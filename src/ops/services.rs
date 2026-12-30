pub(super) mod availability;
pub(super) mod incident;
mod journal;
use super::*;
use crate::ui::pair;
use axum::{
    Form,
    extract::{Path, Query, State},
    response::Redirect,
    routing::get,
};
use serde::Deserialize;
use std::{collections::BTreeMap, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::timeout,
};

const UNIT_HELP: &str = "服务名或范围无效。请从服务列表中重新选择。";
const DENIED: &str = "该服务未授权此操作。请在主机上检查范围和操作权限。";
const OFFLINE: &str = "无法读取 systemd。请确认主机使用 systemd，并检查当前用户会话和权限。";
const MAX_LIST: u64 = 2 * 1024 * 1024;
const MAX_LOG: u64 = 64 * 1024;
type Fields = BTreeMap<String, String>;
#[derive(Clone)]
pub(super) struct Snapshot {
    checked: u64,
    raw: BTreeMap<String, u64>,
    visible: BTreeMap<String, u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    #[default]
    System,
    User,
}
impl Scope {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::System => "系统服务",
            Self::User => "用户服务",
        }
    }
}
pub(super) fn unit_name(name: &str) -> bool {
    name.len() <= 255
        && name.ends_with(".service")
        && name.len() > 8
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:@".contains(&b))
}
fn protected(name: &str) -> bool {
    let stem = name
        .trim_end_matches(".service")
        .split('@')
        .next()
        .unwrap_or_default();
    stem.starts_with("systemd-")
        || matches!(
            stem,
            "perch-panel"
                | "perch-fleet"
                | "perch-center"
                | "perch-agent"
                | "perch-agent-read"
                | "perch-lower"
                | "ssh"
                | "sshd"
                | "dbus"
                | "networking"
                | "NetworkManager"
                | "ufw"
                | "firewalld"
                | "nftables"
                | "polkit"
                | "user"
                | "getty"
                | "serial-getty"
                | "sudo"
        )
}

#[derive(Default, Clone)]
pub(super) struct Policy {
    observer_fault: bool,
    allowed: BTreeMap<(Scope, String), Option<u16>>,
    observed: BTreeMap<(Scope, String), u16>,
    pub(super) term: Vec<String>,
}
impl Policy {
    pub(super) fn demo() -> Self {
        Self::parse(
            "system:demo-web.service=8080,user:report.service",
            "demo-worker",
            8787,
        )
        .unwrap()
    }
    pub(super) fn from_env(port: u16) -> Result<Self> {
        let policy = Self::parse(
            &std::env::var("PERCH_SERVICES").unwrap_or_default(),
            &std::env::var("PERCH_TERM_NAMES").unwrap_or_default(),
            port,
        )?;
        let observers = std::env::var_os("PERCH_HTTP_CHECKS");
        Ok(policy.load_observers(observers.as_deref().unwrap_or_default().to_str(), port))
    }
    fn parse(units: &str, term: &str, port: u16) -> Result<Self> {
        let mut policy = Self::default();
        let invalid = "PERCH_SERVICES 配置无效，使用 system:名称.service 或 user:名称.service，可附加 =本机HTTP端口。";
        for value in units.split(',').map(str::trim).filter(|v| !v.is_empty()) {
            let (scope, rest) = value.split_once(':').ok_or(invalid)?;
            let scope = match scope {
                "user" => Scope::User,
                "system" => Scope::System,
                _ => return Err(invalid),
            };
            let (name, check) = if let Some((name, p)) = rest.split_once('=') {
                let p = p
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p > 0 && *p != port)
                    .ok_or(invalid)?;
                (name, Some(p))
            } else {
                (rest, None)
            };
            if !unit_name(name)
                || protected(name)
                || policy.allowed.len() >= 32
                || policy
                    .allowed
                    .insert((scope, name.to_owned()), check)
                    .is_some()
            {
                return Err(invalid);
            }
        }
        for name in term.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if name.len() > 15
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || matches!(
                    name,
                    "sshd" | "perch-panel" | "systemd" | "ssh" | "sudo" | "login"
                )
                || policy.term.len() >= 32
            {
                return Err("PERCH_TERM_NAMES 只接受明确允许的短进程名，以逗号分隔。");
            }
            policy.term.push(name.to_owned());
        }
        Ok(policy)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Unit {
    unit: String,
    active: String,
    sub: String,
    description: String,
    #[serde(default)]
    enabled: String,
    #[serde(default)]
    stamp: u64,
}
// list-unit-files may involve many synchronous disk reads. Keep it off the request path.
#[derive(Default)]
pub(super) struct UnitFiles(Mutex<BTreeMap<Scope, FileCache>>);
#[derive(Default)]
struct FileCache {
    files: Vec<FileState>,
    refreshed: Option<std::time::Instant>,
    busy: bool,
    error: bool,
}

