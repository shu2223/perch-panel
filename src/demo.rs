//! Isolated preview. No system probes, sockets, files or background services.
use crate::{
    host::{Count, HISTORY, Host, Interface, Point, Process, unix_seconds},
    model::{Action, Installation, Plan, Resource, ResourceLimits, SavedVolume, Service, Snapshot},
};
use rand::{Rng, SeedableRng, rngs::SmallRng};
use std::sync::OnceLock;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// One deterministic hour of correlated activity. Bursts fall off gradually,
/// while RAM and load respond to longer changes in activity.
fn demo_trace() -> Vec<Point> {
    let mut rng = SmallRng::seed_from_u64(8239);
    let (mut burst, mut noise, mut traffic, mut writes) = (0.0_f64, 0., 0., 0.);
    let (mut memory, mut load) = (46.0_f64, [0.84_f64; 3]);
    (0..HISTORY)
        .map(|i| {
            burst *= 0.90;
            if rng.random_ratio(1, 135) || i == HISTORY - 26 {
                burst = rng.random_range(18.0..48.0);
            }
            noise = 0.78 * noise + rng.random_range(-3.5..3.5);
            let cpu = (20. + noise + burst + rng.random_range(-2.5..2.5)).clamp(7., 85.);
            memory += (46. + burst * 0.10 - memory) * 0.045 + rng.random_range(-0.12..0.12);
            for (v, window) in load.iter_mut().zip([60., 300., 900.]) {
                *v += (cpu / 25. - *v) * 3. / window;
            }
            traffic = 0.72 * traffic + rng.random_range(-0.4..0.45);
            writes *= 0.64;
            if rng.random_ratio(1, 28) {
                writes = rng.random_range(2.0..8.0);
            }
            let bytes = |mib: f64| (mib.max(0.) * MIB as f64) as u64;
            Point {
                disk_available: true,
                ram_available: true,
                net_available: true,
                cpu: cpu as f32,
                memory: memory as f32,
                disk: 62.,
                load: Some(load),
                disk_read: Some(bytes(rng.random_range(0.01..0.34) + burst * 0.09)),
                disk_write: Some(bytes(rng.random_range(0.01..0.60) + writes + burst * 0.05)),
                rx: bytes(1.3 + traffic + burst * 0.1 + rng.random_range(0.0..0.52)),
                tx: bytes(0.46 + traffic * 0.42 + burst * 0.04 + rng.random_range(0.0..0.32)),
                ..Point::default()
            }
        })
        .collect()
}

