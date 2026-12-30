//! On-demand single-machine checks. Only read local state. A configuration or
//! a recent sample never implies that an external connection has succeeded.
use super::*;
use crate::{
    container_history::ListIssue,
    files::{
        Workspace,
        backups::{self, Inventory, VaultInfo},
    },
    host::unix_seconds,
    notify::Delivery,
    sites::SiteCheck,
    ui::{date, warning},
};
use std::time::Duration;

const PATH: &str = "/system/checks";
const PANEL: &str = "/system/panel";
const SETUP: &str = "/system/panel#workspace";
const BACKUPS: &str = "/backups";
const NOTICE: &str = "/notifications";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Issue,
    Review,
    Optional,
    Ready,
}
use Mark::*;

struct Check {
    name: &'static str,
    mark: Mark,
    detail: String,
    href: &'static str,
}
fn row(name: &'static str, mark: Mark, detail: impl Into<String>, href: &'static str) -> Check {
    Check {
        name,
        mark,
        detail: detail.into(),
        href,
    }
}
impl Check {
    fn view(&self) -> Markup {
        let (label, class) = match self.mark {
            Ready => ("可用", "ok"),
            Issue => ("需处理", "issue"),
            Review => ("待核对", "review"),
            Optional => ("可选", "optional"),
        };
        html! {
            a.item href=(self.href) {
                div.appname {
                    div.check-name {
                        b{(self.name)} span class=(format!("check-label {class}")){(label)}
                    }
                    small{(&self.detail)}
                }
                (icon("right"))
            }
        }
    }
}

fn resources(app: &App) -> Check {
    let limits = app.node.notices.limits();
    let reading = app.node.reading.read().unwrap();
    let host = &reading.host;
    let name = "主机采样";
    if reading.sampled.elapsed() > Duration::from_secs(10) {
        return row(name, Issue, "主机采样已过期，先检查采集是否恢复。", "/");
    }
    if !host.ready {
        return row(name, Review, "等待主机采样，稍后重新检查。", "/");
    }
    if let Some(w) = warning(host, limits) {
        return row(name, Issue, w.text, w.link);
    }
    if host.disk_total == 0 || host.mem_total == 0 || !host.net_available {
        return row(
            name,
            Review,
            "有资源读数暂时缺失，请在主机概览逐项核对。",
            "/",
        );
    }
    row(
        name,
        Ready,
        format!("最近采样 {}，当前未触发资源提醒。", date(reading.epoch)),
        "/",
    )
}

fn maintenance((reboot, index): (Option<bool>, bool)) -> Check {
    let (mark, detail) = match (reboot, index) {
        (Some(true), _) => (Issue, "发现系统重启提示。先核对原因并安排维护时间。"),
        (None, _) => (Review, "未能核实重启标记，请检查系统维护页。"),
        (_, false) => (Review, "未能核实 Ubuntu 软件源索引，更新预览受限。"),
        _ => (Ready, "未发现重启标记。可查看本机索引，按需预览更新。"),
    };
    row("系统维护", mark, detail, "/system/maintenance")
}