#[derive(Deserialize, Clone)]
struct FileState {
    unit_file: String,
    state: String,
}
impl Unit {
    fn status(&self) -> &str {
        match self.active.as_str() {
            "active" => "运行中",
            "inactive" => "已停止",
            "failed" => "失败",
            "activating" => "启动中",
            "deactivating" => "停止中",
            "reloading" => "重载中",
            _ => "未加载",
        }
    }
    fn badge(&self) -> Markup {
        html! {span.status.idle[self.active!="active"].caution[self.active=="failed"]{i{}(self.status())}}
    }
    fn autostart(&self) -> &str {
        match self.enabled.as_str() {
            "enabled" => "已启用",
            "disabled" => "已禁用",
            "enabled-runtime" => "本次启动",
            "masked" | "masked-runtime" => "已屏蔽",
            "static" => "按需启动",
            "generated" => "自动生成",
            "indirect" => "间接启用",
            "alias" => "别名",
            "" => "未知",
            name => name,
        }
    }
    fn url(&self, scope: Scope) -> String {
        format!("/system/services/{}/{}", scope.key(), self.unit)
    }
    fn permits(&self, scope: Scope, op: &str) -> bool {
        match op {
            "start" => matches!(self.active.as_str(), "inactive" | "failed"),
            "restart" => matches!(self.active.as_str(), "active" | "failed"),
            "stop" => self.active == "active",
            "enable" => scope == Scope::User && self.enabled == "disabled",
            "disable" => scope == Scope::User && self.enabled == "enabled",
            _ => false,
        }
    }
}
fn verb(op: &str) -> Option<&'static str> {
    match op {
        "start" => Some("启动"),
        "stop" => Some("停止"),
        "restart" => Some("重启"),
        "enable" => Some("启用自启"),
        "disable" => Some("禁用自启"),
        _ => None,
    }
}

pub(super) struct Preview {
    units: Vec<(Scope, Unit)>,
    pub(super) stopped: bool,
}
impl Preview {
    pub(super) fn new() -> Self {
        let rows = [
            (
                Scope::System,
                "demo-web",
                "示例网站",
                "failed",
                "failed",
                "enabled",
            ),
            (
                Scope::System,
                "ssh",
                "OpenBSD Secure Shell server",
                "active",
                "running",
                "enabled",
            ),
            (
                Scope::System,
                "docker",
                "Docker Application Container Engine",
                "active",
                "running",
                "enabled",
            ),
            (
                Scope::System,
                "cron",
                "Regular background program processing",
                "active",
                "running",
                "enabled",
            ),
            (
                Scope::System,
                "systemd-journald",
                "Journal Service",
                "active",
                "running",
                "static",
            ),
            (
                Scope::User,
                "perch-panel",
                "Perch host dashboard",
                "active",
                "running",
                "enabled",
            ),
            (
                Scope::User,
                "report",
                "用量报告",
                "inactive",
                "dead",
                "disabled",
            ),
        ];
        Self {
            units: rows
                .into_iter()
                .map(|(scope, name, desc, state, sub, en)| {
                    (
                        scope,
                        Unit {
                            unit: format!("{name}.service"),
                            description: desc.into(),
                            active: state.into(),
                            sub: sub.into(),
                            enabled: en.into(),
                            stamp: 1,
                        },
                    )
                })
                .collect(),
            stopped: false,
        }
    }
    fn failures(&self) -> Option<(String, usize, u64)> {
        let mut units = self
            .units
            .iter()
            .filter(|(s, u)| *s == Scope::System && u.active == "failed");
        Some((
            units.next()?.1.unit.clone(),
            1 + units.count(),
            unix_seconds(),
        ))
    }
}

#[derive(Clone)]
pub(super) struct Runtime {
    pub state: String,
    pub main: Option<u32>,
    pub restarts: Option<u64>,
}
impl Operations {
    pub(super) async fn runtime(&self, scope: Scope, name: &str) -> Option<Runtime> {
        let (unit, fields) = self.details(scope, name).await.ok()?;
        Some(Runtime {
            state: format!("{} · {}", unit.status(), unit.sub),
            main: fields
                .get("MainPID")
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0),
            restarts: fields.get("NRestarts").and_then(|v| v.parse().ok()),
        })
    }
}
fn main_pid(value: &str) -> Markup {
    html! {
        @match value.parse::<u32>(){
            Ok(n) if n>0=>a.process-link href=(format!("/system/processes/{n}")){(n)},
            _=>"—",
        }
    }
}