pub fn host(tick: u64) -> Host {
    static TRACE: OnceLock<(u64, Vec<Point>)> = OnceLock::new();
    let (start, wave) = TRACE.get_or_init(|| (unix_seconds(), demo_trace()));
    let epoch = start.saturating_add(tick.saturating_mul(3));
    let now = (tick % HISTORY as u64) as usize;
    let current = wave[now];
    let total = |base: u64, f: fn(&Point) -> u64| {
        let cycle = wave
            .iter()
            .map(f)
            .sum::<u64>()
            .saturating_mul(tick / HISTORY as u64);
        let tail = wave[1..=now].iter().map(f).sum::<u64>();
        base.saturating_add(cycle.saturating_add(tail).saturating_mul(3))
    };
    let mut traffic = [Count::default(); 3];
    for i in 1..=HISTORY {
        let at = epoch.saturating_sub((HISTORY - i) as u64 * 3);
        let p = wave[(now + i) % HISTORY];
        for (bucket, include) in
            traffic
                .iter_mut()
                .zip([at / 60 + 60 > epoch / 60, at / 86400 == epoch / 86400, true])
        {
            if include {
                bucket.rx += p.rx * 3;
                bucket.tx += p.tx * 3;
                bucket.elapsed += std::time::Duration::from_secs(3);
            }
        }
    }
    Host {
        traffic,
        interfaces: vec![Interface {
            name: "ens3".into(),
            rx: current.rx,
            tx: current.tx,
            rx_total: total(183 * GIB, |p| p.rx),
            tx_total: total(72 * GIB, |p| p.tx),
        }],
        hostname: "ubuntu-sg-01".into(),
        os: "Ubuntu 24.04 LTS".into(),
        kernel: "6.8.0-60-generic".into(),
        arch: "x86_64".into(),
        cpu_model: "AMD EPYC 7B13".into(),
        mount: "/".into(),
        cores: 4,
        cpu: current.cpu,
        mem_total: 8 * GIB,
        mem_used: (8. * GIB as f32 * current.memory / 100.) as u64,
        disk_total: 80 * GIB,
        disk_used: 80 * GIB * 62 / 100,
        net_available: true,
        rx: current.rx,
        tx: current.tx,
        rx_total: total(183 * GIB, |p| p.rx),
        tx_total: total(72 * GIB, |p| p.tx),
        uptime: tick.saturating_mul(3).saturating_add(14 * 86400 + 22767),
        load: current.load,
        process_count: 11,
        processes: [
            ("mariadbd", 1340, 6.3, 548),
            ("apache2", 1892, 4.9, 126),
            ("node", 2574, 3.6, 193),
            ("dockerd", 914, 1.8, 91),
            ("systemd", 1, 0.4, 13),
            ("demo-worker", 3155, 0.3, 680),
            ("sshd", 781, 0.2, 14),
            ("apache2", 1893, 0.2, 47),
            ("apache2", 1894, 0.1, 28),
            ("cron", 825, 0.1, 4),
            ("systemd-journal", 392, 0.0, 35),
        ]
        .into_iter()
        .map(|(name, pid, cpu, mib)| Process {
            name: name.into(),
            pid,
            cpu: if pid == 1892 {
                cpu + (tick as f32 * 0.73).sin() * 0.95
            } else {
                cpu
            },
            memory: if pid == 1892 {
                (mib + (tick % 7) * 2) * MIB
            } else {
                mib * MIB
            },
        })
        .collect(),
        ready: true,
        history: (1..=HISTORY)
            .map(|i| Point {
                epoch: epoch.saturating_sub((HISTORY - i) as u64 * 3),
                ..wave[(now + i) % HISTORY]
            })
            .collect(),
    }
}

pub struct Demo(Snapshot, pub(crate) Option<crate::vpn::Preview>);

fn resource(name: &str, detail: &str) -> Resource {
    Resource {
        name: name.into(),
        detail: detail.into(),
        ..Default::default()
    }
}

fn id() -> String {
    format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    )
}

impl Default for Demo {
    fn default() -> Self {
        let mut snapshot = Snapshot {
            version: "28.2.2".into(),
            networks: vec![
                resource("blog_default", "bridge"),
                resource("bridge", "bridge"),
                resource("host", "host"),
                resource("none", "null"),
            ],
            ..Snapshot::default()
        };
        for (name, image, size, port, volume, path) in [
            (
                "blog-web-1",
                "wordpress:6-apache",
                "698 MiB",
                "8088 → 80",
                "blog_site",
                "/var/www/html",
            ),
            (
                "blog-db-1",
                "mariadb:11.4",
                "331 MiB",
                "",
                "blog_db",
                "/var/lib/mysql",
            ),
            (
                "status-page",
                "louislam/uptime-kuma:1",
                "437 MiB",
                "3101 → 3001",
                "kuma_data",
                "/app/data",
            ),
            (
                "grafana",
                "grafana/grafana:12",
                "752 MiB",
                "3000 → 3000",
                "grafana_data",
                "/var/lib/grafana",
            ),
            (
                "prometheus",
                "prom/prometheus:v3.5.0",
                "302 MiB",
                "9090 → 9090",
                "prometheus_data",
                "/prometheus",
            ),
            (
                "gitea",
                "gitea/gitea:1.24",
                "351 MiB",
                "3200 → 3000",
                "gitea_data",
                "/data",
            ),
            (
                "redis-cache",
                "redis:7-alpine",
                "41 MiB",
                "",
                "redis_data",
                "/data",
            ),
        ] {
            let blog = name.starts_with("blog-");
            let stopped = name == "redis-cache";
            let image_id = format!("sha256:{}", id());
            snapshot.images.push(Resource {
                id: image_id.clone(),
                ..resource(image, size)
            });
            snapshot.volumes.push(resource(volume, "local"));
            snapshot.services.push(Service {
                id: id(),
                image_id,
                name: name.into(),
                image: image.into(),
                state: if stopped { "exited" } else { "running" }.into(),
                status: if stopped {
                    "Exited (0) 2 hours ago"
                } else {
                    "Up 6 days"
                }
                .into(),
                ports: if port.is_empty() {
                    vec![]
                } else {
                    vec![format!("127.0.0.1:{port}/tcp")]
                },
                mounts: vec![format!("{volume} → {path}")],
                networks: vec![if blog { "blog_default" } else { "bridge" }.into()],
                project: blog.then(|| "blog".into()),
                compose_service: blog.then(|| {
                    if name == "blog-web-1" {
                        "web".into()
                    } else {
                        "db".into()
                    }
                }),
                depends_on: if name == "blog-web-1" {
                    vec!["db".into()]
                } else {
                    vec![]
                },
                volume_names: vec![volume.into()],
                ..Default::default()
            });
        }
        snapshot.volumes.push(resource("archive_old", "local"));
        snapshot.images.push(Resource {
            id: format!("sha256:{}", id()),
            ..resource("nginx:stable", "51 MiB")
        });
        snapshot
            .networks
            .push(resource("migration_private", "bridge"));
        Self(snapshot, None)
    }
}

