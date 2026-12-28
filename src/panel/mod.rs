//! User-level installation and controlled switching between locally prepared versions.
mod autostart;
mod checks;
#[cfg(target_os = "linux")]
mod linux;
pub(crate) mod records;
mod views;
use crate::{
    App,
    ui::{icon, page, pair},
};
use axum::{
    Form, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use maud::{Html as Markup, html};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

const VERSION: &str = env!("CARGO_PKG_VERSION");
type Result<T> = std::result::Result<T, &'static str>;
const STALE: &str = "版本列表已变化。请刷新后重新核对。";
const BUSY: &str = "仍有操作或切换任务进行中，请等待完成后再试。";
const MANUAL: &str =
    "手动安装模式。只有使用 --install 安装或明确执行 --adopt 的用户服务才能在这里切换版本。";
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Release {
    version: String,
    sha256: String,
}
fn number(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut values = [0; 3];
    for v in &mut values {
        let part = parts.next()?;
        *v = part.parse().ok()?;
        if v.to_string() != part {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Some(values)
}
impl Release {
    fn valid(&self) -> bool {
        number(&self.version).is_some()
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct Catalog {
    current: Release,
    next: Option<Release>,
    previous: Option<Release>,
    result: Option<(u64, Outcome)>,
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
enum Outcome {
    Installed,
    Adopted,
    Upgraded,
    Reverted,
    Recovered,
    Failed,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Choice {
    Upgrade,
    Rollback,
}
impl Choice {
    fn key(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Rollback => "rollback",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Upgrade => "升级面板",
            Self::Rollback => "回退面板",
        }
    }
}
impl Catalog {
    fn check(&self) -> Result<()> {
        if !self.current.valid()
            || self.next.as_ref().is_some_and(|r| {
                !r.valid()
                    || number(&r.version) <= number(&self.current.version)
                    || r.sha256 == self.current.sha256
            })
            || self.previous.as_ref().is_some_and(|r| {
                !r.valid()
                    || number(&r.version) >= number(&self.current.version)
                    || r.sha256 == self.current.sha256
            })
        {
            return Err(STALE);
        }
        Ok(())
    }
    fn selected(&self, c: Choice) -> Result<&Release> {
        self.check()?;
        match c {
            Choice::Upgrade => self.next.as_ref(),
            Choice::Rollback => self.previous.as_ref(),
        }
        .ok_or(STALE)
    }
    fn switch(&self, choice: Choice, stamp: &str, hash: &str) -> Result<Self> {
        let target = self.selected(choice)?;
        if stamp != self.current.sha256 || hash != target.sha256 {
            return Err(STALE);
        }
        let mut result = Self {
            current: target.clone(),
            next: None,
            previous: None,
            result: None,
        };
        let action = match choice {
            Choice::Upgrade => {
                result.previous = Some(self.current.clone());
                Outcome::Upgraded
            }
            Choice::Rollback => {
                result.next = Some(self.current.clone());
                Outcome::Reverted
            }
        };
        result.result = Some((crate::host::unix_seconds(), action));
        result.check()?;
        Ok(result)
    }
}

pub fn command(args: &[String]) -> Option<Result<()>> {
    match args.first()?.as_str() {
        "--version" | "-V" if args.len() == 1 => {
            println!("perch-panel {VERSION}");
            Some(Ok(()))
        }
        "--install" | "--stage" | "--adopt" | "--recover" | "--perform-switch" => {
            #[cfg(target_os = "linux")]
            {
                Some(linux::cli(args))
            }
            #[cfg(not(target_os = "linux"))]
            {
                Some(Err("自动安装和升级仅支持 Linux 上的 systemd 用户服务。"))
            }
        }
        _ => None,
    }
}

#[derive(Default)]
pub struct Control {
    preview: Mutex<Option<Catalog>>,
    #[cfg(target_os = "linux")]
    boot: std::sync::Arc<tokio::sync::Mutex<()>>,
    inspect: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub(crate) changes: tokio::sync::RwLock<()>,
    pub(crate) restarting: std::sync::atomic::AtomicBool,
}
#[derive(Deserialize)]
struct Request {
    choice: Choice,
    current: String,
    target: String,
    confirm: Option<String>,
}
impl Control {
    // A spawned job may outlive its HTTP request. Hold a second guard until the
    // last filesystem operation or service check has actually completed.
    pub(crate) fn activity(&self) -> Option<tokio::sync::RwLockReadGuard<'_, ()>> {
        let guard = self.changes.try_read().ok()?;
        (!self.restarting.load(std::sync::atomic::Ordering::Acquire)).then_some(guard)
    }
    fn demo_index(&self) -> Catalog {
        let mut state = self.preview.lock().unwrap();
        state
            .get_or_insert_with(|| Catalog {
                current: Release {
                    version: VERSION.into(),
                    sha256: "a".repeat(64),
                },
                next: Some(Release {
                    version: format!(
                        "{}.{}.{}",
                        env!("CARGO_PKG_VERSION_MAJOR"),
                        env!("CARGO_PKG_VERSION_MINOR"),
                        env!("CARGO_PKG_VERSION_PATCH").parse::<u32>().unwrap() + 1
                    ),
                    sha256: "b".repeat(64),
                }),
                previous: None,
                result: None,
            })
            .clone()
    }
}
pub(crate) fn startup(app: &App) {
    #[cfg(target_os = "linux")]
    if !app.demo() {
        return linux::workspace::startup(app);
    }
    crate::files::backups::start(app);
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    current: String,
    confirm: Option<String>,
}
async fn setup(State(app): State<App>, Form(request): Form<Setup>) -> Response {
    if app.demo() || app.node.files.workspace() != crate::files::Workspace::Empty {
        return problem(&app, STALE);
    }
    match catalog(&app).await {
        Ok(info) if info.current.sha256 == request.current => (),
        Ok(_) => return problem(&app, STALE),
        Err(msg) => return problem(&app, msg),
    }
    if request.confirm.as_deref() != Some("yes") {
        return views::render(&app, views::workspace_preview(&request.current));
    }
    #[cfg(target_os = "linux")]
    {
        let worker = app.clone();
        let result = tokio::task::spawn_blocking(move || {
            let result = linux::workspace::create(&worker);
            worker
                .node
                .ops
                .record("面板 · 创建工作目录与备份库".into(), result.is_ok());
            result
        })
        .await
        .unwrap_or(Err(BUSY));
        match result {
            Ok(()) => Redirect::to("/system/panel#workspace").into_response(),
            Err(msg) => problem(&app, msg),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        problem(&app, MANUAL)
    }
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/system/checks", get(checks::index))
        .route("/system/panel", get(index).post(switch))
        .route("/system/panel/workspace", axum::routing::post(setup))
}
async fn catalog(app: &App) -> Result<Catalog> {
    if app.demo() {
        return Ok(app.node.control.demo_index());
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(linux::status)
            .await
            .map_err(|_| BUSY)?
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(MANUAL)
    }
}
async fn inspected(app: &App) -> (Result<Catalog>, autostart::Report) {
    let info = catalog(app).await;
    let report = autostart::inspect(app, &info).await;
    (info, report)
}
async fn index(State(app): State<App>, uri: axum::http::Uri) -> Response {
    let (info, boot) = inspected(&app).await;
    views::render(&app, views::overview(&app, info, boot, uri.query()))
}
fn problem(app: &App, msg: &str) -> Response {
    let mut response = views::render(
        app,
        html! {section.panel.narrow{
            h2{"操作未完成"}p.warn{(msg)}
            a.control href="/system/panel"{(icon("back"))"查看版本"}
        }},
    );
    *response.status_mut() = if matches!(msg, STALE | BUSY) {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    response
}
async fn switch(State(app): State<App>, Form(req): Form<Request>) -> Response {
    let original = match catalog(&app).await {
        Ok(s) => s,
        Err(msg) => return problem(&app, msg),
    };
    let next = match original.switch(req.choice, &req.current, &req.target) {
        Ok(c) => c,
        Err(msg) => return problem(&app, msg),
    };
    if req.confirm.as_deref() != Some("yes") {
        return views::render(&app, views::preview(&original, &next, req.choice));
    }
    let Ok(_guard) = app.node.control.changes.try_write() else {
        return problem(&app, BUSY);
    };
    if app.node.jobs.busy()
        || app
            .node
            .control
            .restarting
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return problem(&app, BUSY);
    }
    if app.demo() {
        let mut state = app.node.control.preview.lock().unwrap();
        if state.as_ref() != Some(&original) {
            return problem(&app, STALE);
        }
        *state = Some(next);
        app.node
            .ops
            .record(format!("面板 · {}", req.choice.label()), true);
        return Redirect::to("/system/panel").into_response();
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        if app.node.control.restarting.swap(true, Ordering::AcqRel) {
            return problem(&app, BUSY);
        }
        let node = app.node.clone();
        let authority = app.gate.authority().to_string();
        let port = app.port;
        let task = tokio::task::spawn_blocking(move || {
            let result = linux::launch(&original, req.choice, port, authority);
            node.ops
                .record(format!("面板 · 提交{}", req.choice.label()), result.is_ok());
            if result.is_err() {
                node.control.restarting.store(false, Ordering::Release)
            } else {
                // Even if the browser disconnects, release the latch if the helper
                // exits before restarting this process.
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(100)).await;
                    node.control.restarting.store(false, Ordering::Release);
                });
            }
            result
        });
        match task.await.unwrap_or(Err(BUSY)) {
            Ok(()) => views::render(&app, views::pending()),
            Err(msg) => problem(&app, msg),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        problem(&app, MANUAL)
    }
}

pub(crate) async fn supports_key() -> bool {
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(linux::supports_key)
            .await
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}
pub(crate) fn change_key(previous: &[u8; 32], next: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::change_key(previous, next)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (previous, next);
        Err(MANUAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn order_and_integrity_checks_reject_unknown_or_stale_versions() {
        for s in [
            "",
            "1.2",
            "0.09.0",
            "../2.1.0",
            "3.beta.0",
            "2.1.0+file",
            "1.2.3.4",
            "9.9.-1",
        ] {
            assert!(number(s).is_none(), "{s}");
        }
        let v = |s: &str, hex: &str| Release {
            version: s.to_owned(),
            sha256: hex.repeat(64),
        };
        let initial = Catalog {
            current: v("0.9.9", "f"),
            next: Some(v("0.9.10", "b")),
            previous: None,
            result: None,
        };
        let old = initial.current.sha256.clone();
        let new = initial.next.as_ref().unwrap().sha256.clone();
        assert_eq!(initial.switch(Choice::Upgrade, &old, "stale"), Err(STALE));
        assert_eq!(initial.switch(Choice::Rollback, &old, &new), Err(STALE));
        let upgraded = initial.switch(Choice::Upgrade, &old, &new).unwrap();
        assert_eq!(upgraded.current.version, "0.9.10");
        assert_eq!(upgraded.switch(Choice::Upgrade, &old, &new), Err(STALE));
        let reverted = upgraded.switch(Choice::Rollback, &new, &old).unwrap();
        assert_eq!(reverted.current, initial.current);
        assert_eq!(reverted.next, initial.next);
        let mut wrong = initial;
        wrong.next = Some(v("0.9.8", "d"));
        assert_eq!(wrong.check(), Err(STALE));
        wrong.next = Some(v("0.9.11", "/"));
        assert_eq!(wrong.check(), Err(STALE));
    }
}