enum Tool {
    System,
    Journal,
}
impl Operations {
    /// Fixed binaries and arguments, no shell, no sudo or interactive authorization.
    async fn command(
        &self,
        tool: Tool,
        scope: Scope,
        args: &[&str],
        limit: u64,
        write: bool,
    ) -> Result<String> {
        if !cfg!(target_os = "linux") || self.preview.is_some() {
            return Err("此功能需要运行在使用 systemd 的 Linux 主机上。");
        }
        let _permit = self
            .commands
            .try_acquire()
            .map_err(|_| "系统查询繁忙，请稍后重试。")?;
        let binary = match tool {
            Tool::System => "/usr/bin/systemctl",
            Tool::Journal => "/usr/bin/journalctl",
        };
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("SYSTEMD_COLORS", "0")
            .arg("--no-pager")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if matches!(tool, Tool::System) {
            cmd.arg("--no-ask-password");
        }
        let inventory = args.first() == Some(&"list-unit-files");
        if inventory && scope == Scope::System {
            // Read files in this process so a slow disk does not block PID 1's job queue.
            cmd.arg("--root=/");
        }
        if scope == Scope::User {
            cmd.arg("--user");
            #[cfg(target_os = "linux")]
            cmd.env(
                "XDG_RUNTIME_DIR",
                format!("/run/user/{}", rustix::process::geteuid().as_raw()),
            );
        }
        let mut child = cmd.args(args).spawn().map_err(|_| OFFLINE)?;
        let mut bytes = Vec::new();
        let mut out = child.stdout.take().ok_or(OFFLINE)?.take(limit + 1);
        timeout(
            Duration::from_secs(if inventory {
                90
            } else if write {
                30
            } else {
                12
            }),
            async {
                out.read_to_end(&mut bytes).await.map_err(|_| OFFLINE)?;
                if bytes.len() > limit as usize {
                    if !matches!(tool, Tool::Journal) {
                        return Err("返回的服务列表过大，无法完整显示。");
                    }
                    bytes.truncate(limit as usize);
                    bytes.extend_from_slice("\n… 日志已截断。".as_bytes());
                } else if !child.wait().await.map_err(|_| OFFLINE)?.success() {
                    return Err(if write {
                        "未能执行操作。请检查该服务的权限、依赖和日志。"
                    } else {
                        OFFLINE
                    });
                }
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            },
        )
        .await
        .map_err(|_| "系统响应超时。请刷新核实状态再决定是否重试。")?
    }

    async fn units(&self, scope: Scope, failed: bool) -> Result<Vec<Unit>> {
        if let Some(sim) = &self.preview {
            return Ok(sim
                .lock()
                .unwrap()
                .units
                .iter()
                .filter(|(s, u)| *s == scope && (!failed || u.active == "failed"))
                .map(|(_, u)| u.clone())
                .collect());
        }
        let state = if failed { "--state=failed" } else { "--all" };
        let text = self
            .command(
                Tool::System,
                scope,
                &["list-units", "--type=service", state, "--output=json"],
                MAX_LIST,
                false,
            )
            .await?;
        serde_json::from_str(&text).map_err(|_| OFFLINE)
    }

