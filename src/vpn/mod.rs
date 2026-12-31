//! One Shadowsocks endpoint per host. Status never contains the import secret.
mod docker;
mod qr;
mod view;

use crate::{App, engine::Engine, jobs, model::Action};
use axum::{
    Form, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bollard::models::ContainerStateStatusEnum as Status;
use std::net::{IpAddr, Ipv4Addr};

pub(crate) const PATH: &str = "/system/network/vpn";
const DELETE: &str = "/system/network/vpn/delete";
pub(crate) const NAME: &str = "perch-shadowrocket";
pub(crate) const DEPLOY: &str = "部署节点";
const METHOD: &str = "chacha20-ietf-poly1305";
const CHANGED: &str = "节点已变化或操作与当前状态不符。请刷新后核对主机、容器和端口。";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(PATH, get(show).post(change))
        .route(DELETE, post(remove))
}

#[derive(Clone)]
struct NodeInfo {
    id: String,
    host: String,
    port: u16,
    state: Status,
    published: bool,
}
impl NodeInfo {
    fn ready(&self) -> bool {
        self.state == Status::RUNNING && self.published
    }
    fn stopped(&self) -> bool {
        matches!(
            self.state,
            Status::EXITED | Status::STOPPED | Status::CREATED | Status::DEAD
        )
    }
}
pub(crate) struct Preview {
    info: NodeInfo,
    password: String,
}

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}
fn public(ip: Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_link_local()
        || ip.is_loopback()
        || ip.is_documentation()
        || matches!(
            ip.octets(),
            [0 | 224..=255, ..] | [100, 64..=127, ..] | [198, 18..=19, ..] | [192, 0, 0, _]
        ))
}
fn valid_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return public(ip);
    }
    host.len() <= 253
        && host.contains('.')
        && host
            .rsplit('.')
            .next()
            .is_some_and(|t| t.bytes().any(|c| c.is_ascii_alphabetic()))
        && host.split('.').all(|s| {
            (1..=63).contains(&s.len())
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn candidate() -> Option<String> {
    let networks = sysinfo::Networks::new_with_refreshed_list().ok()?;
    let mut ips = networks
        .values()
        .flat_map(|n| n.ip_networks())
        .filter_map(|ip| match ip.addr {
            IpAddr::V4(v4) if public(v4) => Some(v4),
            _ => None,
        });
    let ip = ips.next()?;
    ips.all(|other| other == ip).then(|| ip.to_string())
}

async fn current(app: &App) -> Result<Option<NodeInfo>, String> {
    if let Some(sim) = &app.node.simulation {
        return Ok(sim.lock().unwrap().1.as_ref().map(|p| p.info.clone()));
    }
    docker::inspect(&Engine::connect().await?).await
}
async fn show(State(app): State<App>) -> Response {
    if app.node.ops.access.read_only() || crate::fleet::remote_read_only() {
        return view::failure(
            &app,
            StatusCode::FORBIDDEN,
            "当前为只读授权。部署和查看节点凭据需要标准或更高权限，并允许管理目标机 Docker。",
        );
    }
    match current(&app).await {
        Err(e) => view::failure(&app, StatusCode::SERVICE_UNAVAILABLE, &e),
        Ok(Some(node)) => view::status(&app, &node),
        Ok(None) => {
            let host = if app.demo() {
                "demo.example.org".into()
            } else {
                tokio::task::spawn_blocking(candidate)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            };
            let used = crate::ops::occupied_ports(&app).await;
            let port = (8388..=65535).find(|p| !used.contains(p));
            view::setup(&app, &host, port)
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "lowercase")]
enum Request {
    Deploy { host: String, port: String },
    Start { id: String },
    Stop { id: String },
    Reveal { id: String, host: Option<String> },
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    id: String,
    confirm: String,
}

async fn change(
    State(app): State<App>,
    form: Result<Form<Request>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(Form(req)) = form else {
        return view::failure(
            &app,
            StatusCode::BAD_REQUEST,
            "表单无效，请核对地址和端口。",
        );
    };
    match req {
        Request::Deploy { host, port } => {
            let host = host.trim().to_ascii_lowercase();
            let Ok(port) = port.parse::<u16>() else {
                return view::failure(&app, StatusCode::BAD_REQUEST, "端口须为 1024–65535。");
            };
            if !valid_host(&host) || port < 1024 || port == app.port {
                return view::failure(
                    &app,
                    StatusCode::BAD_REQUEST,
                    "请填写公网 IPv4 或域名，端口须为 1024–65535 且不能与面板相同。",
                );
            }
            let target = app.clone();
            jobs::start(&app, DEPLOY, NAME.into(), move |job| async move {
                job.step("核对已知的 TCP 和 UDP 端口占用");
                if crate::ops::occupied_ports(&target).await.contains(&port) {
                    return Err(format!(
                        "端口 {port} 已占用，未创建节点。请检查网络与端口，选择其他端口。"
                    ));
                }
                if let Some(sim) = &target.node.simulation {
                    let mut demo = sim.lock().unwrap();
                    if demo.1.is_some() {
                        return Err(CHANGED.into());
                    }
                    if demo.snapshot().services.iter().any(|s| s.name == NAME) {
                        return Err("演示容器名称已占用，请检查容器。".into());
                    }
                    let id = format!("{:064x}", rand::random::<u128>());
                    job.attach(&id);
                    demo.1 = Some(Preview {
                        info: NodeInfo {
                            id,
                            host,
                            port,
                            state: Status::RUNNING,
                            published: true,
                        },
                        password: secret(),
                    });
                    return Ok("仅模拟部署。未拉取镜像、占用端口或提供真实代理。".into());
                }
                docker::deploy(&target, &Engine::connect().await?, &host, port, &job).await
            })
        }
        Request::Start { id } => operate(&app, &id, Operation::Start).await,
        Request::Stop { id } => operate(&app, &id, Operation::Stop).await,
        Request::Reveal { id, host } => {
            let host = host.as_deref().map(str::trim);
            if host.is_some_and(|h| !valid_host(h)) {
                return view::failure(
                    &app,
                    StatusCode::BAD_REQUEST,
                    "请填写公网 IPv4 或直连域名。",
                );
            }
            operate(&app, &id, Operation::Reveal(host)).await
        }
    }
}

async fn remove(State(app): State<App>, Form(form): Form<Removal>) -> Response {
    if form.confirm != "yes" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    operate(&app, &form.id, Operation::Remove).await
}

#[derive(Clone, Copy)]
enum Operation<'a> {
    Start,
    Stop,
    Remove,
    Reveal(Option<&'a str>),
}
async fn operate(app: &App, id: &str, op: Operation<'_>) -> Response {
    let result = run(app, id, op).await;
    let label = match op {
        Operation::Start => "启动",
        Operation::Stop => "停用",
        Operation::Remove => "移除",
        Operation::Reveal(_) => "查看导入信息",
    };
    app.node
        .ops
        .record(format!("Shadowrocket · {label}"), result.is_ok());
    match result {
        Ok(Some(uri)) => view::import(app, &uri),
        Ok(None) => Redirect::to(PATH).into_response(),
        Err(e) => view::failure(app, StatusCode::CONFLICT, &e),
    }
}

async fn run(app: &App, id: &str, op: Operation<'_>) -> Result<Option<String>, String> {
    let _guard = app
        .node
        .writes
        .try_lock()
        .map_err(|_| "有容器操作正在执行，请稍后复查。")?;
    let node = current(app).await?.filter(|n| n.id == id).ok_or(CHANGED)?;
    let allowed = match op {
        Operation::Start => matches!(node.state, Status::EXITED | Status::STOPPED),
        Operation::Stop => matches!(node.state, Status::RUNNING | Status::RESTARTING),
        Operation::Remove => node.stopped(),
        Operation::Reveal(_) => node.ready(),
    };
    if !allowed {
        return Err(CHANGED.into());
    }
    let password = if let Some(sim) = &app.node.simulation {
        let mut demo = sim.lock().unwrap();
        let p = demo.1.as_mut().filter(|p| p.info.id == id).ok_or(CHANGED)?;
        match op {
            Operation::Start => {
                p.info.state = Status::RUNNING;
                None
            }
            Operation::Stop => {
                p.info.state = Status::EXITED;
                None
            }
            Operation::Remove => {
                demo.1 = None;
                None
            }
            Operation::Reveal(_) => Some(p.password.clone()),
        }
    } else {
        let engine = Engine::connect().await?;
        match op {
            Operation::Start => {
                engine.act(id, Action::Start).await?;
                None
            }
            Operation::Stop => {
                engine.act(id, Action::Stop).await?;
                None
            }
            Operation::Remove => {
                engine.remove_stopped(id).await?;
                None
            }
            Operation::Reveal(_) => Some(docker::password(&engine, id).await?),
        }
    };
    if let (Operation::Reveal(host), Some(pass)) = (op, password) {
        let host = host.unwrap_or(&node.host);
        let user = URL_SAFE_NO_PAD.encode(format!("{METHOD}:{pass}"));
        let tag = if app.demo() {
            "Perch-Demo".into()
        } else {
            format!("Perch-{}", &id[..6])
        };
        return Ok(Some(format!("ss://{user}@{host}:{}#{tag}", node.port)));
    }
    Ok(None)
}
