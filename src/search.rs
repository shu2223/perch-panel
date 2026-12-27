use crate::{
    App,
    host::Host,
    ui::{icon, page},
};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use maud::{Html, html};
use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
}

const CHARTS: &[(&str, &str, &str)] = &[
    ("cpu", "CPU 使用率", "处理器 占用"),
    ("docker-cpu", "容器 CPU 使用率", "Docker 处理器"),
    ("memory", "内存使用率", "RAM 占用"),
    ("docker-memory", "容器内存", "Docker RAM"),
    ("disk", "磁盘使用率", "系统盘 硬盘 存储 空间 容量"),
    ("io", "磁盘读写", "硬盘 I/O 读取 写入"),
    ("network", "网络流量", "带宽 网速 上传 下载"),
    ("docker-network", "容器网络流量", "Docker 带宽 网速"),
    ("load", "系统负载", "平均负载"),
    ("processes", "活跃进程", "进程列表 PID"),
];

fn matches(terms: &[&str], fields: &[&str]) -> bool {
    let text = fields.join(" ").to_lowercase();
    terms.iter().all(|word| text.contains(word))
}

fn link(url: &str, title: &str, detail: &str) -> Html {
    html! {
        a.item href=(url) {
            div.appname { b { (title) } small { (detail) } }
            (icon("right"))
        }
    }
}

fn local_results(host: &Host, terms: &[&str]) -> Vec<Html> {
    let mut results = Vec::new();
    for (url, title, detail, keywords) in [
        (
            "/",
            host.hostname.as_str(),
            host.os.as_str(),
            "主机概览 服务器 监控 首页 VPS",
        ),
        (
            "/systems",
            "主机列表",
            "查看所有系统",
            "servers systems 服务器",
        ),
        (
            "/system",
            "系统信息",
            "内核、架构与硬件",
            &format!(
                "{} {} {} {}",
                host.os, host.kernel, host.arch, host.cpu_model
            ),
        ),
        (
            "/docker",
            "Docker 容器",
            "应用、镜像、数据卷与网络",
            "服务 容器管理 日志",
        ),
        (
            "/k8s",
            "K8s 工作室",
            "Kubernetes · 工作负载、Pod 日志与服务",
            "容器管理 集群 命名空间 namespace deployment service 扩缩容 重启 副本",
        ),
        (
            "/docker/new",
            "部署应用",
            "从应用库选择模板",
            "应用部署 新建 安装 Nginx Uptime Kuma FreshRSS",
        ),
    ] {
        if matches(terms, &[title, detail, keywords]) {
            results.push(link(url, title, detail));
        }
    }
    if !terms.is_empty() {
        for &(id, title, aliases) in CHARTS {
            if matches(terms, &[id, title, aliases, "图表"]) {
                results.push(link(&format!("/#{id}"), title, "主机概览 · 图表"));
            }
        }
    }
    results
}

pub async fn search(State(app): State<App>, Query(query): Query<SearchQuery>) -> Response {
    let q = query.q.trim();
    if q.chars().count() > 64 {
        return page(app.demo(), "search", "搜索", false, html! {
            section.panel { h2 { "搜索内容过长" } p.muted { "请将关键词缩短至 64 个字符以内。" } }
        }).into_response();
    }
    let normalized = q.to_lowercase();
    let terms: Vec<_> = normalized.split_whitespace().collect();
    // Release the sampler's read lock before awaiting the local Docker API.
    let mut results = local_results(&app.node.reading.read().unwrap().host, &terms);
    let mut notice = None;
    if !terms.is_empty() {
        match tokio::time::timeout(Duration::from_secs(2), app.snapshot()).await {
            Ok(Ok(snapshot)) => {
                for s in snapshot.services {
                    if s.id.len() == 64
                        && s.id.bytes().all(|b| b.is_ascii_hexdigit())
                        && matches(
                            &terms,
                            &[
                                "Docker 容器 应用",
                                &s.name,
                                &s.image,
                                &s.id,
                                s.project.as_deref().unwrap_or(""),
                            ],
                        )
                    {
                        results.push(link(
                            &format!("/docker/c/{}", s.id),
                            &s.name,
                            &format!("容器 · {}", s.image),
                        ));
                    }
                }
            }
            Ok(Err(_)) => notice = Some("无法读取 Docker，未搜索容器。"),
            Err(_) => notice = Some("Docker 响应超时，未搜索容器。"),
        }
    }
    page(
        app.demo(),
        "search",
        "搜索",
        false,
        html! {
            div.row.title {
                h1 { @if terms.is_empty() { "常用入口" } @else { "搜索结果" } }
                a.control href="/" { "返回概览" }
            }
            form.mobile-query action="/search" role="search" {
                input type="search" name="q" value=(q) placeholder="搜索主机、指标和容器" maxlength="64" aria-label="搜索主机、指标和容器";
                button.control {"搜索"}
            }
            section.panel.catalog {
                @if !terms.is_empty() { p.muted.appname { "“" (q) "” · " (results.len()) " 项结果" } }
                @if results.is_empty() { p { "没有匹配的结果，试试主机名、内存或应用名称。" } }
                @for entry in results { (entry) }
            }
            @if let Some(message) = notice { p.muted { (message) } }
        },
    )
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_links_and_chart_search() {
        let h = Host {
            hostname: "Ubuntu-SG".into(),
            ..Default::default()
        };
        assert_eq!(local_results(&h, &[]).len(), 6);
        let first = |terms: &[&str]| {
            local_results(&h, terms)
                .into_iter()
                .next()
                .unwrap()
                .into_string()
        };
        assert!(first(&["ubuntu-sg"]).contains("Ubuntu-SG"));
        assert!(first(&["docker", "内存"]).contains("/#docker-memory"));
        assert!(first(&["应用部署"]).contains("/docker/new"));
        assert!(first(&["kubernetes"]).contains("/k8s"));
    }
}