const MISSING: &str = "未找到演示容器，请刷新。";
const BUSY: &str = "端口已被占用，请换一个端口或停止占用它的服务。";

fn fixture(pid: u32) -> Option<(&'static str, &'static str)> {
    match pid {
        1340 => Some(("blog-db-1", "mariadb:11.4")),
        1892..=1894 => Some(("blog-web-1", "wordpress:6-apache")),
        2574 => Some(("status-page", "louislam/uptime-kuma:1")),
        _ => None,
    }
}

impl Demo {
    pub(crate) fn container_for_pid(&self, pid: u32) -> Option<&Service> {
        let (name, image) = fixture(pid)?;
        self.0
            .services
            .iter()
            .find(|s| s.state == "running" && s.name == name && s.image == image)
    }
    pub(crate) fn filter_processes(&self, host: &mut Host) {
        host.processes.retain(|proc| {
            fixture(proc.pid).is_none() || self.container_for_pid(proc.pid).is_some()
        });
        host.process_count = host.processes.len();
    }
    pub fn snapshot(&self) -> Snapshot {
        self.0.clone()
    }

    pub fn logs(&self, id: &str) -> Result<String, String> {
        let s = self.0.services.iter().find(|s| s.id == id).ok_or(MISSING)?;
        let event = if s.state == "running" {
            "服务已就绪"
        } else {
            "收到停止信号，已正常退出"
        };
        Ok(format!(
            "[演示] {} · {}\n[INFO] 正在初始化服务\n[INFO] {event}",
            s.name, s.image
        ))
    }

    fn busy(&self, binding: &str, except: &str) -> bool {
        self.0.services.iter().any(|s| {
            s.id != except
                && s.state == "running"
                && s.ports
                    .iter()
                    .any(|p| p.split_whitespace().next() == Some(binding))
        })
    }

    pub fn act(&mut self, id: &str, action: Action) -> Result<(), String> {
        let i = self
            .0
            .services
            .iter()
            .position(|s| s.id == id)
            .ok_or(MISSING)?;
        let stop = action == Action::Stop;
        if !stop
            && self.0.services[i]
                .ports
                .iter()
                .filter_map(|p| p.split_whitespace().next())
                .any(|p| self.busy(p, id))
        {
            return Err(BUSY.into());
        }
        let s = &mut self.0.services[i];
        s.state = if stop { "exited" } else { "running" }.into();
        s.status = if stop {
            "Exited (0) just now"
        } else {
            "Up a few seconds"
        }
        .into();
        Ok(())
    }

