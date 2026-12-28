mod observe;
mod trends;
use super::*;
use crate::{
    host::Process,
    ui::{pair, size},
};
use axum::{
    Form,
    extract::{Path, Query, State},
    response::Redirect,
    routing::get,
};
pub(super) use observe::Review;
pub(crate) use observe::container_processes;
use serde::Deserialize;
pub(super) use trends::Book;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/system/processes", get(list))
        .route("/system/processes/trends", get(trends::list))
        .route("/system/processes/trends/{id}", get(trends::detail))
        .route("/system/processes/trends/{id}/csv", get(trends::export))
        .route(
            "/system/processes/trends/{id}/stop",
            axum::routing::post(trends::stop),
        )
        .route(
            "/system/processes/{pid}/track",
            axum::routing::post(trends::start),
        )
        .route("/system/processes/{pid}", get(observe::detail))
        .route("/system/processes/review/{id}", get(observe::result))
        .route(
            "/system/processes/{pid}/terminate",
            get(confirm).post(terminate),
        )
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Filter {
    q: String,
    sort: String,
    page: Option<usize>,
}
const DENIED: &str = "进程不可操作。仅支持明确配置且由面板用户拥有的普通进程。";
const CHANGED: &str = "原进程已退出或身份改变，请刷新列表。";

#[cfg(any(test, target_os = "linux"))]
fn start_ticks(stat: &str) -> Option<u64> {
    // /proc/<pid>/stat field 2 may include spaces and closing parentheses.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn inspect(pid: u32, name: &str, expected: Option<u64>) -> Result<u64> {
    use rustix::process::{Pid, PidfdFlags, Signal, geteuid, pidfd_open, pidfd_send_signal};
    use std::{fs, os::unix::fs::MetadataExt};
    if pid < 2 || pid == std::process::id() || pid > i32::MAX as u32 || geteuid().is_root() {
        return Err(DENIED);
    }
    // Hold a reference to the original process across identity checks and signaling.
    let fd = pidfd_open(
        Pid::from_raw(pid as i32).ok_or(DENIED)?,
        PidfdFlags::empty(),
    )
    .map_err(|_| CHANGED)?;
    let dir = format!("/proc/{pid}");
    if fs::metadata(&dir).map_err(|_| CHANGED)?.uid() != geteuid().as_raw() {
        return Err(DENIED);
    }
    let stat = fs::read_to_string(format!("{dir}/stat")).map_err(|_| CHANGED)?;
    let exe = fs::read_link(format!("{dir}/exe")).map_err(|_| DENIED)?;
    if exe.file_name().and_then(|v| v.to_str()) != Some(name)
        || fs::read_to_string(format!("{dir}/comm"))
            .map_err(|_| CHANGED)?
            .trim_end()
            != name
    {
        return Err(DENIED);
    }
    let stamp = start_ticks(&stat).ok_or(CHANGED)?;
    if let Some(expected) = expected {
        if stamp != expected {
            return Err(CHANGED);
        }
        pidfd_send_signal(fd, Signal::TERM)
            .map_err(|_| "发送结束请求失败。进程已退出或权限不足。")?;
    }
    Ok(stamp)
}

#[cfg(not(target_os = "linux"))]
fn inspect(_: u32, _: &str, _: Option<u64>) -> Result<u64> {
    Err(DENIED)
}

fn candidate(app: &App, pid: u32, name: &str) -> bool {
    pid > 1 && pid != std::process::id() && app.node.ops.policy.term.iter().any(|t| t == name)
}

