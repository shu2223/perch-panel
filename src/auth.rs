//! Local-only by default. A proxy deployment pins a single external HTTPS origin.
mod access;
mod account;
pub(crate) use account::{recover, valid_file};
mod manage;
use crate::{App, ui};
#[cfg(target_os = "linux")]
pub(crate) use access::digest;
use access::*;
use axum::{
    Form,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
pub(crate) use manage::routes;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(12 * 3600);

pub fn random_key() -> String {
    format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    )
}

pub struct Gate {
    access: Mutex<Access>,
    saved: tokio::sync::Mutex<u64>,
    origins: Vec<String>,
    secure: bool,
    file: Option<std::path::PathBuf>,
    hashing: std::sync::Arc<tokio::sync::Mutex<()>>,
}
impl Gate {
    pub fn new(port: u16, token: String, origin: Option<String>) -> Result<Self, String> {
        let secure = origin.is_some();
        let origins = if let Some(url) = origin {
            let authority = url
                .strip_prefix("https://")
                .and_then(|s| s.parse::<axum::http::uri::Authority>().ok())
                .filter(|s| !s.as_str().contains('@') && !s.host().is_empty())
                .ok_or(
                    "请使用完整的 HTTPS 来源，例如 https://panel.example.com，不带路径或尾部斜线。",
                )?;
            vec![format!("https://{authority}")]
        } else {
            vec![
                format!("http://127.0.0.1:{port}"),
                format!("http://localhost:{port}"),
            ]
        };
        Ok(Self {
            access: Mutex::new(Access::new(&token)),
            saved: Default::default(),
            origins,
            secure,
            file: None,
            hashing: Default::default(),
        })
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn authority(&self) -> &str {
        self.origins[0]
            .split_once("://")
            .map_or("", |(_, host)| host)
    }
    pub(crate) fn uses_https(&self) -> bool {
        self.secure
    }
    fn accepts(&self, headers: &HeaderMap, write: bool) -> bool {
        let Some(host) = text(headers, "host") else {
            return false;
        };
        self.origins.iter().any(|url| {
            url.split_once("://")
                .is_some_and(|(_, expected)| expected == host)
                && (!write || text(headers, "origin") == Some(url))
        })
    }

    fn cookie(&self, key: &str, seconds: u64) -> String {
        let secure = if self.secure { "; Secure" } else { "" };
        format!("perch={key}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}")
    }
    pub(crate) fn end_term(&self) {
        let mut access = self.access.lock().unwrap();
        access.sessions.clear();
        access.generation = access.generation.wrapping_add(1);
    }
    fn signed_in(&self, headers: &HeaderMap) -> bool {
        let Some(id) = session_id(headers) else {
            return false;
        };
        self.access.lock().unwrap().lookup(id).is_some()
    }

    /// Link a pending operation to this login without retaining its cookie.
    pub(crate) fn session_tag(&self, headers: &HeaderMap) -> Option<String> {
        let id = session_id(headers)?;
        let mut access = self.access.lock().unwrap();
        let current = access.lookup(id)?;
        Some(access.sessions[current].tag.clone())
    }
}
fn text<'a>(headers: &'a HeaderMap, field: &str) -> Option<&'a str> {
    headers.get(field)?.to_str().ok()
}
fn session_id(headers: &HeaderMap) -> Option<&str> {
    text(headers, "cookie")?
        .split(';')
        .find_map(|p| p.trim().strip_prefix("perch="))
}