    async fn unit_files(&self, scope: Scope) -> Result<Vec<FileState>> {
        let text = self
            .command(
                Tool::System,
                scope,
                &["list-unit-files", "--type=service", "--output=json"],
                MAX_LIST,
                false,
            )
            .await?;
        serde_json::from_str(&text).map_err(|_| OFFLINE)
    }
    fn with_files(
        self: &Arc<Self>,
        scope: Scope,
        units: Vec<Unit>,
    ) -> (Vec<Unit>, Option<&'static str>) {
        if self.preview.is_some() {
            return (units, None);
        }
        let (mut files, notice) = {
            let mut guard = self.files.0.lock().unwrap();
            let entry = guard.entry(scope).or_default();
            if !entry.busy
                && entry.refreshed.is_none_or(|t| {
                    t.elapsed() >= Duration::from_secs(if entry.error { 60 } else { 300 })
                })
            {
                entry.busy = true;
                let ops = self.clone();
                tokio::spawn(async move {
                    let result = ops.unit_files(scope).await;
                    let mut guard = ops.files.0.lock().unwrap();
                    if let Some(slot) = guard.get_mut(&scope) {
                        slot.busy = false;
                        slot.refreshed = Some(std::time::Instant::now());
                        slot.error = result.is_err();
                        if let Ok(files) = result {
                            slot.files = files
                        }
                    }
                });
            }
            let notice = if entry.busy {
                Some("正在后台读取自启配置，稍后刷新查看完整列表。")
            } else if entry.error {
                Some("未能更新自启配置，当前列表可能不完整。")
            } else {
                None
            };
            (entry.files.clone(), notice)
        };
        // Explicitly allowed, unloaded units must stay reachable during a refresh.
        for (s, name) in self.policy.allowed.keys() {
            if *s == scope && !files.iter().any(|f| f.unit_file == *name) {
                files.push(FileState {
                    unit_file: name.clone(),
                    state: String::new(),
                });
            }
        }
        let mut all: BTreeMap<_, _> = units.into_iter().map(|u| (u.unit.clone(), u)).collect();
        for file in files {
            if file.state == "alias" || file.unit_file.ends_with("@.service") {
                continue;
            }
            all.entry(file.unit_file.clone())
                .or_insert_with(|| Unit {
                    unit: file.unit_file,
                    active: String::new(),
                    sub: String::new(),
                    description: String::new(),
                    enabled: String::new(),
                    stamp: 0,
                })
                .enabled = file.state;
        }
        (all.into_values().collect(), notice)
    }
    async fn scan_failures(&self) -> Result<Vec<Unit>> {
        let mut units = self.units(Scope::System, true).await?;
        if self.preview.is_none() {
            // One bounded systemctl query per batch, even with multiple failed units.
            for chunk in units.chunks_mut(64) {
                let mut args = vec!["show", "--property=Id,StateChangeTimestampMonotonic", "--"];
                args.extend(
                    chunk
                        .iter()
                        .map(|u| u.unit.as_str())
                        .filter(|v| unit_name(v)),
                );
                if args.len() == 3 {
                    continue;
                }
                let text = self
                    .command(Tool::System, Scope::System, &args, MAX_LIST, false)
                    .await?;
                for group in text.split("\n\n") {
                    let fields = group
                        .lines()
                        .filter_map(|l| l.split_once('='))
                        .collect::<BTreeMap<_, _>>();
                    if let (Some(name), Some(stamp)) = (
                        fields.get("Id"),
                        fields.get("StateChangeTimestampMonotonic"),
                    ) && let Some(row) = chunk.iter_mut().find(|u| u.unit == *name)
                    {
                        row.stamp = stamp.parse().map_err(|_| OFFLINE)?;
                    }
                }
            }
        }
        Ok(units)
    }
    fn snapshot<'a>(&self, units: impl Iterator<Item = &'a Unit>) -> Snapshot {
        let mut s = Snapshot {
            checked: unix_seconds(),
            raw: Default::default(),
            visible: Default::default(),
        };
        for u in units {
            s.raw.insert(u.unit.clone(), u.stamp);
            if !self.incidents.ignored(u) {
                s.visible.insert(u.unit.clone(), u.stamp);
            }
        }
        s
    }
    pub(super) async fn refresh_failures(&self) {
        let _scan = self.scanning.lock().await;
        let result = self
            .scan_failures()
            .await
            .ok()
            .map(|units| self.snapshot(units.iter()));
        *self.failures.write().unwrap() = result;
    }
    pub(crate) fn configure_demo_agent(&self) {
        if let Some(sim) = &self.preview {
            for (_, unit) in &mut sim.lock().unwrap().units {
                match unit.unit.as_str() {
                    "demo-web.service" => {
                        unit.active = "active".into();
                        unit.sub = "running".into();
                    }
                    "perch-panel.service" => {
                        unit.unit = "perch-agent.service".into();
                        unit.description = "Perch Agent".into();
                    }
                    _ => {}
                }
            }
        }
    }
    fn recent_failures(&self) -> Option<Snapshot> {
        if let Some(sim) = &self.preview {
            let sim = sim.lock().unwrap();
            return Some(
                self.snapshot(
                    sim.units
                        .iter()
                        .filter(|(s, u)| *s == Scope::System && u.active == "failed")
                        .map(|(_, u)| u),
                ),
            );
        }
        self.failures
            .read()
            .unwrap()
            .as_ref()
            .filter(|s| unix_seconds().abs_diff(s.checked) <= 90)
            .cloned()
    }
    pub(crate) fn notification_status(&self) -> Option<bool> {
        self.recent_failures().map(|s| !s.raw.is_empty())
    }
    pub(crate) fn alerts(&self) -> Option<BTreeMap<String, u64>> {
        self.recent_failures().map(|s| s.visible)
    }
    pub(crate) fn failed_status(&self) -> Option<bool> {
        self.alerts().map(|a| !a.is_empty())
    }
    pub(crate) fn failed_url(&self) -> String {
        self.alerts()
            .and_then(|a| (a.len() == 1).then(|| a.into_keys().next()).flatten())
            .filter(|u| unit_name(u))
            .map_or_else(
                || "/system/services?state=failed".into(),
                |u| format!("/system/services/system/{u}"),
            )
    }
    pub fn health(&self) -> Markup {
        let Some(alerts) = self.alerts() else {
            return html! {};
        };
        let count = alerts.len();
        let Some(unit) = alerts.into_keys().next() else {
            return html! {};
        };
        let url = if count == 1 && unit_name(&unit) {
            format!("/system/services/system/{unit}")
        } else {
            "/system/services?state=failed".to_string()
        };
        html! {
            a.warn.service-alert href=(url){
                (icon("alert")) b{(count)" 项系统服务失败"} span{(&unit) @if count>1{" 等"}} span.more{"查看原因"(icon("right"))}
            }
        }
    }
    async fn details(&self, scope: Scope, name: &str) -> Result<(Unit, Fields)> {
        if !unit_name(name) {
            return Err(UNIT_HELP);
        }
        if let Some(sim) = &self.preview {
            let row = sim
                .lock()
                .unwrap()
                .units
                .iter()
                .find(|(s, u)| *s == scope && u.unit == name)
                .ok_or(UNIT_HELP)?
                .1
                .clone();
            let mut values = Fields::new();
            let failed = row.active == "failed";
            if failed {
                values.insert("StateChangeTimestamp".into(), "10:14:33 UTC · 演示".into());
            }
            values.insert(
                "Result".into(),
                if failed { "exit-code" } else { "success" }.into(),
            );
            values.insert(
                "ExecMainStatus".into(),
                if failed { "1" } else { "0" }.into(),
            );
            values.insert(
                "MainPID".into(),
                match (row.active.as_str(), name) {
                    ("active", "ssh.service") => "781",
                    ("active", "docker.service") => "914",
                    ("active", "cron.service") => "825",
                    ("active", "systemd-journald.service") => "392",
                    ("active", "demo-web.service") => "1892",
                    _ => "0",
                }
                .into(),
            );
            return Ok((row, values));
        }
        const FIELDS: &str = concat!(
            "--property=Id,LoadState,ActiveState,SubState,Description,UnitFileState,",
            "StateChangeTimestampMonotonic,StateChangeTimestamp,Result,MainPID,ExecMainStatus,NRestarts,ActiveEnterTimestamp,Requires"
        );
        let text = self
            .command(
                Tool::System,
                scope,
                &["show", FIELDS, "--", name],
                MAX_LOG,
                false,
            )
            .await?;
        let values: Fields = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let get = |k: &str| values.get(k).cloned().unwrap_or_default();
        if get("LoadState") == "not-found" || get("Id") != name {
            return Err(UNIT_HELP);
        }
        let row = Unit {
            unit: name.into(),
            active: get("ActiveState"),
            sub: get("SubState"),
            description: get("Description"),
            enabled: get("UnitFileState"),
            stamp: get("StateChangeTimestampMonotonic")
                .parse()
                .map_err(|_| OFFLINE)?,
        };
        Ok((row, values))
    }
    async fn control(&self, scope: Scope, name: &str, op: &str, stamp: u64) -> Result<()> {
        if !self.can_control(scope, name) || protected(name) || verb(op).is_none() {
            return Err(DENIED);
        }
        let (row, _) = self.details(scope, name).await?;
        if !row.permits(scope, op) || stamp != row.stamp {
            return Err("服务状态已变化，请重新核对。");
        }
        if let Some(sim) = &self.preview {
            let mut sim = sim.lock().unwrap();
            let row = &mut sim
                .units
                .iter_mut()
                .find(|(s, u)| *s == scope && u.unit == name)
                .ok_or(UNIT_HELP)?
                .1;
            match op {
                "enable" => row.enabled = "enabled".into(),
                "disable" => row.enabled = "disabled".into(),
                "stop" => {
                    row.active = "inactive".into();
                    row.sub = "dead".into();
                }
                _ => {
                    row.active = "active".into();
                    row.sub = "running".into();
                }
            }
            row.stamp += 1;
        } else {
            self.command(Tool::System, scope, &[op, "--", name], MAX_LOG, true)
                .await?;
        }
        if matches!(op, "enable" | "disable") {
            self.files.0.lock().unwrap().remove(&scope);
        }
        let (after, _) = self.details(scope, name).await?;
        let ok = match op {
            "enable" => after.enabled == "enabled",
            "disable" => after.enabled == "disabled",
            "stop" => after.active == "inactive",
            _ => after.active == "active",
        };
        if scope == Scope::System {
            self.refresh_failures().await;
        }
        if !ok {
            return Err("服务还未达到目标状态，请查看服务日志。");
        }
        Ok(())
    }
}

