use axum::{extract::Request, http::Uri, middleware::Next, response::Response};
use maud::{Html, html};

tokio::task_local! {static LOCATION: Uri;}

// Page rendering is synchronous. Keep the current location local to this request.
pub async fn location(
    axum::extract::State(app): axum::extract::State<crate::App>,
    mut req: Request,
    next: Next,
) -> Response {
    let uri = req.uri().clone();
    let managed = req
        .extensions()
        .get::<Option<crate::fleet::Fleet>>()
        .and_then(Option::as_ref);
    if let Some(f) = managed
        && uri.path_and_query().is_some_and(|p| p.as_str() == "/")
        && req.method() == axum::http::Method::GET
        && f.multiple()
    {
        use axum::response::IntoResponse;
        return axum::response::Redirect::to("/fleet").into_response();
    }
    let enabled = managed.is_some();
    // Only GET navigation carries UI state. Preserve every application parameter
    // byte for byte so that strict query extractors still reject unknown fields.
    if req.method() == axum::http::Method::GET
        && let Some(query) = uri.query()
        && query.split('&').any(|pair| pair.starts_with("via="))
    {
        let rest = query
            .split('&')
            .filter(|pair| !pair.starts_with("via="))
            .collect::<Vec<_>>()
            .join("&");
        let mut target = uri.path().to_owned();
        if !rest.is_empty() {
            target.push('?');
            target.push_str(&rest);
        }
        if let Ok(clean) = target.parse() {
            *req.uri_mut() = clean;
        }
    }
    let name = app.node.reading.read().unwrap().host.hostname.clone();
    HOSTNAME
        .scope(
            name,
            LOCATION.scope(uri, async move {
                if !crate::fleet_demo::center()
                    && ["/system/panel", "/system/access", "/system/checks"]
                        .iter()
                        .any(|base| req.uri().path().starts_with(base))
                {
                    return crate::fleet_demo::agent_settings(req.method());
                }
                crate::access::CURRENT
                    .scope(
                        app.node.ops.access.level(),
                        crate::fleet::MANAGED.scope(enabled, next.run(req)),
                    )
                    .await
            }),
        )
        .await
}

fn field(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.trim().to_owned())
        .filter(|s| !s.is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control))
}

pub fn term() -> Option<String> {
    LOCATION
        .try_with(|uri| field(uri, if uri.path() == "/search" { "q" } else { "via" }))
        .ok()
        .flatten()
}

// Keep only a bounded search term. Never accept a return URL from a request.
pub fn from_search(url: &str) -> String {
    let Some(q) = term() else {
        return url.to_owned();
    };
    let (path, anchor) = url.split_at(url.find('#').unwrap_or(url.len()));
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}via={}{anchor}", crate::ops::encode(&q))
}

tokio::task_local! {static HOSTNAME: String;}

pub fn hostname() -> String {
    HOSTNAME.try_with(Clone::clone).unwrap_or_default()
}

type Entry = (&'static str, &'static str, &'static str);
const MODULES: &[Entry] = &[
    ("/", "主机概览", "home"),
    ("/docker", "应用管理", "box"),
    ("/sites", "网站管理", "web"),
    ("/files", "文件管理", "folder"),
    ("/system/network", "网络管理", "network"),
    ("/system", "系统管理", "cpu"),
    ("/backups", "备份与恢复", "disk"),
    ("/system/checks", "服务器设置", "server"),
];

pub fn module_label(url: &str) -> &'static str {
    MODULES
        .iter()
        .find(|item| item.0 == url)
        .map_or("", |item| item.1)
}

fn path() -> String {
    LOCATION
        .try_with(|u| u.path().to_string())
        .unwrap_or_default()
}

fn module(path: &str) -> &str {
    if path.starts_with("/docker/backups") {
        return "/backups";
    }
    if [
        "/system/checks",
        "/system/panel",
        "/system/access",
        "/notifications",
    ]
    .iter()
    .any(|p| path.starts_with(p))
    {
        return "/system/checks";
    }
    if path.starts_with("/k8s") || path == "/systems" {
        return "/docker";
    }
    MODULES
        .iter()
        .map(|e| e.0)
        .filter(|p| path == *p || path.strip_prefix(p).is_some_and(|t| t.starts_with('/')))
        .max_by_key(|p| p.len())
        .unwrap_or("")
}

pub fn tree() -> Html {
    let url = path();
    menu(MODULES, module(&url))
}

pub fn menu(entries: &[Entry], current: &str) -> Html {
    html! {nav.tree aria-label="管理目录"{
        @for &(url,title,key) in entries {
            a href=(if url=="/" && crate::fleet::managed(){"/?local=1"}else{url}) aria-current=[(url==current).then_some("page")]{
                (crate::ui::icon(key)) (title)
            }
        }
    }}
}

pub fn secondary() -> Html {
    let url = path();
    let links: &[(&str, &str)] = match module(&url) {
        "/system/network" => &[
            ("/system/network", "网络与端口"),
            (crate::vpn::PATH, "Shadowrocket 节点"),
        ],
        "/system/checks" if !crate::fleet_demo::center() => &[
            ("/system/checks", "Agent 状态"),
            ("/notifications", "消息通知"),
        ],
        "/system/checks" => &[
            ("/system/checks", "接管检查"),
            ("/system/panel", "面板管理"),
            ("/system/access", "登录与安全"),
            ("/notifications", "消息通知"),
        ],
        "/backups" => &[("/backups", "文件备份"), ("/docker/backups", "应用卷备份")],
        "/docker" => &[
            ("/docker", "Docker 资源"),
            ("/docker/new", "应用商店"),
            ("/systems", "资源明细"),
            ("/docker/jobs", "任务记录"),
            ("/k8s", "K8s 工作室"),
        ],
        "/system" => &[
            ("/system", "系统信息"),
            ("/system/processes", "进程"),
            ("/system/services", "服务"),
            ("/system/logs", "日志"),
            ("/system/storage", "磁盘"),
            ("/system/maintenance", "维护"),
        ],
        _ => return html! {},
    };
    let selected = if !crate::fleet_demo::center()
        && module(&url) == "/system/checks"
        && !url.starts_with("/notifications")
    {
        "/system/checks"
    } else if url.starts_with("/system/availability") {
        "/system/services"
    } else {
        links
            .iter()
            .map(|l| l.0)
            .filter(|p| url.starts_with(p))
            .max_by_key(|p| p.len())
            .unwrap_or("")
    };
    html! {nav.module-tabs aria-label="模块功能" {
        @for &(p,label) in links{
            a href=(p) aria-current=[(p==selected).then_some("page")]{(label)}
        }
    }}
}

pub fn risk_note() -> Html {
    let path = path();
    if crate::fleet_demo::center()
        && (path.starts_with("/system/panel")
            || path.starts_with("/system/maintenance")
            || path.starts_with("/system/access/key")
            || path.contains("perch-fleet.service")
            || path.contains("perch-panel.service"))
    {
        html! {div.warn.center-risk{(crate::ui::icon("alert"))span{"当前主机承载管理中心。重启主机、切换面板版本或更换密钥可能中断管理访问。请先确认可从服务商控制台恢复访问。"}}}
    } else {
        html! {}
    }
}

pub(crate) fn agent_tree(prefix: &str, path: &str) -> Html {
    let current = module(path.split('?').next().unwrap_or("/"));
    html! {nav.tree aria-label="管理目录"{
        @for &(url,title,key) in MODULES{
            a href=(format!("{prefix}{url}")) aria-current=[(url==current).then_some("page")]{
                (crate::ui::icon(key)) (title)
            }
        }
    }}
}