    pub fn remove(&mut self, key: &str) -> Result<(), String> {
        let list = &mut self.0.services;
        let index = list
            .iter()
            .position(|s| s.id == key && s.state == "exited" && s.project.is_none())
            .ok_or(MISSING)?;
        list.remove(index);
        Ok(())
    }
    pub fn replace(
        &mut self,
        key: &str,
        backup: &str,
        previous: Option<String>,
        limits: Option<ResourceLimits>,
    ) -> Result<String, String> {
        let list = &mut self.0.services;
        let index = list.iter().position(|s| s.id == key).ok_or(MISSING)?;
        let name = list[index].name.clone();
        let target = if let Some(prev) = previous {
            list.iter().position(|s| s.id == prev).ok_or(MISSING)?
        } else {
            if list.len() >= 32 {
                return Err("演示环境最多容纳 32 个容器。".into());
            }
            let mut other = list[index].clone();
            other.id = id();
            let info = other.installed.as_mut().ok_or(MISSING)?;
            info.previous = Some(key.into());
            if let Some(limits) = limits {
                info.limits = limits;
            } else {
                other.image_id = format!("sha256:{}", other.id);
                for image in &mut self.0.images {
                    if image.name == other.image {
                        image.name = image.id.chars().skip(7).take(12).collect();
                    }
                }
                self.0.images.push(Resource {
                    id: other.image_id.clone(),
                    ..resource(&other.image, "演示镜像")
                });
            }
            list.push(other);
            list.len() - 1
        };
        list[index].name = backup.into();
        list[index].state = "exited".into();
        list[index].status = "Exited (0) just now".into();
        list[target].name = name;
        list[target].state = "running".into();
        list[target].status = "Up a few seconds".into();
        Ok(list[target].id.clone())
    }

    pub fn deploy(&mut self, plan: &Plan) -> Result<String, String> {
        if self.0.services.len() >= 32 {
            return Err("演示环境最多容纳 32 个容器。".into());
        }
        if self.0.services.iter().any(|s| s.name == plan.name) {
            return Err("名称已被使用，请换一个名称。".into());
        }
        let binding = format!("127.0.0.1:{}", plan.port);
        if self.busy(&binding, "") {
            return Err(BUSY.into());
        }
        let id = id();
        let mut s = Service {
            id: id.clone(),
            name: plan.name.clone(),
            image: plan.image.into(),
            state: "running".into(),
            status: "Up a few seconds".into(),
            ports: vec![format!("{binding} → {}/tcp", plan.internal)],
            networks: vec!["bridge".into()],
            ..Service::default()
        };
        if let Some(path) = plan.data_path {
            let volume = plan
                .volume
                .clone()
                .unwrap_or_else(|| format!("perch-{}-{}", plan.name, &id[..16]));
            if plan.volume.is_none() {
                self.0.volumes.push(resource(&volume, "local"));
            }
            s.volume_names.push(volume.clone());
            s.mounts.push(format!("{volume} → {path}"));
        }
        let app = Installation {
            limits: plan.limits,
            original: plan.name.clone(),
            image: plan.image.into(),
            port: plan.port,
            volume: s.volume_names.first().cloned(),
            previous: None,
        };
        if let Some(name) = app.volume.clone()
            && plan.volume.is_none()
        {
            self.0.saved.push(SavedVolume {
                name,
                app: app.clone(),
            });
        }
        s.installed = Some(app);
        if let Some(image) = self.0.images.iter().find(|image| image.name == plan.image) {
            s.image_id = image.id.clone();
        } else {
            s.image_id = format!("sha256:{id}");
            self.0.images.push(Resource {
                id: s.image_id.clone(),
                ..resource(plan.image, "演示镜像")
            });
        }
        self.0.services.insert(0, s);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_trace_rolls_forward_without_rewriting_earlier_samples() {
        for tick in [0, 1, 5, HISTORY as u64 - 1, HISTORY as u64] {
            let a = host(tick);
            let b = host(tick + 1);
            assert_eq!(a.history.len(), HISTORY);
            assert_eq!(a.history[1..], b.history[..HISTORY - 1]);
            let current = b.history.last().unwrap();
            assert_eq!(current.epoch - b.history[0].epoch, 3597);
            assert_eq!(current.cpu, b.cpu);
            assert_eq!(current.load, b.load);
            assert_eq!(current.rx, b.rx);
            assert_eq!(b.rx_total - a.rx_total, 3 * b.rx);
            assert_eq!(b.tx_total - a.tx_total, 3 * b.tx);
            assert!(current.disk_write.is_some() && current.disk_read.is_some());
        }
    }
}
