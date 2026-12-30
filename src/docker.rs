//! Routes for the optional deployment module. Overview requests never contact Docker.
mod compose;
mod lifecycle;
mod limits;
mod resources;
mod volumes;
use crate::{
    App,
    engine::Engine,
    jobs::{self, Job},
    model::{Action, Plan, ResourceLimits, Service, Snapshot},
    ui::{icon, page, pair},
};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use maud::{Html as Markup, html};
use serde::Deserialize;

pub fn routes() -> Router<App> {
    Router::new()
        .merge(compose::routes())
        .merge(lifecycle::routes())
        .merge(limits::routes())
        .merge(volumes::routes())
        .route("/docker", get(index))
        .route("/docker/resources", get(resources::index))
        .route("/docker/new", get(catalog))
        .route("/docker/new/{slug}", get(setup).post(deploy))
        .route("/docker/c/{id}", get(detail))
        .route("/docker/c/{id}/{op}", get(confirm).post(act))
}
struct Template {
    slug: &'static str,
    title: &'static str,
    desc: &'static str,
    image: &'static str,
    port: u16,
    internal: u16,
    path: Option<&'static str>,
}
const APPS: [Template; 3] = [
    Template {
        slug: "nginx",
        title: "Nginx",
        desc: "让服务器显示一个示例网页。即使还没准备好自己的网站，也可以先试试部署。",
        image: "nginx:stable-alpine",
        port: 8080,
        internal: 80,
        path: None,
    },
    Template {
        slug: "uptime-kuma",
        title: "Uptime Kuma",
        desc: "定期检查网站和服务是否可以访问。",
        image: "louislam/uptime-kuma:2",
        port: 3001,
        internal: 3001,
        path: Some("/app/data"),
    },
    Template {
        slug: "freshrss",
        title: "FreshRSS",
        desc: "在自己的服务器上集中阅读 RSS 订阅。",
        image: "freshrss/freshrss:1",
        port: 8081,
        internal: 80,
        path: Some("/var/www/FreshRSS/data"),
    },
];

#[derive(Deserialize, Default)]
struct Config {
    #[serde(default)]
    cpu: u16,
    #[serde(default)]
    memory: u16,
    name: String,
    port: u16,
    confirm: Option<String>,
}
impl Template {
    fn plan(&self, form: &Config, panel: u16) -> Result<Plan, String> {
        let name = form.name.trim();
        if !(2..=40).contains(&name.len())
            || !name.as_bytes()[0].is_ascii_alphanumeric()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err("名称须为 2–40 个字符，以英文字母或数字开头，只能使用英文字母、数字、短横线、下划线和点。".into());
        }
        if form.port < 1024 || form.port == panel {
            return Err("请选择 1024–65535 之间的端口，并避开面板端口。".into());
        }
        let limits = ResourceLimits::checked(form.cpu, form.memory)
            .ok_or("请选择列表中的 CPU 和内存上限。")?;
        Ok(Plan {
            limits,
            volume: None,
            name: name.into(),
            image: self.image,
            port: form.port,
            internal: self.internal,
            data_path: self.path,
        })
    }
}
fn start_link() -> Markup {
    html! {a.back href="/docker"{(icon("back"))"Docker 部署"}}
}
fn render(app: &App, title: &str, content: Markup) -> Response {
    page(app.demo(), "box", title, false, content).into_response()
}
fn error(app: &App, msg: &str) -> Response {
    let mut resp = render(
        app,
        "操作未完成",
        html! {
            (start_link())section.panel.narrow{h1{"操作未完成"}p{(msg)}a.control href="/docker"{"查看当前状态"}}
        },
    );
    *resp.status_mut() = StatusCode::BAD_GATEWAY;
    resp
}
impl App {
    pub(crate) async fn snapshot(&self) -> Result<Snapshot, String> {
        if let Some(s) = &self.node.simulation {
            return Ok(s.lock().unwrap().snapshot());
        }
        Engine::connect().await?.snapshot().await
    }
    pub(crate) async fn find(&self, id: &str) -> Result<Service, String> {
        let item = if let Some(sim) = &self.node.simulation {
            sim.lock()
                .unwrap()
                .snapshot()
                .services
                .into_iter()
                .find(|s| s.id == id)
        } else {
            Engine::connect().await?.by_id(id).await?
        };
        item.ok_or("未找到这个容器，请刷新列表。".into())
    }
    async fn logs(&self, id: &str) -> Result<String, String> {
        if let Some(s) = &self.node.simulation {
            return s.lock().unwrap().logs(id);
        }
        Engine::connect().await?.logs(id).await
    }
    async fn run_plan(&self, plan: Plan, job: &Job) -> Result<String, String> {
        job.step("核对名称、端口和数据卷");
        if let Some(sim) = &self.node.simulation {
            let mut s = sim.lock().unwrap();
            validate_install(&s.snapshot(), &plan, true)?;
            job.step("模拟拉取并启动应用");
            let id = s.deploy(&plan)?;
            job.attach(&id);
            job.step("模拟本机访问检查");
            return Ok("模拟部署完成，本机入口返回 HTTP 200。".into());
        }
        let engine = Engine::connect().await?;
        validate_install(&engine.snapshot().await?, &plan, false)?;
        engine.pull(&plan, job).await?;
        // Only serialize the short mutation phase. Pulling does not block other containers.
        let id = {
            let _guard = self.node.writes.lock().await;
            validate_install(&engine.snapshot().await?, &plan, false)?;
            engine.launch(&plan, job).await?
        };
        job.step("检查本机 HTTP 入口");
        if let Some(code) = ready(&engine, &id, &plan).await {
            return Ok(format!(
                "部署完成，本机入口返回 HTTP {code}。请按应用要求完成首次配置。"
            ));
        }
        Err("容器已创建，但尚未确认应用可访问。请打开容器查看状态和日志，稍后再检查。".into())
    }
    async fn change(&self, id: &str, action: Action) -> Result<(), String> {
        let _guard = self
            .node
            .writes
            .try_lock()
            .map_err(|_| "另一项操作正在进行，请稍后重试。")?;
        let current = self.find(id).await?;
        if lifecycle::reserved(&current) && action != Action::Stop {
            return Err("保留的容器只能通过应用版本切换恢复。".into());
        }
        let result = if let Some(s) = &self.node.simulation {
            s.lock().unwrap().act(id, action)
        } else {
            Engine::connect().await?.act(id, action).await
        };
        let verb = match action {
            Action::Start => "启动",
            Action::Stop => "停止",
            Action::Restart => "重启",
        };
        self.node
            .ops
            .record(format!("Docker · {verb} {}", current.name), result.is_ok());
        result
    }
}

