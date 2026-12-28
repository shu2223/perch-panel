//! One local sampler per host. Only bounded resource samples are persisted.
pub(crate) mod metrics;
mod traffic;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sysinfo::{
    Disk, DiskRefreshKind, Disks, MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, Networks,
    ProcessRefreshKind, ProcessesToUpdate, System,
};
pub use traffic::{Count, Interface};

pub const HISTORY: usize = 1200;
const TOP: usize = 5;

/// Byte counts except for rx/tx (bytes per second), uptime (seconds) and cpu (%).
/// A zero capacity indicates missing data. Rates are valid only when ready.
#[derive(Clone, Default)]
pub struct Host {
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub cpu_model: String,
    pub mount: String,
    pub cores: usize,
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disk_used: u64,
    pub disk_total: u64,
    pub net_available: bool,
    pub rx: u64,
    pub tx: u64,
    pub interfaces: Vec<Interface>,
    pub traffic: [Count; 3],
    pub rx_total: u64,
    pub tx_total: u64,
    pub uptime: u64,
    pub load: Option<[f64; 3]>,
    pub process_count: usize,
    pub processes: Vec<Process>,
    pub ready: bool,
    pub history: Vec<Point>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    #[serde(skip)]
    pub previous: bool,
    pub epoch: u64,
    pub disk_available: bool,
    pub ram_available: bool,
    pub net_available: bool,
    pub cpu: f32,
    pub memory: f32,
    pub disk: f32,
    pub disk_read: Option<u64>,
    pub disk_write: Option<u64>,
    pub load: Option<[f64; 3]>,
    pub rx: u64,
    pub tx: u64,
}

#[derive(Clone, Default)]
pub struct Process {
    pub name: String,
    pub pid: u32,
    pub cpu: f32,
    pub memory: u64,
}

impl Process {
    pub(crate) fn matches(&self, lowercase: &str) -> bool {
        self.name.to_lowercase().contains(lowercase) || self.pid.to_string() == lowercase
    }
}

pub struct Monitor {
    system: Option<System>,
    networks: Option<Networks>,
    disk: Option<Disk>,
    disk_stat: Option<PathBuf>,
    sectors: Option<(u64, u64)>,
    history: VecDeque<Point>,
    last: Option<Instant>,
    host: Host,
    traffic: traffic::Traffic,
    restored: Option<(u64, u64)>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new()
    }
}

impl Monitor {
    pub fn new() -> Self {
        #[cfg(windows)]
        let mount = format!(
            "{}\\",
            std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
        );
        #[cfg(not(windows))]
        let mount = "/".to_owned();

        // Keep just the root volume. Other mounts can be slow network filesystems.
        let disk = Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing())
            .ok()
            .map(Vec::from)
            .and_then(|disks| {
                disks
                    .into_iter()
                    .find(|d| d.mount_point() == Path::new(&mount))
            });
        Self {
            system: System::new().ok(),
            networks: Networks::new().ok(),
            disk,
            disk_stat: if cfg!(target_os = "linux") {
                std::fs::read_to_string("/proc/self/mountinfo")
                    .ok()
                    .and_then(|mounts| root_stat_path(&mounts))
            } else {
                None
            },
            sectors: None,
            history: VecDeque::with_capacity(HISTORY),
            last: None,
            traffic: Default::default(),
            restored: None,
            host: Host {
                mount,
                hostname: System::host_name().unwrap_or_else(|_| "本机".into()),
                os: System::long_os_version().unwrap_or_else(|_| std::env::consts::OS.into()),
                kernel: System::kernel_version().unwrap_or_else(|_| "—".into()),
                arch: System::cpu_arch(),
                ..Host::default()
            },
        }
    }

    /// Call from a single background worker, e.g. every three seconds.
    pub fn sample(&mut self) -> Host {
        let now = Instant::now();
        let elapsed = self.last.map(|last| now.duration_since(last));
        if elapsed.is_some_and(|dt| dt < MINIMUM_CPU_UPDATE_INTERVAL) {
            return self.snapshot();
        }
        self.last = Some(now);
        let counters = self
            .disk_stat
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|stats| sector_counts(&stats));
        let io = disk_rates(self.sectors, counters, elapsed.unwrap_or_default());
        self.sectors = counters;
        let h = &mut self.host;
        h.ready = elapsed.is_some();
        h.uptime = System::uptime().unwrap_or_default();
        #[cfg(not(windows))]
        {
            h.load = System::load_average()
                .ok()
                .map(|v| [v.one, v.five, v.fifteen]);
        }
        if let Some(nets) = &mut self.networks {
            nets.refresh(true);
            let amount = h.update_network(nets, elapsed.unwrap_or_default());
            h.traffic = self.traffic.record(unix_seconds(), amount);
        }
        if let Some(sys) = &mut self.system {
            // On Linux sysinfo refreshes global CPU counters at the end of a
            // process scan with CPU enabled. An extra read before a slow scan
            // would divide a full round of process time by just the scan time.
            #[cfg(not(target_os = "linux"))]
            sys.refresh_cpu_usage();
            sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .without_tasks()
                    .with_cpu()
                    .with_memory(),
            );
            h.cores = sys.cpus().len();
            if h.cpu_model.is_empty()
                && let Some(cpu) = sys.cpus().first()
            {
                h.cpu_model = cpu.brand().trim().to_owned();
            }
            h.cpu = if h.ready {
                cpu_percent(sys.global_cpu_usage())
            } else {
                0.0
            };
            h.mem_total = sys.total_memory();
            h.mem_used = sys.used_memory().min(h.mem_total);
            h.update_processes(sys);
        }
        if let Some(disk) = &mut self.disk {
            h.disk_total = if disk.refresh_specifics(DiskRefreshKind::nothing().with_storage()) {
                disk.total_space()
            } else {
                0
            };
            h.disk_used = h.disk_total.saturating_sub(disk.available_space());
        }
        if h.ready {
            let point = Point {
                previous: false,
                epoch: unix_seconds(),
                disk_available: h.disk_total != 0,
                ram_available: h.mem_total != 0,
                net_available: h.net_available,
                cpu: h.cpu,
                memory: percent(h.mem_used, h.mem_total),
                disk: percent(h.disk_used, h.disk_total),
                disk_read: io.map(|v| v.0),
                disk_write: io.map(|v| v.1),
                load: h.load,
                rx: h.rx,
                tx: h.tx,
            };
            record(&mut self.history, point);
        }
        self.check_capacity();
        self.snapshot()
    }

    fn snapshot(&self) -> Host {
        // Renderers get a contiguous immutable view. Only the sampler owns the ring.
        Host {
            history: self.history.iter().copied().collect(),
            ..self.host.clone()
        }
    }
}