fn check(app: &App, pid: u32, expected: Option<u64>) -> Result<(Process, u64)> {
    let proc = {
        let sample = app.node.reading.read().unwrap();
        if sample.sampled.elapsed() > Duration::from_secs(10) {
            return Err(CHANGED);
        }
        sample
            .host
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .cloned()
            .ok_or(CHANGED)?
    };
    if !candidate(app, pid, &proc.name) {
        return Err(DENIED);
    }
    let ticks = if let Some(sim) = &app.node.ops.preview {
        let mut sim = sim.lock().unwrap();
        if sim.stopped || expected.is_some_and(|n| n != 1) {
            return Err(CHANGED);
        }
        if expected.is_some() {
            sim.stopped = true;
        }
        1
    } else {
        inspect(pid, &proc.name, expected)?
    };
    Ok((proc, ticks))
}
async fn list(State(app): State<App>, Query(filter): Query<Filter>) -> Response {
    if filter.q.chars().count() > 64
        || !matches!(filter.sort.as_str(), "" | "cpu" | "memory" | "pid" | "name")
    {
        return error(&app, "processes", "筛选条件无效。", StatusCode::BAD_REQUEST);
    }
    let term = filter.q.trim().to_lowercase();
    let (mut rows, epoch, ready, cores) = {
        let view = app.node.reading.read().unwrap();
        (
            view.host.processes.clone(),
            view.epoch,
            view.host.ready,
            view.host.cores,
        )
    };
    if app.node.ops.demo_worker_stopped() {
        rows.retain(|p| p.name != "demo-worker");
    }
    let total = rows.len();
    rows.retain(|p| p.matches(&term));
    rows.sort_unstable_by(|a, b| {
        match filter.sort.as_str() {
            "memory" => b.memory.cmp(&a.memory),
            "name" => a.name.cmp(&b.name),
            "pid" => a.pid.cmp(&b.pid),
            _ => b.cpu.total_cmp(&a.cpu),
        }
        .then_with(|| a.pid.cmp(&b.pid))
    });
    let (n, count, range) = window(filter.page, rows.len());
    let base = format!(
        "/system/processes?sort={}&q={}",
        filter.sort,
        encode(&filter.q)
    );
    let term_enabled = !app.node.ops.policy.term.is_empty();
    view(
        &app,
        "processes",
        "进程管理",
        html! {
            section.panel.os-panel{
                div.row.os-head{
                    h2{"进程列表"}
                    a.control href="/system/processes/trends"{(icon("clock"))"进程趋势"}
                    span.muted{(rows.len())" / "(total)" 个 · "(clock(epoch))}
                }
                form.os-filter method="get"{
                    input type="search" name="q" value=(&filter.q) maxlength="64" placeholder="名称或 PID" aria-label="进程名称或 PID";
                    select name="sort" aria-label="排序方式"{
                        @for (key,label) in [("cpu","CPU 从高到低"),("memory","内存从高到低"),("pid","PID 从小到大"),("name","名称 A–Z")]{
                            option selected[filter.sort==key] value=(key){(label)}
                        }
                    }
                    button.control{"筛选"}
                }
                div.process-list{
                    div.process-row.keys{span{"进程名"}span{"PID"}span{"CPU"}span{"内存"} @if term_enabled {span{}}}
                    @for p in &rows[range]{
                        div.process-row{
                            a.process-link href=(format!("/system/processes/{}",p.pid)) title=(&p.name){b{(&p.name)}}
                            span{(p.pid)}
                            span{@if ready&&cores>0{(format!("{:.1}%",p.cpu))}@else{"—"}}
                            span{(size(p.memory))}
                            @if term_enabled{
                                @if candidate(&app,p.pid,&p.name){
                                    a.stop href=(format!("/system/processes/{}/terminate",p.pid)){"结束"}
                                }@else{span{}}
                            }
                        }
                    }
                }
                @if rows.is_empty(){p.muted{"没有匹配的进程。"}}
                (pages(&base,n,count))
                div.row.os-head.os-foot{span.muted{"CPU 按整机容量计算 · 仅显示主进程"}a.control href=(format!("{base}&page={n}")){(icon("refresh"))"刷新"}}
            }
            (observe::recent(&app))
        },
    )
}
#[derive(Deserialize)]
struct Identity {
    stamp: Option<u64>,
}
async fn confirm(
    State(app): State<App>,
    Path(pid): Path<u32>,
    Query(expected): Query<Identity>,
) -> Response {
    let (proc, stamp) = match check(&app, pid, None) {
        Ok(v) => v,
        Err(msg) => return error(&app, "processes", msg, StatusCode::FORBIDDEN),
    };
    if expected.stamp.is_some_and(|n| n != stamp) {
        return error(&app, "processes", CHANGED, StatusCode::CONFLICT);
    }
    view(
        &app,
        "processes",
        "确认结束进程",
        html! {
            section.panel.narrow{
                h2{"结束 "(&proc.name)"？"}
                dl{(pair("PID",pid))(pair("内存",size(proc.memory)))}
                (observe::warning(&app,&proc,stamp))
                p.warn{"将发送 SIGTERM，未保存的工作可能丢失。进程可以延迟退出或被服务重新拉起。"}
                form.buttons method="post"{
                    input type="hidden" name="stamp" value=(stamp);
                    a.control href="/system/processes"{"取消"}
                    button.primary name="confirm" value="yes"{"确认结束"}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Terminate {
    confirm: String,
    stamp: u64,
}
async fn terminate(
    State(app): State<App>,
    Path(pid): Path<u32>,
    Form(f): Form<Terminate>,
) -> Response {
    if f.confirm != "yes" {
        return error(&app, "processes", "请先确认操作。", StatusCode::BAD_REQUEST);
    }
    let Ok(_guard) = app.node.writes.try_lock() else {
        return error(
            &app,
            "processes",
            "另一项操作正在执行。",
            StatusCode::CONFLICT,
        );
    };
    let review = observe::review(&app, pid, f.stamp).await;
    let result = review.and_then(|receipt| check(&app, pid, Some(f.stamp)).map(|_| receipt));
    app.node
        .ops
        .record(format!("发送 SIGTERM · PID {pid}"), result.is_ok());
    match result {
        Ok(receipt) => observe::keep(&app, receipt),
        Err(msg) => error(&app, "processes", msg, StatusCode::CONFLICT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_identity_uses_start_ticks_not_name_or_pid_alone() {
        let line = "131 (odd ) name) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 7488 1";
        assert_eq!(start_ticks(line), Some(7488));
        assert_eq!(start_ticks("131 (missing fields) S 1"), None);
    }
}
