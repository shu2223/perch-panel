//! Shared local execution boundary. No network forwarding to arbitrary hosts,
//! no incoming cookies, and no access to panel administration or cluster credentials.
use crate::App;
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::DefaultBodyLimit,
    http::{Request, header},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    Read,
    Standard,
    Full,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Call {
    pub path: String,
    pub form: Option<String>,
    #[serde(default)]
    pub multipart: Option<String>,
    #[serde(default)]
    pub boundary: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: String,
    pub body64: String,
    #[serde(default)]
    pub attachment: bool,
}
impl Call {
    pub fn get(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            form: None,
            multipart: None,
            boundary: None,
        }
    }
    fn writing(&self) -> bool {
        self.form.is_some() || self.multipart.is_some()
    }
    fn authorize(&self, level: Level) -> Result<()> {
        if let Some(job) = self.path.strip_prefix("/@result/") {
            ensure!(
                job.len() == 64 && job.bytes().all(|b| b.is_ascii_hexdigit()) && !self.writing(),
                "无效任务编号"
            );
            return Ok(());
        }
        let p = self.path.split('?').next().unwrap_or_default();
        ensure!(
            p.starts_with('/')
                && !p.contains("//")
                && !p.contains("..")
                && !p.contains(['%', '\\', '#'])
                && self.path.len() < 8192,
            "无效路径"
        );
        ensure!(
            !(p.starts_with("/system/network/vpn")
                && p != crate::vpn::PATH
                && p != crate::vpn::DELETE),
            "旧节点入口已停用，请同步升级管理中心和目标 Agent 后打开 AeroP 3.1 节点。"
        );
        let base = p.split('/').nth(1).unwrap_or_default();
        ensure!(
            matches!(
                base,
                "" | "system"
                    | "systems"
                    | "search"
                    | "docker"
                    | "sites"
                    | "files"
                    | "backups"
                    | "notifications"
            ),
            "该模块不允许远程访问"
        );
        if base == "system" && p != "/system" {
            ensure!(
                matches!(
                    p.split('/').nth(2),
                    Some(
                        "services"
                            | "logs"
                            | "network"
                            | "processes"
                            | "storage"
                            | "availability"
                            | "maintenance"
                    )
                ),
                "仅可访问主机业务"
            );
        }
        if self.writing() {
            ensure!(level >= Level::Standard, "只读授权");
            let native_vpn = p == crate::vpn::PATH
                && self.form.as_ref().is_some_and(|form| {
                    form_urlencoded::parse(form.as_bytes())
                        .any(|(k, v)| k == "backend" && v == "native")
                });
            if native_vpn
                || p.starts_with("/system/maintenance")
                || p.starts_with("/system/processes")
                || p == "/backups/trim"
                || p == "/backups"
                    && self.form.as_ref().is_some_and(|form| {
                        form_urlencoded::parse(form.as_bytes())
                            .any(|(k, v)| k == "op" && v == "delete")
                    })
                || p.ends_with("/delete")
            {
                ensure!(level == Level::Full, "需完全管理授权");
            }
        } else if level == Level::Read {
            ensure!(
                !matches!(base, "files" | "backups") && !p.contains("/download"),
                "读取业务文件需标准授权"
            );
        }
        Ok(())
    }
}
pub(crate) fn operation_routes() -> Router<App> {
    Router::new()
        .route("/system", get(crate::system))
        .merge(crate::docker::routes())
        .merge(crate::vpn::routes())
        .merge(crate::ops::routes())
        .merge(crate::files::routes())
        .merge(crate::jobs::routes())
        .merge(crate::sites::routes())
        .merge(crate::notify::routes())
}

pub(crate) async fn execute(app: &App, level: Level, call: &Call) -> Result<Reply> {
    call.authorize(level)?;
    let _guard = if call.writing() {
        Some(app.node.control.activity().context("正在切换版本")?)
    } else {
        None
    };
    let mut builder = Request::builder().uri(&call.path);
    let body = if let Some(b) = &call.multipart {
        let key = call.boundary.as_ref().context("缺少 boundary")?;
        ensure!(
            call.form.is_none()
                && !key.is_empty()
                && key.len() <= 70
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "无效表单"
        );
        builder = builder.method("POST").header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={key}"),
        );
        Body::from(B64.decode(b)?)
    } else if let Some(form) = &call.form {
        builder = builder
            .method("POST")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        Body::from(form.clone())
    } else {
        Body::empty()
    };
    let req = builder.body(body)?;
    let operation = operation_routes()
        .route("/", get(crate::home))
        .route("/systems", get(crate::systems))
        .route("/search", get(crate::search::search))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            crate::navigation::location,
        ));
    let response = crate::auth::LIGHT
        .scope(
            true,
            REMOTE.scope(
                level,
                operation
                    .layer(DefaultBodyLimit::max(4096))
                    .with_state(app.clone())
                    .oneshot(req),
            ),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let (location, content_type) = {
        let get = |name| {
            response
                .headers()
                .get(name)
                .and_then(|s| s.to_str().ok())
                .map(str::to_owned)
        };
        (
            get(header::LOCATION),
            get(header::CONTENT_TYPE).unwrap_or_default(),
        )
    };
    let attachment = response.headers().contains_key(header::CONTENT_DISPOSITION);
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|_| anyhow::anyhow!("响应超过 16 MiB 或读取中断"))?;
    Ok(Reply {
        status,
        location,
        content_type,
        body64: B64.encode(bytes),
        attachment,
    })
}