fn system_services(app: &App) -> Check {
    if app.node.notices.http_issue() {
        return row(
            "系统服务",
            Issue,
            "有本机 HTTP 入口响应异常，请核对服务状态和日志。",
            "/system/availability",
        );
    }
    if app.node.ops.check_config_error() {
        return row(
            "系统服务",
            Issue,
            "只读 HTTP 检查配置未生效，请核对服务和端口。",
            "/system/availability",
        );
    }
    let (mark, detail, link) = match app.node.ops.notification_status() {
        Some(true) if app.node.ops.failed_status() == Some(false) => (
            Review,
            "本次提醒已忽略。系统仍有失败记录，可在故障历史中复查。",
            "/system/services/history",
        ),
        Some(true) => (
            Issue,
            "检测到失败的系统服务，打开列表查看日志。",
            "/system/services?state=failed",
        ),
        Some(false) => (
            Ready,
            "最近一次检查未见失败的系统服务。",
            "/system/services",
        ),
        None => (
            Review,
            "暂无近期检查结果，请核对 systemd 是否可用。",
            "/system/services",
        ),
    };
    row("系统服务", mark, detail, link)
}
fn permissions(app: &App) -> Check {
    if crate::fleet_demo::center() {
        match app.node.ops.access.level() {
            crate::fleet::Level::Read => {
                return row(
                    "服务与进程权限",
                    Optional,
                    "只读权限，已暂停本机写操作。",
                    "/center/access",
                );
            }
            crate::fleet::Level::Full => {
                return row(
                    "服务与进程权限",
                    Review,
                    "完全权限 · root。面板失陷可能导致整台服务器失陷。",
                    "/center/access",
                );
            }
            crate::fleet::Level::Standard => {}
        }
    }
    let (services, names) = app.node.ops.authorized_counts();
    if services == 0 && names == 0 {
        return row(
            "服务与进程权限",
            Optional,
            "未配置服务和进程操作允许名单。可在管理权限中核对本机身份。",
            "/center/access",
        );
    }
    row(
        "服务与进程权限",
        Ready,
        format!("已指定 {services} 项服务、{names} 个进程名。执行还需相应系统权限。"),
        if services > 0 {
            "/system/services"
        } else {
            "/system/processes"
        },
    )
}
fn gateway(app: &App) -> Check {
    let (mark, detail) = if app.demo() {
        (Optional, "本机演示免登录。真实面板需要管理密钥。")
    } else if app.gate.uses_https() {
        (
            Ready,
            "已配置 HTTPS 来源。请另行验证公网证书和备用登录方式。",
        )
    } else {
        (
            Ready,
            "本机回环入口。远程访问请保留 SSH 转发或配置独立 HTTPS 入口。",
        )
    };
    row("登录入口", mark, detail, "/system/access")
}
fn installation(app: &App, catalog: &Result<Catalog>, boot: autostart::Report) -> Check {
    let name = "面板版本与自启";
    if app.demo() {
        return row(
            name,
            Optional,
            "模拟版本与自启设置，不会改动本机程序。",
            "/system/panel#autostart",
        );
    }
    match catalog {
        Ok(c) => row(
            name,
            if boot.ready() { Ready } else { Review },
            format!("已核对 Perch {}。{}", c.current.version, boot.summary()),
            "/system/panel#autostart",
        ),
        Err(MANUAL) => row(
            name,
            Optional,
            "当前手动管理。如需在网页升级，请先接入版本管理。",
            PANEL,
        ),
        Err(_) => row(
            name,
            Issue,
            "无法核对安装记录。请先查看面板管理中的具体原因。",
            PANEL,
        ),
    }
}
fn records(app: &App) -> Check {
    let r = &app.node.records;
    let refs = [
        &r.metrics,
        &r.jobs,
        &r.access,
        &r.notices,
        &r.certificates,
        &r.http,
        &r.rules,
    ];
    let bad = refs
        .iter()
        .filter(|r| r.status() == records::Status::Invalid)
        .count();
    let name = "本机记录";
    if bad > 0 {
        return row(
            name,
            Issue,
            format!("{bad} 类记录无法读写，请核对记录目录的权限和磁盘空间。"),
            PANEL,
        );
    }
    if !refs.iter().all(|r| r.enabled()) {
        return row(
            name,
            Optional,
            "仅保留在内存中。重启后将失去部分记录。",
            PANEL,
        );
    }
    row(
        name,
        Ready,
        "已启用趋势、任务、登录和通知等本机记录。",
        PANEL,
    )
}

