//! Small per-node task history. Dropping the browser request does not cancel a deployment.
mod receipts;
use crate::{
    App,
    host::unix_seconds,
    ui::{self, clock, icon, size},
};
use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use bollard::models::CreateImageInfo;
use maud::{Html as Markup, html};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};

type Outcome = Result<String, String>;
#[derive(Default)]
pub struct Jobs(Mutex<VecDeque<Arc<Job>>>, tokio::sync::Mutex<()>);

pub struct Job {
    id: String,
    pub label: &'static str,
    pub name: String,
    started: Instant,
    state: Mutex<StateData>,
}
#[derive(Default)]
struct StateData {
    events: Vec<(u64, String)>,
    project: Option<String>,
    pulled: bool,
    layers: BTreeMap<String, Layer>,
    container: Option<String>,
    outcome: Option<(u64, Outcome)>,
    interrupted: bool,
}
#[derive(Default)]
struct Layer {
    bytes: u64,
    done: bool,
}

impl Job {
    pub fn new(label: &'static str, name: String) -> Self {
        let task = Self {
            id: format!("{:032x}", rand::random::<u128>()),
            label,
            name,
            started: Instant::now(),
            state: Default::default(),
        };
        task.step("已提交任务");
        task
    }
    fn href(&self) -> String {
        format!("/docker/jobs/{}", self.id)
    }
    fn active(&self) -> bool {
        self.state.lock().unwrap().outcome.is_none()
    }
    pub fn step(&self, step: impl Into<String>) {
        let mut state = self.state.lock().unwrap();
        if state.events.len() < 64 {
            state.events.push((unix_seconds(), step.into()))
        }
    }
    pub fn attach(&self, id: &str) {
        if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
            self.state.lock().unwrap().container = Some(id.into());
        }
    }
    pub fn project(&self, project: &str) {
        self.state.lock().unwrap().project = Some(project.to_owned())
    }
    pub fn pulled(&self) {
        self.state.lock().unwrap().pulled = true;
        self.step("镜像拉取成功");
    }
    pub fn progress(&self, info: &CreateImageInfo) {
        // Never render registry messages or credentials. Only collect numeric download progress.
        let Some(id) = info
            .id
            .as_ref()
            .filter(|s| (6..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.layers.len() >= 256 && !state.layers.contains_key(id) {
            return;
        }
        let layer = state.layers.entry(id.clone()).or_default();
        match info.status.as_deref() {
            Some("Downloading") => {
                let bytes = info
                    .progress_detail
                    .as_ref()
                    .and_then(|p| p.current)
                    .unwrap_or(0)
                    .max(0) as u64;
                layer.bytes = layer.bytes.max(bytes);
            }
            Some("Pull complete" | "Already exists") => layer.done = true,
            _ => {}
        }
    }
    fn finish(&self, outcome: Outcome) {
        self.state.lock().unwrap().outcome = Some((self.started.elapsed().as_secs(), outcome));
    }
}
impl Jobs {
    pub(crate) fn fleet_rows(&self, prefix: &str) -> Markup {
        let tasks = self.0.lock().unwrap();
        html! {
            @if tasks.is_empty(){p.muted{"还没有模拟部署任务。"}}
            @for job in tasks.iter().take(3){
                @let data=job.state.lock().unwrap();
                a.item href=(format!("{prefix}{}",job.href())){
                    b{(job.label)" "(&job.name)}
                    span{(match &data.outcome{Some((_,Ok(_)))=>"已完成",Some((_,Err(_)))=>"需要检查",None=>"进行中"})}
                }
            }
        }
    }
    pub fn busy(&self) -> bool {
        self.0.lock().unwrap().front().is_some_and(|j| j.active())
    }
    fn submit(&self, label: &'static str, name: String) -> Result<Arc<Job>, String> {
        let mut tasks = self.0.lock().unwrap();
        if let Some(active) = tasks.front().filter(|j| j.active()) {
            return Err(active.href());
        }
        tasks.truncate(19);
        let job = Arc::new(Job::new(label, name));
        tasks.push_front(job.clone());
        Ok(job)
    }
    pub fn summary(&self) -> Markup {
        let tasks = self.0.lock().unwrap();
        html! {
            @if let Some(task)=tasks.front(){
                @let state=task.state.lock().unwrap();
                @let label=match &state.outcome{
                    Some((_,Ok(_)))=>"已完成",Some((_,Err(_)))=>"需要检查",None=>state.events.last().map_or("进行中",|e|e.1.as_str())
                };
                div.row.job-summary{
                    a.back href=(task.href()){
                        (icon("clock")) span.appname{(task.label)" "(&task.name)" · "(label)}
                    }
                    a.back href="/docker/jobs"{"全部任务"(icon("right"))}
                }
            }
        }
    }
}

pub fn start<F, Fut>(app: &App, label: &'static str, name: String, run: F) -> Response
where
    F: FnOnce(Arc<Job>) -> Fut + Send + 'static,
    Fut: Future<Output = Outcome> + Send + 'static,
{
    let job=match app.node.jobs.submit(label,name){
        Ok(task)=>task,
        Err(href)=>{
            return (StatusCode::CONFLICT,ui::page(app.demo(),"box","已有任务",false,html!{
                section.panel.narrow{h1{"已有任务正在运行"}p{"本次操作未提交。请等待当前任务结束后再试。"}
                    a.control href=(href){"查看当前任务"(icon("right"))}}
            })).into_response()
        }
    };
    let href = job.href();
    let node = app.node.clone();
    tokio::spawn(async move {
        let Some(_active) = node.control.activity() else {
            job.finish(Err("面板正在切换版本，任务未执行。".into()));
            return;
        };
        node.jobs.remember(&node.records.jobs).await;
        let result = run(job.clone()).await;
        let area = if label == crate::vpn::DEPLOY {
            "AeroP 3.1"
        } else {
            "Docker"
        };
        node.ops
            .record(format!("{area} · {label} · {}", job.name), result.is_ok());
        job.finish(result);
        node.jobs.remember(&node.records.jobs).await;
    });
    Redirect::to(&href).into_response()
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/docker/jobs", get(index))
        .route("/docker/jobs/{id}", get(detail))
}
fn duration(sec: u64) -> String {
    if sec < 60 {
        format!("{sec} 秒")
    } else {
        format!("{} 分 {} 秒", sec / 60, sec % 60)
    }
}
async fn index(State(app): State<App>) -> Response {
    let tasks = app.node.jobs.0.lock().unwrap();
    let active = tasks.front().is_some_and(|task| task.active());
    ui::layout(app.demo(),"box","任务记录",active.then_some(4),html!{
        div.row.title{h1{"任务记录"}a.control href="/docker"{(icon("back"))"Docker 管理"}}
        section.panel.catalog{
            @if tasks.is_empty(){p.muted{"还没有任务。"}}
            @for job in tasks.iter(){
                @let state=job.state.lock().unwrap();
                @let (sec,status)=match &state.outcome{
                    Some((n,Ok(_)))=>(*n,"已完成"),Some((n,Err(_)))=>(*n,"需要检查"),None=>(job.started.elapsed().as_secs(),"进行中")
                };
                a.item href=(job.href()){
                    div.appname{b{(job.label)" "(&job.name)}small{(ui::date(state.events[0].0)) @if state.interrupted{" · 中断，结果待核对"}@else{" · 用时 "(duration(sec))}}}
                    span.status.caution[status=="需要检查"].idle[status=="进行中"]{i{}(status)}(icon("right"))
                }
            }
        }
        p.muted{"保留最近 20 条任务。重启后只恢复任务摘要。中断的操作需要人工核对，不会自动重试。"}
        (app.node.records.jobs.note())
    }).into_response()
}
async fn detail(State(app): State<App>, Path(id): Path<String>) -> Response {
    let job = app
        .node
        .jobs
        .0
        .lock()
        .unwrap()
        .iter()
        .find(|j| j.id == id)
        .cloned();
    let Some(job) = job else {
        return (StatusCode::NOT_FOUND,ui::page(app.demo(),"box","未找到任务",false,html!{
            section.panel.narrow{h1{"未找到任务"}p{"任务记录可能已过期或面板已重启，请先核对容器状态。"}a.control href="/docker"{"查看容器"}}
        })).into_response();
    };
    let state = job.state.lock().unwrap();
    let elapsed = state
        .outcome
        .as_ref()
        .map_or_else(|| job.started.elapsed().as_secs(), |v| v.0);
    let live = state.outcome.is_none();
    let fail = matches!(&state.outcome, Some((_, Err(_))));
    let status = if live {
        "进行中"
    } else if fail {
        "需要检查"
    } else {
        "已完成"
    };
    ui::layout(app.demo(),"box","任务详情",live.then_some(3),html!{
        div.row.title{h1{"任务详情"}a.control href="/docker/jobs"{(icon("history"))"全部任务"}}
        section.panel.job{
            div.row.os-head{
                h2{(job.label)" "(&job.name)}
                span.status.caution[fail].idle[live]{i{}(status)}
            }
            p.muted{
                @if state.interrupted{"任务执行期间面板曾中断，实际执行时间未知。"}@else{"已用 "(duration(elapsed))}
                @if live && job.label == crate::vpn::DEPLOY {" · 每 3 秒刷新。关闭后，可从 VPN 节点或全部任务查看进度。"}
                @else if live{" · 每 3 秒刷新。可以关闭此页，稍后从 Docker 管理查看进度。"}
            }
            ol.steps{
                @for (i,(time,event)) in state.events.iter().enumerate(){
                    li{time{(clock(*time))}span{(event)
                        @if live && i+1==state.events.len(){progress aria-label="正在执行"{}}
                    }}
                }
            }
            @if !state.layers.is_empty(){
                @let done=state.layers.values().filter(|v|v.done).count();
                @let bytes=state.layers.values().fold(0u64,|a,v|a.saturating_add(v.bytes));
                p.muted{@if state.pulled{"已完成拉取"}@else{"已完成 "(done)" / "(state.layers.len())" 个已报告的镜像层"} @if bytes>0{" · 上报下载量 "(size(bytes))}}
            }
            @if let Some((_,outcome))=&state.outcome{
                @match outcome{Ok(msg)=>p.hint.success role="status"{(msg)},Err(msg)=>p.warn.failure role="alert"{(msg)}}
            }
            div.buttons.os-actions{
                @if matches!(job.label,"备份卷"|"恢复卷"){a.control href="/docker/backups"{"卷备份"}}
                @if job.label == crate::vpn::DEPLOY && !live {
                    @if !fail && let Some(id)=&state.container {
                        form method="post" action=(crate::vpn::PATH){
                            input type="hidden" name="id" value=(id);
                            button.primary name="op" value="reveal"{"显示 P3.1 二维码 · 含客户端私钥"}
                            button.control name="op" value="download"{"下载客户端配置 ZIP"}
                        }
                    }
                    a.control href=(crate::vpn::PATH){"检查节点"}
                }@else if let Some(project)=&state.project{
                    a.primary href=(format!("/docker/compose/{}",crate::ops::encode(project))){"查看项目"}
                }@else if let Some(container)=&state.container{
                    a.primary href=(format!("/docker/c/{container}")){"查看容器"}
                    a.control href=(format!("/docker/c/{container}?tab=logs")){"运行日志"}
                }
                @if job.label != crate::vpn::DEPLOY {a.control href="/docker"{"Docker 管理"}}
            }
        }
    }).into_response()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_jobs_do_not_replace_an_active_operation_and_history_is_bounded() {
        let jobs = Jobs::default();
        let first = jobs.submit("部署", "one".into()).ok().unwrap();
        assert_eq!(jobs.submit("部署", "two".into()).err(), Some(first.href()));
        first.finish(Ok("ok".into()));
        for n in 0..23 {
            jobs.submit("部署", n.to_string())
                .ok()
                .unwrap()
                .finish(Ok("ok".into()));
        }
        let list = jobs.0.lock().unwrap();
        assert_eq!(list.len(), 20);
        assert_eq!(list.front().unwrap().name, "22");
    }
}
