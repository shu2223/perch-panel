use axum::{extract::Request, http::Uri, middleware::Next, response::Response};
use maud::{Html, html};

tokio::task_local! {static LOCATION: Uri;}

// Page rendering is synchronous. Keep the current location local to this request.
pub async fn location(mut req: Request, next: Next) -> Response {
    let uri = req.uri().clone();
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
    LOCATION.scope(uri, next.run(req)).await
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

pub fn tree() -> Html {
    let uri = LOCATION.try_with(Clone::clone).unwrap_or_default();
    let path = uri.path();
    let groups = crate::search::groups(None);
    let current = if path == "/docker" && field(&uri, "tab").as_deref() == Some("compose") {
        "/docker?tab=compose"
    } else if path == "/system/availability" {
        "/system/services"
    } else if path == "/system/checks" {
        "/system/checks"
    } else if path == "/search" {
        "/search"
    } else {
        groups
            .iter()
            .flat_map(|g| g.entries.iter())
            .map(|e| e.0)
            .filter(|url| {
                path == *url
                    || path
                        .strip_prefix(url)
                        .is_some_and(|tail| tail.starts_with('/'))
            })
            .max_by_key(|url| url.len())
            .unwrap_or("")
    };
    let branch = |url: &str, title: &str| {
        html! {
            a href=(url) aria-current=[(current==url).then_some("page")]{
                span aria-hidden="true"{"└"}(title)
            }
        }
    };
    html! {nav.tree aria-label="管理目录"{
        @for group in groups{
            div{
                h2{(group.title)}
                @for (url,title,_,_) in group.entries{ (branch(url,title)) }
                @if group.icon=="server"{ (branch("/system/checks","接管检查")) }
                @if group.icon=="folder"{ (branch("/search","常用入口")) }
            }
        }
    }}
}
