//! Routes for the optional deployment module. Overview requests never contact Docker.
use crate::{
    App,
    engine::Engine,
    model::{Action, Plan, Service, Snapshot},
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
        .route("/docker", get(index))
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
        desc: "启动一个网页服务器，用欢迎页验证首次部署。",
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

#[derive(Deserialize)]
struct Config {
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
            return Err("名称须为 2–40 位，以字母或数字开头，可包含短横线、下划线和点。".into());
        }
        if form.port < 1024 || form.port == panel {
            return Err("请选择 1024–65535 之间的端口，并避开面板端口。".into());
        }
        Ok(Plan {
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
    async fn find(&self, id: &str) -> Result<Service, String> {
        self.snapshot()
            .await?
            .services
            .into_iter()
            .find(|s| s.id == id)
            .ok_or("未找到这个容器，请刷新列表。".into())
    }
    async fn logs(&self, id: &str) -> Result<String, String> {
        if let Some(s) = &self.node.simulation {
            return s.lock().unwrap().logs(id);
        }
        Engine::connect().await?.logs(id).await
    }
    async fn run_plan(&self, plan: &Plan) -> Result<String, String> {
        let _guard = self
            .node
            .writes
            .try_lock()
            .map_err(|_| "另一项操作正在进行，请稍后重试。")?;
        if let Some(s) = &self.node.simulation {
            return s.lock().unwrap().deploy(plan);
        }
        let docker = Engine::connect().await?;
        let snapshot = docker.snapshot().await?;
        if snapshot.services.iter().any(|s| s.name == plan.name) {
            return Err("已存在同名容器，请更换名称。".into());
        }
        if std::net::TcpListener::bind(("127.0.0.1", plan.port)).is_err() {
            return Err("该端口已占用或不可用，请换一个端口。".into());
        }
        docker.deploy(plan).await
    }
    async fn change(&self, id: &str, action: Action) -> Result<(), String> {
        let _guard = self
            .node
            .writes
            .try_lock()
            .map_err(|_| "另一项操作正在进行，请稍后重试。")?;
        if let Some(s) = &self.node.simulation {
            return s.lock().unwrap().act(id, action);
        }
        Engine::connect().await?.act(id, action).await
    }
}

#[derive(Default, Deserialize)]
struct View {
    tab: Option<String>,
}
fn badge(s: &Service) -> Markup {
    let state = match s.state.as_str() {
        "running" if s.status.contains("(unhealthy)") => "健康检查失败",
        "running" => "运行中",
        "created" => "待启动",
        "restarting" => "重启中",
        "paused" => "已暂停",
        "exited" if s.status.starts_with("Exited (0)") => "已停止",
        "exited" => "已退出",
        "dead" => "异常",
        "removing" => "移除中",
        _ => "未知状态",
    };
    html! {span.status.idle[state!="运行中"].caution[matches!(state,"健康检查失败"|"已退出"|"异常"|"重启中")]{i{}(state)}}
}
fn service_url(s: &Service) -> String {
    format!("/docker/c/{}", s.id)
}
async fn index(State(app): State<App>, Query(view): Query<View>) -> Response {
    let result = app.snapshot().await;
    render(
        &app,
        "Docker 部署",
        html! {
            div.row.title{
                h1{"Docker 部署"}
                div.buttons{
                    a.control href="/docker"{(icon("refresh"))"刷新"}
                    @if result.is_ok(){a.primary href="/docker/new"{(icon("plus"))"部署应用"}}
                }
            }
            @match result{
                Err(msg)=>section.panel.offline{
                    (icon("box")) h2{"Docker 未连接"}
                    p{(msg)}
                    p.muted{"主机监控仍可正常使用。已安装 Docker 时，请检查本地服务和套接字访问权限。"}
                    a.control href="https://docs.docker.com/engine/install/ubuntu/" rel="noreferrer" target="_blank"{"Ubuntu 安装指南 ↗"}
                },
                Ok(snap)=>{
                    @let tab=view.tab.as_deref().unwrap_or("containers");
                    div.subnav{
                        @for (key,label,count) in [("containers","容器",snap.services.len()),("images","镜像",snap.images.len()),("volumes","数据卷",snap.volumes.len()),("networks","网络",snap.networks.len())]{
                            a.selected[tab==key] href=(format!("/docker?tab={key}")){(label)" "(count)}
                        }
                    }
                    section.panel.catalog {
                        @if let Some(items)=match tab {"images"=>Some(&snap.images),"volumes"=>Some(&snap.volumes),"networks"=>Some(&snap.networks),_=>None}{
                            @if items.is_empty(){p.muted{"当前没有资源。"}}
                            @for r in items {div.item{b{(&r.name)}span.muted{(&r.detail)}}}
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
            section.panel.narrow{
                h1{"部署 "(t.title)}p.muted{(t.desc)}
                form.stack method="post"{
                    label{"应用名称" input required name="name" value=(&form.name) minlength="2" maxlength="40";}
                    label{"服务器端口" input required type="number" name="port" value=(form.port) min="1024" max="65535";}
                    @if !msg.is_empty(){div.warn{(msg)}}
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
            confirm: None,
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
                    }
                    p.hint{@if app.demo(){"仅模拟部署，不会下载镜像或访问服务器。"}@else{"仅绑定服务器本机。远程访问需配置端口转发或 HTTPS 反向代理。首次拉取可能需要几分钟，请勿重复提交。"}}
                    form.buttons method="post"{
                        input type="hidden" name="name" value=(&plan.name);
                        input type="hidden" name="port" value=(plan.port);
                        a.control href=(format!("/docker/new/{}",t.slug)){"返回配置"}
                        button.primary name="confirm" value="yes"{"确认部署"}
                    }
                }
            },
        );
    }
    match app.run_plan(&plan).await {
        Ok(id) => Redirect::to(&format!("/docker/c/{id}")).into_response(),
        Err(msg) => setup_page(&app, t, &form, &msg),
    }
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
                    } @else if matches!(s.state.as_str(),"created"|"exited"){
                        a.primary href=(format!("{href}/start")){"启动"}
                    }
                }
            }
            div.subnav{
                a.selected[logs.is_none()] href=(&href){"部署详情"}
                a.selected[logs.is_some()] href=(format!("{href}?tab=logs")){"运行日志"}
            }
            @if let Some(result)=logs{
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
                    @if let Some(project)=&s.project{(pair("Compose 项目",project))}
                    (pair("端口映射",lines(&s.ports)))(pair("数据挂载",lines(&s.mounts)))(pair("所在网络",lines(&s.networks)))(pair("容器 ID",&s.id))
                }
                @if s.state=="running" && !s.status.contains("(healthy)"){p.muted{"容器运行不代表应用已就绪，请结合日志确认。"}}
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
                    confirm: None,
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