fn notifications(app: &App) -> Check {
    let name = "消息通知";
    match app.node.notices.delivery() {
        Delivery::Local => row(
            name,
            Optional,
            "当前只在面板内显示消息。需要外部通知时配置 Webhook。",
            NOTICE,
        ),
        Delivery::Invalid => row(
            name,
            Issue,
            "未能使用指定的通知配置，请核对文件和地址。",
            NOTICE,
        ),
        Delivery::Simulated => row(
            name,
            Optional,
            "演示只模拟送达，不会向外部发送消息。",
            NOTICE,
        ),
        Delivery::Webhook {
            pending: 0,
            last: Some((at, ok)),
        } if at <= unix_seconds() && unix_seconds().saturating_sub(at) < 86400 => {
            if ok {
                row(
                    name,
                    Ready,
                    format!("最近投递于 {} 收到成功响应。请另核对实际接收。", date(at)),
                    NOTICE,
                )
            } else {
                row(
                    name,
                    Issue,
                    "最近一次投递重试后仍失败，请检查通知渠道。",
                    NOTICE,
                )
            }
        }
        Delivery::Webhook { pending: 0, .. } => row(
            name,
            Review,
            "Webhook 已配置。请发送测试通知并核对接收端。",
            NOTICE,
        ),
        Delivery::Webhook { pending, .. } => row(
            name,
            Review,
            format!("有 {pending} 条消息等待投递。请查看发送状态。"),
            NOTICE,
        ),
    }
}

