//! A dedicated Caddy instance. The browser can only map validated names to approved loopback ports.
mod access;
mod backend;
mod certificates;
pub(crate) use certificates::{SiteCheck, start};
mod tls;
mod views;

use crate::{
    App,
    ui::{icon, page},
};
use axum::{
    Form, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use backend::Backend;
use maud::{Html as Markup, html};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};

type Result<T> = std::result::Result<T, &'static str>;
const STALE: &str = "网站配置有更新，请刷新列表后重新核对。";
const INVALID: &str = "域名格式不正确，或此域名已保留给面板。";
const DENIED: &str = "请选择管理员已授权的上游端口。";
const CONFIG: &str =
    "网站管理需要 PERCH_WEB_MODE=local 或 public 以及 PERCH_WEB_PORTS 中明确指定的本机应用端口。";
const BUSY: &str = "正在应用其他网站更改，请稍后再试。";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Local,
    Public,
}
impl Mode {
    fn tls(self) -> u16 {
        if self == Self::Local { 18443 } else { 443 }
    }
    fn plain(self) -> u16 {
        if self == Self::Local { 18080 } else { 80 }
    }
    fn url(self, name: &str) -> String {
        if self == Self::Local {
            format!("https://{name}:18443/")
        } else {
            format!("https://{name}/")
        }
    }
}
struct Policy {
    mode: Mode,
    ports: BTreeSet<u16>,
    panel_name: String,
}
impl Policy {
    fn new(mode: Mode, ports: &str, panel: u16, origin: Option<&str>) -> Result<Self> {
        let panel_name = origin
            .and_then(|s| s.parse::<axum::http::Uri>().ok())
            .and_then(|url| {
                url.host()
                    .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
            })
            .unwrap_or_default();
        let mut allowed = BTreeSet::new();
        for p in ports.split(',') {
            let v = p.trim().parse::<u16>().map_err(|_| CONFIG)?;
            if v < 1024 || [panel, mode.plain(), mode.tls()].contains(&v) {
                return Err(CONFIG);
            }
            allowed.insert(v);
        }
        if allowed.len() > 64 || [mode.plain(), mode.tls()].contains(&panel) {
            return Err(CONFIG);
        }
        Ok(Self {
            mode,
            ports: allowed,
            panel_name,
        })
    }
    fn validate(&self, domain: &str, port: u16) -> Result<()> {
        if !self.ports.contains(&port) {
            return Err(DENIED);
        }
        let Some((_, tld)) = domain.rsplit_once('.') else {
            return Err(INVALID);
        };
        if domain.len() > 253
            || domain == self.panel_name
            || domain.split('.').any(|part| {
                part.is_empty()
                    || part.len() > 63
                    || part.starts_with('-')
                    || part.ends_with('-')
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        {
            return Err(INVALID);
        }
        match self.mode {
            Mode::Local if tld != "localhost" => Err("本机验证请使用以 .localhost 结尾的域名。"),
            Mode::Public
                if matches!(
                    tld,
                    "localhost" | "local" | "internal" | "invalid" | "example" | "test"
                ) || tld.len() < 2
                    || !tld.bytes().any(|b| b.is_ascii_lowercase()) =>
            {
                Err(INVALID)
            }
            _ => Ok(()),
        }
    }
    fn check(&self, doc: &Document) -> Result<()> {
        if doc.mode != self.mode || doc.sites.len() > 64 {
            return Err("请核对网站模式与站点数，单台主机最多支持 64 个站点。");
        }
        for (name, site) in &doc.sites {
            self.validate(name, site.port)?;
            if access::parse(&site.allow.join(","))? != site.allow {
                return Err("网站来源限制格式异常，请核对配置。");
            }
        }
        Ok(())
    }
}
#[derive(Clone, Deserialize, Serialize, Debug, PartialEq, Eq)]
struct Site {
    port: u16,
    enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize, Debug, PartialEq, Eq)]
struct Document {
    mode: Mode,
    version: u64,
    sites: BTreeMap<String, Site>,
}
impl Document {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            version: rand::random(),
            sites: Default::default(),
        }
    }
}
#[derive(Clone)]
struct History {
    current: Document,
    previous: Option<Document>,
}
struct Manager {
    policy: Policy,
    history: RwLock<History>,
    backend: Option<Backend>,
    write: tokio::sync::Mutex<()>,
    checks: tokio::sync::Semaphore,
    monitor: certificates::Monitor,
}
pub struct Sites {
    inner: Result<Option<Arc<Manager>>>,
}
impl Sites {
    pub fn new(demo: bool, port: u16, origin: Option<&str>) -> Self {
        Self {
            inner: Manager::setup(demo, port, origin).map(|mgr| mgr.map(Arc::new)),
        }
    }
}
impl Manager {
    fn setup(demo: bool, port: u16, origin: Option<&str>) -> Result<Option<Self>> {
        let (policy, history, backend) = if demo {
            let policy = Policy::new(Mode::Local, "8088,3101,3000", 8787, None)?;
            let mut current = Document::new(Mode::Local);
            current.sites.insert(
                "blog.localhost".into(),
                Site {
                    port: 8088,
                    allow: vec![],
                    enabled: true,
                },
            );
            current.sites.insert(
                "status.localhost".into(),
                Site {
                    port: 3101,
                    allow: vec![],
                    enabled: false,
                },
            );
            (
                policy,
                History {
                    current,
                    previous: None,
                },
                None,
            )
        } else {
            let Some(mode) = std::env::var_os("PERCH_WEB_MODE") else {
                return Ok(None);
            };
            let mode = match mode.to_str() {
                Some("local") => Mode::Local,
                Some("public") => Mode::Public,
                _ => return Err(CONFIG),
            };
            let policy = Policy::new(
                mode,
                &std::env::var("PERCH_WEB_PORTS").map_err(|_| CONFIG)?,
                port,
                origin,
            )?;
            let (backend, history) = Backend::open(&policy)?;
            (policy, history, Some(backend))
        };
        Ok(Some(Self {
            policy,
            history: RwLock::new(history),
            backend,
            write: Default::default(),
            checks: tokio::sync::Semaphore::new(2),
            monitor: Default::default(),
        }))
    }
    fn plan(&self, action: &Edit) -> Result<(History, Document)> {
        let history = self.history.read().unwrap().clone();
        let mut doc = history.current.clone();
        if doc.version != action.stamp {
            return Err(STALE);
        }
        let domain = &action.domain;
        match action.op {
            Op::Add => {
                if doc.sites.contains_key(domain) {
                    return Err("该域名已经绑定，请在原网站中修改。");
                }
                doc.sites.insert(
                    domain.clone(),
                    Site {
                        port: action.port,
                        allow: access::parse(action.allow.as_deref().unwrap_or_default())?,
                        enabled: true,
                    },
                );
            }
            Op::Access => {
                let site = doc.sites.get_mut(domain).ok_or(STALE)?;
                site.allow =
                    access::parse(action.allow.as_deref().ok_or("请明确提交允许的来源。")?)?;
            }
            Op::Update | Op::Enable | Op::Disable => {
                let site = doc.sites.get_mut(domain).ok_or(STALE)?;
                if action.op == Op::Update {
                    site.port = action.port
                } else {
                    site.enabled = action.op == Op::Enable
                }
            }
            Op::Delete => {
                doc.sites.remove(domain).ok_or(STALE)?;
            }
            Op::Undo => {
                doc = history.previous.clone().ok_or("暂时没有可恢复的配置。")?;
            }
        }
        if doc.sites == history.current.sites {
            return Err("当前配置与提交内容一致，无需修改。");
        }
        self.policy.check(&doc)?;
        doc.version = rand::random();
        Ok((history, doc))
    }
    async fn apply(&self, action: &Edit) -> Result<()> {
        let _guard = self.write.try_lock().map_err(|_| BUSY)?;
        let (history, doc) = self.plan(action)?;
        if let Some(backend) = &self.backend {
            backend.publish(&history.current, &doc).await?
        }
        *self.history.write().unwrap() = History {
            current: doc,
            previous: Some(history.current),
        };
        self.monitor.wake.notify_one();
        Ok(())
    }
}
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Add,
    Access,
    Update,
    Enable,
    Disable,
    Delete,
    Undo,
}
impl Op {
    fn id(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Access => "access",
            Self::Update => "update",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Delete => "delete",
            Self::Undo => "undo",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Add => "绑定域名",
            Self::Access => "修改访问限制",
            Self::Update => "更换上游",
            Self::Enable => "启用网站",
            Self::Disable => "停用网站",
            Self::Delete => "移除网站",
            Self::Undo => "恢复上次配置",
        }
    }
}
#[derive(Deserialize)]
struct Edit {
    op: Op,
    stamp: u64,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    confirm: String,
    allow: Option<String>,
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/sites", get(index).post(edit))
        .route("/sites/new", get(new_site))
        .route(
            "/sites/certificates",
            get(certificates::index).post(certificates::action),
        )
        .route("/sites/view/{domain}", get(detail))
        .route("/sites/view/{domain}/check", get(check))
}
fn render(app: &App, title: &str, markup: Markup) -> Response {
    page(app.demo(), "sites", title, false, markup).into_response()
}
fn problem(app: &App, msg: &str) -> Response {
    let mut resp = render(
        app,
        "网站管理",
        html! {
            section.panel.narrow{h1{"操作未完成"}p{(msg)}a.control href="/sites"{(icon("back"))"返回网站管理"}}
        },
    );
    *resp.status_mut() = match msg {
        STALE => StatusCode::CONFLICT,
        BUSY => StatusCode::SERVICE_UNAVAILABLE,
        DENIED => StatusCode::FORBIDDEN,
        _ => StatusCode::BAD_REQUEST,
    };
    resp
}
fn manager(app: &App) -> Result<Arc<Manager>> {
    app.node.sites.inner.clone()?.ok_or("网站管理尚未开启。")
}
async fn index(State(app): State<App>) -> Response {
    let content = match &app.node.sites.inner {
        Ok(Some(mgr)) => views::index(mgr),
        Ok(None) => views::disabled(None),
        Err(msg) => views::disabled(Some(msg)),
    };
    render(&app, "网站管理", content)
}
async fn new_site(State(app): State<App>) -> Response {
    match manager(&app) {
        Ok(mgr) => render(&app, "绑定域名", views::new_site(&mgr)),
        Err(msg) => problem(&app, msg),
    }
}
async fn detail(State(app): State<App>, Path(domain): Path<String>) -> Response {
    match manager(&app).and_then(|m| views::detail(&m, &domain)) {
        Ok(body) => render(&app, "网站详情", body),
        Err(msg) => problem(&app, msg),
    }
}
async fn edit(State(app): State<App>, Form(mut action): Form<Edit>) -> Response {
    let mgr = match manager(&app) {
        Ok(m) => m,
        Err(msg) => return problem(&app, msg),
    };
    action.domain = action.domain.trim().to_ascii_lowercase();
    if action.confirm != "yes" {
        return match mgr.plan(&action) {
            Ok((old, new)) => render(
                &app,
                "预览配置",
                views::preview(&action, &old.current, &new),
            ),
            Err(msg) => problem(&app, msg),
        };
    }
    let op = action.op;
    let dest = if matches!(op, Op::Delete | Op::Undo) {
        "/sites".into()
    } else {
        format!("/sites/view/{}", crate::ops::encode(&action.domain))
    };
    let node = app.node.clone();
    // Once confirmed, finish validation and rollback even if the browser disconnects.
    let task = tokio::spawn(async move {
        let _active = node.control.activity().ok_or(BUSY)?;
        let result = mgr.apply(&action).await;
        node.ops
            .record(format!("网站管理 · {}", op.label()), result.is_ok());
        result
    });
    match task
        .await
        .unwrap_or(Err("未能核对更改结果，请重新检查网站。"))
    {
        Ok(()) => Redirect::to(&dest).into_response(),
        Err(msg) => problem(&app, msg),
    }
}
async fn check(State(app): State<App>, Path(domain): Path<String>) -> Response {
    let mgr = match manager(&app) {
        Ok(m) => m,
        Err(msg) => return problem(&app, msg),
    };
    let Some(site) = mgr
        .history
        .read()
        .unwrap()
        .current
        .sites
        .get(&domain)
        .cloned()
        .filter(|s| s.enabled)
    else {
        return problem(&app, "请先启用网站。");
    };
    let Ok(_permit) = mgr.checks.try_acquire() else {
        return problem(&app, BUSY);
    };
    let restricted = !access::accepts_local(&site.allow);
    let report = if let Some(b) = &mgr.backend {
        b.probe(mgr.policy.mode, &domain, site.port).await
    } else {
        backend::Report {
            upstream: Some(200),
            https: Some(if restricted { 403 } else { 200 }),
            expires: Some("演示证书".into()),
            addresses: vec!["127.0.0.1".into()],
        }
    };
    render(
        &app,
        "检查网站",
        views::report(&domain, &report, mgr.policy.mode, restricted),
    )
}
