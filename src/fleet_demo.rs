//! Demo-only fleet. Each simulated online host owns a separate node and router.
//! The address bar pins the operation target even when two tabs are open.
use crate::{
    App, Node, auth, files, navigation, ops, sites,
    ui::{self, icon},
};
use axum::{
    Router,
    extract::{Query, Request, State},
    http::{HeaderMap, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::{Html, html};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Machine {
    pub prefix: &'static str,
    pub name: &'static str,
    city: &'static str,
    extra: f32,
}
const MACHINES: [Machine; 3] = [
    Machine {
        prefix: "/nodes/sg",
        name: "ubuntu-sg-01",
        city: "新加坡",
        extra: 0.,
    },
    Machine {
        prefix: "/nodes/jp",
        name: "ubuntu-jp-01",
        city: "东京",
        extra: 28.,
    },
    Machine {
        prefix: "/nodes/us",
        name: "ubuntu-us-01",
        city: "洛杉矶",
        extra: 8.,
    },
];
impl Machine {
    pub fn role(self) -> &'static str {
        if self.prefix == MACHINES[0].prefix {
            "管理中心"
        } else {
            "Agent"
        }
    }
    pub fn sample(self, h: &mut crate::Host) {
        h.hostname = self.name.into();
        let extra = self.extra;
        for p in &mut h.history {
            p.cpu = (p.cpu + extra).min(99.);
            p.memory = (p.memory + extra / 2.).min(98.);
            p.disk += extra / 2.;
        }
        if let Some(last) = h.history.last() {
            h.cpu = last.cpu;
            h.mem_used = (h.mem_total as f32 * last.memory / 100.) as u64;
        }
        h.disk_used += (h.disk_total as f32 * extra / 200.) as u64;
    }
}

tokio::task_local! {static TARGET: Machine;}
pub fn target() -> Option<Machine> {
    TARGET.try_with(|t| *t).ok()
}
pub fn center() -> bool {
    !crate::fleet::remote() && target().is_none_or(|m| m.prefix == MACHINES[0].prefix)
}

// Only apply to trusted, already-escaped Maud fragments in the simulated host workspace.
// The masthead, fleet routes and static resources stay outside this transformation.
pub fn scoped(markup: Html) -> Html {
    let Some(host) = target() else { return markup };
    let mut s = markup.into_string();
    for attr in ["href", "action", "formaction"] {
        s = s.replace(
            &format!(" {attr}=\"/"),
            &format!(" {attr}=\"{}/", host.prefix),
        );
    }
    Html::from_already_escaped(s)
}
pub fn local(url: &str) -> String {
    format!("{}{url}", target().map_or("", |m| m.prefix))
}
async fn bind(State(host): State<Machine>, req: Request, next: Next) -> Response {
    TARGET
        .scope(host, async move {
            let mut response = next.run(req).await;
            if let Some(dest) = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                && dest.starts_with('/')
                && !dest.starts_with("//")
                && let Ok(value) = local(dest).parse()
            {
                response.headers_mut().insert(header::LOCATION, value);
            }
            response
        })
        .await
}
pub fn multi(headers: &HeaderMap, port: u16) -> bool {
    target().is_none()
        && headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| {
                c.split(';')
                    .any(|s| s.trim() == format!("perch_scenario_{port}=multi"))
            })
}
async fn scenario(
    State(f): State<Fleet>,
    axum::extract::Path(mode): axum::extract::Path<String>,
) -> Response {
    let dest = match mode.as_str() {
        "multi" => "/fleet",
        "single" => "/",
        _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
    };
    (
        [(
            header::SET_COOKIE,
            format!(
                "perch_scenario_{}={mode}; Path=/; HttpOnly; SameSite=Strict",
                f.0[0].port
            ),
        )],
        Redirect::to(dest),
    )
        .into_response()
}
pub fn switcher() -> Html {
    html! {div id="host-picker" popover="auto"{
        div.row{h2{"切换服务器"}button popovertarget="host-picker" popovertargetaction="hide"{"关闭"}}
        @for m in MACHINES{
            a.item href=(format!("{}/",m.prefix)){b{(m.name)}small{(m.city)" · "(m.role())}}
        }
        a.item href="/fleet/offline"{"ubuntu-de-01" small{"法兰克福 · 离线"}}
    }}
}

