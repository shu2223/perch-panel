//! On-demand Ubuntu maintenance inventory. No package installation, deletion,
//! index refresh, or host power actions are exposed.
use super::*;
use crate::ui::{date, layout, pair, size};
use axum::{
    Form,
    extract::{Query, State},
    response::Redirect,
    routing::get,
};
use serde::Deserialize;
#[cfg(target_os = "linux")]
mod local;
mod parser;
use parser::*;

const PLATFORM: &str = "软件包预览仅适用于使用 APT 的 Ubuntu 主机。";
const INDEX: &str = "未能读取本机软件源索引。请先在服务器上核对 APT 配置和索引。";
const BUSY: &str = "当前已有一项维护检查。请等待本次检查结束。";

struct HostState {
    ubuntu: bool,
    reboot: Option<bool>,
    reasons: Vec<String>,
    disks: Vec<(&'static str, u64)>,
    indexes: Option<(usize, u64)>,
    refreshed: Option<u64>,
    dpkg: Option<u64>,
}
impl HostState {
    fn preview() -> Self {
        let now = unix_seconds();
        Self {
            ubuntu: true,
            reboot: Some(true),
            reasons: vec!["linux-image-example".into()],
            disks: vec![("/", 28 << 30), ("/boot", 640 << 20)],
            indexes: Some((4, now.saturating_sub(10950))),
            refreshed: Some(now.saturating_sub(8400)),
            dpkg: Some(now.saturating_sub(86400)),
        }
    }
    fn ready(&self) -> Result<()> {
        if !self.ubuntu {
            return Err(PLATFORM);
        }
        if !matches!(self.indexes, Some((n,_)) if n>0) {
            return Err(INDEX);
        }
        Ok(())
    }
}
struct Report {
    list: List,
    audit: Option<bool>,
}
#[derive(Clone)]
struct Completed {
    time: u64,
    result: Result<Arc<Report>>,
}
#[derive(Default)]
pub(super) struct Progress {
    running: Option<(Mode, u64)>,
    upgrade: Option<Completed>,
    unused: Option<Completed>,
}
impl Progress {
    fn last(&self, mode: Mode) -> Option<Completed> {
        match mode {
            Mode::Upgrade => self.upgrade.clone(),
            Mode::Unused => self.unused.clone(),
        }
    }
    fn begin(&mut self, mode: Mode) -> Result<()> {
        if self.running.is_some() {
            return Err(BUSY);
        }
        self.running = Some((mode, unix_seconds()));
        Ok(())
    }
    fn finish(&mut self, mode: Mode, report: Result<Report>) {
        let slot = match mode {
            Mode::Upgrade => &mut self.upgrade,
            Mode::Unused => &mut self.unused,
        };
        *slot = Some(Completed {
            time: unix_seconds(),
            result: report.map(Arc::new),
        });
        self.running = None;
    }
}
pub(super) fn routes() -> Router<App> {
    Router::new().route("/system/maintenance", get(index).post(start))
}
async fn host(app: &App) -> Result<HostState> {
    if app.demo() {
        return Ok(HostState::preview());
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(local::status)
            .await
            .map_err(|_| PLATFORM)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(PLATFORM)
    }
}
async fn plan(demo: bool, mode: Mode) -> Result<Report> {
    if demo {
        let sample = match mode {
            Mode::Upgrade => {
                "2 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.\nInst demo-tools [1.0] (1.1 Ubuntu:24.04/noble-updates [amd64])\nInst demo-lib [2.1] (2.2 Ubuntu:24.04/noble-security [amd64])"
            }
            Mode::Unused => {
                "0 upgraded, 0 newly installed, 1 to remove and 0 not upgraded.\nRemv demo-legacy [1.6-1]"
            }
        };
        return Ok(Report {
            list: parse(sample, mode)?,
            audit: Some(true),
        });
    }
    #[cfg(target_os = "linux")]
    {
        local::inspect(mode).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(PLATFORM)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    mode: Mode,
}
async fn start(State(app): State<App>, Form(form): Form<Action>) -> Response {
    let mode = form.mode;
    if let Err(msg) = host(&app).await.and_then(|s| s.ready()) {
        return error(&app, "maintenance", msg, StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Err(msg) = app.node.ops.maintenance.lock().unwrap().begin(mode) {
        return error(&app, "maintenance", msg, StatusCode::CONFLICT);
    }
    // The preview takes no write locks and is safe to abandon at shutdown.
    let ops = app.node.ops.clone();
    let demo = app.demo();
    let run = async move {
        let result = plan(demo, mode).await;
        let ok = result.is_ok();
        ops.maintenance.lock().unwrap().finish(mode, result);
        ops.record(format!("系统维护 · {}", mode.label()), ok);
    };
    if demo {
        run.await;
    } else {
        tokio::spawn(run);
    }
    Redirect::to(&format!("/system/maintenance?mode={}", mode.key())).into_response()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filter {
    mode: Mode,
    q: String,
    page: Option<usize>,
}
fn info(state: &HostState) -> Markup {
    let stamp = |t: Option<u64>| t.map_or_else(|| "没有可用记录".into(), date);
    html! {
        div.columns.panel-info{
            section.panel.os-panel{
                h2{"重启与磁盘空间"}
                @match state.reboot{
                    Some(true)=>p.warn{"系统提示需要重启。请先确认备份和维护时间。"},
                    Some(false)=>p.muted{"未发现系统重启标记。"},
                    None=>p.muted{"无法读取系统重启标记。"},
                }
                @if !state.reasons.is_empty(){p.muted{"相关软件包 · "(state.reasons.join("、"))}}
                dl{
                    @for (path,available) in &state.disks{
                        (pair(&format!("{path} 可用"),size(*available)))
                    }
                }
                p.muted{"/boot 可能与系统盘共用空间。"}
                div.buttons.os-actions{
                    @if crate::fleet_demo::center(){a.control href="/system/panel#autostart"{"面板自启检查"}}
                    @else{a.control href="/system/checks"{"Agent 状态"}}
                    a.control href="/system/storage"{"磁盘分析"}
                    a.control href="/backups"{"备份恢复"}
                }
            }
            section.panel.os-panel{
                h2{"本机软件包索引"}
                @if state.ubuntu{
                    dl{
                        (pair("索引文件",state.indexes.map_or_else(||"未知".into(),|(n,_)|format!("{n} 份发布信息"))))
                        (pair("最近修改",stamp(state.indexes.and_then(|(_,v)|(v>0).then_some(v)))))
                        (pair("刷新成功标记",stamp(state.refreshed)))
                        (pair("安装状态变更",stamp(state.dpkg)))
                    }
                    @if state.indexes.is_some_and(|(n,t)|n>0 && unix_seconds().saturating_sub(t)>7*86400){
                        p.warn{"最近的索引文件已超过 7 天，请先核对软件源和索引。"}
                    }
                    p.muted{"修改时间取自本机索引文件，不能保证所有软件源都已刷新。"}
                }@else{p.muted{(PLATFORM)}}
            }
        }
    }
}
fn results(f: &Filter, report: &Report) -> Markup {
    let mode = f.mode;
    let list = &report.list;
    let term = f.q.trim().to_ascii_lowercase();
    let rows: Vec<_> = list
        .items
        .iter()
        .filter(|i| i.name.contains(&term))
        .collect();
    let (num, count, range) = window(f.page, rows.len());
    let base = format!("/system/maintenance?mode={}&q={}", mode.key(), encode(&f.q));
    html! {
        @match report.audit{
            Some(true)=>p.muted{"dpkg 检查未报告未完成的安装。"},
            Some(false)=>p.warn{"dpkg 报告需要检查的安装状态，请先在服务器上核对 dpkg --audit。"},
            None=>p.muted{"未能核对 dpkg 安装状态。"},
        }
        @if mode==Mode::Upgrade{
            h2{"可升级 "(list.items.len())" 个 · 本次未升级 "(list.deferred)" 个"}
            p.muted{"仅根据本机索引模拟常规升级。需新增依赖等情况可能暂缓。来源标记只表示候选版本列出了安全更新源。"}
            @if list.items.is_empty(){p{"当前模拟未列出可升级的软件包。请核对索引时间和软件源范围。"}}
        }@else{
            h2{"可考虑清理 "(list.items.len())" 个包"}
            p.muted{"由 APT 模拟自动移除得出。请先核实应用依赖和内核版本，检查不会删除任何软件包。"}
        }
        @if !list.items.is_empty(){
            form.os-filter method="get" action="/system/maintenance"{
                input type="hidden" name="mode" value=(mode.key());
                input type="search" name="q" value=(&f.q) maxlength="100" aria-label="按包名查找" placeholder="按包名查找";
                button.control{"筛选"}
            }
            @if rows.is_empty(){p.muted{"没有匹配的软件包。"}}
            @for item in &rows[range]{
                div.panel-version.access-item{
                    div{b{(&item.name)}
                        small{(&item.old) @if let Some(v)=&item.next{" → "(v)}}
                    }
                    @if item.security{span.muted{"含安全更新源"}}
                }
            }
            (pages(&base,num,count))
        }
    }
}
async fn index(State(app): State<App>, Query(f): Query<Filter>) -> Response {
    if f.q.len() > 100 || f.q.chars().any(char::is_control) {
        return error(
            &app,
            "maintenance",
            "包名筛选条件无效。",
            StatusCode::BAD_REQUEST,
        );
    }
    let state = match host(&app).await {
        Ok(s) => s,
        Err(msg) => return error(&app, "maintenance", msg, StatusCode::SERVICE_UNAVAILABLE),
    };
    let (running, last) = {
        let progress = app.node.ops.maintenance.lock().unwrap();
        (progress.running, progress.last(f.mode))
    };
    layout(app.demo(),"server","系统维护",running.map(|_|5),html!{
        div.row.title{h1{"系统维护"}a.control href="/system"{(icon("back"))"系统信息"}}

        (info(&state))
        section.panel.os-panel.panel-getting{
            div.switches{
                @for mode in [Mode::Upgrade,Mode::Unused]{
                    a.selected[mode==f.mode] href=(format!("/system/maintenance?mode={}",mode.key())){(mode.label())}
                }
            }
            p.muted{"按需模拟，不刷新索引、不安装或删除软件、不重启主机。结果仅保留到面板重启。"}
            @if let Some((mode,time))=running{
                div.hint{"正在进行"(mode.label())" · "(date(time))" 开始。每 5 秒刷新，可离开页面。"}
            }@else if let Err(msg)=state.ready(){p.warn{(msg)}}
            @else{
                form.os-filter method="post" action="/system/maintenance"{
                    button.control name="mode" value=(f.mode.key()){(icon("refresh"))(if f.mode==Mode::Upgrade{"检查可用更新"}else{"预览可清理的包"})}
                }
            }
            @if let Some(c)=last{
                p.muted{"上次"(f.mode.label())" · "(date(c.time))}
                @if state.dpkg.is_some_and(|t|t>c.time) || state.indexes.is_some_and(|(_,t)|t>c.time){
                    p.warn{"本机状态已有变化，请重新检查。"}
                }
                @match c.result{
                    Ok(report)=>(results(&f,&report)),
                    Err(msg)=>p.warn{(msg)},
                }
            }
        }
    }).into_response()
}

pub(crate) async fn readiness(app: &App) -> (Option<bool>, bool) {
    match host(app).await {
        Ok(info) => (info.reboot, info.ready().is_ok()),
        Err(_) => (None, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_one_check_runs_and_an_error_cannot_be_presented_as_an_empty_list() {
        let mut progress = Progress::default();
        progress.begin(Mode::Upgrade).unwrap();
        assert_eq!(progress.begin(Mode::Unused), Err(BUSY));
        progress.finish(Mode::Upgrade, Err(INDEX));
        assert!(matches!(
            progress.last(Mode::Upgrade).unwrap().result,
            Err(INDEX)
        ));
        progress.begin(Mode::Unused).unwrap();
        let mut host = HostState::preview();
        host.indexes = None;
        assert_eq!(host.ready(), Err(INDEX));
        host.indexes = Some((0, 0));
        assert_eq!(host.ready(), Err(INDEX));
    }
}
