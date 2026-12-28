//! Read one process on demand. Cgroup membership is a navigation hint only.
//! Never infer permission to signal a process from service membership.
mod container;
use super::*;
use crate::{
    ops::services::{Runtime, Scope},
    ui::date,
};
pub(crate) use container::container_processes;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Owner {
    scope: Scope,
    name: String,
}
impl Owner {
    async fn runtime(&self, app: &App) -> Option<Runtime> {
        app.node.ops.runtime(self.scope, &self.name).await
    }
    fn links(&self) -> Markup {
        html! {
            div.buttons.os-actions{
                a.control href=(format!("/system/services/{}/{}",self.scope.key(),encode(&self.name))){"服务详情"(icon("right"))}
                a.control href=(format!("/system/logs?scope={}&unit={}",self.scope.key(),encode(&self.name))){"查看服务日志"(icon("right"))}
            }
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn service_from_group(text: &str, uid: u32) -> Option<Owner> {
    let path = text.lines().find_map(|l| l.strip_prefix("0::/"))?;
    let mut parts = path.split('/');
    let scope = match parts.next()? {
        "system.slice" => Scope::System,
        "user.slice"
            if parts.next()? == format!("user-{uid}.slice")
                && parts.next()? == format!("user@{uid}.service") =>
        {
            Scope::User
        }
        _ => return None,
    };
    // Stop at the first unit. Descendants of a delegation (including scopes
    // owned by a container runtime) are not independent host services.
    let name = parts.find(|s| !s.ends_with(".slice"))?;
    services::unit_name(name).then(|| Owner {
        scope,
        name: name.into(),
    })
}
struct Info {
    stamp: u64,
    state: char,
    parent: u32,
    owner: Option<Owner>,
    container: Option<String>,
}
#[cfg(any(test, target_os = "linux"))]
fn parse_stat(stat: &str, name: &str) -> Option<(u64, char, u32)> {
    let (comm, rest) = stat.rsplit_once(')')?;
    if comm.split_once('(')?.1 != name {
        return None;
    }
    let mut fields = rest.split_whitespace();
    Some((
        start_ticks(stat)?,
        fields.next()?.chars().next()?,
        fields.next()?.parse().ok()?,
    ))
}
#[cfg(target_os = "linux")]
fn inspect_process(proc: &Process) -> Option<Info> {
    use std::fs::read_to_string;
    let path = format!("/proc/{}", proc.pid);
    let read_stat = || parse_stat(&read_to_string(format!("{path}/stat")).ok()?, &proc.name);
    let (first, _, _) = read_stat()?;
    let cgroup = read_to_string(format!("{path}/cgroup")).ok();
    let owner = cgroup
        .as_deref()
        .and_then(|v| service_from_group(v, rustix::process::geteuid().as_raw()));
    let container = cgroup.as_deref().and_then(container::identity);
    let (stamp, state, parent) = read_stat()?;
    (first == stamp).then_some(Info {
        stamp,
        state,
        parent,
        owner,
        container,
    })
}
#[cfg(not(target_os = "linux"))]
fn inspect_process(_: &Process) -> Option<Info> {
    None
}

fn info(app: &App, proc: &Process) -> Option<Info> {
    if let Some(sim) = &app.node.ops.preview {
        if proc.name == "demo-worker" && sim.lock().unwrap().stopped {
            return None;
        }
        let unit = match proc.pid {
            914 => Some("docker.service"),
            781 => Some("ssh.service"),
            825 => Some("cron.service"),
            392 => Some("systemd-journald.service"),
            _ => None,
        };
        return Some(Info {
            stamp: 1,
            state: 'S',
            parent: match proc.pid {
                1 => 0,
                1893 | 1894 => 1892,
                _ => 1,
            },
            container: container::simulated(app, proc.pid),
            owner: unit.map(|v| Owner {
                scope: Scope::System,
                name: v.into(),
            }),
        });
    }
    inspect_process(proc)
}
pub(super) fn live_stamp(app: &App, proc: &Process) -> Option<u64> {
    info(app, proc)
        .filter(|v| !matches!(v.state, 'Z' | 'X' | 'x'))
        .map(|v| v.stamp)
}
#[cfg(target_os = "linux")]
pub(super) fn sample_stamp(proc: &Process) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", proc.pid)).ok()?;
    let (stamp, state, _) = parse_stat(&stat, &proc.name)?;
    (!matches!(state, 'Z' | 'X' | 'x')).then_some(stamp)
}
#[cfg(not(target_os = "linux"))]
pub(super) fn sample_stamp(_: &Process) -> Option<u64> {
    None
}
fn process_state(state: char) -> &'static str {
    match state {
        'R' => "运行或等待调度",
        'S' => "休眠",
        'D' => "等待内核操作",
        'T' | 't' => "暂停",
        'Z' => "已退出，等待回收",
        'I' => "空闲",
        'X' | 'x' => "已结束",
        _ => "未知",
    }
}
fn process_link(pid: Option<u32>) -> Markup {
    html! {
        @match pid{
            Some(n) if n>0=>a.process-link href=(format!("/system/processes/{n}")){(n)},
            _=>"—",
        }
    }
}
fn service_card(owner: &Owner, status: Option<&Runtime>, pid: u32) -> Markup {
    html! {
        section.panel.os-panel{
            h2{(owner.scope.title())" · "(&owner.name)}
            @if let Some(runtime)=status{
                dl{
                    (pair("当前状态",&runtime.state))
                    (pair("主进程 PID",process_link(runtime.main)))
                    @if let Some(n)=runtime.restarts{(pair("自动重启次数",n))}
                }
                @if pid!=0 && runtime.main==Some(pid){p.muted{"该进程是服务主进程。"}}
            }@else{p.muted{"暂时无法核对该服务的运行状态。"}}
            (owner.links())
        }
    }
}
#[derive(Deserialize)]
pub(super) struct Source {
    stamp: Option<u64>,
    container: Option<String>,
    trend: Option<String>,
}
pub(super) async fn detail(
    State(app): State<App>,
    Path(pid): Path<u32>,
    Query(origin): Query<Source>,
) -> Response {
    let (sample, ready, epoch) = {
        let view = app.node.reading.read().unwrap();
        (
            view.host.processes.iter().find(|p| p.pid == pid).cloned(),
            view.host.ready && view.host.cores > 0,
            view.epoch,
        )
    };
    let Some(proc) = sample else {
        return error(
            &app,
            "processes",
            "最近一次采样未找到此进程。请等待下一次采样或返回列表重新查看。",
            StatusCode::NOT_FOUND,
        );
    };
    let Some(live) = info(&app, &proc) else {
        return error(
            &app,
            "processes",
            "进程已改变、已退出或当前用户无法读取详情。",
            StatusCode::CONFLICT,
        );
    };
    if (origin.stamp.is_some() || origin.container.is_some())
        && (origin.stamp != Some(live.stamp)
            || live.container.is_none()
            || origin.container != live.container)
    {
        return error(
            &app,
            "processes",
            "PID 或容器归属已有变化。请回到容器进程列表重新核对。",
            StatusCode::CONFLICT,
        );
    }
    if let Some(ref token) = origin.trend
        && (origin.container.is_some() || !trends::matches(&app, token, &proc, live.stamp))
    {
        return error(
            &app,
            "processes",
            "原进程已改变或记录已结束，请返回进程趋势查看。",
            StatusCode::CONFLICT,
        );
    }
    let linked = if let Some(ref id) = live.container {
        Some(container::card(&app, &proc, id, live.stamp).await)
    } else {
        None
    };
    let refresh = match &origin.container {
        Some(id) => format!(
            "/system/processes/{pid}?container={id}&stamp={}",
            live.stamp
        ),
        None if origin.trend.is_some() => {
            format!("/system/processes/{pid}?trend={}", origin.trend.unwrap())
        }
        None => format!("/system/processes/{pid}"),
    };
    let service = if let Some(ref owner) = live.owner {
        owner.runtime(&app).await
    } else {
        None
    };
    let allow = candidate(&app, pid, &proc.name)
        && check(&app, pid, None).is_ok_and(|(_, n)| n == live.stamp);
    view(
        &app,
        "processes",
        "进程详情",
        html! {
            a.back href="/system/processes"{(icon("back"))"进程列表"}
            section.panel.os-panel{
                div.row.os-head{h2{(&proc.name)" · PID "(pid)}
                    a.control href=(refresh){(icon("refresh"))"刷新"}
                }
                div.columns{
                    dl{(pair("进程状态",process_state(live.state)))(pair("父进程 PID",process_link(Some(live.parent))))}
                    dl{(pair("CPU",if ready{format!("{:.1}%",proc.cpu)}else{"—".into()}))(pair("内存",size(proc.memory)))}
                }
                p.muted{"资源采样 "(date(epoch))" · CPU 按整机容量计算。"}
                div.buttons.os-actions{
                    @if !matches!(live.state,'Z'|'X'|'x'){
                        (trends::controls(&app,&proc,live.stamp))
                    }
                    a.control href="/system/processes/trends"{"全部记录"}
                    @if allow{
                        a.control href=(format!("/system/processes/{pid}/terminate?stamp={}",live.stamp)){"结束进程"}
                    }
                }
            }
            @if let Some(content)=linked{(content)}
            @else if let Some(ref owner)=live.owner{(service_card(owner,service.as_ref(),pid))}
            @else{section.panel.os-panel{
                h2{"所属服务"}
                p.muted{"未能关联到系统服务或当前用户的服务。容器、交互会话和其他账户的进程可能没有可查看的服务。"}
            }}
        },
    )
}

// The result page refers to the process checked before sending SIGTERM,
// never to an arbitrary PID supplied on the result URL.
#[derive(Clone)]
pub(crate) struct Review {
    tag: String,
    pid: u32,
    name: String,
    stamp: u64,
    created: u64,
    owner: Option<Owner>,
    prior: Option<Runtime>,
}
pub(super) async fn review(app: &App, pid: u32, expected: u64) -> Result<Review> {
    let (proc, stamp) = check(app, pid, None)?;
    if stamp != expected {
        return Err(CHANGED);
    }
    let current = info(app, &proc)
        .filter(|v| v.stamp == stamp)
        .ok_or(CHANGED)?;
    let prior = if let Some(unit) = &current.owner {
        unit.runtime(app).await
    } else {
        None
    };
    Ok(Review {
        tag: format!("{:032x}", rand::random::<u128>()),
        pid,
        name: proc.name,
        stamp,
        created: unix_seconds(),
        owner: current.owner,
        prior,
    })
}
pub(super) fn warning(app: &App, proc: &Process, stamp: u64) -> Markup {
    html! {
        @if let Some(v)=info(app,proc) && v.stamp==stamp && let Some(owner)=v.owner{
            p.muted{"所属"(owner.scope.title())" · "(&owner.name)}
            (owner.links())
        }
    }
}
pub(super) fn recent(app: &App) -> Markup {
    let rows = app.node.ops.reviews.lock().unwrap();
    html! {
        @if !rows.is_empty(){
            section.panel.os-panel{
                h2{"最近的结束请求"}
                p.muted{"保留本次面板运行期间最近 20 次已发送的请求。打开后重新检查进程和所属服务。"}
                @for row in rows.iter(){
                    a.item href=(format!("/system/processes/review/{}",row.tag)){
                        div.appname{b{"PID "(row.pid)}small{(date(row.created))}}
                        span.more{"复查"(icon("right"))}
                    }
                }
            }
        }
    }
}
pub(super) fn keep(app: &App, mut receipt: Review) -> Response {
    let url = format!("/system/processes/review/{}", receipt.tag);
    receipt.created = unix_seconds();
    let mut rows = app.node.ops.reviews.lock().unwrap();
    rows.truncate(19);
    rows.push_front(receipt);
    Redirect::to(&url).into_response()
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
enum Outcome {
    Running,
    Exited,
    Zombie,
    Reused,
    Unknown,
}
impl Outcome {
    fn label(&self) -> &'static str {
        match self {
            Self::Running => "原进程仍在运行，可能正在处理结束请求。请稍后复查。",
            Self::Exited => "原进程已退出，当前未找到该 PID。",
            Self::Zombie => "原进程已退出，等待父进程回收。",
            Self::Reused => "原进程已退出，此 PID 已由另一个进程使用。",
            Self::Unknown => "当前无法核对原进程状态，请稍后复查。",
        }
    }
}
#[cfg(any(test, target_os = "linux"))]
fn compare(stat: &str, stamp: u64) -> Outcome {
    match start_ticks(stat) {
        None => Outcome::Unknown,
        Some(now) if now != stamp => Outcome::Reused,
        Some(_) => match stat
            .rsplit_once(')')
            .and_then(|(_, s)| s.split_whitespace().next())
        {
            Some("Z" | "X" | "x") => Outcome::Zombie,
            Some(_) => Outcome::Running,
            None => Outcome::Unknown,
        },
    }
}
fn outcome(app: &App, row: &Review) -> Outcome {
    if app.demo() && row.stamp == 1 {
        return Outcome::Exited;
    }
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string(format!("/proc/{}/stat", row.pid)) {
            Ok(text) => compare(&text, row.stamp),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Outcome::Exited,
            _ => Outcome::Unknown,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = row;
        Outcome::Unknown
    }
}
fn change(pid: u32, before: Option<&Runtime>, after: Option<&Runtime>) -> Markup {
    let Some((first, last)) = before.zip(after) else {
        return html! {};
    };
    let restart = first
        .restarts
        .zip(last.restarts)
        .is_some_and(|(a, b)| b > a);
    html! {
        @if restart{
            p{"服务的自动重启次数增加了。"}
        }
        @if first.main==Some(pid) && let Some(new)=last.main && new!=pid{
            p{"服务主进程已更换，新的 PID 为 "(process_link(Some(new)))"。"}
        }
    }
}
pub(super) async fn result(State(app): State<App>, Path(id): Path<String>) -> Response {
    let receipt = app
        .node
        .ops
        .reviews
        .lock()
        .unwrap()
        .iter()
        .find(|v| v.tag == id)
        .cloned();
    let Some(row) = receipt else {
        return error(
            &app,
            "processes",
            "未找到这次结束请求。旧记录可能已过期或面板已重启。",
            StatusCode::NOT_FOUND,
        );
    };
    let status = if let Some(owner) = &row.owner {
        owner.runtime(&app).await
    } else {
        None
    };
    let state = outcome(&app, &row);
    let uncertain = matches!(state, Outcome::Running | Outcome::Unknown);
    view(
        &app,
        "processes",
        "结束请求复查",
        html! {
            a.back href="/system/processes"{(icon("back"))"进程列表"}
            section.panel.os-panel{
                div.row.os-head{
                    h2{(&row.name)" · PID "(row.pid)}
                    a.control href=(format!("/system/processes/review/{id}")){(icon("refresh"))"复查"}
                }
                p.muted{(date(row.created))" 发送结束请求 · SIGTERM"}
                div.hint[!uncertain].warn[uncertain]{(state.label())}
                (change(row.pid,row.prior.as_ref(),status.as_ref()))
                p.muted{"检查时间 "(date(unix_seconds()))"。刷新只检查状态，不会再发送信号。"}
            }
            @if let Some(owner)=&row.owner{(service_card(owner,status.as_ref(),if state==Outcome::Running{row.pid}else{0}))}
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_requires_host_or_current_user_unit_and_no_nested_scope() {
        let own = |s: &str| service_from_group(s, 1000);
        let system =
            own("0::/system.slice/system-foo.slice/sshd@1.service/nested.service").unwrap();
        assert_eq!(system.scope, Scope::System);
        assert_eq!(system.name, "sshd@1.service");
        let user =
            own("0::/user.slice/user-1000.slice/user@1000.service/app.slice/perch-panel.service")
                .unwrap();
        assert_eq!(user.scope, Scope::User);
        assert_eq!(user.name, "perch-panel.service");
        for s in [
            "0::/user.slice/user-1000.slice/user@1000.service/init.scope",
            "0::/user.slice/user-1001.slice/user@1001.service/app.slice/other.service",
            "0::/user.slice/user-1000.slice/session-2.scope/unknown.service",
            "0::/system.slice/docker-22.scope/a.service",
            "0::/system.slice/-extra.service",
            "1:cpu:/system.slice/fake.service",
            "0::/system.slice/../../x.service",
        ] {
            assert!(own(s).is_none());
        }
    }
    #[test]
    fn same_pid_after_restart_is_not_the_original_process() {
        let raw = "212 (weird ) n) S 80 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 347 20";
        assert_eq!(parse_stat(raw, "weird ) n"), Some((347, 'S', 80)));
        assert_eq!(parse_stat(raw, "wrong"), None);
        assert_eq!(compare(raw, 347), Outcome::Running);
        assert_eq!(compare(raw, 66), Outcome::Reused);
        assert_eq!(compare(&raw.replace(" S ", " Z "), 347), Outcome::Zombie);
        assert_eq!(compare("bad stat", 347), Outcome::Unknown);
        let a = Runtime {
            state: "active".into(),
            main: Some(212),
            restarts: Some(0),
        };
        let b = Runtime {
            state: "active".into(),
            main: Some(321),
            restarts: Some(1),
        };
        let page = change(212, Some(&a), Some(&b)).into_string();
        assert!(page.contains("自动重启") && page.contains("/system/processes/321"));
    }
}