mod api;
mod web;
pub(crate) fn remote_name() -> Option<String> {
    web::SELECTED.try_with(|v| v.0.clone()).ok()
}
pub(crate) fn search_url() -> String {
    web::SELECTED
        .try_with(|v| format!("{}/search", v.1))
        .unwrap_or_else(|_| crate::fleet_demo::local("/search"))
}
tokio::task_local! {static REMOTE: Level;}
pub(crate) fn remote() -> bool {
    REMOTE.try_with(|_| ()).is_ok()
}
pub(crate) fn remote_read_only() -> bool {
    REMOTE.try_with(|v| *v == Level::Read).unwrap_or(false)
}
pub(crate) fn full_agent_request() -> bool {
    REMOTE.try_with(|v| *v == Level::Full).unwrap_or(false)
        && env::var_os("PERCH_AGENT_SYSTEM").is_some()
        && crate::access::root()
}
tokio::task_local! {pub(crate) static MANAGED: bool;}
pub(crate) fn managed() -> bool {
    MANAGED.try_with(|v| *v).unwrap_or(false)
}
impl Fleet {
    pub(crate) fn multiple(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .state
            .directory
            .members
            .values()
            .filter(|m| !m.pending)
            .take(2)
            .count()
            > 1
    }
}
mod history;
mod leadership;
mod rollout;
mod store;
mod update;
pub(crate) use update::supervisor::enter_service;
pub(crate) use web::add_form;
pub(crate) use web::notice as update_notice;
mod tunnel;
mod wire;
use crate::host::unix_seconds as now;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use store::*;
use tokio::time::{sleep, timeout};

type Shared = Arc<Mutex<Store>>;
#[derive(Clone)]
pub(crate) struct Fleet(Shared, Arc<tokio::sync::Semaphore>);
const PARALLEL: u32 = 128;
type Active = (Shared, Arc<tokio::sync::Semaphore>, u64);
async fn active_center(
    axum::extract::State((shared, barrier, epoch)): axum::extract::State<Active>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Ok(_permit) = barrier.try_acquire() else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    {
        let db = shared.lock().unwrap();
        if !db.state.primary() || db.state.epoch != epoch {
            return axum::http::StatusCode::CONFLICT.into_response();
        }
    }
    if req.method() == axum::http::Method::POST
        && req.uri().path() != "/login"
        && env::var_os("PERCH_FLEET_TRIAL").is_some()
        && update::status()["trial"] != 0
    {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "中心试运行中，请等待启动验证完成后再操作",
        )
            .into_response();
    }
    next.run(req).await
}

pub(crate) fn command(arg: &str) -> Result<()> {
    match arg {
        "--fleet-retention" => {
            let mut db = Store::open()?;
            let mut args = env::args().skip(2);
            let days = args.next().context("缺少保留天数")?.parse()?;
            let mib = args.next().context("缺少容量 MiB")?.parse()?;
            ensure!(args.next().is_none(), "多余参数");
            db.history.set(days, mib)?;
            println!("{}", db.history.stats()?);
            Ok(())
        }
        "--fleet-publisher" => {
            println!("{}", B64.encode(update::feed::key()?));
            Ok(())
        }
        "--fleet-supervise" => update::supervise(),
        "--fleet-arm" => leadership::arm(),
        "--fleet-takeover-fenced" => leadership::recover(false),
        "--fleet-follow" => leadership::recover(true),
        "--fleet-init" | "--fleet-join" | "--fleet-repair" => store::command(arg),
        _ => bail!("不支持的管理命令"),
    }
}

static LAST_ACTIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

