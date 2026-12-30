//! Bounded, read-only snapshots of the local Docker daemon. Called by a separate timer.
use crate::engine::Engine;
use bollard::{
    Docker,
    models::{
        ContainerCpuStats, ContainerMemoryStats, ContainerNetworkStats, ContainerSummaryStateEnum,
    },
    query_parameters::{ListContainersOptionsBuilder, StatsOptionsBuilder},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::time::{Instant as Deadline, timeout, timeout_at};

const LIMIT: usize = 12;
const PARALLEL: usize = 4;
// Leave room for a complete stats wave on slow engines, without overlapping
// the next 15-second cycle. Only one list request is in flight.
const LIST_BUDGET: Duration = Duration::from_secs(12);
const SAMPLE_BUDGET: Duration = Duration::from_secs(14);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListIssue {
    Timeout,
    Unavailable,
    Denied,
    Stopped,
    Missing,
}
impl ListIssue {
    pub fn message(self) -> &'static str {
        match self {
            Self::Timeout => "读取容器列表超时，将自动重试。",
            Self::Denied => crate::engine::DENIED,
            Self::Missing => crate::engine::MISSING,
            Self::Stopped => crate::engine::STOPPED,
            Self::Unavailable => "未能读取容器列表，请检查 Docker 服务和权限。",
        }
    }
    fn from_message(msg: String) -> Self {
        match msg.as_str() {
            crate::engine::DENIED => Self::Denied,
            crate::engine::STOPPED => Self::Stopped,
            crate::engine::MISSING => Self::Missing,
            crate::engine::TIMED_OUT => Self::Timeout,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Clone, Default)]
pub struct Sample {
    pub epoch: u64,
    pub entries: Vec<Entry>,
    pub counts: Counts,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Counts {
    pub total: usize,
    pub running: usize,
    pub attention: usize,
    pub first: Option<(String, String, &'static str)>,
}
impl Counts {
    pub fn observe(&mut self, id: &str, name: &str, state: &str, status: &str) {
        self.total += 1;
        self.running += usize::from(state == "running");
        let (reason, problem) = crate::model::container_state(state, status);
        if problem {
            self.attention += 1;
            if self.first.is_none() && id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.first = Some((id.to_owned(), name.chars().take(64).collect(), reason));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StatsIssue {
    Timeout,
    Unavailable,
}
impl StatsIssue {
    pub fn label(self) -> &'static str {
        match self {
            Self::Timeout => "统计超时",
            Self::Unavailable => "统计不可用",
        }
    }
}

#[derive(Clone, Default)]
pub struct Entry {
    pub issue: Option<StatsIssue>,
    pub id: String,
    pub name: String,
    pub cpu: Option<f64>,
    pub memory: Option<u64>,
    pub network: Option<u64>,
}

struct Counters {
    at: Instant,
    cpu: Option<ContainerCpuStats>,
    interfaces: HashMap<String, ContainerNetworkStats>,
}

// Docker CPU percentages are per core. A container can exceed 100%.
fn cpu_percent(now: &ContainerCpuStats, old: &ContainerCpuStats) -> Option<f64> {
    let usage = now.cpu_usage.as_ref()?;
    let cores = now
        .online_cpus
        .filter(|&n| n > 0)
        .or_else(|| Some(usage.percpu_usage.as_ref()?.len() as u32))?;
    let total = usage
        .total_usage?
        .checked_sub(old.cpu_usage.as_ref()?.total_usage?)?;
    let system = now.system_cpu_usage?.checked_sub(old.system_cpu_usage?)?;
    (cores > 0 && system > 0).then(|| 100.0 * cores as f64 * total as f64 / system as f64)
}

fn memory_bytes(mem: &ContainerMemoryStats) -> Option<u64> {
    let Some(used) = mem.usage else {
        return mem.privateworkingset;
    };
    // The Docker CLI excludes inactive file pages on both cgroup v1 and v2.
    let cache = mem
        .stats
        .as_ref()
        .and_then(|stats| {
            stats
                .get("total_inactive_file")
                .or_else(|| stats.get("inactive_file"))
        })
        .copied()
        .filter(|&n| n < used)
        .unwrap_or_default();
    Some(used - cache)
}

fn network_rate(now: &Counters, old: &Counters) -> Option<u64> {
    let elapsed = now.at.checked_duration_since(old.at)?.as_secs_f64();
    if elapsed == 0. || now.interfaces.is_empty() || now.interfaces.len() != old.interfaces.len() {
        return None;
    }
    // A reset in one interface/direction must not be hidden by traffic on another.
    let bytes = now.interfaces.iter().try_fold(0u64, |sum, (name, net)| {
        let prev = old.interfaces.get(name)?;
        sum.checked_add(net.rx_bytes?.checked_sub(prev.rx_bytes?)?)?
            .checked_add(net.tx_bytes?.checked_sub(prev.tx_bytes?)?)
    })?;
    Some((bytes as f64 / elapsed).round() as u64)
}

#[derive(Default)]
pub struct Collector {
    engine: Option<Engine>,
    previous: HashMap<String, Counters>,
}

impl Collector {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn sample(&mut self) -> Result<Sample, ListIssue> {
        self.sample_with_budget(LIST_BUDGET).await
    }

    async fn sample_with_budget(&mut self, budget: Duration) -> Result<Sample, ListIssue> {
        let deadline = Deadline::now() + SAMPLE_BUDGET;
        // Only an unavailable list invalidates container states. Keep collected
        // values even if later requests for individual metrics miss the deadline.
        let listed = timeout(budget, self.discover())
            .await
            .map_err(|_| ListIssue::Timeout)
            .and_then(|r| r.map_err(ListIssue::from_message));
        let active = match listed {
            Ok(rows) => rows,
            Err(reason) => {
                *self = Self::new();
                return Err(reason);
            }
        };
        let epoch = crate::host::unix_seconds();
        let docker = &self.engine.as_ref().unwrap().0;
        // Count all states before bounding the more expensive stats requests.
        let mut counts = Counts::default();
        for s in &active {
            counts.observe(
                s.id.as_deref().unwrap_or_default(),
                s.names
                    .as_ref()
                    .and_then(|v| v.first())
                    .map_or("未命名", |s| s.trim_start_matches('/')),
                &s.state
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                s.status.as_deref().unwrap_or_default(),
            );
        }
        let mut targets: Vec<_> = active
            .into_iter()
            .filter_map(|s| {
                let id = s.id?;
                if s.state != Some(ContainerSummaryStateEnum::RUNNING)
                    || id.len() != 64
                    || !id.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return None;
                }
                let name = s
                    .names?
                    .into_iter()
                    .next()?
                    .trim_start_matches('/')
                    .to_owned();
                Some((name, id))
            })
            .collect();
        targets.sort_unstable();
        targets.truncate(LIMIT);
        let mut results = stream::iter(targets)
            .map(|(name, id)| read(docker, name, id, deadline))
            .buffer_unordered(PARALLEL);
        let mut entries = Vec::new();
        let mut next = HashMap::new();
        while let Some((mut entry, current)) = results.next().await {
            if let Some(now) = current {
                if let Some(old) = self.previous.get(&entry.id) {
                    entry.cpu = now
                        .cpu
                        .as_ref()
                        .zip(old.cpu.as_ref())
                        .and_then(|(a, b)| cpu_percent(a, b));
                    entry.network = network_rate(&now, old);
                }
                next.insert(entry.id.clone(), now);
            }
            entries.push(entry);
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        self.previous = next;
        Ok(Sample {
            epoch,
            entries,
            counts,
        })
    }

    async fn discover(&mut self) -> Result<Vec<bollard::models::ContainerSummary>, String> {
        if self.engine.is_none() {
            self.engine = Some(Engine::connect().await?);
        }
        let docker = &self.engine.as_ref().unwrap().0;
        let options = ListContainersOptionsBuilder::new().all(true).build();
        docker
            .list_containers(Some(options))
            .await
            .map_err(crate::engine::explain)
    }
}

async fn read(
    docker: &Docker,
    name: String,
    id: String,
    deadline: Deadline,
) -> (Entry, Option<Counters>) {
    let mut entry = Entry {
        id,
        name,
        ..Default::default()
    };
    let query = StatsOptionsBuilder::new()
        .stream(false)
        .one_shot(true)
        .build();
    let now = Deadline::now();
    if now >= deadline {
        entry.issue = Some(StatsIssue::Timeout);
        return (entry, None);
    }
    let response = timeout_at(
        deadline.min(now + Duration::from_secs(2)),
        docker.stats(&entry.id, Some(query)).try_next(),
    )
    .await;
    let Ok(Ok(Some(stats))) = response else {
        entry.issue = Some(if response.is_err() {
            StatsIssue::Timeout
        } else {
            StatsIssue::Unavailable
        });
        return (entry, None);
    };
    if stats.cpu_stats.is_none()
        && stats.memory_stats.is_none()
        && stats.networks.as_ref().is_none_or(HashMap::is_empty)
    {
        entry.issue = Some(StatsIssue::Unavailable);
        return (entry, None);
    }
    entry.memory = stats.memory_stats.as_ref().and_then(memory_bytes);
    let counters = Counters {
        at: Instant::now(),
        cpu: stats.cpu_stats,
        interfaces: stats.networks.unwrap_or_default(),
    };
    (entry, Some(counters))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::ContainerCpuUsage;

    #[tokio::test]
    async fn a_list_stays_current_when_some_or_all_counters_fail() {
        use axum::{
            Router,
            extract::State,
            http::{StatusCode, Uri},
        };
        use serde_json::json;
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };
        async fn fake(State(phase): State<Arc<AtomicU8>>, uri: Uri) -> (StatusCode, String) {
            let phase = phase.load(Ordering::SeqCst);
            let err = (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"message":"private-error"}"#.into(),
            );
            if uri.path().ends_with("/containers/json") && phase == 5 {
                return (StatusCode::FORBIDDEN, r#"{"message":"denied"}"#.into());
            }
            if uri.path().ends_with("/containers/json") && phase == 4 {
                std::future::pending::<()>().await;
            }
            if uri.path().ends_with("/containers/json") && phase != 3 {
                let all: Vec<_> = (1..=13)
                    .rev()
                    .map(|n| {
                        json!({
                            "Id":format!("{n:064x}"),"Names":[format!("/demo-{n:02}")],
                            "State":"running","Status":"Up 5 seconds"
                        })
                    })
                    .collect();
                return (StatusCode::OK, serde_json::to_string(&all).unwrap());
            }
            if uri.path().ends_with("/stats")
                && (phase == 0 || phase == 1 && !uri.path().contains(&format!("{:064x}", 1)))
            {
                return (StatusCode::OK,r#"{"memory_stats":{"usage":42},"networks":{"eth0":{"rx_bytes":100,"tx_bytes":300}}}"#.into());
            }
            err
        }
        let phase = Arc::new(AtomicU8::new(0));
        let router = Router::new().fallback(fake).with_state(phase.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Docker::connect_with_http(&addr, 3, bollard::API_DEFAULT_VERSION).unwrap();
        let (expired, counters) =
            read(&client, "slow".into(), "b".repeat(64), Deadline::now()).await;
        assert_eq!(expired.issue, Some(StatsIssue::Timeout));
        assert!(counters.is_none());
        let mut collector = Collector {
            engine: Some(Engine(client)),
            ..Default::default()
        };
        let healthy = collector.sample().await.unwrap();
        assert_eq!(healthy.entries.len(), 12);
        assert_eq!(healthy.counts.running, 13);
        assert!(
            healthy
                .entries
                .iter()
                .all(|e| e.memory == Some(42) && e.issue.is_none())
        );
        phase.store(1, Ordering::SeqCst);
        let partial = collector.sample().await.unwrap();
        assert_eq!(partial.entries[0].name, "demo-01");
        assert_eq!(partial.entries[0].issue, Some(StatsIssue::Unavailable));
        assert_eq!(partial.entries[0].memory, None);
        assert!(
            partial.entries[1..]
                .iter()
                .all(|e| e.network == Some(0) && e.issue.is_none())
        );
        phase.store(2, Ordering::SeqCst);
        let stats_down = collector.sample().await.unwrap();
        assert_eq!(stats_down.counts.running, 13);
        assert!(
            stats_down
                .entries
                .iter()
                .all(|e| e.issue.is_some() && e.memory.is_none() && e.network.is_none())
        );
        assert!(collector.previous.is_empty());
        phase.store(0, Ordering::SeqCst);
        let recovered = collector.sample().await.unwrap();
        assert!(
            recovered
                .entries
                .iter()
                .all(|e| e.issue.is_none() && e.memory == Some(42) && e.network.is_none())
        );
        phase.store(3, Ordering::SeqCst);
        let error = collector.sample().await.err().unwrap();
        assert_eq!(error, ListIssue::Unavailable);
        assert!(collector.previous.is_empty() && collector.engine.is_none());
        phase.store(5, Ordering::SeqCst);
        let client = Docker::connect_with_http(&addr, 3, bollard::API_DEFAULT_VERSION).unwrap();
        collector.engine = Some(Engine(client));
        assert_eq!(collector.sample().await.err(), Some(ListIssue::Denied));
        phase.store(4, Ordering::SeqCst);
        let client = Docker::connect_with_http(&addr, 3, bollard::API_DEFAULT_VERSION).unwrap();
        collector.engine = Some(Engine(client));
        let delayed = collector
            .sample_with_budget(Duration::from_millis(30))
            .await;
        assert_eq!(delayed.err(), Some(ListIssue::Timeout));
        assert!(collector.engine.is_none());
        server.abort();
    }

    #[test]
    fn cpu_handles_multiple_cores_idle_and_counter_resets() {
        let stats = |n, system| ContainerCpuStats {
            cpu_usage: Some(ContainerCpuUsage {
                total_usage: Some(n),
                ..Default::default()
            }),
            system_cpu_usage: Some(system),
            online_cpus: Some(4),
            ..Default::default()
        };
        let old = stats(5, 50);
        assert_eq!(cpu_percent(&stats(25, 100), &old), Some(160.));
        assert_eq!(cpu_percent(&stats(5, 100), &old), Some(0.));
        assert_eq!(cpu_percent(&stats(3, 100), &old), None);
        assert_eq!(cpu_percent(&old, &old), None);
    }

    #[test]
    fn cache_is_subtracted_once_for_both_cgroup_versions() {
        for key in ["total_inactive_file", "inactive_file"] {
            let stats = ContainerMemoryStats {
                usage: Some(100),
                stats: Some(HashMap::from([(key.into(), 20)])),
                ..Default::default()
            };
            assert_eq!(memory_bytes(&stats), Some(80));
        }
        assert_eq!(memory_bytes(&ContainerMemoryStats::default()), None);
    }

    #[test]
    fn network_requires_comparable_samples() {
        let at = Instant::now();
        let stats = |rx, tx, t| Counters {
            at: at + Duration::from_secs(t),
            cpu: None,
            interfaces: HashMap::from([(
                "eth0".into(),
                ContainerNetworkStats {
                    rx_bytes: Some(rx),
                    tx_bytes: Some(tx),
                    ..Default::default()
                },
            )]),
        };
        let old = stats(10, 20, 0);
        assert_eq!(network_rate(&stats(20, 30, 2), &old), Some(10));
        assert_eq!(network_rate(&stats(9, 200, 2), &old), None);
        assert_eq!(network_rate(&old, &old), None);
    }
}
