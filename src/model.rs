#[derive(Clone, Default)]
pub struct Snapshot {
    pub volume_warnings: bool,
    pub version: String,
    pub services: Vec<Service>,
    pub images: Vec<Resource>,
    pub volumes: Vec<Resource>,
    pub saved: Vec<SavedVolume>,
    pub networks: Vec<Resource>,
}

#[derive(Clone, Default)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: Vec<String>,
    pub mounts: Vec<String>,
    pub networks: Vec<String>,
    pub project: Option<String>,
    pub one_off: bool,
    pub compose_service: Option<String>,
    pub depends_on: Vec<String>,
    pub installed: Option<Installation>,
    pub image_id: String,
    pub volume_names: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub limits: ResourceLimits,
    pub original: String,
    pub image: String,
    pub port: u16,
    pub volume: Option<String>,
    pub previous: Option<String>,
}
#[derive(Clone, Debug)]
pub struct SavedVolume {
    pub name: String,
    pub app: Installation,
}

#[derive(Clone, Default)]
pub struct Resource {
    pub id: String,
    pub project: Option<String>,
    pub name: String,
    pub detail: String,
}

/// CPU is expressed as hundredths of one core. Zero leaves the corresponding
/// Docker value unset. Only these bounded choices can reach a deployment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    pub cpu: u16,
    pub memory: u16,
}
impl ResourceLimits {
    pub const CPU: &[u16] = &[0, 25, 50, 75, 100, 150, 200, 300, 400, 600, 800, 1200, 1600];
    pub const MEMORY: &[u16] = &[
        0, 128, 256, 384, 512, 768, 1024, 1536, 2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576,
        32768,
    ];
    pub fn checked(cpu: u16, memory: u16) -> Option<Self> {
        (Self::CPU.contains(&cpu) && Self::MEMORY.contains(&memory)).then_some(Self { cpu, memory })
    }
    pub fn nano_cpus(self) -> Option<i64> {
        (self.cpu > 0).then_some(i64::from(self.cpu) * 10_000_000)
    }
    pub fn bytes(self) -> Option<i64> {
        (self.memory > 0).then_some(i64::from(self.memory) * 1024 * 1024)
    }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub limits: ResourceLimits,
    pub volume: Option<String>,
    pub name: String,
    pub image: &'static str,
    pub port: u16,
    pub internal: u16,
    pub data_path: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

/// Running does not imply readiness. Do not count clean stops as failures.
pub fn container_state(state: &str, status: &str) -> (&'static str, bool) {
    match state {
        "running" if status.contains("(unhealthy)") => ("健康检查失败", true),
        "running" if status.contains("(health: starting)") => ("健康检查中", false),
        "running" => ("运行中", false),
        "created" => ("待启动", false),
        "restarting" => ("重启中", true),
        "paused" => ("已暂停", false),
        "exited" if status.starts_with("Exited (0)") => ("已停止", false),
        "exited" => ("异常退出", true),
        "dead" => ("异常", true),
        "removing" => ("移除中", false),
        _ => ("未知状态", true),
    }
}