async fn install_check(app: App) {
    let dir = std::path::Path::new("/run/perch-agent");
    for _ in 0..45 {
        let mut status = wire::agent_status(&app);
        status["connected"] =
            json!(now().saturating_sub(LAST_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)) < 8);
        status["pid"] = json!(std::process::id());
        let tmp = dir.join(format!(".check-{}", rand::random::<u64>()));
        if std::fs::write(&tmp, status.to_string()).is_ok() {
            let _ = std::fs::rename(tmp, dir.join("check.json"));
        }
        if status["connected"] == true && status["host_ready"] == true && status["sampled"] == true
        {
            break;
        }
        sleep(Duration::from_secs(1)).await;
    }
}
pub(crate) async fn serve(app: App) -> Result<()> {
    let store = Store::open()?;
    if env::var_os("PERCH_AGENT_SYSTEM").is_some() {
        ensure!(
            (store.level == Level::Full) == crate::access::root(),
            "Agent 档位与 Linux 运行身份不符"
        );
        tokio::spawn(install_check(app.clone()));
    }
    let shared = Arc::new(Mutex::new(store));
    tokio::spawn(history::sample(shared.clone(), app.clone()));
    let mut agent = tokio::spawn(wire::run(shared.clone(), app.clone()));
    loop {
        if shared.lock().unwrap().state.primary() {
            let bind = env::var("PERCH_FLEET_BIND")?;
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", app.port)).await?;
            let tls = tokio::net::TcpListener::bind(&bind).await?;
            eprintln!("Perch 管理中心 · 本机网页端口 {}", app.port);
            let barrier = Arc::new(tokio::sync::Semaphore::new(PARALLEL as usize));
            let epoch = shared.lock().unwrap().state.epoch;
            let local_tls = tls.local_addr()?;
            let routes =
                crate::router_with(app.clone(), Some(Fleet(shared.clone(), barrier.clone())))
                    .layer(axum::middleware::from_fn_with_state(
                        (shared.clone(), barrier.clone(), epoch),
                        active_center,
                    ));
            let manager = Fleet(shared.clone(), barrier);
            let maintenance = async {
                update::probe(app.port).await;
                rollout::scheduler(manager, app.clone(), epoch).await;
            };
            let watch = async {
                while shared.lock().unwrap().state.primary() {
                    sleep(Duration::from_millis(150)).await
                }
            };
            tokio::select! {
                r=axum::serve(listener,routes)=>r?,
                _=maintenance=>bail!("更新调度意外退出"),
                _=tunnel::supervise(shared.clone(),local_tls)=>app.gate.end_term(),
                r=wire::listen(shared.clone(),tls)=>r?,
                _=watch=>app.gate.end_term(),
                r=&mut agent=>{r??;bail!("采集线程意外终止")}
            }
        } else if shared.lock().unwrap().state.transfer.is_some() {
            let tls = tokio::net::TcpListener::bind(env::var("PERCH_FLEET_BIND")?).await?;
            let watch = async {
                while shared.lock().unwrap().state.transfer.is_some() {
                    sleep(Duration::from_millis(250)).await
                }
            };
            tokio::select! {r=wire::listen(shared.clone(),tls)=>r?,_=watch=>(),r=&mut agent=>{r??;bail!("Agent 停止")}}
        } else {
            tokio::select! {_=sleep(Duration::from_millis(250))=>(),r=&mut agent=>{r??;bail!("Agent 意外终止")}}
        }
    }
}

pub(crate) use api::api_routes;
#[derive(Serialize, Deserialize, Clone)]
struct Job {
    id: String,
    target: String,
    epoch: u64,
    expires: u64,
    call: Call,
}
async fn perform(shared: &Shared, app: &App, level: Level, job: &Job) -> Value {
    let run = async {
        {
            let db = shared.lock().unwrap();
            ensure!(
                job.epoch == db.state.epoch
                    && job.target == db.state.id
                    && job.expires >= now()
                    && job.expires <= now() + 60,
                "任务过期或目标不符"
            );
            job.call.authorize(level)?;
            if let Some(id) = job.call.path.strip_prefix("/@result/") {
                let (ts, status) = db
                    .db
                    .query_row(
                        "SELECT ts,CAST(result AS INTEGER) FROM runs WHERE id=?",
                        [id],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<u16>>(1)?)),
                    )
                    .context("本机无回执，请复查实际状态")?;
                return Ok(
                    json!({"status":200,"target":db.state.id,"operation":id,"started":ts,"response_status":status}),
                );
            }
            ensure!(
                db.db.execute(
                    "INSERT OR IGNORE INTO runs(id,ts) VALUES(?,?)",
                    rusqlite::params![job.id, now() as i64]
                )? == 1,
                "任务曾执行，请复查"
            );
        }
        let reply = execute(app, level, &job.call).await?;
        let db = shared.lock().unwrap();
        db.db.execute(
            "UPDATE runs SET result=? WHERE id=?",
            rusqlite::params![reply.status, job.id],
        )?;
        db.db.execute(
            "DELETE FROM runs WHERE ts<?",
            [now().saturating_sub(86400 * 30) as i64],
        )?;
        Ok::<_, anyhow::Error>(serde_json::to_value(reply)?)
    };
    run.await.unwrap_or_else(|e| json!({"error":e.to_string()}))
}
