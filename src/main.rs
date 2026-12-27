mod auth;
mod charts;
mod container_history;
mod demo;
mod docker;
mod engine;
mod history;
mod host;
mod k8s;
mod model;
mod search;
mod ui;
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
    reading: Arc<RwLock<Reading>>,
    history: Arc<RwLock<History>>,
    simulation: Option<Mutex<demo::Demo>>,
    writes: tokio::sync::Mutex<()>,
}
impl Node {
    fn start(demo: bool) -> Self {
        let mut monitor = (!demo).then(host::Monitor::new);
        let mut sample = move |tick| match &mut monitor {
            Some(m) => m.sample(),
            None => demo::host(tick),
        };
        let reading = Arc::new(RwLock::new(Reading::new(sample(0))));
        let shared = reading.clone();
        std::thread::spawn(move || {
            for tick in 1.. {
                std::thread::sleep(SAMPLE_INTERVAL);
                let current = Reading::new(sample(tick));
                *shared.write().unwrap() = current;
            }
        });
        let simulation = demo.then(|| Mutex::new(demo::Demo::default()));
        let history = if let Some(sim) = &simulation {
            Arc::new(RwLock::new(History::preview(
                &sim.lock().unwrap().snapshot().services,
            )))
        } else {
            History::start()
        };
        Self {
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
async fn home(State(app): State<App>, Query(options): Query<Options>) -> Response {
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
    ui::dashboard(&view, &stats, app.demo(), options).into_response()
}
async fn systems(State(app): State<App>) -> Response {
    app.refresh_preview();
    let view = app.node.reading.read().unwrap();
    let stats = app.node.history.read().unwrap();
    ui::systems(&view, &stats, app.demo()).into_response()
}
async fn system(State(app): State<App>) -> Response {
    let view = app.node.reading.read().unwrap();
    ui::system(&view, app.demo()).into_response()
}
async fn login_page(State(app): State<App>) -> Response {
    if app.demo() {
        Redirect::to("/").into_response()
    } else {
        ui::login("").into_response()
    }
}
fn asset(kind: &'static str, data: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public,max-age=3600"),
        ],
        data,
    )
}
fn router(app: App) -> Router {
    Router::new()
        .route(
            "/",
            get(home).layer(CompressionLayer::new().quality(CompressionLevel::Fastest)),
        )
        .route("/system", get(system))
        .route("/systems", get(systems))
        .route("/search", get(search::search))
        .route("/theme", post(auth::theme))
        .route("/login", get(login_page).post(auth::login))
        .route("/logout", post(auth::logout))
        .route(
            "/style.css",
            get(async || asset("text/css; charset=utf-8", include_str!("style.css"))),
        )
        .route(
            "/mark.svg",
            get(async || asset("image/svg+xml", include_str!("mark.svg"))),
        )
        .merge(docker::routes())
        .merge(k8s::routes())
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn_with_state(app.clone(), auth::protect))
        .with_state(app)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let mut demo = false;
    let mut port = 8787u16;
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
            "--generate-token" => {
                println!("{}", auth::random_key());
                return Ok(());
            }
            "-h" | "--help" => {
                println!(
                    "perch-panel [--demo] [--port 8787]\nperch-panel --generate-token\nPERCH_TOKEN_FILE  管理密钥文件\nPERCH_ORIGIN      HTTPS 反向代理来源\nPERCH_KUBECONFIG  可信 kubeconfig 文件路径（可选）\nPERCH_K8S_IN_CLUSTER=1  使用 Pod 的服务账号，与上项二选一"
                );
                return Ok(());
            }
            _ => return Err(format!("不支持的选项 {arg}，可用 --help 查看帮助。")),
        }
    }
    let origin = env::var("PERCH_ORIGIN").ok();
    if demo && origin.is_some() {
        return Err("演示模式只允许本机访问，请移除 PERCH_ORIGIN。".into());
    }
    let mut generated = false;
    let token = if demo {
        String::new()
    } else if let Some(path) = env::var_os("PERCH_TOKEN_FILE") {
        let key = std::fs::read_to_string(path).map_err(|_| "无法读取 PERCH_TOKEN_FILE")?;
        let key = key.trim();
        if !(32..=128).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("密钥应为 32–128 个非空白 ASCII 字符，请用 --generate-token 创建。".into());
        }
        key.to_owned()
    } else if std::io::stdout().is_terminal() {
        generated = true;
        auth::random_key()
    } else {
        return Err("后台运行需要 PERCH_TOKEN_FILE，避免登录密钥进入日志。".into());
    };
    let gate = Arc::new(Gate::new(port, token.clone(), origin.clone())?);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("无法监听本机端口 {port}，{e}"))?;
    println!(
        "Perch · {}",
        origin.unwrap_or_else(|| format!("http://127.0.0.1:{port}"))
    );
    if demo {
        println!("演示模式 · 仅使用模拟数据，不连接本机、Docker 或 Kubernetes。")
    }
    if generated {
        println!("本次访问密钥  {token}")
    }
    let app = App {
        gate,
        node: Arc::new(Node::start(demo)),
        studio: Arc::new(k8s::Studio::new(demo)),
        port,
    };
    axum::serve(listener, router(app))
        .await
        .map_err(|e| e.to_string())
}
