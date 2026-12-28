//! Single-host operations. Never run a shell, take command lines from HTTP, or elevate.
mod disk;
mod maintenance;
mod network;
mod processes;
mod services;
pub(crate) use maintenance::readiness;
pub(crate) use processes::container_processes;
pub(crate) use services::availability::reminder as http_reminder;
pub(crate) use services::http_status;

use crate::{
    App,
    host::unix_seconds,
    ui::{clock, icon, page},
};
use axum::{
    Router,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use maud::{Html as Markup, html};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

type Result<T> = std::result::Result<T, &'static str>;

pub struct Operations {
    policy: services::Policy,
    preview: Option<Mutex<services::Preview>>,
    events: Mutex<VecDeque<String>>,
    checked: std::sync::atomic::AtomicU64,
    failures: RwLock<Option<(String, usize, u64)>>,
    files: services::UnitFiles,
    net_scan: Arc<tokio::sync::Semaphore>,
    commands: tokio::sync::Semaphore,
    storage: disk::Storage,
    maintenance: Mutex<maintenance::Progress>,
    reviews: Mutex<VecDeque<processes::Review>>,
    trends: Mutex<processes::Book>,
}

impl Operations {
    pub fn new(demo: bool, port: u16) -> Result<Arc<Self>> {
        let policy = if demo {
            services::Policy::demo()
        } else {
            services::Policy::from_env(port)?
        };
        Ok(Arc::new(Self {
            policy,
            preview: demo.then(|| Mutex::new(services::Preview::new())),
            events: Default::default(),
            failures: Default::default(),
            checked: Default::default(),
            files: Default::default(),
            net_scan: Arc::new(tokio::sync::Semaphore::new(2)),
            commands: tokio::sync::Semaphore::new(4),
            storage: Default::default(),
            maintenance: Default::default(),
            reviews: Default::default(),
            trends: Default::default(),
        }))
    }
    pub(crate) fn demo_worker_stopped(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|s| s.lock().unwrap().stopped)
    }
    pub fn preview_host(&self, tick: u64) -> crate::host::Host {
        let mut host = crate::demo::host(tick);
        if self.demo_worker_stopped() {
            host.processes.retain(|p| p.name != "demo-worker");
            host.process_count = host.processes.len();
        }
        host
    }
    pub fn start(self: &Arc<Self>) {
        if !cfg!(target_os = "linux") || self.preview.is_some() {
            return;
        }
        let ops = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(node) = ops.upgrade() {
                node.refresh_failures().await;
                drop(node);
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
    }
    pub(crate) fn record(&self, action: String, success: bool) {
        let mut lines = self.events.lock().unwrap();
        if lines.len() >= 100 {
            lines.pop_back();
        }
        let t = unix_seconds();
        let state = if success { "完成" } else { "未完成" };
        let line = format!("{} · {action} · {state}", clock(t));
        if self.preview.is_none() {
            eprintln!("Perch · {line}");
        }
        lines.push_front(line);
    }
}

pub fn routes() -> Router<App> {
    Router::new()
        .merge(services::routes())
        .merge(processes::routes())
        .merge(disk::routes())
        .merge(maintenance::routes())
        .merge(network::routes())
}

pub fn tabs(current: &str) -> Markup {
    html! {div.subnav.os-tabs aria-label="系统管理"{
        @for (key,label) in [("","系统信息"),("processes","进程"),("services","服务"),("logs","日志"),("storage","磁盘"),("network","网络")]{
            a.selected[key==current] href=(if key.is_empty(){"/system".to_owned()}else{format!("/system/{key}")}){(label)}
        }
        a href="/files"{"文件"}
        a.selected[current=="panel"] href="/system/panel"{"面板"}
    }}
}
fn view(app: &App, tab: &str, title: &str, content: Markup) -> Response {
    page(
        app.demo(),
        "server",
        title,
        false,
        html! {
            div.row.title{h1{(title)} a.control href="/" {(icon("home"))"主机概览"}}
            (tabs(tab))
            (content)
        },
    )
    .into_response()
}

fn error(app: &App, tab: &str, msg: &str, status: StatusCode) -> Response {
    let mut response = view(
        app,
        tab,
        "操作未完成",
        html! {
            section.panel.narrow{h2{"无法完成请求"}p{(msg)}
             a.more href=(format!("/system/{tab}")){(icon("back"))"返回列表"}}
        },
    );
    *response.status_mut() = status;
    response
}

pub(crate) fn encode(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub(crate) fn pages(base: &str, page: usize, count: usize) -> Markup {
    html! {
        @if count>1 {
            div.row.pager{
                @if page>1 { a.control href=(format!("{base}&page={}",page-1)) {"上一页"} } @else {span{}}
                span.muted{(page)" / "(count)}
                @if page<count {a.control href=(format!("{base}&page={}",page+1)) {"下一页"}} @else {span{}}
            }
        }
    }
}

pub(crate) fn window(page: Option<usize>, len: usize) -> (usize, usize, std::ops::Range<usize>) {
    let count = len.div_ceil(40).max(1);
    let current = page.unwrap_or(1).clamp(1, count);
    (current, count, (current - 1) * 40..len.min(current * 40))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pagination_clamps_untrusted_page_numbers() {
        assert_eq!(window(Some(usize::MAX), 85), (3, 3, 80..85));
        assert_eq!(window(Some(0), 0), (1, 1, 0..0));
        assert_eq!(window(Some(1), 40), (1, 1, 0..40));
    }
}