fn containers(history: &crate::History, now: u64) -> Check {
    let name = "Docker 容器";
    let link = "/docker";
    if let Some(sample) = history.latest(now) {
        let counts = &sample.counts;
        if counts.attention > 0 {
            return row(
                name,
                Issue,
                format!(
                    "{} 个容器需要查看。共 {} 个，{} 个运行中。请核对状态与日志。",
                    counts.attention, counts.total, counts.running
                ),
                link,
            );
        }
        if sample.entries.iter().any(|entry| entry.issue.is_some()) {
            return row(
                name,
                Review,
                format!(
                    "读取到 {} 个容器，{} 个运行中。部分资源统计缺失，请稍后复查。",
                    counts.total, counts.running
                ),
                "/systems",
            );
        }
        return row(
            name,
            Ready,
            format!(
                "读取到 {} 个容器，{} 个运行中。",
                counts.total, counts.running
            ),
            link,
        );
    }
    if matches!(history.error, Some(ListIssue::Timeout)) {
        let last = history
            .samples
            .back()
            .map(|s| format!("上次读取于 {}。", date(s.epoch)))
            .unwrap_or_default();
        return row(
            name,
            Review,
            format!("容器列表读取超时。{last}系统将自动重试，主机管理仍可使用。"),
            link,
        );
    }
    if let Some(issue @ (ListIssue::Denied | ListIssue::Stopped | ListIssue::Missing)) =
        history.error
    {
        return row(
            name,
            if issue == ListIssue::Missing {
                Optional
            } else {
                Review
            },
            format!("容器数量未知。{}", issue.message()),
            link,
        );
    }
    if !history.samples.is_empty() {
        return row(
            name,
            Review,
            "之前已读取容器，当前没有新数据。请检查连接。",
            link,
        );
    }
    match history.error {
        Some(ListIssue::Unavailable) => row(
            name,
            Optional,
            "Docker 未连接。主机管理不依赖 Docker。",
            link,
        ),
        _ => row(name, Review, "等待首次读取容器列表，稍后复查。", link),
    }
}
fn sites(check: SiteCheck) -> Check {
    let name = "网站与证书";
    let link = "/sites";
    match check {
        SiteCheck::Disabled => row(
            name,
            Optional,
            "尚未配置独立 Caddy 入口。需要管理域名时再启用。",
            link,
        ),
        SiteCheck::Invalid => row(
            name,
            Issue,
            "无法加载网站配置，请核对 Caddy、授权端口和配置目录。",
            link,
        ),
        SiteCheck::Configured { enabled: 0, .. } => {
            row(name, Optional, "已配置网站管理，当前没有启用的网站。", link)
        }
        SiteCheck::Configured {
            enabled,
            local,
            automatic,
            problems,
            running,
        } => {
            let zone = if local { "内部" } else { "公网" };
            let schedule = if automatic {
                "已开启定时检查"
            } else {
                "按需检查"
            };
            let (mark, detail) = match problems {
                Some(n) if n > 0 => (Issue, format!("{n} 个网站的证书临近到期或未能核实。")),
                _ if running => (Review, "正在检查证书。请稍后复查。".into()),
                Some(_) => (
                    Ready,
                    format!("本机已核对 {enabled} 份{zone}证书，{schedule}。"),
                ),
                None => (
                    Review,
                    format!("有 {enabled} 个启用的网站，需重新核对本机证书。"),
                ),
            };
            row(name, mark, detail, "/sites/certificates")
        }
    }
}
fn files(inventory: &Inventory, workspace: Workspace) -> Check {
    let name = "工作目录";
    match inventory.files {
        Ok(Some(n)) => row(
            name,
            Ready,
            format!("可读取 {n} 个顶层项目。写入权限请用测试文件核对。"),
            "/files",
        ),
        Ok(None) if workspace == Workspace::Empty => row(
            name,
            Optional,
            "还没有工作目录。需要管理文件时可先到面板管理设置。",
            SETUP,
        ),
        Ok(None) => row(
            name,
            Optional,
            "未指定工作目录。可由管理员设置 PERCH_FILES_ROOT。",
            SETUP,
        ),
        Err(crate::files::BUSY) => row(name, Review, "工作目录正在使用，请稍后复查。", "/files"),
        Err(_) => row(
            name,
            Issue,
            "无法列出工作目录，请核对目录、权限与项目数量。",
            if matches!(workspace, Workspace::Invalid(_)) {
                SETUP
            } else {
                "/files"
            },
        ),
    }
}
fn backups(inventory: &Inventory, workspace: Workspace) -> Check {
    let name = "备份库";
    match &inventory.vault {
        Ok(Some(info)) if info.count >= info.limit => row(
            name,
            Issue,
            "备份库已满。先下载独立副本，再按需清理。",
            BACKUPS,
        ),
        Ok(Some(info)) if info.count >= info.limit.saturating_sub(7) => row(
            name,
            Review,
            format!(
                "只剩 {} 份 ZIP 备份名额，建议下载并核对旧副本。",
                info.limit - info.count
            ),
            BACKUPS,
        ),
        Ok(Some(info)) if info.count > 0 => row(
            name,
            Ready,
            format!("列出 {} 份 ZIP。请另行校验、下载并演练恢复。", info.count),
            BACKUPS,
        ),
        Ok(Some(_)) if !matches!(inventory.files, Ok(Some(_))) => row(
            name,
            Review,
            "已指定备份库。工作目录可用后才能备份文件。",
            SETUP,
        ),
        Ok(Some(_)) => row(
            name,
            Review,
            "还没有工作目录 ZIP 备份。建议先用测试文件走一遍恢复。",
            BACKUPS,
        ),
        Ok(None) if workspace == Workspace::Empty => {
            row(name, Optional, "需要保留备份时，可先准备独立目录。", SETUP)
        }
        Ok(None) => row(
            name,
            Optional,
            "如需备份，请由管理员设置 PERCH_BACKUP_ROOT。",
            SETUP,
        ),
        Err(crate::files::BUSY) => row(name, Review, "备份库正在使用，请稍后复查。", BACKUPS),
        Err(_) => row(
            name,
            Issue,
            "备份库检查未通过。核对位置、所有者与 0700 权限。",
            BACKUPS,
        ),
    }
}
fn schedule(inventory: &Inventory, now: u64) -> Check {
    let name = "每日备份";
    let Ok(Some(VaultInfo {
        daily,
        count,
        limit,
    })) = &inventory.vault
    else {
        if inventory.vault.is_err() {
            return row(name, Review, "未能核对每日计划。请先检查备份库。", BACKUPS);
        }
        return row(
            name,
            Optional,
            "准备好工作目录和备份库后，可为指定项目安排每日计划。",
            SETUP,
        );
    };
    let (mark, detail) = match daily {
        Err(_) => (Issue, "无法读取计划，请先检查现有备份配置。".into()),
        Ok(None) => (Optional, "未启用定时计划。可先手动备份并验证恢复。".into()),
        Ok(Some(s)) if s.source_available == Some(false) => (
            Issue,
            "找不到或无法读取备份来源，请检查原文件和计划。".into(),
        ),
        Ok(Some(_)) if count >= limit => (Issue, "备份库已满，下一次计划无法新增副本。".into()),
        Ok(Some(s)) if s.failed => (
            Issue,
            "最近一次定时备份未完成，请检查来源、容量和通知。".into(),
        ),
        Ok(Some(s)) if s.source_available.is_none() => {
            (Review, "未能核对定时备份来源，请检查工作目录。".into())
        }
        Ok(Some(s)) if s.next <= now => (Review, "已到计划执行时间，请稍后核对任务结果。".into()),
        Ok(Some(s)) => (
            Ready,
            format!("已设置每日计划，下次执行 {}。", date(s.next)),
        ),
    };
    row(name, mark, detail, BACKUPS)
}

