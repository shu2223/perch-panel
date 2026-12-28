//! Readiness of the current panel's own user service. No state-changing commands.
use super::*;

#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
enum Toggle {
    On,
    Off,
    Runtime,
    Blocked,
    #[default]
    Unknown,
}
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
enum Unit {
    Matches,
    Changed,
    Reload,
    #[default]
    Unknown,
}
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct Report {
    linger: Toggle,
    enabled: Toggle,
    unit: Unit,
}

impl Report {
    pub(super) fn from_status(
        linger: Option<&str>,
        service: Option<&str>,
        pid: u32,
        path: &std::path::Path,
    ) -> Self {
        let mut report = Self {
            linger: match linger {
                Some("yes") => Toggle::On,
                Some("no") => Toggle::Off,
                _ => Toggle::Unknown,
            },
            ..Default::default()
        };
        let Some(data) = service else { return report };
        let mut fields = std::collections::HashMap::new();
        for row in data.lines() {
            let Some((k, v)) = row.split_once('=') else {
                return report;
            };
            if fields.insert(k, v).is_some() {
                return report;
            }
        }
        let get = |k| fields.get(k).copied().unwrap_or_default();
        if get("LoadState").is_empty()
            || get("ActiveState").is_empty()
            || get("MainPID").parse::<u32>().is_err()
            || get("FragmentPath").is_empty()
        {
            return report;
        }
        if get("LoadState") != "loaded"
            || get("ActiveState") != "active"
            || get("SubState") != "running"
            || pid == 0
            || get("MainPID").parse() != Ok(pid)
            || std::path::Path::new(get("FragmentPath")) != path
        {
            report.unit = Unit::Changed;
            return report;
        }
        report.unit = match get("NeedDaemonReload") {
            "yes" => Unit::Reload,
            "no" => Unit::Matches,
            _ => Unit::Unknown,
        };
        report.enabled = match get("UnitFileState") {
            "enabled" => Toggle::On,
            "enabled-runtime" => Toggle::Runtime,
            "disabled" => Toggle::Off,
            "masked" | "masked-runtime" => Toggle::Blocked,
            _ => Toggle::Unknown,
        };
        report
    }
}

pub(super) async fn inspect(app: &App, status: &Result<Catalog>) -> Report {
    if app.demo() {
        let path = "/demo/perch-panel.service";
        let fields = "MainPID=52\nFragmentPath=/demo/perch-panel.service\nLoadState=loaded\nActiveState=active\nSubState=running\nNeedDaemonReload=no\nUnitFileState=enabled";
        return Report::from_status(Some("yes"), Some(fields), 52, std::path::Path::new(path));
    }
    if status.is_err() {
        return Report::default();
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(guard) = app.node.control.boot.clone().try_lock_owned() else {
            return Report::default();
        };
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            linux::autostart_status()
        })
        .await
        .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Report::default()
    }
}