impl Host {
    fn update_network(&mut self, nets: &Networks, elapsed: Duration) -> Count {
        self.interfaces.clear();
        self.net_available = false;
        self.rx_total = 0;
        self.tx_total = 0;
        let (mut rx, mut tx) = (0u64, 0u64);
        for (name, net) in nets {
            if !include_interface(&name.to_string_lossy()) {
                continue;
            }
            self.net_available = true;
            if self.interfaces.len() < 256 {
                self.interfaces.push(Interface {
                    name: name.to_string_lossy().into_owned(),
                    rx: rate(net.received(), elapsed),
                    tx: rate(net.transmitted(), elapsed),
                    rx_total: net.total_received(),
                    tx_total: net.total_transmitted(),
                });
            }
            self.rx_total = self.rx_total.saturating_add(net.total_received());
            self.tx_total = self.tx_total.saturating_add(net.total_transmitted());
            // sysinfo tracks deltas per interface, including new and reset counters.
            rx = rx.saturating_add(net.received());
            tx = tx.saturating_add(net.transmitted());
        }
        self.rx = rate(rx, elapsed);
        self.tx = rate(tx, elapsed);
        self.interfaces.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Count {
            rx,
            tx,
            elapsed: if self.net_available {
                elapsed
            } else {
                Duration::ZERO
            },
        }
    }

    fn update_processes(&mut self, sys: &System) {
        // PID 0 on Windows accounts for idle time. Avoid collecting cmdline or env.
        let mut processes: Vec<_> = sys
            .processes()
            .values()
            .filter(|p| p.pid().as_u32() != 0)
            .collect();
        self.process_count = processes.len();
        let cpu = |p: &sysinfo::Process| {
            if self.ready {
                cpu_percent(p.cpu_usage() / self.cores.max(1) as f32)
            } else {
                0.0
            }
        };
        let order = |a: &&sysinfo::Process, b: &&sysinfo::Process| {
            cpu(b)
                .total_cmp(&cpu(a))
                .then_with(|| b.memory().cmp(&a.memory()))
                .then_with(|| a.pid().cmp(&b.pid()))
        };
        if processes.len() > TOP {
            processes.select_nth_unstable_by(TOP, order);
        }
        // The overview needs only the top five. Sort the full list on demand.
        let count = processes.len().min(TOP);
        processes[..count].sort_unstable_by(order);
        self.processes = processes
            .into_iter()
            .map(|p| Process {
                name: p.name().to_string_lossy().into_owned(),
                pid: p.pid().as_u32(),
                cpu: cpu(p),
                memory: p.memory(),
            })
            .collect();
    }
}

pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn record(history: &mut VecDeque<Point>, point: Point) {
    if history.back().is_some_and(|p| p.epoch > point.epoch) {
        history.clear();
    }
    if history.back().is_some_and(|p| p.epoch == point.epoch) {
        history.pop_back();
    }
    while history.len() >= HISTORY
        || history
            .front()
            .is_some_and(|p| point.epoch.saturating_sub(p.epoch) >= 3600)
    {
        history.pop_front();
    }
    history.push_back(point);
}