tokio::task_local! {pub static LIGHT:bool;}
fn light(headers: &HeaderMap) -> bool {
    text(headers, "cookie").is_some_and(|s| s.split(';').any(|v| v.trim() == "perch_theme=light"))
}
pub async fn theme(State(app): State<App>, headers: HeaderMap) -> Response {
    let dest = text(&headers, "referer")
        .and_then(|referer| {
            app.gate
                .origins
                .iter()
                .find_map(|origin| referer.strip_prefix(origin))
        })
        .filter(|path| path.starts_with('/') && !path.starts_with("//") && !path.contains('\\'))
        .unwrap_or("/");
    let value = if light(&headers) { "dark" } else { "light" };
    let secure = if app.gate.secure { "; Secure" } else { "" };
    let cookie =
        format!("perch_theme={value}; Path=/; SameSite=Strict; HttpOnly; Max-Age=31536000{secure}");
    ([(header::SET_COOKIE, cookie)], Redirect::to(dest)).into_response()
}
pub async fn protect(State(app): State<App>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let add_page = path == "/fleet/add" && req.method() == axum::http::Method::GET;
    let public = matches!(
        path,
        "/login" | "/style.css" | "/mark.svg" | "/fonts/DM.ttf" | "/fonts/Plex.ttf"
    );
    let mut response = if !app.gate.accepts(
        req.headers(),
        !matches!(req.method().as_str(), "GET" | "HEAD"),
    ) {
        (
            StatusCode::FORBIDDEN,
            "访问来源不匹配，请使用面板配置的地址。",
        )
            .into_response()
    } else if !public && !app.demo() && !app.gate.signed_in(req.headers()) {
        Redirect::to("/login").into_response()
    } else if req.method() == axum::http::Method::POST
        && app.node.ops.access.read_only()
        && !matches!(
            path,
            "/login"
                | "/logout"
                | "/theme"
                | "/system/access/account"
                | "/center/access"
                | "/api/fleet"
                | "/fleet/action"
        )
        && !path.starts_with("/nodes/")
        && !path.starts_with("/fleet/send/")
    {
        (StatusCode::FORBIDDEN,crate::ui::page(app.demo(),"server","只读权限",false,maud::html!{
            h1{"管理中心处于只读模式"}p{"此次操作未执行。"}a.control href="/center/access"{"调整管理权限"}
        })).into_response()
    } else if req.method() == axum::http::Method::POST
        && !matches!(
            path,
            "/login" | "/logout" | "/theme" | "/system/panel" | "/center/access"
        )
    {
        if let Some(_guard) = app.node.control.activity() {
            LIGHT.scope(light(req.headers()), next.run(req)).await
        } else {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "面板正在切换版本，请稍后刷新。",
            )
                .into_response()
        }
    } else {
        LIGHT.scope(light(req.headers()), next.run(req)).await
    };
    let h = response.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY,"default-src 'none'; img-src 'self'; font-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'".parse().unwrap());
    if add_page {
        use base64::Engine;
        use sha2::Digest;
        let hash = base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(
            include_str!("fleet/web/add.js").replace("\r\n", "\n"),
        ));
        let policy = format!(
            "{}; script-src 'sha256-{hash}'; connect-src 'self'",
            h[header::CONTENT_SECURITY_POLICY].to_str().unwrap()
        );
        h.insert(header::CONTENT_SECURITY_POLICY, policy.parse().unwrap());
    }
    // A browser navigating via an HTML POST sends Origin: null under "no-referrer".
    h.insert(header::REFERRER_POLICY, "same-origin".parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.entry(header::CACHE_CONTROL)
        .or_insert("no-store".parse().unwrap());
    response
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Login {
    token: String,
    username: String,
    password: String,
}
pub async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    form: Result<Form<Login>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(Form(form)) = form else {
        return (StatusCode::BAD_REQUEST, "登录表单无效，请刷新后重试。").into_response();
    };
    if app.demo() {
        return Redirect::to("/").into_response();
    }
    let client = Client::from_agent(text(&headers, "user-agent").unwrap_or_default());
    let result =
        account::authenticate(&app, form, client, session_id(&headers).map(str::to_owned)).await;
    app.gate.flush(&app.node.records.access).await;
    let key = match result {
        Ok(key) => key,
        Err(THROTTLED) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                ui::login(THROTTLED, app.gate.has_account()),
            )
                .into_response();
        }
        Err(WAIT) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                ui::login(WAIT, app.gate.has_account()),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                ui::login("登录凭据不正确，请检查后重试。", app.gate.has_account()),
            )
                .into_response();
        }
    };
    (
        [(header::SET_COOKIE, app.gate.cookie(&key, TTL.as_secs()))],
        Redirect::to("/"),
    )
        .into_response()
}
pub async fn logout(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Some(id) = session_id(&headers) {
        app.gate.access.lock().unwrap().sign_out(id);
        app.gate.flush(&app.node.records.access).await;
    }
    (
        [(header::SET_COOKIE, app.gate.cookie("", 0))],
        Redirect::to("/login"),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_and_host_must_match() {
        let gate = Gate::new(8787, random_key(), None).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:8787".parse().unwrap());
        assert!(gate.accepts(&headers, false));
        assert!(!gate.accepts(&headers, true));
        headers.insert("origin", "http://localhost:8787".parse().unwrap());
        assert!(!gate.accepts(&headers, true));
        headers.insert("origin", "http://127.0.0.1:8787".parse().unwrap());
        assert!(gate.accepts(&headers, true));
        headers.insert("host", "other.example".parse().unwrap());
        assert!(!gate.accepts(&headers, false));
    }
    #[test]
    fn proxy_does_not_trust_any_forwarded_host() {
        let gate = Gate::new(8787, random_key(), Some("https://panel.example.com".into())).unwrap();
        assert!(gate.cookie("test", 2).contains("; Secure"));
        assert!(Gate::new(8787, random_key(), Some("http://test".into())).is_err());
        assert!(Gate::new(8787, random_key(), Some("https://test/".into())).is_err());
    }
}