#[derive(Default, Deserialize)]
struct View {
    tab: Option<String>,
}
fn badge(s: &Service) -> Markup {
    let (state, caution) = crate::model::container_state(&s.state, &s.status);
    html! {span.status.idle[state!="运行中"].caution[caution]{i{}(state)}}
}
fn service_url(s: &Service) -> String {
    format!("/docker/c/{}", s.id)
}
async fn catalog_snapshot(app: &App) -> Result<Snapshot, String> {
    if app.demo() {
        app.snapshot().await
    } else {
        Engine::connect().await?.catalog().await
    }
}
async fn index(State(app): State<App>, Query(view): Query<View>) -> Response {
    let result = catalog_snapshot(&app).await;
    render(
        &app,
        "Docker 资源",
        html! {
            div.row.title{
                h1{"Docker 资源"}
                div.buttons{
                    @if result.is_ok(){a.control href="/docker/resources"{(icon("box"))"资源引用"}}
                    a.control href="/docker/backups"{(icon("disk"))"卷备份"}
                    a.control href="/docker"{(icon("refresh"))"刷新"}

                }
            }
            (app.node.jobs.summary())
            @match result{
                Err(msg)=>section.panel.offline{
                    (icon("box")) h2{"Docker 未连接"}
                    p{(msg)}
                    p.muted{"容器数量未知。主机监控仍可正常使用。恢复后请刷新复查。"}
                    @if msg==crate::engine::MISSING {
                        a.control href="https://docs.docker.com/engine/install/ubuntu/" rel="noreferrer" target="_blank"{"Ubuntu 安装指南 ↗"}
                    }
                    @if crate::fleet::remote(){
                        a.control href="/system/checks"{"检查 Agent 权限"}
                    }
                },
                Ok(snap)=>{
                    @let tab=view.tab.as_deref().unwrap_or("containers");
                    div.subnav{
                        @for (key,label,count) in [("containers","容器",snap.services.len()),("compose","Compose",compose::count(&snap)),("images","镜像",snap.images.len()),("volumes","数据卷",snap.volumes.len()),("networks","网络",snap.networks.len())]{
                            a.selected[tab==key] href=(format!("/docker?tab={key}")){(label)" "(count)}
                        }
                    }
                    section.panel.catalog {
                        @if tab=="compose"{(compose::index(&snap))}
                        @else if let Some(items)=match tab {"images"=>Some(&snap.images),"volumes"=>Some(&snap.volumes),"networks"=>Some(&snap.networks),_=>None}{
                            @if items.is_empty(){p.muted{"当前没有资源。"}}
                            @for r in items {div.item{
                                div.appname{b{(&r.name)}small{(&r.detail)}}
                                @if tab=="volumes"{(lifecycle::volume_link(&snap,&r.name,app.port))}
                            }}
                        } @else {
                            @if snap.services.is_empty(){p{"这台服务器还没有容器。"}a.control href="/docker/new"{"选择第一个应用"}}
                            @for s in &snap.services{
                                a.item href=(service_url(s)){
                                    div.emblem{(icon("box"))}
                                    div.appname{b{(&s.name)}small{(&s.image)}}
                                    span.binding{(s.ports.first().map_or("无已发布端口",String::as_str))}
                                    (badge(s))(icon("right"))
                                }
                            }
                        }
                    }
                    p.muted{"Docker Engine "(&snap.version)" · " (snap.services.iter().filter(|s|s.state=="running").count()) " 个容器运行中"}
                }
            }
        },
    )
}
async fn catalog(State(app): State<App>) -> Response {
    render(
        &app,
        "部署应用",
        html! {
            (start_link())h1{"选择应用"}
            div.cards{
                @for t in &APPS{
                    a.panel href=(format!("/docker/new/{}",t.slug)){
                        @let glyph=match t.slug{"nginx"=>"web","freshrss"=>"rss",_=>"network"};
                        div class=(format!("emblem {glyph}")){(icon(glyph))}
                        h2{(t.title)}p.muted{(t.desc)}code{(t.image)}
                        div.more{"配置部署"(icon("right"))}
                    }
                }
            }
        },
    )
}
fn setup_page(app: &App, t: &Template, form: &Config, msg: &str) -> Response {
    render(
        app,
        "配置应用",
        html! {
            (start_link())
            section.panel.narrow.setup{
                h1{"部署 "(t.title)}p.muted{(t.desc)}
                @if !msg.is_empty(){div.warn role="alert"{(msg)}}
                form.stack method="post"{
                    label{"应用名称" input required name="name" value=(&form.name) minlength="2" maxlength="40" aria-describedby="name-tip";}
                    p.field-note id="name-tip"{"用这个名字在 Docker 里找应用、看日志。它不会改变网站域名。"}
                    details.explain{
                        summary{"怎么起名？"}
                        p{"第一次可以沿用模板名。同一台服务器上不能重名，部署第二份时可以加上用途，例如 " code{(t.slug)"-test"} "。"}
                        p{"用英文字母或数字开头，共 2–40 个字符。还可以用短横线、下划线和点。"}
                    }
                    label{"服务器端口" input required type="number" name="port" value=(form.port) min="1024" max="65535" aria-describedby="port-tip";}
                    p.field-note id="port-tip"{"服务器通过这个号码找到应用。仅限服务器本机访问，不对公网开放。"}
                    details.explain{
                        summary{"端口被占用怎么办？"}
                        p{"可以先用模板的 "(t.port)"。如果提示占用，先到「网络与端口」查看监听端口，换一个空闲的号码（1024–65535），避开面板端口 "(app.port)"。不用停掉原有服务。"}
                        p{"例如，填 "(t.port)" 时，服务器会把 " code{"127.0.0.1:"(t.port)} " 的请求转给容器内的 "(t.internal)" 端口。从自己的电脑访问还需配置 SSH 转发或 HTTPS 反向代理。"}
                    }
                    (limits::choices(&ResourceLimits{cpu:form.cpu,memory:form.memory},app))
                    p.field-note{"下一步只核对配置，确认后才会部署。"}
                    div.buttons{a.control href="/docker/new"{"返回应用库"} button.primary{"预览部署"}}
                }
            }
        },
    )
}
async fn setup(State(app): State<App>, Path(slug): Path<String>) -> Response {
    let Some(t) = APPS.iter().find(|a| a.slug == slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    setup_page(
        &app,
        t,
        &Config {
            name: slug,
            port: t.port,
            ..Default::default()
        },
        "",
    )
}
async fn deploy(
    State(app): State<App>,
    Path(slug): Path<String>,
    Form(form): Form<Config>,
) -> Response {
    let Some(t) = APPS.iter().find(|a| a.slug == slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let plan = match t.plan(&form, app.port) {
        Ok(v) => v,
        Err(msg) => return setup_page(&app, t, &form, &msg),
    };
    if let Err(msg) = limits::capacity(&app, plan.limits) {
        return setup_page(&app, t, &form, msg);
    }
    if form.confirm.as_deref() == Some("edit") {
        return setup_page(&app, t, &form, "");
    }
    if form.confirm.as_deref() != Some("yes") {
        return render(
            &app,
            "预览部署",
            html! {
                (start_link())section.panel.narrow{
                    h1{"确认部署 "(&plan.name)}
                    dl{
                        (pair("拉取镜像",plan.image))
                        (pair("端口映射",format!("127.0.0.1:{} → {}/tcp",plan.port,plan.internal)))
                        (pair("应用数据",plan.data_path.map_or("不创建数据卷".into(),|p|format!("新建独立数据卷，挂载到 {p}"))))
                        (pair("重启策略","随 Docker 启动，手动停止后保持停止"))
                        (limits::summary(plan.limits))
                    }
                    p.hint{@if app.demo(){"仅模拟部署和访问检查，不会下载镜像或访问服务器。"}@else{"仅绑定服务器本机，不对公网开放。首次拉取镜像最多等待 20 分钟，请勿重复提交。"}}
                    (limits::review(plan.limits,&app))
                    p.muted{"部署后，在任务结果中查看本机 HTTP 响应。如果检查失败，先核对容器状态和日志，容器可能已经创建。"}
                    form.buttons method="post"{
                        input type="hidden" name="name" value=(&plan.name);
                        input type="hidden" name="port" value=(plan.port);
                        (limits::hidden(plan.limits))
                        button.control name="confirm" value="edit"{"返回配置"}
                        button.primary name="confirm" value="yes"{"确认部署"}
                    }
                }
            },
        );
    }
    submit(&app, plan)
}
fn submit(app: &App, plan: Plan) -> Response {
    let worker = app.clone();
    jobs::start(app, "部署", plan.name.clone(), move |job| async move {
        worker.run_plan(plan, &job).await
    })
}
fn validate_install(snapshot: &Snapshot, plan: &Plan, demo: bool) -> Result<(), String> {
    if snapshot.services.iter().any(|s| s.name == plan.name) {
        return Err("已存在同名容器，请更换名称。".into());
    }
    if !demo && std::net::TcpListener::bind(("127.0.0.1", plan.port)).is_err() {
        return Err("端口已被占用或不可用，请换一个端口。".into());
    }
    if let Some(name) = plan.volume.as_ref()
        && (!snapshot
            .saved
            .iter()
            .any(|v| &v.name == name && v.app.image == plan.image && v.app.original == plan.name)
            || snapshot
                .services
                .iter()
                .any(|s| s.volume_names.contains(name)))
    {
        return Err("原数据卷已被占用或无法核实，请刷新列表。".into());
    }
    Ok(())
}
async fn ready(engine: &Engine, id: &str, plan: &Plan) -> Option<u16> {
    let port = plan.port;
    // Uptime Kuma took close to 100 seconds on a busy emulated ARM host.
    let seconds = if APPS
        .iter()
        .any(|t| t.slug == "uptime-kuma" && t.image == plan.image)
    {
        180
    } else {
        100
    };
    let timeout = std::time::Duration::from_secs(seconds);
    tokio::time::timeout(timeout, async {
        let mut restarting = 0;
        loop {
            let code = crate::ops::http_status(port)
                .await
                .filter(|n| (200..400).contains(n));
            // A slow inventory read must not immediately roll back a responsive app.
            if let Ok(row) = engine.by_id(id).await {
                let state = row?;
                if state.state == "restarting" {
                    restarting += 1;
                    if restarting >= 3 {
                        return None;
                    }
                } else {
                    restarting = 0;
                }
                if matches!(state.state.as_str(), "dead" | "exited" | "removing") {
                    return None;
                }
                if code.is_some()
                    && state.state == "running"
                    && state
                        .ports
                        .iter()
                        .any(|p| p.starts_with(&format!("127.0.0.1:{port} → ")))
                    && !state.status.contains("(unhealthy)")
                {
                    return code;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    })
    .await
    .ok()
    .flatten()
}
fn lines(list: &[String]) -> Markup {
    html! {
        @if list.is_empty(){"未列出"}@for entry in list{div{(entry)}}
    }
}

async fn detail(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(view): Query<View>,
) -> Response {
    let s = match app.find(&id).await {
        Ok(s) => s,
        Err(m) => return error(&app, &m),
    };
    let href = service_url(&s);
    let logs = if view.tab.as_deref() == Some("logs") {
        Some(app.logs(&id).await)
    } else {
        None
    };
    let processes = if view.tab.as_deref() == Some("processes") {
        Some(crate::ops::container_processes(&app, &s).await)
    } else {
        None
    };
    let resources = if logs.is_none() && processes.is_none() {
        limits::details(&app, &s).await
    } else {
        html! {}
    };
    render(
        &app,
        &s.name,
        html! {
            (start_link())
            div.row.title{
                h1{(&s.name)" "(badge(&s))}
                div.buttons {
                    @if s.state=="running" {
                        a.control href=(format!("{href}/restart")){"重启"}
                        a.control href=(format!("{href}/stop")){"停止"}
                    } @else if !lifecycle::reserved(&s)&&matches!(s.state.as_str(),"created"|"exited"){
                        a.primary href=(format!("{href}/start")){"启动"}
                    }
                }
            }
            div.subnav{
                a.selected[logs.is_none()&&processes.is_none()] href=(&href){"部署详情"}
                a.selected[processes.is_some()] href=(format!("{href}?tab=processes")){"容器进程"}
                a.selected[logs.is_some()] href=(format!("{href}?tab=logs")){"运行日志"}
            }
            @if let Some(content)=processes{(content)}
            @else if let Some(result)=logs{
                section.panel{
                    div.row{h2{"最近 100 行"}a.control href=(format!("{href}?tab=logs")){(icon("refresh"))"刷新日志"}}
                    p.muted{"日志可能含有敏感信息，请先检查再分享。"}
                    @match result{
                        Ok(data)=>pre{(if data.is_empty(){"暂无输出"}else{&data})},
                        Err(msg)=>p.warn{(msg)},
                    }
                }
            } @else {
                section.panel{dl{
                    (pair("镜像",&s.image))(pair("容器状态",&s.status))
                    (resources)
                    @if let Some(project)=&s.project{
                        (pair("Compose 项目",html!{a.back href=(format!("/docker/compose/{}",crate::ops::encode(project))){(project)(icon("right"))}}))
                    }
                    (pair("端口映射",lines(&s.ports)))(pair("数据挂载",lines(&s.mounts)))(pair("所在网络",lines(&s.networks)))(pair("容器 ID",&s.id))
                }
                @if s.state=="running" && !s.status.contains("(healthy)"){p.muted{"容器运行不代表应用已就绪，请结合日志确认。"}}
                (lifecycle::controls(&s,app.port))
                @if s.ports.iter().any(|b|b.starts_with("127.0.0.1:")){p.hint{"127.0.0.1 指服务器本机。从其他设备访问时，需要为对应端口设置 SSH 转发或 HTTPS 反向代理。"}}
                }
            }
        },
    )
}
fn verb(op: &str) -> Option<(Action, &'static str)> {
    match op {
        "start" => Some((Action::Start, "启动")),
        "stop" => Some((Action::Stop, "停止")),
        "restart" => Some((Action::Restart, "重启")),
        _ => None,
    }
}
async fn confirm(State(app): State<App>, Path((id, op)): Path<(String, String)>) -> Response {
    let Some((action, label)) = verb(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let s = match app.find(&id).await {
        Ok(s) => s,
        Err(msg) => return error(&app, &msg),
    };
    render(
        &app,
        label,
        html! {
            (start_link())section.panel.narrow{
                h1{(label)" "(&s.name)"？"}
                p{@match action{
                    Action::Stop=>"停止后，依赖这个容器的服务可能无法访问。配置了自动删除的临时容器可能被 Docker 移除，请先确认数据已保存。",
                    Action::Restart=>"重启会短暂中断服务，当前连接可能断开。",
                    Action::Start=>"将使用已有的端口映射、数据挂载和网络设置启动这个容器。",
                }}
                form.buttons method="post"{
                    a.control href=(service_url(&s)){"取消"}button.primary name="confirm" value="yes"{"确认"(label)}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Confirm {
    confirm: String,
}
async fn act(
    State(app): State<App>,
    Path((id, op)): Path<(String, String)>,
    Form(form): Form<Confirm>,
) -> Response {
    let Some((action, _)) = verb(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if form.confirm != "yes" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match app.change(&id, action).await {
        Ok(()) => Redirect::to(&format!("/docker/c/{id}")).into_response(),
        Err(msg) => error(&app, &msg),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_only_uses_trusted_image_and_valid_name_port() {
        let make = |name: &str, port| {
            APPS[0].plan(
                &Config {
                    name: name.into(),
                    port,
                    ..Default::default()
                },
                8787,
            )
        };
        assert!(make("web", 8787).is_err());
        assert!(make("web", 80).is_err());
        assert!(make("x /etc", 8001).is_err());
        assert_eq!(make("web-2", 8080).unwrap().image, "nginx:stable-alpine");
        assert!(verb("remove").is_none());
    }
}