fn kubernetes(app: &App) -> Check {
    use crate::k8s::Setup;
    let (mark, detail) = match app.studio.setup() {
        Setup::Demo => (Ready, "使用演示集群，不读取本机凭据。"),
        Setup::Disabled => (Optional, "未配置集群。需要时可单独接入 Kubernetes。"),
        Setup::Pending => (Review, "已指定连接方式，打开工作室后再核对凭据与权限。"),
        Setup::Invalid => (Issue, "无法加载集群配置，请在工作室查看接入要求。"),
        Setup::Loaded => (Ready, "配置已加载。请在工作室核对当前连接和资源权限。"),
    };
    row("K8s 接入配置", mark, detail, "/k8s")
}

fn summary(
    app: &App,
    (release, boot): (Result<Catalog>, autostart::Report),
    maintenance_state: (Option<bool>, bool),
    inventory: Inventory,
) -> Markup {
    let now = unix_seconds();
    let workspace = app.node.files.workspace();
    let groups = [
        (
            "主机状态",
            "server",
            vec![
                resources(app),
                system_services(app),
                maintenance(maintenance_state),
            ],
        ),
        (
            "访问与授权",
            "network",
            vec![gateway(app), permissions(app), notifications(app)],
        ),
        (
            "数据恢复",
            "folder",
            vec![
                files(&inventory, workspace),
                backups(&inventory, workspace),
                schedule(&inventory, now),
            ],
        ),
        (
            "面板与应用",
            "box",
            vec![
                installation(app, &release, boot),
                records(app),
                containers(&app.node.history.read().unwrap(), now),
                kubernetes(app),
                sites(
                    app.node
                        .sites
                        .inspection(app.node.notices.certificate_settings()),
                ),
            ],
        ),
    ];
    let all = || groups.iter().flat_map(|(_, _, list)| list);
    let count = |m| all().filter(|c| c.mark == m).count();
    let first = all()
        .find(|c| c.mark == Issue)
        .or_else(|| all().find(|c| c.mark == Review));
    html! {
        section.panel.check-summary{
            div{
                h2{
                    @if count(Issue)>0 {(count(Issue))" 项需处理"}
                    @else {"暂未发现需要处理的问题"}
                }
                p.muted{(count(Review))" 项待核对 · "(count(Ready))" 项可用 · "(count(Optional))" 项可选"}
            }
            @if let Some(c)=first {
                a.control href=(c.href){(if c.mark==Issue{"先处理"}else{"先核对"})" · "(c.name)(icon("right"))}
            }
        }
        div.checks{
            @for (title,key,rows) in &groups {
                section.panel.catalog{
                    h2{(icon(key))(title)}
                    @for entry in rows {(entry.view())}
                }
            }
        }
        p.muted.check-note{"检查于 "(date(now))"。本次只读检查不会更改配置。公网访问和备份恢复需另行验证。"}
    }
}