impl Report {
    pub(super) fn ready(self) -> bool {
        self.unit == Unit::Matches && self.linger == Toggle::On && self.enabled == Toggle::On
    }
    pub(super) fn summary(self) -> &'static str {
        match (self.unit, self.linger, self.enabled) {
            (Unit::Changed, ..) => "用户服务与当前面板不符。",
            (Unit::Reload, ..) => "服务配置已变更，需核对加载状态。",
            (_, Toggle::Off, _) => "用户常驻未开启，退出登录后面板可能停止。",
            (_, _, Toggle::Off) => "面板未启用自启。",
            (_, _, Toggle::Runtime) => "仅本次启动有效，重启后需重新核对。",
            (_, _, Toggle::Blocked) => "服务已被屏蔽。",
            _ if self.ready() => "用户常驻与面板自启已开启。",
            _ => "未能确认全部自启条件，请复查。",
        }
    }
    pub(super) fn view(self, app: &App, registered: bool, query: Option<&str>) -> Markup {
        // A second click on an unchanged fragment only scrolls. Alternate two
        // fixed GET URLs so every click reads the service state again.
        let refresh = if query == Some("view=boot") {
            "/system/panel#autostart"
        } else {
            "/system/panel?view=boot#autostart"
        };
        let unit = match self.unit {
            Unit::Matches => "与当前进程一致",
            Unit::Changed => "未匹配当前面板",
            Unit::Reload => "配置变更待加载",
            Unit::Unknown => "未核实",
        };
        let linger = match self.linger {
            Toggle::On => "已开启",
            Toggle::Off => "未开启",
            _ => "未核实",
        };
        let enabled = match self.enabled {
            Toggle::On => "已启用",
            Toggle::Off => "未启用",
            Toggle::Runtime => "仅本次启动",
            Toggle::Blocked => "已屏蔽",
            Toggle::Unknown => "未核实",
        };
        html! {
            section.panel.os-panel.panel-getting id="autostart"{
                div.row.os-head{
                    h2{"面板常驻与开机自启"}
                    a.control href=(refresh){(icon("refresh"))"重新核对"}
                }
                @if registered{
                    @if app.demo(){p.muted{"以下为模拟配置，不读取本机服务。"}}
                    p.warn[!self.ready()]{(self.summary())}
                    dl {
                        (pair("面板用户服务",unit))
                        (pair("用户常驻 · linger",linger))
                        (pair("用户服务自启",enabled))
                    }
                    @if self.unit!=Unit::Matches{
                        p.muted{"请检查面板所属用户、服务文件与加载状态。核对后刷新，避免在状态不明时重启。"}
                    }
                    @if self.linger!=Toggle::On{
                        p.muted{"常驻决定用户服务管理器能否随主机启动并在最后一次退出登录后继续运行。请由管理员核对该用户的 linger 设置。"}
                    }
                    @if self.enabled!=Toggle::On && matches!(self.unit,Unit::Matches|Unit::Reload){
                        p.muted{"请检查 perch-panel.service 的自启设置。仅启动当前进程无法保证下次开机启动。"}
                    }
                    @if !self.ready(){
                        details{
                            summary{"如何在服务器上核对"}
                            p.muted{"用面板所属的普通用户执行以下只读命令。"}
                            pre{"loginctl show-user \"$(id -u)\" -p Linger\nsystemctl --user is-enabled perch-panel.service\nsystemctl --user status perch-panel.service --no-pager"}
                            p.muted{"如需调整常驻或自启，请由管理员确认影响。此页面不会更改设置。"}
                        }
                    }
                }@else{
                    p.muted{"尚未核实当前程序由已登记的用户服务运行。临时启动的面板可能随终端退出。请先检查安装方式。"}
                }
                p.muted{"SSH 转发会随连接断开。下次访问时请重新建立隧道。此处只核对配置，重启前请保留独立救援入口，启动后再检查网站和应用。"}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIVE: &str = "MainPID=123\nFragmentPath=/home/a=b/perch-panel.service\nLoadState=loaded\nActiveState=active\nSubState=running\nNeedDaemonReload=no\nUnitFileState=enabled";
    fn parse(linger: Option<&str>, raw: Option<&str>) -> Report {
        Report::from_status(
            linger,
            raw,
            123,
            std::path::Path::new("/home/a=b/perch-panel.service"),
        )
    }
    #[test]
    fn only_an_identified_service_with_persistent_enablement_and_linger_can_be_ready() {
        assert!(parse(Some("yes"), Some(LIVE)).ready());
        for value in [None, Some(""), Some("1"), Some("no"), Some("yes\nno")] {
            let report = parse(value, Some(LIVE));
            assert!(!report.ready());
            assert_eq!(report.enabled, Toggle::On);
        }
        for (value, enabled) in [
            ("enabled-runtime", Toggle::Runtime),
            ("disabled", Toggle::Off),
            ("masked", Toggle::Blocked),
            ("static", Toggle::Unknown),
            ("linked", Toggle::Unknown),
            ("", Toggle::Unknown),
        ] {
            let raw = LIVE.replace("enabled", value);
            let report = parse(Some("yes"), Some(&raw));
            assert_eq!(report.enabled, enabled);
            assert!(!report.ready());
        }
    }
    #[test]
    fn stale_daemon_or_different_process_cannot_confirm_a_reboot() {
        for (from, to) in [
            ("MainPID=123", "MainPID=23"),
            ("a=b", "a=b1"),
            ("=active", "=inactive"),
            ("=running", "=exited"),
            ("=loaded", "=not-found"),
        ] {
            let raw = LIVE.replace(from, to);
            let report = parse(Some("yes"), Some(&raw));
            assert!(!report.ready());
            assert_eq!(report.unit, Unit::Changed);
            assert_eq!(report.enabled, Toggle::Unknown);
        }
        let waiting = parse(Some("yes"), Some(&LIVE.replace("Reload=no", "Reload=yes")));
        assert_eq!(waiting.unit, Unit::Reload);
        assert!(!waiting.ready());
    }
    #[test]
    fn incomplete_or_ambiguous_status_is_never_treated_as_an_installed_service() {
        for raw in [
            None,
            Some("not-found"),
            Some("MainPID=123"),
            Some(&format!("{LIVE}\nMainPID=123")),
            Some(&format!("{LIVE}\ninvalid")),
        ] {
            let report = parse(Some("yes"), raw);
            assert_eq!(report.unit, Unit::Unknown);
            assert_eq!(report.linger, Toggle::On);
            assert!(!report.ready());
        }
    }
}