#[derive(Clone)]
struct Fleet(Arc<Vec<App>>);
pub fn routes(root: Router, center: App) -> Router {
    let mut router = root;
    let mut hosts = Vec::new();
    for m in MACHINES {
        let mut app = center.clone();
        if m.prefix != MACHINES[0].prefix {
            let port = center.port;
            app.node = Arc::new(Node::start(
                true,
                ops::Operations::new(true, port).expect("demo permissions"),
                files::Files::new(true).expect("demo storage"),
                sites::Sites::new(true, port, None),
                Some(m),
            ));
            app.studio = Arc::new(crate::k8s::Studio::new(true));
            app.node.ops.configure_demo_agent();
            app.node.ops.begin_checks(&app);
        }
        let node =
            crate::router_with(app.clone(), None).layer(middleware::from_fn_with_state(m, bind));
        router = router.nest(&format!("{}/", m.prefix), node);
        hosts.push(app);
    }
    let global = Router::new()
        .route("/scenario/{mode}", post(scenario))
        .route("/fleet", get(overview))
        .route("/fleet/servers", get(servers))
        .route("/fleet/add",get(||async{page(1,crate::fleet::add_form("10.0.0.1:9443",true))}))
        .route("/fleet/alerts", get(alerts))
        .route("/fleet/jobs", get(jobs))
        .route("/fleet/settings", get(settings))
        .route("/fleet/updates",get(||async{page(5,html!{
            h1{"更新中心"}div.warn{"演示数据 · 不检查网络、不下载或切换程序。"}
            h2{"稳定版 · 示例"}p{"检查签名及版本后，先更新管理中心，再逐台验证 Agent。面板重启时需要重新登录。"}
            @for (n,s) in [("ubuntu-sg-01 · 管理中心","可更新"),("ubuntu-jp-01","可更新"),("ubuntu-us-01","已是最新版本"),("ubuntu-de-01","离线 · 不补执行")] {
                div.item{b{(n)}span{(s)}}
            }
        })}))
        .route("/fleet/offline", get(offline))
        .layer(middleware::from_fn_with_state(center, auth::protect))
        .with_state(Fleet(Arc::new(hosts)));
    router.merge(global)
}
pub(crate) const NAV: &[(&str, &str, &str)] = &[
    ("/fleet", "群集概览", "home"),
    ("/fleet/servers", "服务器", "server"),
    ("/fleet/alerts", "告警中心", "network"),
    ("/fleet/jobs", "任务记录", "history"),
    ("/fleet/settings", "管理中心设置", "lock"),
    ("/fleet/updates", "更新中心", "refresh"),
];
fn page(index: usize, content: Html) -> Response {
    let (url, title, _) = NAV[index];
    ui::fleet_page(title, navigation::menu(NAV, url), content).into_response()
}
fn roster(f: &Fleet, query: &str, summary: bool) -> Html {
    let q = query.trim().to_lowercase();
    let matches = |name: &str, city: &str, role: &str| {
        format!("{name} {city} {role}").to_lowercase().contains(&q)
    };
    let metric =
        |n: f32| html! {span.fleet-metric{(ui::blocks(n.into(),9)) b{(format!("{n:.1}%"))}}};
    let online = MACHINES
        .iter()
        .zip(f.0.iter())
        .filter(|(m, _)| matches(m.name, m.city, &format!("{} 在线", m.role())))
        .collect::<Vec<_>>();
    html! {
        div.fleet-section{
            div.row{
                h2{"服务器状态"}
                @if summary{a.more href="/fleet/servers"{"查找服务器"(icon("right"))}}
            }
            div.node-line.node-head{span{"服务器"}span{"连接"}span{"CPU"}span{"内存"}span{"系统盘"}span{}}
            @for (m,app) in &online {
                    @let reading=app.node.reading.read().unwrap();
                    @let h=&reading.host;
                    a.node-line href=(format!("{}/",m.prefix)){
                        div{strong{(m.name)}@if m.prefix==MACHINES[0].prefix{span.role-tag{"管理中心"}}
                            small{(m.city)" · "(h.os) @if m.prefix!=MACHINES[0].prefix{" · Agent"}}}
                        span.online{ "在线" }
                        (metric(h.cpu))
                        (metric(h.mem_used as f32*100./h.mem_total as f32))
                        (metric(h.disk_used as f32*100./h.disk_total as f32))
                        (icon("right"))
                    }
            }
            @if matches("ubuntu-de-01","法兰克福","Agent 离线"){
                a.node-line.offline-node href="/fleet/offline"{
                    div{strong{"ubuntu-de-01"}small{"法兰克福 · Agent"}}
                    span.lost{"离线"}span{"—"}span{"—"}span{"—"}(icon("right"))
                }
            }@else if online.is_empty(){p.muted{"没有匹配的服务器。"}}
        }
    }
}
fn issues(f: &Fleet) -> Html {
    html! {
        a.item href="/fleet/offline"{div.appname{b{"ubuntu-de-01"}small{"Agent 失联 · 无法获取实时用量"}}span.more{"检查连接"(icon("right"))}}
        @for (m,app) in MACHINES.iter().zip(f.0.iter()){
            @if app.node.ops.failed_status()==Some(true){
                a.item href=(format!("{}{}",m.prefix,app.node.ops.failed_url())){
                    div.appname{b{(m.name) @if m.prefix==MACHINES[0].prefix{" "span.role-tag{"管理中心"}}}small{"系统服务失败"}}
                    span.more{"查看服务"(icon("right"))}
                }
            }
        }
    }
}
async fn overview(State(f): State<Fleet>) -> Response {
    let failed =
        f.0.iter()
            .filter(|app| app.node.ops.failed_status() == Some(true))
            .count();
    page(
        0,
        html! {
            div.row.title{h1{"群集概览"} a.primary href="/fleet/add"{"添加主机"} a.control href="/fleet"{(icon("refresh"))"刷新"}}
            (crate::access::badge(f.0[0].node.ops.access.level()))
            div.fleet-stats{
                @for (label,n,url) in [("已接入",f.0.len()+1,"/fleet/servers"),("在线",f.0.len(),"/fleet/servers?q=%E5%9C%A8%E7%BA%BF"),("离线",1,"/fleet/offline"),("服务异常主机",failed,"/fleet/alerts")]{
                    a href=(url){span{(label)}b{(n)}}
                }
            }
            (roster(&f,"",true))
            div.fleet-section{h2{"需要处理"}(issues(&f))}
        },
    )
}
#[derive(serde::Deserialize, Default)]
struct Find {
    #[serde(default)]
    q: String,
}
async fn servers(State(f): State<Fleet>, Query(find): Query<Find>) -> Response {
    page(
        1,
        html! {
            div.row.title{h1{"服务器"}a.primary href="/fleet/add"{"添加主机"}}
            form.directory-query action="/fleet/servers" role="search"{
                input name="q" type="search" value=(&find.q) maxlength="64" placeholder="搜索名称、地区、身份或连接状态" aria-label="查找服务器";
                button.control{"搜索"} @if !find.q.is_empty(){a.control href="/fleet/servers"{"清除"}}
            }
            (roster(&f,&find.q,false))
        },
    )
}
async fn alerts(State(f): State<Fleet>) -> Response {
    page(
        2,
        html! {div.row.title{h1{"告警中心"}a.control href="/fleet/alerts"{"刷新"}}
        p.muted{"连接异常与失败的系统服务。资源阈值和通知记录可在各主机的服务器设置中查看。"}
        (issues(&f))},
    )
}
async fn jobs(State(f): State<Fleet>) -> Response {
    page(
        3,
        html! {div.row.title{h1{"任务记录"}a.control href="/fleet/jobs"{"刷新"}}
            p.muted{"按服务器查看模拟部署记录。离线服务器的任务状态暂时无法核实。"}
            @for (m,app) in MACHINES.iter().zip(f.0.iter()){
                div.fleet-section{
                    a.row href=(format!("{}/docker/jobs",m.prefix)){h2{(m.name)}span.more{"全部任务"(icon("right"))}}
                    (app.node.jobs.fleet_rows(m.prefix))
                }
            }
        },
    )
}
async fn settings() -> Response {
    page(
        4,
        html! {div.row.title{h1{"管理中心设置"}}
            section.panel{
                h2{"ubuntu-sg-01 " span.role-tag{"管理中心"}}
                p{"这台服务器提供登录入口，也管理自身。更改面板服务或连接设置可能中断所有主机的管理入口。"}
                div.buttons{a.control href="/nodes/sg/system/panel"{"面板管理"}a.control href="/nodes/sg/system/access"{"登录与安全"}}
            }
            section.panel{h2{"接入其他服务器"}p{"正式版可通过 SSH 自动安装，也可复制一条命令。当前仅演示四台模拟主机，不生成凭据，也不会连接外部服务器。"}}
        },
    )
}
async fn offline(Query(query): Query<std::collections::HashMap<String, String>>) -> Response {
    page(
        1,
        html! {div.row.title{h1{"ubuntu-de-01"}span.lost{"Agent 离线"}}
            section.panel{h2{"无法确认服务器的当前状态"}
                p{"这是模拟断线场景。主机仍计入群集，暂不显示实时用量，也不能提交新操作。连接中断不能证明业务已经停止。"}
                p{"先通过服务商控制台检查主机、网络和 Agent 进程。恢复连接后，核对任务记录再决定是否重试。"}
                @if query.contains_key("check"){p.lost{"复查结果 · 模拟 Agent 仍处于离线状态。"}}
                div.buttons{a.control href="/fleet/offline?check=1"{"重新检查"}a.control href="/fleet"{"返回群集概览"}}
            }
        },
    )
}

// Agent hosts do not run their own center or expose its authentication controls.
pub fn agent_settings(method: &axum::http::Method) -> Response {
    let denied = method != axum::http::Method::GET && method != axum::http::Method::HEAD;
    let status = if denied {
        axum::http::StatusCode::FORBIDDEN
    } else {
        axum::http::StatusCode::OK
    };
    (status,ui::page(true,"server","Agent 状态",false,html!{
        div.row.title{h1{"Agent 状态"}span.online{"模拟在线"}}
        @if denied{div.warn{"未执行操作。Agent 主机无法修改管理中心配置。"}}
        section.panel{
            h2{(navigation::hostname())}
            p{"当前服务器通过 Agent 接入。面板升级、接管检查和登录安全由 ubuntu-sg-01 统一管理。请从群集概览进入管理中心设置。"}
            p.muted{"本页演示连接身份。真实配对、断线重连和离线任务尚未接入。"}
            div.buttons{a.control href="/system/services"{"系统服务"}a.control href="/system/logs"{"系统日志"}}
        }
    })).into_response()
}