pub(super) async fn index(State(app): State<App>) -> Response {
    // The task owns the guard through cancellation or timeout. Repeated page loads
    // cannot start an unbounded number of background hash and directory reads.
    let body = match app.node.control.inspect.clone().try_lock_owned() {
        Err(_) => None,
        Ok(guard) => {
            let worker = app.clone();
            let task = tokio::spawn(async move {
                let _guard = guard;
                let _active = worker.node.control.activity()?;
                let node = worker.node.clone();
                let (release, maintenance, inventory) = tokio::join!(
                    inspected(&worker),
                    crate::ops::readiness(&worker),
                    tokio::task::spawn_blocking(move || backups::inventory(&node.files))
                );
                Some((release, maintenance, inventory.ok()?))
            });
            tokio::time::timeout(Duration::from_secs(15), task)
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .flatten()
        }
    };
    let (code, content) = match body {
        Some((release, maintenance, inventory)) => {
            app.refresh_preview();
            (
                StatusCode::OK,
                summary(&app, release, maintenance, inventory),
            )
        }
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            html! {section.panel.narrow{h2{"本次检查未完成"}p{"正在检查、切换版本或读取超时。请稍后重新检查。"}}},
        ),
    };
    (
        code,
        page(
            app.demo(),
            "server",
            "接管检查",
            false,
            html! {
                div.row.title{
                    h1{"接管检查"}
                    a.control href=(PATH){(icon("refresh"))"重新检查"}
                }

                (content)
            },
        ),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container_history::Sample;
    #[test]
    fn never_connected_is_optional_but_an_interruption_or_stale_sample_needs_review() {
        let mut history = crate::History {
            error: Some(ListIssue::Unavailable),
            ..Default::default()
        };
        assert_eq!(containers(&history, 100).mark, Optional);
        history.samples.push_back(Sample {
            epoch: 100,
            ..Default::default()
        });
        assert_eq!(containers(&history, 101).mark, Review);
        history.error = None;
        assert_eq!(containers(&history, 102).mark, Ready);
        assert_eq!(containers(&history, 146).mark, Review);
        history.samples[0].counts.total = 1;
        history.samples[0].counts.running = 1;
        history.samples[0]
            .entries
            .push(crate::container_history::Entry {
                issue: Some(crate::container_history::StatsIssue::Timeout),
                ..Default::default()
            });
        let missing = containers(&history, 102);
        assert_eq!(missing.mark, Review);
        assert!(missing.detail.contains("读取到 1 个容器，1 个运行中"));
        history.samples[0].counts.attention = 1;
        assert_eq!(containers(&history, 103).mark, Issue);
    }
    #[test]
    fn delayed_list_reports_last_read_and_never_reuses_old_counts() {
        let mut history = crate::History {
            error: Some(ListIssue::Timeout),
            ..Default::default()
        };
        let first = containers(&history, 100);
        assert_eq!(first.mark, Review);
        assert!(first.detail.contains("自动重试"));
        assert!(!first.detail.contains("上次读取"));
        let mut sample = Sample {
            epoch: 100,
            ..Default::default()
        };
        sample.counts.running = 17;
        history.samples.push_back(sample);
        let later = containers(&history, 101);
        assert_eq!(later.mark, Review);
        assert!(later.detail.contains(&date(100)));
        assert!(!later.detail.contains("17 个运行中"));
    }
    #[test]
    fn limits_schedule_and_certificate_coverage_are_checked_separately() {
        let mut data = Inventory {
            files: Ok(Some(1)),
            vault: Ok(Some(VaultInfo {
                count: 64,
                limit: 64,
                daily: Ok(Some(backups::Schedule {
                    next: 100,
                    failed: false,
                    source_available: Some(true),
                })),
            })),
        };
        assert_eq!(backups(&data, Workspace::Managed).mark, Issue);
        assert_eq!(schedule(&data, 90).mark, Issue);
        data.vault.as_mut().unwrap().as_mut().unwrap().count = 12;
        assert_eq!(schedule(&data, 90).mark, Ready);
        assert_eq!(schedule(&data, 105).mark, Review);
        data.vault.as_mut().unwrap().as_mut().unwrap().daily = Err("missing");
        assert_eq!(schedule(&data, 90).mark, Issue);
        let status = |problems| {
            sites(SiteCheck::Configured {
                enabled: 2,
                local: true,
                automatic: true,
                running: false,
                problems,
            })
            .mark
        };
        assert_eq!(status(None), Review);
        assert_eq!(status(Some(0)), Ready);
        assert_eq!(status(Some(1)), Issue);
        assert_eq!(sites(SiteCheck::Disabled).mark, Optional);
    }
}
