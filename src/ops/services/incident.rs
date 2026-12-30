//! An acknowledgement is bound to a boot and one systemd state change.
use super::*;
use crate::fleet::Level;
use std::path::PathBuf;

const SAVE: &str = "故障记录无法保存。请检查数据目录权限和磁盘空间。";
const CHANGED: &str = "这次故障已结束或状态已变化，请重新打开服务详情。";
#[derive(Clone, serde::Serialize, Deserialize)]
struct Event {
    unit: String,
    id: String,
    time: u64,
    state: String,
    evidence: String,
    #[serde(default)]
    privileged: bool,
}
pub(in crate::ops) struct Book {
    boot: String,
    file: Option<PathBuf>,
    entries: Mutex<Result<Vec<Event>>>,
    demo: bool,
}
impl Book {
    pub(in crate::ops) fn new(demo: bool) -> Self {
        let boot = if demo {
            "demo".into()
        } else {
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let file = (!demo)
            .then(crate::access::directory)
            .flatten()
            .map(|dir| dir.join("service-incidents.json"));
        let entries = match &file {
            Some(p) => match std::fs::read(p) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| SAVE),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
                Err(_) => Err(SAVE),
            },
            None => Ok(vec![]),
        };
        Self {
            boot,
            file,
            entries: Mutex::new(entries),
            demo,
        }
    }
    fn id(&self, u: &Unit) -> String {
        format!("{}-{}", self.boot, u.stamp)
    }
    // Keep acknowledgements only while their exact systemd state is still present.
    pub(super) fn ignored(&self, u: &Unit) -> bool {
        let id = self.id(u);
        self.entries.lock().unwrap().as_ref().is_ok_and(|rows| {
            rows.iter()
                .any(|e| e.unit == u.unit && e.id == id && e.state == "ignored")
        })
    }
    fn save(&self, event: Event, active: Option<&Snapshot>) -> Result<()> {
        let mut guard = self.entries.lock().unwrap();
        let mut entries = guard.as_ref().map_err(|_| SAVE)?.clone();
        entries.retain(|e| e.unit != event.unit || e.id != event.id);
        entries.insert(0, event);
        if let Some(snapshot) = active {
            let mut count = 0;
            entries.retain(|e| {
                count += 1;
                count <= 100
                    || (e.state == "ignored"
                        && snapshot
                            .raw
                            .get(&e.unit)
                            .is_some_and(|stamp| e.id == format!("{}-{stamp}", self.boot)))
            });
        } else {
            return Err("暂时无法复查系统服务，请稍后再试。");
        }
        if !self.demo {
            let path = self.file.as_ref().ok_or(SAVE)?;
            let tmp = path.with_extension(format!("{}.tmp", rand::random::<u64>()));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let f = options.open(&tmp).map_err(|_| SAVE)?;
            serde_json::to_writer(&f, &entries).map_err(|_| SAVE)?;
            f.sync_all().map_err(|_| SAVE)?;
            drop(f);
            std::fs::rename(tmp, path).map_err(|_| SAVE)?;
        }
        *guard = Ok(entries);
        Ok(())
    }
}
impl Operations {
    fn can_reset(&self, name: &str) -> bool {
        self.can_control(Scope::System, name)
            || (unit_name(name) && !crate::fleet::remote() && self.access.level() == Level::Full)
    }
    pub(super) fn can_control(&self, scope: Scope, name: &str) -> bool {
        !self.access.read_only()
            && !protected(name)
            && unit_name(name)
            && (self.policy.allowed.contains_key(&(scope, name.into()))
                || (scope == Scope::System
                    && (!crate::fleet::remote() || crate::fleet::full_agent_request())
                    && self.access.level() == Level::Full))
    }
}
fn value<'a>(fields: &'a Fields, k: &str) -> &'a str {
    fields
        .get(k)
        .filter(|v| !v.is_empty())
        .map_or("未知", String::as_str)
}
fn reason(fields: &Fields) -> &'static str {
    match value(fields, "Result") {
        "timeout" => "操作超时。请核对启动或停止阶段的日志。",
        "signal" | "core-dump" => "进程因信号终止。请核对信号来源和崩溃记录。",
        "oom-kill" => "系统报告内存不足，进程被终止。请核对内存用量和限制。",
        "start-limit-hit" => "短时间内启动次数过多，已触发启动限制。请先排查此前的失败。",
        "exit-code" => "进程以非零状态退出。具体原因请核对下方日志。",
        "watchdog" => "服务未及时回应看门狗检查。",
        _ => "目前无法确定具体原因。请核对故障时段的日志和依赖服务。",
    }
}
fn clue(logs: &Result<String>) -> Option<&'static str> {
    let lines = logs.as_ref().ok()?;
    for line in lines.lines().rev().take(8) {
        let text = line.to_lowercase();
        for (token, tip) in [
            (
                "address already in use",
                "日志报告地址已被占用。检查监听端口和占用进程。",
            ),
            (
                "permission denied",
                "日志报告权限不足。核对服务运行账户和访问的路径。",
            ),
            (
                "no space left on device",
                "日志报告空间不足。检查对应分区的可用容量和 inode。",
            ),
            (
                "no such file or directory",
                "日志中有路径不存在的记录。请核对配置和启动文件。",
            ),
            (
                "connection refused",
                "日志报告连接被拒绝。检查目标地址及上游服务是否正在监听。",
            ),
            (
                "无法连接上游服务",
                "日志报告无法连接上游服务。请核对上游服务和监听端口。",
            ),
        ] {
            if text.contains(token) {
                return Some(tip);
            }
        }
    }
    None
}
fn excerpt(logs: &Result<String>) -> String {
    match logs {
        Err(msg) => format!("读取日志失败。{msg}"),
        Ok(s) if s.trim().is_empty() || s.trim() == "-- No entries --" => {
            "未读到日志。可能没有本次启动的记录，或当前账户无权读取。请检查权限或扩大查询时段。"
                .into()
        }
        Ok(s) => {
            let tail = s.lines().rev().take(8).collect::<Vec<_>>();
            tail.into_iter()
                .rev()
                .map(|l| l.chars().take(512).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        }
    }
}
pub(super) fn summary(
    ops: &Operations,
    scope: Scope,
    u: &Unit,
    fields: &Fields,
    logs: &Result<String>,
) -> Markup {
    let id = ops.incidents.id(u);
    let ignored = ops.incidents.ignored(u);
    html! {
        section.incident{
            h3{"失败原因 · "(value(fields,"Result"))}
            @if let Some(hint)=clue(logs){p{b{(hint)}}}
            p{(reason(fields))}
            p.muted{"状态变更时间 "(value(fields,"StateChangeTimestamp"))" · 退出状态 "(value(fields,"ExecMainStatus"))}
            h3{"最近日志摘录"}pre{(excerpt(logs))}
            div.buttons{
                a.control href="#recent-logs"{"查看最近日志"}
                a.control href=(format!("/system/logs?scope={}&unit={}&level=err",scope.key(),encode(&u.unit))){"筛选错误日志"}
                a.control href="/system/services/history"{"故障历史"}
            }
            @if scope==Scope::System {
                @if ignored {p{"本次已忽略 · 系统仍标记失败。再次失败会重新提醒。"}}
                @if ops.incidents.boot.is_empty() || u.stamp==0 {p.warn{"无法确认本次故障的时间标记，暂不能处理。"}}
                @else if !ops.access.read_only(){
                    form.stack method="post" action=(format!("{}/incident",u.url(scope))){
                        input type="hidden" name="incident" value=(id);
                        input type="hidden" name="confirm" value="yes";
                        div.buttons{button.control name="op" value=(if ignored{"restore"}else{"ignore"}){(if ignored{"恢复本次提醒"}else{"忽略本次提醒"})}}
                    }
                    @if ops.can_reset(&u.unit) {
                        form.stack method="post" action=(format!("{}/incident",u.url(scope))){
                            input type="hidden" name="incident" value=(id);
                            input type="hidden" name="op" value="archive";
                            p{"归档错误摘要并清除本服务的 systemd 失败标记，同时重置启动限速和重启计数。不会启动服务、修复故障或删除系统日志。"}
                            label{input type="checkbox" name="confirm" value="yes" required; " 我已核对 "(u.unit.as_str())" 和重置影响"}
                            div.buttons{button.control{"归档并清除失败状态"}}
                        }
                    } @else {p.muted{"清除失败状态需要该服务的管理权限。"}}
                }
            }
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    incident: String,
    op: String,
    confirm: String,
}
async fn apply(ops: &Operations, name: &str, d: Decision) -> Result<()> {
    let (unit, fields) = ops.details(Scope::System, name).await?;
    let book = &ops.incidents;
    if unit.active != "failed"
        || unit.stamp == 0
        || book.boot.is_empty()
        || d.incident != book.id(&unit)
    {
        return Err(CHANGED);
    }
    let logs = journal::recent(ops, Scope::System, name).await;
    let mut event = Event {
        unit: name.into(),
        time: unix_seconds(),
        privileged: crate::access::root() && !ops.incidents.demo,
        id: d.incident,
        state: match d.op.as_str() {
            "ignore" => "ignored",
            "restore" => "restored",
            "archive" => "pending",
            _ => return Err(UNIT_HELP),
        }
        .into(),
        evidence: format!(
            "{} · {} · 退出状态 {} · {}\n{}",
            value(&fields, "StateChangeTimestamp"),
            value(&fields, "Result"),
            value(&fields, "ExecMainStatus"),
            reason(&fields),
            excerpt(&logs)
        ),
    };
    ops.refresh_failures().await;
    let active = ops.recent_failures();
    if active.as_ref().and_then(|s| s.raw.get(name)) != Some(&unit.stamp) {
        return Err(CHANGED);
    }
    book.save(event.clone(), active.as_ref())?;
    if d.op != "archive" {
        return Ok(());
    }
    let result = reset(ops, &unit).await;
    event.state = if result.is_ok() {
        "cleared"
    } else {
        "unverified"
    }
    .into();
    book.save(event, active.as_ref())
        .map_err(|_| "已尝试重置，归档结果更新失败。请核对当前状态。")?;
    result
}
async fn reset(ops: &Operations, u: &Unit) -> Result<()> {
    if let Some(sim) = &ops.preview {
        let mut sim = sim.lock().unwrap();
        let (_, row) = sim
            .units
            .iter_mut()
            .find(|(s, row)| {
                *s == Scope::System
                    && row.unit == u.unit
                    && row.active == "failed"
                    && row.stamp == u.stamp
            })
            .ok_or(CHANGED)?;
        row.active = "inactive".into();
        row.sub = "dead".into();
        row.stamp += 1;
    } else {
        let (fresh, _) = ops.details(Scope::System, &u.unit).await?;
        if fresh.active != "failed" || fresh.stamp != u.stamp {
            return Err(CHANGED);
        }
        ops.command(
            Tool::System,
            Scope::System,
            &["reset-failed", "--", &u.unit],
            MAX_LOG,
            true,
        )
        .await?;
    }
    if ops
        .units(Scope::System, true)
        .await?
        .iter()
        .any(|row| row.unit == u.unit)
    {
        return Err("复查时服务仍在失败列表中，请检查最新日志。");
    }
    Ok(())
}
pub(super) async fn action(
    State(app): State<App>,
    Path((scope, name)): Path<(Scope, String)>,
    Form(d): Form<Decision>,
) -> Response {
    let ops = &app.node.ops;
    if scope != Scope::System
        || !unit_name(&name)
        || d.confirm != "yes"
        || ops.access.read_only()
        || (d.op == "archive" && !ops.can_reset(&name))
    {
        return error(&app, "services", DENIED, StatusCode::FORBIDDEN);
    }
    let Ok(_write) = app.node.writes.try_lock() else {
        return StatusCode::CONFLICT.into_response();
    };
    let archive = d.op == "archive";
    let action = match d.op.as_str() {
        "ignore" => "忽略本次提醒",
        "restore" => "恢复本次提醒",
        _ => "归档并清除失败状态",
    };
    let result = apply(ops, &name, d).await;
    ops.record(format!("{action} · {name}"), result.is_ok());
    ops.refresh_failures().await;
    match result {
        Ok(()) if archive => Redirect::to("/system/services/history").into_response(),
        Ok(()) => Redirect::to(&format!("/system/services/system/{name}")).into_response(),
        Err(msg) => error(&app, "services", msg, StatusCode::CONFLICT),
    }
}
pub(super) async fn history(State(app): State<App>) -> Response {
    let guard = app.node.ops.incidents.entries.lock().unwrap();
    let Ok(rows) = guard.as_ref() else {
        return error(&app, "services", SAVE, StatusCode::SERVICE_UNAVAILABLE);
    };
    view(
        &app,
        "services",
        "故障历史",
        html! {
            a.back href="/system/services"{"返回系统服务"}
            p.muted{"本机最近 100 条处理记录 · 时间为处理时间。清除标记不代表服务已恢复。"}
            @if rows.is_empty(){p{"还没有处理记录。"}}
            @for e in rows{
                section.panel.os-panel{
                    h2{(e.unit.as_str())}
                    p{(crate::ui::date(e.time))" · "(match e.state.as_str(){"cleared"=>"已清除失败标记","ignored"=>"已忽略本次提醒","restored"=>"已恢复提醒",_=>"重置结果尚未确认，请复查"})}
                    details{summary{"查看故障日志摘要"}pre{(&e.evidence)}}
                    a.more href=(format!("/system/services/system/{}",encode(&e.unit))){"复查服务"}
                }
            }
        },
    )
}
