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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;

const LIMIT: usize = 12;
const PARALLEL: usize = 4;

#[derive(Clone, Default)]
pub struct Sample {
    pub epoch: u64,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Default)]
pub struct Entry {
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

    pub async fn sample(&mut self) -> Result<Sample, String> {
        let result = timeout(Duration::from_secs(8), self.poll())
            .await
            .unwrap_or_else(|_| Err("Docker 采样超时。".into()));
        if result.is_err() {
            // Renegotiate after a daemon restart and warm up fresh counters.
            *self = Self::new();
        }
        result
    }

    async fn poll(&mut self) -> Result<Sample, String> {
        if self.engine.is_none() {
            self.engine = Some(Engine::connect().await?);
        }
        let docker = &self.engine.as_ref().unwrap().0;
        let options = ListContainersOptionsBuilder::new()
            .filters(&HashMap::from([("status", vec!["running"])]))
            .build();
        let active = docker
            .list_containers(Some(options))
            .await
            .map_err(|_| "无法列出正在运行的容器，请检查 Docker 连接和权限。")?;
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
            .map(|(name, id)| read(docker, name, id))
            .buffered(PARALLEL);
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
        if !entries.is_empty() && next.is_empty() {
            return Err("未能读取容器资源统计，请检查 Docker 状态和权限。".into());
        }
        self.previous = next;
        Ok(Sample {
            epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            entries,
        })
    }
}

async fn read(docker: &Docker, name: String, id: String) -> (Entry, Option<Counters>) {
    let mut entry = Entry {
        id,
        name,
        ..Default::default()
    };
    let query = StatsOptionsBuilder::new()
        .stream(false)
        .one_shot(true)
        .build();
    let response = timeout(
        Duration::from_secs(2),
        docker.stats(&entry.id, Some(query)).try_next(),
    )
    .await;
    let Ok(Ok(Some(stats))) = response else {
        return (entry, None);
    };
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
