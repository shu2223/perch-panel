mod access;
mod auth;
mod charts;
mod container_history;
mod demo;
#[cfg(all(windows, feature = "desktop-demo"))]
mod desktop_demo;
mod docker;
mod document;
mod engine;
mod files;
mod fleet;
mod fleet_demo;
mod history;
mod host;
mod jobs;
mod k8s;
mod model;
mod navigation;
mod notify;
mod ops;
mod panel;
mod search;
mod sites;
mod ui;
mod vpn;
#[cfg(test)]
mod web_tests;

use auth::Gate;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Query, State},
    http::header,
    middleware,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use history::History;
use host::Host;
use serde::Deserialize;
use std::{
    env,
    io::IsTerminal,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tower_http::compression::{CompressionLayer, CompressionLevel};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(3);

struct Reading {
    host: Host,
    sampled: Instant,
    epoch: u64,
}
impl Reading {
    fn new(host: Host) -> Self {
        Self {
            host,
            sampled: Instant::now(),
            epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }
}
/// A node owns both its sampler and deployment target. The browser never chooses a socket.
struct Node {
    records: panel::records::Records,
    metrics: host::metrics::Recorder,
    control: panel::Control,
    notices: notify::Notices,
    sites: sites::Sites,
    jobs: jobs::Jobs,
    files: files::Files,
    ops: Arc<ops::Operations>,
    reading: Arc<RwLock<Reading>>,
    history: Arc<RwLock<History>>,
    simulation: Option<Arc<Mutex<demo::Demo>>>,
    writes: tokio::sync::Mutex<()>,
}
impl Node {
    fn start(
        demo: bool,
        ops: Arc<ops::Operations>,
        files: files::Files,
        sites: sites::Sites,
        machine: Option<fleet_demo::Machine>,
    ) -> Self {
        ops.start();
        let records = panel::records::Records::new(demo);
        let mut monitor = (!demo).then(|| host::Monitor::resume(&records.metrics));
        let (metrics, requests) = host::metrics::Recorder::start(records.metrics.clone());
        let preview = ops.clone();
        let simulation = demo.then(|| Arc::new(Mutex::new(demo::Demo::default())));
        let fixtures = simulation.clone();
        let sample = move |m: &mut Option<host::Monitor>, tick| match m {
            Some(m) => m.sample(),
            None => {
                let mut host = preview.preview_host(tick);
                if let Some(m) = machine {
                    m.sample(&mut host);
                }
                if let Some(sim) = &fixtures {
                    sim.lock().unwrap().filter_processes(&mut host);
                }
                host
            }
        };
        let reading = Arc::new(RwLock::new(Reading::new(sample(&mut monitor, 0))));
        let shared = reading.clone();
        let observer = ops.clone();
        std::thread::spawn(move || {
            for tick in 1.. {
                let deadline = Instant::now() + SAMPLE_INTERVAL;
                loop {
                    match requests.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(reply) => {
                            if let Some(m) = &monitor {
                                let _ = reply.send(m.series());
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                let current = Reading::new(sample(&mut monitor, tick));
                observer.sample_trends(&current);
                *shared.write().unwrap() = current;
            }
        });
        let history = if let Some(sim) = &simulation {
            Arc::new(RwLock::new(History::preview(
                &sim.lock().unwrap().snapshot().services,
            )))
        } else {
            History::start()
        };
        let jobs = jobs::Jobs::resume(&records.jobs);
        let notices = notify::Notices::resume(demo, &records);
        Self {
            records,
            metrics,
            control: Default::default(),
            notices,
            sites,
            jobs,
            files,
            ops,
            reading,
            simulation,
            history,
            writes: Default::default(),
        }
    }
}
#[derive(Clone)]
struct App {
    gate: Arc<Gate>,
    node: Arc<Node>,
    studio: Arc<k8s::Studio>,
    port: u16,
}
impl App {
    fn demo(&self) -> bool {
        self.node.simulation.is_some()
    }
    fn refresh_preview(&self) {
        if let Some(sim) = &self.node.simulation {
            let snapshot = sim.lock().unwrap().snapshot();
            self.node
                .history
                .write()
                .unwrap()
                .update_preview(&snapshot.services);
        }
    }
}

#[derive(Deserialize, Default)]
struct Options {
    pause: Option<u8>,
    span: Option<usize>,
    cols: Option<u8>,
    filter: Option<String>,
}
async fn home(
    State(app): State<App>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    Query(options): Query<Options>,
) -> Response {
    if app.demo() && uri.query().is_none() && fleet_demo::multi(&headers, app.port) {
        return Redirect::to("/fleet").into_response();
    }
    if options.term().chars().count() > 64 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            "容器筛选词不能超过 64 个字符。",
        )
            .into_response();
    }
    app.refresh_preview();
    let view = app.node.reading.read().unwrap();
    let stats = app.node.history.read().unwrap();
    ui::dashboard(
        &view,
        &stats,
        app.demo(),
        options,
        maud::html!{@if fleet::managed() && !fleet::remote(){(fleet::update_notice(&[]))}(app.node.ops.health())(ops::http_reminder(&app))(app.node.sites.reminder(app.node.notices.certificate_settings().0))},
        app.node.notices.limits(),
    )
    .into_response()
}
async fn systems(State(app): State<App>) -> Response {
    app.refresh_preview();
    let view = app.node.reading.read().unwrap();
    let stats = app.node.history.read().unwrap();
    ui::systems(&view, &stats, app.demo(), app.node.notices.limits()).into_response()
}
async fn system(State(app): State<App>) -> Response {
    let view = app.node.reading.read().unwrap();
    ui::system(&view, app.demo()).into_response()
}
async fn login_page(State(app): State<App>) -> Response {
    if app.demo() {
        Redirect::to("/").into_response()
    } else {
        let mut response = ui::login("", app.gate.has_account()).into_response();
        response
            .headers_mut()
            .insert("x-perch-access-protocol", "1".parse().unwrap());
        response
    }
}
fn asset(kind: &'static str, data: impl IntoResponse) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public,max-age=3600"),
        ],
        data,
    )
}
fn router(app: App) -> Router {
    let root = router_with(app.clone(), None);
    if app.demo() {
        fleet_demo::routes(root, app)
    } else {
        root
    }
}
fn router_with(app: App, fleet: Option<fleet::Fleet>) -> Router {
    let base = if let Some(f) = fleet.clone() {
        fleet::api_routes(f)
    } else {
        Router::new()
    };
    Router::new()
        .merge(base)
        .route(
            "/",
            get(home).layer(CompressionLayer::new().quality(CompressionLevel::Fastest)),
        )
        .merge(fleet::operation_routes())
        .route("/systems", get(systems))
        .route("/search", get(search::search))
        .route("/theme", post(auth::theme))
        .route("/login", get(login_page).post(auth::login))
        .route("/logout", post(auth::logout))
        .route(
            "/style.css",
            get(async || {
                asset(
                    "text/css; charset=utf-8",
                    concat!(
                        include_str!("style.css"),
                        include_str!("workspace.css"),
                        "/*\n",
                        include_str!("fonts/LICENSE.txt"),
                        "*/"
                    ),
                )
            }),
        )
        .route(
            "/mark.svg",
            get(async || asset("image/svg+xml", include_str!("mark.svg"))),
        )
        .route(
            "/fonts/DM.ttf",
            get(async || asset("font/ttf", include_bytes!("fonts/DM.ttf").as_slice())),
        )
        .route(
            "/fonts/Plex.ttf",
            get(async || asset("font/ttf", include_bytes!("fonts/Plex.ttf").as_slice())),
        )
        .merge(k8s::routes())
        .merge(access::routes())
        .merge(panel::routes())
        .merge(auth::routes())
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            navigation::location,
        ))
        .layer(axum::Extension(fleet))
        .layer(middleware::from_fn_with_state(app.clone(), auth::protect))
        .with_state(app)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if env::args().skip(1).eq(["--aerop31-native"]) {
        return vpn::serve(true)
            .await
            .map_err(|e| format!("AeroP 3.1: {e}"));
    }
    #[cfg(target_os = "linux")]
    if env::args().skip(1).eq(["--aerop31-node"]) {
        return vpn::serve(false)
            .await
            .map_err(|e| format!("AeroP 3.1: {e}"));
    }
    if !cfg!(all(windows, feature = "desktop-demo"))
        && let Some(arg) = env::args().nth(1).filter(|s| s.starts_with("--fleet-"))
    {
        return fleet::command(&arg).map_err(|e| format!("{e:#}"));
    }
    if let Some(result) = panel::command(&env::args().skip(1).collect::<Vec<_>>()) {
        return result.map_err(str::to_owned);
    }
    fleet::enter_service().map_err(|e| format!("{e:#}"))?;
    const DESKTOP: bool = cfg!(all(windows, feature = "desktop-demo"));
    let mut demo = DESKTOP;
    #[cfg(all(windows, feature = "desktop-demo"))]
    let mut browse = true;
    let mut port = if DESKTOP { 0 } else { 8787u16 };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--demo" => demo = true,
            "--port" => {
                port = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or("端口范围为 1–65535")?
            }
            #[cfg(all(windows, feature = "desktop-demo"))]
            "--no-browser" => browse = false,
            "--recover-login" if !DESKTOP => return auth::recover(),
            "--generate-token" if !DESKTOP => {
                println!("{}", auth::random_key());
                return Ok(());
            }
            "-h" | "--help" if DESKTOP => {
                println!(
                    "Perch 本机演示 [--no-browser] [--port 端口]。仅使用模拟数据，退出后还原。"
                );
                return Ok(());
            }
            "-h" | "--help" => {
                println!(
                    "perch-panel [--demo] [--port 8787]\nperch-panel --generate-token | --recover-login | --version\nperch-panel --install [--port 8787] | --adopt | --stage | --recover\nPERCH_TOKEN_FILE  管理密钥文件\nPERCH_ORIGIN      HTTPS 反向代理来源\nPERCH_KUBECONFIG  可信 kubeconfig 文件路径（可选）\nPERCH_K8S_IN_CLUSTER=1  使用 Pod 的服务账号，与上项二选一"
                );
                return Ok(());
            }
            _ => return Err(format!("不支持的选项 {arg}，可用 --help 查看帮助。")),
        }
    }
    let origin = if DESKTOP {
        None
    } else {
        env::var("PERCH_ORIGIN").ok()
    };
    if demo && origin.is_some() {
        return Err("演示模式只允许本机访问，请移除 PERCH_ORIGIN。".into());
    }
    let mut generated = false;
    let token = if demo {
        String::new()
    } else if let Some(path) = env::var_os("PERCH_TOKEN_FILE") {
        let key = std::fs::read_to_string(path).map_err(|_| "无法读取 PERCH_TOKEN_FILE")?;
        let key = key.trim();
        if !auth::valid_file(key) {
            return Err("登录文件格式异常，请核对版本或恢复私密备份，未重置凭据。".into());
        }
        key.to_owned()
    } else if std::io::stdout().is_terminal() {
        generated = true;
        auth::random_key()
    } else {
        return Err("后台运行需要 PERCH_TOKEN_FILE，避免登录密钥进入日志。".into());
    };
    let managed = env::var_os("PERCH_FLEET_DIR").is_some() && !demo;
    if managed && env::var_os("PERCH_TOKEN_FILE").is_none() {
        return Err("请为本机单独设置 PERCH_TOKEN_FILE".into());
    }
    let listener = if managed {
        None
    } else {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| format!("无法监听本机端口 {port}，{e}"))?;
        port = listener
            .local_addr()
            .map_err(|_| "无法确认本机监听地址。")?
            .port();
        Some(listener)
    };
    let mut gate = Gate::new(port, token.clone(), origin.clone())?;
    if !demo && !generated {
        gate.configure(env::var_os("PERCH_TOKEN_FILE").unwrap().into(), &token)?;
    }
    let gate = Arc::new(gate);
    let ops = ops::Operations::new(demo, port)?;
    let files = files::Files::new(demo)?;
    let sites = sites::Sites::new(demo, port, origin.as_deref());
    if !managed {
        println!(
            "Perch · {}",
            origin.unwrap_or_else(|| format!("http://127.0.0.1:{port}"))
        );
    }
    if demo {
        println!("演示模式 · 仅使用模拟数据，不连接本机、Docker 或 Kubernetes。")
    }
    if generated {
        println!("本次访问密钥  {token}")
    }
    let app = App {
        gate,
        node: Arc::new(Node::start(demo, ops, files, sites, None)),
        studio: Arc::new(k8s::Studio::new(demo)),
        port,
    };
    app.gate.load_events(&app.node.records.access);
    panel::startup(&app);
    app.node.ops.begin_checks(&app);
    notify::start(&app);
    sites::start(&app);
    let node = app.node.clone();
    let Some(listener) = listener else {
        return tokio::select! {
           result=fleet::serve(app)=>result.map_err(|e|format!("{e:#}")),
           _=shutdown(node)=>Ok(())
        };
    };
    #[cfg(all(windows, feature = "desktop-demo"))]
    {
        println!("保留这个窗口以继续演示。按 Ctrl+C 或关闭窗口即可退出。");
        if browse {
            desktop_demo::open(port);
        }
    }
    axum::serve(listener, router(app))
        .with_graceful_shutdown(shutdown(node))
        .await
        .map_err(|e| e.to_string())
}

async fn shutdown(node: Arc<Node>) {
    #[cfg(target_os = "linux")]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _=term.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tokio::signal::ctrl_c().await;
    node.control
        .restarting
        .store(true, std::sync::atomic::Ordering::Release);
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(node.metrics.flush(), node.notices.flush(&node.records));
    })
    .await;
}
