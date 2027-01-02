//! One AeroP 3.1 endpoint per host. Status never contains the import secret.
mod docker;
mod native;
mod pair;
mod qr;
#[cfg(target_os = "linux")]
mod runtime;

use pair::{Bundle, Client, Pair, Policy};
#[cfg(target_os = "linux")]
pub(crate) use runtime::serve;
mod view;

use crate::{App, engine::Engine, jobs, model::Action};
use axum::{
    Form, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};

use bollard::models::ContainerStateStatusEnum as Status;
use std::net::{IpAddr, Ipv4Addr};

pub(crate) const PATH: &str = "/system/network/vpn/p31";
pub(crate) const DELETE: &str = "/system/network/vpn/p31/delete";
pub(crate) const NAME: &str = "perch-aerop31";
pub(crate) const DEPLOY: &str = "部署 P3.1 节点";
const DEFAULT_PORT: u16 = 42000;
const CHANGED: &str = "节点已变化或操作与当前状态不符。请刷新后核对主机、容器和端口。";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(PATH, get(show).post(change))
        .route(DELETE, post(remove))
}

#[derive(Clone)]
struct NodeInfo {
    native: bool,
    failed: bool,
    id: String,
    host: String,
    port: u16,
    state: Status,
    published: bool,
    healthy: bool,
    connected: bool,
    fingerprint: String,
    restart_expected: bool,
}
impl NodeInfo {
    fn ready(&self) -> bool {
        self.state == Status::RUNNING && self.published && self.healthy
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
    client: Client,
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
fn valid_host(host: &str, demo: bool) -> bool {
    host.parse::<Ipv4Addr>()
        .is_ok_and(|a| public(a) || (demo && a.is_documentation()))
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
    if native::exists() {
        if !native::allowed(app) {
            return Err(native::DENIED.into());
        }
        return native::current().await.map(Some);
    }
    docker::inspect(&Engine::connect().await?).await
}
async fn show(State(app): State<App>) -> Response {
    if app.node.ops.access.read_only() || crate::fleet::remote_read_only() {
        return view::failure(
            &app,
            StatusCode::FORBIDDEN,
            "当前为只读授权。原生节点需要完全管理权限，Docker 节点需要标准或更高权限及 Docker 访问权。",
        );
    }
    let docker_error = match current(&app).await {
        Ok(Some(node)) => return view::status(&app, &node),
        Err(e) if native::exists() => return view::failure(&app, StatusCode::CONFLICT, &e),
        Err(e) => Some(e),
        Ok(None) => None,
    };
    let check = native::check(&app, docker_error.as_deref()).await;
    {
        let host = if app.demo() {
            "192.0.2.25".into()
        } else {
            tokio::task::spawn_blocking(candidate)
                .await
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let used = crate::ops::occupied_ports(&app).await;
        let port = (DEFAULT_PORT..=65535).find(|p| !used.contains(p));
        view::setup(&app, &host, port, &check, docker_error.as_deref())
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Backend {
    Native,
    Docker,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "lowercase")]
enum Request {
    Deploy {
        backend: Option<Backend>,
        host: String,
        port: String,
        mode: Option<String>,
        routes: Option<String>,
        dns: Option<String>,
    },
    Start {
        id: String,
    },
    Restart {
        id: String,
    },
    Stop {
        id: String,
    },
    Reveal {
        id: String,
        host: Option<String>,
    },
    Download {
        id: String,
        host: Option<String>,
    },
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
    if app.node.ops.access.read_only() || crate::fleet::remote_read_only() {
        return StatusCode::FORBIDDEN.into_response();
    }
    match req {
        Request::Deploy {
            backend,
            host,
            port,
            mode,
            routes,
            dns,
        } => {
            let native = matches!(backend, Some(Backend::Native));
            if native && !native::allowed(&app) {
                return view::failure(&app, StatusCode::FORBIDDEN, native::DENIED);
            }
            let host = host.trim().to_ascii_lowercase();
            let Ok(port) = port.parse::<u16>() else {
                return view::failure(&app, StatusCode::BAD_REQUEST, "端口须为 1024–65535。");
            };
            if !valid_host(&host, app.demo()) || port < 1024 || port == app.port {
                return view::failure(
                    &app,
                    StatusCode::BAD_REQUEST,
                    "请填写网关公网 IPv4，端口须为 1024–65535 且不能与面板相同。",
                );
            }
            let policy = match Policy::parse(
                mode.as_deref().unwrap_or("full"),
                routes.as_deref().unwrap_or(""),
                dns.as_deref().unwrap_or("1.1.1.1"),
            ) {
                Ok(policy) => policy,
                Err(msg) => return view::failure(&app, StatusCode::BAD_REQUEST, msg),
            };
            let endpoint = std::net::SocketAddrV4::new(host.parse().expect("validated IPv4"), port);
            let generated =
                tokio::task::spawn_blocking(move || Pair::generate(endpoint, policy)).await;
            let Ok(Ok(pair)) = generated else {
                return view::failure(
                    &app,
                    StatusCode::BAD_REQUEST,
                    "无法生成 P3.1 配对。请检查 DNS 和 CIDR 是否为公网地址、避开网关地址，并确认私有临时目录可用。未创建节点。",
                );
            };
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
                            native,
                            failed: false,
                            id,
                            host,
                            port,
                            state: Status::RUNNING,
                            published: true,
                            healthy: true,
                            connected: false,
                            fingerprint: String::new(),
                            restart_expected: true,
                        },
                        client: pair.client,
                    });
                    return Ok("仅模拟部署。未拉取镜像、占用端口或提供真实隧道。".into());
                }
                if native::exists() {
                    return Err(CHANGED.into());
                }
                if native {
                    let _lock = target.node.writes.lock().await;
                    match current(&target).await {
                        Ok(None) => (),
                        Err(e) if e == crate::engine::MISSING => (),
                        Ok(Some(_)) => return Err(CHANGED.into()),
                        Err(e) => return Err(e),
                    }
                    return native::deploy(&host, port, pair, &job).await;
                }
                docker::deploy(&target, &Engine::connect().await?, &host, port, pair, &job).await
            })
        }
        Request::Start { id } => operate(&app, &id, Operation::Start).await,
        Request::Restart { id } => operate(&app, &id, Operation::Restart).await,
        Request::Stop { id } => operate(&app, &id, Operation::Stop).await,
        Request::Reveal { id, host } => export(&app, &id, host, false).await,
        Request::Download { id, host } => export(&app, &id, host, true).await,
    }
}