// mountinfo fields 3 and 5 identify the device and mount point. This also works
// with LVM and /dev/root aliases and avoids adding up unrelated disks.
fn root_stat_path(mountinfo: &str) -> Option<PathBuf> {
    mountinfo.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (major, minor) = fields.nth(2)?.split_once(':')?;
        if fields.nth(1)? != "/" {
            return None;
        }
        let major = major.parse::<u32>().ok()?;
        let minor = minor.parse::<u32>().ok()?;
        (major != 0).then(|| PathBuf::from(format!("/sys/dev/block/{major}:{minor}/stat")))
    })
}

fn sector_counts(stats: &str) -> Option<(u64, u64)> {
    let mut fields = stats.split_ascii_whitespace();
    Some((fields.nth(2)?.parse().ok()?, fields.nth(3)?.parse().ok()?))
}

// https://docs.kernel.org/block/stat.html specifies 512-byte sectors even
// when the hardware uses another block size. Gaps and resets need a new baseline.
fn disk_rates(
    previous: Option<(u64, u64)>,
    current: Option<(u64, u64)>,
    elapsed: Duration,
) -> Option<(u64, u64)> {
    if elapsed.is_zero() {
        return None;
    }
    let (old_read, old_write) = previous?;
    let (read, write) = current?;
    Some((
        rate(read.checked_sub(old_read)?.checked_mul(512)?, elapsed),
        rate(write.checked_sub(old_write)?.checked_mul(512)?, elapsed),
    ))
}

// Avoid counting local traffic and Docker bridge traffic more than once.
fn include_interface(name: &str) -> bool {
    !matches!(name, "lo" | "lo0" | "docker_gwbridge")
        && !name.starts_with("veth")
        && !name
            .strip_prefix("docker")
            .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
        && !name
            .strip_prefix("br-")
            .is_some_and(|tail| tail.len() == 12 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn cpu_percent(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0., 100.)
    } else {
        0.
    }
}

fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.
    } else {
        100. * used.min(total) as f32 / total as f32
    }
}

fn rate(bytes: u64, elapsed: Duration) -> u64 {
    if elapsed.is_zero() {
        0
    } else {
        (bytes as f64 / elapsed.as_secs_f64()).round() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_use_real_elapsed_time() {
        assert_eq!(rate(5600, Duration::ZERO), 0);
        assert_eq!(rate(5600, Duration::from_millis(3500)), 1600);
        assert_eq!(rate(5600, Duration::from_millis(250)), 22400);
    }

    #[test]
    fn percentages_are_bounded() {
        assert_eq!(percent(10, 0), 0.);
        assert_eq!(percent(1, 4), 25.);
        assert_eq!(percent(11, 10), 100.);
        assert_eq!(cpu_percent(f32::NAN), 0.);
        assert_eq!(cpu_percent(100.1), 100.);
    }

    #[test]
    fn exclude_loopback_and_docker_links() {
        for name in [
            "lo",
            "docker0",
            "docker_gwbridge",
            "br-1234abcde567",
            "vethabc",
        ] {
            assert!(!include_interface(name));
        }
        for name in ["eth0", "ens3", "br-wan", "Ethernet", "Wi-Fi"] {
            assert!(include_interface(name));
        }
    }

    #[test]
    fn history_keeps_one_hour_and_handles_clock_changes() {
        let mut history = VecDeque::new();
        for epoch in 1..=1220 {
            record(
                &mut history,
                Point {
                    epoch,
                    ..Default::default()
                },
            );
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history[0].epoch, 21);
        assert_eq!(history[HISTORY - 1].epoch, 1220);
        record(
            &mut history,
            Point {
                epoch: 4820,
                ..Default::default()
            },
        );
        assert_eq!(history.len(), 1);
        record(
            &mut history,
            Point {
                epoch: 100,
                ..Default::default()
            },
        );
        assert_eq!(history[0].epoch, 100);
    }

    #[test]
    fn disk_counters_only_include_the_root_device() {
        let mounts = "1 1 8:2 / /home rw - ext4 /dev/sda2 rw\n2 1 253:0 / / rw - ext4 /dev/mapper/vg-root rw";
        assert_eq!(
            root_stat_path(mounts),
            Some("/sys/dev/block/253:0/stat".into())
        );
        assert_eq!(root_stat_path("2 1 0:12 / / rw - overlay overlay rw"), None);
        let sample = sector_counts("1 3 4096 4 5 6 1024 8 9 10 11");
        assert_eq!(sample, Some((4096, 1024)));
        assert_eq!(sector_counts("1 2 3"), None);
        let dt = Duration::from_secs(2);
        assert_eq!(
            disk_rates(Some((4086, 1019)), sample, dt),
            Some((2560, 1280))
        );
        assert_eq!(disk_rates(sample, sample, dt), Some((0, 0)));
        assert_eq!(disk_rates(None, sample, dt), None);
        assert_eq!(disk_rates(sample, Some((1, 2)), dt), None);
        assert_eq!(disk_rates(sample, None, dt), None);
    }
}