pub(crate) async fn http_status(port: u16) -> Option<u16> {
    // Operator-configured loopback ports only. Do not follow redirects or read bodies.
    timeout(Duration::from_secs(2), async {
        let mut stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .ok()?;
        let request =
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut buf = [0; 13];
        stream.read_exact(&mut buf).await.ok()?;
        status_line(&buf)
    })
    .await
    .ok()
    .flatten()
}

fn status_line(buf: &[u8; 13]) -> Option<u16> {
    if !buf.starts_with(b"HTTP/1.")
        || !matches!(buf[7], b'0' | b'1')
        || buf[8] != b' '
        || !matches!(buf[12], b' ' | b'\r')
        || !buf[9..12].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    std::str::from_utf8(&buf[9..12])
        .ok()?
        .parse()
        .ok()
        .filter(|n| (100..600).contains(n))
}

fn log_view(result: Result<String>) -> Markup {
    html! {
        @match result{
            Ok(lines) if lines.trim().is_empty()||lines.trim()=="-- No entries --"=>p.muted{"暂无可见记录。请检查筛选条件和当前用户的日志读取权限。"},
            Ok(lines)=>pre{(lines)},
            Err(msg)=>p.warn{(msg)},
        }
    }
}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/system/services/history", get(incident::history))
        .route(
            "/system/services/{scope}/{unit}/incident",
            axum::routing::post(incident::action),
        )
        .route("/system/services", get(list))
        .route(
            "/system/availability",
            get(availability::index).post(availability::change),
        )
        .route("/system/services/{scope}/{unit}", get(detail))
        .route(
            "/system/services/{scope}/{unit}/{op}",
            get(confirm).post(act),
        )
        .route("/system/logs", get(journal::logs))
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Filter {
    scope: Scope,
    q: String,
    state: String,
    page: Option<usize>,
}
async fn list(State(app): State<App>, Query(filter): Query<Filter>) -> Response {
    if filter.q.chars().count() > 64
        || !matches!(
            filter.state.as_str(),
            "" | "failed" | "active" | "inactive" | "managed"
        )
    {
        return error(&app, "services", "筛选条件无效。", StatusCode::BAD_REQUEST);
    }
    let ops = &app.node.ops;
    let scope = filter.scope;
    let units = match ops.units(scope, false).await {
        Ok(v) => v,
        Err(msg) => return error(&app, "services", msg, StatusCode::SERVICE_UNAVAILABLE),
    };
    let (mut units, notice) = ops.with_files(scope, units);
    let total = units.len();
    let failed = units.iter().filter(|u| u.active == "failed").count();
    let active = units.iter().filter(|u| u.active == "active").count();
    let term = filter.q.trim().to_lowercase();
    let managed = |u: &Unit| ops.can_control(scope, &u.unit);
    units.retain(|u| {
        let state = match filter.state.as_str() {
            "" => true,
            "managed" => managed(u),
            "inactive" => u.active.is_empty() || u.active == "inactive",
            other => u.active == other,
        };
        state
            && (u.unit.to_lowercase().contains(&term)
                || u.description.to_lowercase().contains(&term))
    });
    units.sort_by_cached_key(|u| {
        (
            u.active != "failed",
            !managed(u),
            u.active != "active",
            u.unit.clone(),
        )
    });
    let (n, count, range) = window(filter.page, units.len());
    let base = format!(
        "/system/services?scope={}&q={}&state={}",
        scope.key(),
        encode(&filter.q),
        filter.state
    );
    view(
        &app,
        "services",
        "服务管理",
        html! {
            section.panel.os-panel{
                div.row.os-head{
                    div.switches{
                        @for s in [Scope::System,Scope::User] {
                            a.selected[s==scope] href=(format!("/system/services?scope={}",s.key())){(s.title())}
                        }
                    }
                    div.buttons{
                        span.muted{"共 "(total)" 项 · "(active)" 运行 · "(failed)" 失败"}
                        a.control href="/system/availability"{(icon("web"))"服务检查"}
                        a.control href="/system/services/history"{(icon("history"))"故障历史"}
                    }
                }
                form.os-filter method="get"{
                    input type="hidden" name="scope" value=(scope.key());
                    @if let Some(q)=crate::navigation::term(){input type="hidden" name="via" value=(q);}
                    input type="search" name="q" value=(&filter.q) maxlength="64" placeholder="搜索服务或描述" aria-label="搜索服务或描述";
                    select name="state" aria-label="服务状态"{
                        @for (key,label) in [("","全部状态"),("failed","失败"),("active","运行中"),("inactive","已停或未加载"),("managed","可管理")] {
                            option selected[key==filter.state] value=(key){(label)}
                        }
                    }
                    button.control{"筛选"}
                }
                @if let Some(notice)=notice {
                    div.row.os-head{span.muted{(notice)}a.control href=(format!("{base}&page={n}")){(icon("refresh"))"刷新"}}
                }
                @if units.is_empty(){p.muted{"没有匹配的服务。"}}
                @for u in &units[range] {
                    @let valid=unit_name(&u.unit);
                    a.item.unit href=[valid.then(|| crate::navigation::from_search(&u.url(scope)))]{
                        div.appname{b{(&u.unit)}small{(&u.description) @if !valid{" · 特殊名称仅展示"}}}
                        @if managed(u){span.tag{"可管理"}}
                        span.autostart{"自启 · "(u.autostart())}
                        (u.badge())(icon("right"))
                    }
                }
                (pages(&base,n,count))
                p.muted{"只有主机上明确授权的服务可操作。列表不包含别名及未实例化的服务模板。"}
            }
        },
    )
}
async fn detail(State(app): State<App>, Path((scope, name)): Path<(Scope, String)>) -> Response {
    let ops = &app.node.ops;
    let (unit, fields) = match ops.details(scope, &name).await {
        Ok(v) => v,
        Err(msg) => {
            return error(
                &app,
                "services",
                msg,
                if msg == UNIT_HELP {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                },
            );
        }
    };
    let managed = ops.can_control(scope, &name);
    if scope == Scope::System && ops.preview.is_none() {
        ops.refresh_failures().await;
    }
    let href = unit.url(scope);
    let get = |k: &str| {
        fields
            .get(k)
            .filter(|v| !v.is_empty())
            .map_or("—", String::as_str)
    };
    let logs = journal::recent(ops, scope, &name).await;
    let check = if let Some(port) = ops.policy.check_port(scope, &name) {
        let code = ops.probe(scope, &name, port).await;
        Some((port, code))
    } else {
        None
    };
    view(
        &app,
        "services",
        "服务详情",
        html! {
            a.back href=(format!("/system/services?scope={}",scope.key())){(icon("back"))(scope.title())}
            section.panel.os-panel{
                div.row.os-head{
                    div.appname{h2{(&name)}small{(&unit.description)}} (unit.badge())
                }
                div.buttons.os-actions{
                    a.control href=(&href){(icon("refresh"))"复查"}
                    @if managed{
                        @for op in ["start","restart","stop","enable","disable"] {
                            @if unit.permits(scope,op){a.control href=(format!("{href}/{op}")){(verb(op).unwrap())}}
                        }
                    }@else{span.muted{"只读 · 未授权服务操作"} @if crate::fleet_demo::center(){a.control href="/center/access"{"调整权限"}}}
                }
                @if unit.active=="failed" {(incident::summary(ops,scope,&unit,&fields,&logs))}
                @if let Some((port,status))=check{
                    @let ok=status.is_some_and(|code|(200..400).contains(&code));
                    div.hint[ok].warn[!ok]{(icon("web"))
                        "本机 127.0.0.1:"(port)" · "
                        @if let Some(code)=status{"HTTP "(code)}@else{"未收到有效的 HTTP 响应"}
                        @if !ok{" · 请检查服务日志，稍后复查。"}
                        " " a.more href="/system/availability"{"服务检查"(icon("right"))}
                    }
                }
                div.columns{dl{
                    (pair("当前状态",format!("{} · {}",unit.active,unit.sub)))
                    (pair("开机自启",unit.autostart()))
                    (pair("主进程 PID",main_pid(get("MainPID"))))
                    (pair("最近启动",get("ActiveEnterTimestamp")))
                }dl{
                    (pair("运行结果",get("Result")))
                    (pair("退出状态",get("ExecMainStatus")))
                    (pair("自动重启次数",get("NRestarts")))
                    (pair("依赖服务",get("Requires")))
                }}
            }
            section.panel.os-panel id="recent-logs" tabindex="-1"{
                div.row.os-head{h2{"最近日志"}
                 a.control href=(crate::navigation::from_search(&format!("/system/logs?scope={}&unit={}",scope.key(),encode(&name)))){"筛选日志"(icon("right"))}}
                (log_view(logs))
            }
        },
    )
}
async fn confirm(
    State(app): State<App>,
    Path((scope, name, op)): Path<(Scope, String, String)>,
) -> Response {
    let ops = &app.node.ops;
    let Some(label) = verb(&op) else {
        return error(&app, "services", UNIT_HELP, StatusCode::NOT_FOUND);
    };
    if !ops.can_control(scope, &name) {
        return error(&app, "services", DENIED, StatusCode::FORBIDDEN);
    }
    let unit = match ops.details(scope, &name).await {
        Ok((u, _)) if u.permits(scope, &op) => u,
        _ => {
            return error(
                &app,
                "services",
                "服务状态不允许此操作，请刷新。",
                StatusCode::CONFLICT,
            );
        }
    };
    view(
        &app,
        "services",
        "确认服务操作",
        html! {
            section.panel.narrow{
                h2{(label)" · "(&name)}
                p{(scope.title())" · "(unit.status())" · 自启"(unit.autostart())}
                p.hint{
                    @if app.demo(){"仅修改演示数据。"}
                    @else if op=="enable"||op=="disable" {"这会更改后续用户会话的启动行为，当前运行状态保持不变。"}
                    @else{"将更改服务运行状态，可能影响依赖它的应用或中断当前连接。"}
                }
                form.buttons method="post"{
                    input type="hidden" name="stamp" value=(unit.stamp);
                    a.control href=(unit.url(scope)){"取消"}
                    button.primary name="confirm" value="yes"{"确认"(label)}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Confirmation {
    stamp: u64,
    confirm: String,
}
async fn act(
    State(app): State<App>,
    Path((scope, name, op)): Path<(Scope, String, String)>,
    Form(f): Form<Confirmation>,
) -> Response {
    let ops = &app.node.ops;
    if f.confirm != "yes" || !unit_name(&name) || verb(&op).is_none() {
        return error(&app, "services", UNIT_HELP, StatusCode::BAD_REQUEST);
    }
    if !ops.can_control(scope, &name) {
        return error(&app, "services", DENIED, StatusCode::FORBIDDEN);
    }
    let Ok(_guard) = app.node.writes.try_lock() else {
        return error(
            &app,
            "services",
            "另一项操作正在执行。",
            StatusCode::CONFLICT,
        );
    };
    let result = ops.control(scope, &name, &op, f.stamp).await;
    ops.record(
        format!("{} · {} {}", scope.title(), verb(&op).unwrap(), name),
        result.is_ok(),
    );
    match result {
        Ok(()) => {
            Redirect::to(&format!("/system/services/{}/{}", scope.key(), name)).into_response()
        }
        Err(msg) => error(&app, "services", msg, StatusCode::CONFLICT),
    }
}

impl Operations {
    pub(crate) fn authorized_counts(&self) -> (usize, usize) {
        (self.policy.allowed.len(), self.policy.term.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_lines_must_have_three_digits_and_valid_boundaries() {
        assert_eq!(status_line(b"HTTP/1.1 200 "), Some(200));
        assert_eq!(status_line(b"HTTP/1.0 503\r"), Some(503));
        for row in [
            b"HTTP/1.1 2000",
            b"HTTP/1.1 600 ",
            b"HTTP/1.1 +20 ",
            b"HTTP/1.\xc3\xa9200 ",
            b"HTTP/1.9 200 ",
        ] {
            assert_eq!(status_line(row), None);
        }
    }
    #[test]
    fn http_only_targets_are_independent_of_unit_control() {
        let make = |s: &str| {
            Policy::parse("user:worker.service=8090", "", 8787)
                .unwrap()
                .with_observers(s, 8787)
        };
        let policy = make("system:example.service=8080").unwrap();
        let isolated = Policy::parse("user:worker.service=8090", "", 8787)
            .unwrap()
            .load_observers(Some("user:t.service=8088,user:worker.service=8888"), 8787);
        assert!(isolated.observer_fault && isolated.observed.is_empty());
        assert_eq!(
            isolated.check_port(Scope::User, "worker.service"),
            Some(8090)
        );
        assert_eq!(
            policy.check_port(Scope::System, "example.service"),
            Some(8080)
        );
        assert_eq!(policy.check_port(Scope::User, "worker.service"), Some(8090));
        assert!(
            !policy
                .allowed
                .contains_key(&(Scope::System, "example.service".into()))
        );
        for invalid in [
            "system:example.service",
            "user:worker.service=8091",
            "system:demo.service=8787",
            "system:demo.service=http://local",
            "system:demo.service=0",
            "system:*.service=80",
        ] {
            assert!(make(invalid).is_err());
        }
    }
    #[test]
    fn only_configured_named_units_and_loopback_ports() {
        assert!(
            Policy::parse(
                "system:web.service=80,user:task@job.service",
                "worker",
                8787
            )
            .is_ok()
        );
        for value in [
            "web.service",
            "system:*.service",
            "user:../demo.service",
            "user:perch-panel.service",
            "user:perch-fleet.service",
            "system:perch-agent.service",
            "system:perch-agent-read.service",
            "system:sshd@abc.service",
            "system:app.service=8787",
            "system:app.service=0",
            "system:app.service,system:app.service",
            "system:--help.service",
        ] {
            assert!(Policy::parse(value, "", 8787).is_err(), "{value}");
        }
    }
    #[tokio::test]
    async fn service_changes_require_current_state_and_match_scope() {
        let ops = Operations::new(true, 8787).unwrap();
        assert!(
            ops.control(Scope::System, "ssh.service", "stop", 1)
                .await
                .is_err()
        );
        assert!(
            ops.control(Scope::User, "demo-web.service", "start", 1)
                .await
                .is_err()
        );
        assert!(
            ops.control(Scope::System, "demo-web.service", "restart", 1)
                .await
                .is_ok()
        );
        assert!(
            ops.control(Scope::System, "demo-web.service", "stop", 1)
                .await
                .is_err()
        );
        assert!(ops.health().into_string().is_empty());
        assert!(
            ops.control(Scope::User, "report.service", "enable", 1)
                .await
                .is_ok()
        );
        assert!(
            ops.control(Scope::User, "report.service", "disable", 2)
                .await
                .is_ok()
        );
    }
}