async fn export(app: &App, id: &str, host: Option<String>, download: bool) -> Response {
    let host = host.as_deref().map(str::trim);
    if host.is_some_and(|h| !valid_host(h, app.demo())) {
        return view::failure(
            app,
            StatusCode::BAD_REQUEST,
            "请填写有效的网关公网 IPv4 地址。",
        );
    }
    operate(
        app,
        id,
        Operation::Export {
            host: host.and_then(|h| h.parse().ok()),
            download,
        },
    )
    .await
}
async fn remove(State(app): State<App>, Form(form): Form<Removal>) -> Response {
    if app.node.ops.access.read_only() || crate::fleet::remote_read_only() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if form.confirm != "yes" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    operate(&app, &form.id, Operation::Remove).await
}

#[derive(Clone, Copy)]
enum Operation {
    Start,
    Stop,
    Restart,
    Remove,
    Export {
        host: Option<Ipv4Addr>,
        download: bool,
    },
}
async fn operate(app: &App, id: &str, op: Operation) -> Response {
    let result = run(app, id, op).await;
    let label = match op {
        Operation::Start => "启动",
        Operation::Stop => "停用",
        Operation::Restart => "重启",
        Operation::Remove => "移除",
        Operation::Export { download: true, .. } => "下载客户端配置",
        Operation::Export { .. } => "查看配对二维码",
    };
    app.node
        .ops
        .record(format!("AeroP 3.1 · {label}"), result.is_ok());
    match result {
        Ok(Some(bundle)) if matches!(op, Operation::Export { download: true, .. }) => (
            [
                (axum::http::header::CONTENT_TYPE, "application/zip"),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=perch-aerop31-client.zip",
                ),
                (axum::http::header::CACHE_CONTROL, "no-store"),
            ],
            bundle.zip,
        )
            .into_response(),
        Ok(Some(bundle)) => view::import(app, id, &bundle),
        Ok(None) => Redirect::to(PATH).into_response(),
        Err(e) => view::failure(app, StatusCode::CONFLICT, &e),
    }
}

async fn run(app: &App, id: &str, op: Operation) -> Result<Option<Bundle>, String> {
    let _guard = app
        .node
        .writes
        .try_lock()
        .map_err(|_| "有主机操作正在执行，请稍后复查。")?;
    let node = current(app).await?.filter(|n| n.id == id).ok_or(CHANGED)?;
    let allowed = match op {
        Operation::Start => matches!(node.state, Status::EXITED | Status::STOPPED),
        Operation::Restart => node.state == Status::RUNNING,
        Operation::Stop => {
            matches!(node.state, Status::RUNNING | Status::RESTARTING)
                || (node.native && node.restart_expected)
        }
        Operation::Remove => node.stopped(),
        Operation::Export { .. } => node.ready(),
    };
    if !allowed {
        return Err(CHANGED.into());
    }
    let pair = if let Some(sim) = &app.node.simulation {
        let mut demo = sim.lock().unwrap();
        let p = demo.1.as_mut().filter(|p| p.info.id == id).ok_or(CHANGED)?;
        match op {
            Operation::Start | Operation::Restart => {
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
            Operation::Export { .. } => Some(p.client.clone()),
        }
    } else if node.native {
        if !native::allowed(app) {
            return Err(native::DENIED.into());
        }
        native::operate(id, op).await?
    } else {
        let engine = Engine::connect().await?;
        match op {
            Operation::Start => {
                engine.act(id, Action::Start).await?;
                None
            }
            Operation::Restart => {
                engine.act(id, Action::Restart).await?;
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
            Operation::Export { .. } => Some(docker::client(&engine, &node).await?),
        }
    };
    if let (Operation::Export { host, .. }, Some(client)) = (op, pair) {
        let original =
            std::net::SocketAddrV4::new(node.host.parse().map_err(|_| CHANGED)?, node.port);
        return client
            .export(original, host)
            .map(Some)
            .map_err(|_| "客户端配置无效，或地址与 DNS、网段冲突。请核对后重试。".into());
    }
    Ok(None)
}
