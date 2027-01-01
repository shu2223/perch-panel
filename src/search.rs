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
        a.item href=(crate::navigation::from_search(url)) {
            div.appname { b { (title) } small { (detail) } }
            (icon("right"))
        }
    }
}

pub(crate) type Shortcut<'a> = (&'static str, &'a str, &'a str, &'static str);

pub(crate) struct Group<'a> {
    pub(crate) title: &'static str,
    pub(crate) entries: Vec<Shortcut<'a>>,
}

pub(crate) fn groups(host: Option<&Host>) -> [Group<'_>; 4] {
    let mut groups = [
        Group {
            title: "主机与面板",
            entries: vec![
                (
                    "/",
                    host.map_or("主机概览", |h| h.hostname.as_str()),
                    host.map_or("", |h| h.os.as_str()),
                    "主机概览 服务器 监控 首页 VPS",
                ),
                (
                    "/systems",
                    "资源明细",
                    "主机与容器的实时用量",
                    "servers systems 服务器",
                ),
                ("/system", "系统信息", "内核、架构与硬件", "系统管理"),
                (
                    "/system/panel",
                    "面板管理",
                    "自启检查、升级与回退",
                    "首次使用 设置 更新 升级面板 工作目录 备份库 安装检查 开机自启 重启 自动启动 退出 SSH 常驻 linger",
                ),
                (
                    "/system/access",
                    "登录与安全",
                    "管理员账号、密码、登录记录、会话与访问密钥",
                    "安全 管理员 访问记录 浏览器 登出 退出 令牌 更换密钥",
                ),
            ],
        },
        Group {
            title: "运行与排查",
            entries: vec![
                (
                    "/system/services",
                    "系统服务",
                    "查失败原因、重启与自启",
                    "服务管理 systemd 网站打不开 服务故障",
                ),
                (
                    "/system/logs",
                    "系统日志",
                    "按时间或服务查找、下载日志",
                    "journalctl 错误 告警 审计 日志中心",
                ),
                (
                    "/system/processes",
                    "进程管理",
                    "按 CPU、内存或 PID 查找进程",
                    "任务 排序 process 卡顿 占用高 进程趋势 进程记录 CPU 峰值 内存峰值",
                ),
                (
                    "/system/network",
                    "网络与端口",
                    "查看监听地址、进程和流量",
                    "端口占用 访问范围 TCP UDP IPv4 IPv6 Docker 带宽 网卡",
                ),
                (
                    crate::vpn::PATH,
                    "AeroP 3.1 节点",
                    "部署 VPN 网关，生成二维码和客户端配置包",
                    "VPN AeroP P3.1 隧道 二维码 节点",
                ),
                (
                    "/notifications",
                    "消息通知",
                    "设置告警值、查看故障与恢复",
                    "Webhook 推送 通知中心 阈值 资源告警 CPU 内存 系统盘",
                ),
            ],
        },
        Group {
            title: "网站与应用",
            entries: vec![
                (
                    "/docker/new",
                    "部署应用",
                    "从应用库选择模板",
                    "应用部署 新建 安装 应用商店 Nginx Uptime Kuma FreshRSS",
                ),
                (
                    "/sites",
                    "网站管理",
                    "绑定域名、反向代理与 HTTPS",
                    "域名 证书 TLS 证书检查 证书到期 网站打不开 Caddy 站点 访问限制 IP 来源",
                ),
                (
                    "/docker",
                    "Docker 容器",
                    "应用、镜像、数据卷与网络",
                    "Docker 资源 服务 容器管理 日志 资源引用 无引用 未引用 未使用镜像",
                ),
                (
                    "/k8s",
                    "K8s 工作室",
                    "Kubernetes 节点、用量与部署",
                    "容器管理 多集群 切换 节点 调度 资源监控 CPU 内存 用量 日志 工作负载 YAML 部署 metrics node 命名空间 namespace deployment pod service 扩缩容 重启 副本",
                ),
                (
                    "/docker?tab=compose",
                    "Compose 项目",
                    "核对配置差异、整组启停容器",
                    "服务组 stack YAML YML JSON 比较配置 预览变更 应用栈",
                ),
                (
                    "/docker/jobs",
                    "任务记录",
                    "部署进度与检查结果",
                    "应用 后台 下载 升级",
                ),
            ],
        },
        Group {
            title: "存储与维护",
            entries: vec![
                (
                    "/files",
                    "文件管理",
                    "上传、下载、编辑与版本恢复",
                    "压缩 解压 权限 ZIP 文件夹 历史 对比 清理旧版",
                ),
                (
                    "/backups",
                    "备份恢复",
                    "导入副本、恢复与定时计划",
                    "文件备份 定时恢复 ZIP 备份库 校验 SHA-256 误删",
                ),
                (
                    "/docker/backups",
                    "应用卷备份",
                    "备份已停应用、恢复到新实例",
                    "Docker 模板 数据卷 TAR 恢复 新容器",
                ),
                (
                    "/system/storage",
                    "磁盘分析",
                    "查看分区和目录占用",
                    "存储 挂载点 空间不足 硬盘满了 磁盘满了",
                ),
                (
                    "/system/maintenance",
                    "系统维护",
                    "重启提示、更新与清理预览",
                    "Ubuntu APT 软件源 索引 版本 空间 状态 检查更新 软件包",
                ),
            ],
        },
    ];
    groups[0].entries.push((
        "/system/services/history",
        "故障历史",
        "复查已处理的系统服务故障",
        "系统服务失败 归档 已忽略 日志 清除",
    ));
    if crate::fleet_demo::center() {
        groups[0].entries.push((
            "/center/access",
            "管理中心主机权限",
            "查看当前身份并调整权限",
            "提权 降权 root 只读 标准 完全权限 管理权限 授权",
        ));
    }
    if crate::fleet::managed() && crate::fleet_demo::center() {
        groups[0].entries.push((
            "/fleet/updates",
            "更新中心",
            "检查管理中心和 Agent 版本",
            "一键升级 面板更新 回退 定时升级",
        ));
    }
    groups
}

fn search_start() -> Html {
    html! {
        div.row.title { h1 { "搜索" } }
        (query_box(""))
        div.suggestions { "常用搜索"
            @for q in ["网站打不开","内存不够","怎么备份","安装应用",if crate::fleet_demo::center(){"接管检查"}else{"Agent 状态"}] {
                a href=(format!("/search?q={}",crate::ops::encode(q))){(q)}
            }
        }
        p.muted{"可以输入功能、指标、进程名、PID、容器名或故障现象。"}
    }
}

fn query_box(q: &str) -> Html {
    html! {
        form.directory-query action="/search" role="search" {
            input type="search" name="q" value=(q) placeholder="搜索功能、指标、进程或容器" maxlength="64" aria-label="搜索功能、指标、进程或容器";
            button.control { (icon("search")) "搜索" }
        }
    }
}

fn local_results(host: &Host, terms: &[&str]) -> Vec<Html> {
    let mut results = Vec::new();
    let hardware = format!(
        "{} {} {} {}",
        host.os, host.kernel, host.arch, host.cpu_model
    );
    for group in groups(Some(host)) {
        for (url, title, detail, keywords) in group.entries {
            let extra = if url == "/system" {
                hardware.as_str()
            } else {
                ""
            };
            if !crate::fleet_demo::center() && matches!(url, "/system/panel" | "/system/access") {
                continue;
            }
            if matches(
                terms,
                &[
                    title,
                    detail,
                    keywords,
                    extra,
                    group.title,
                    crate::navigation::module_label(url),
                ],
            ) {
                results.push(link(url, title, detail));
            }
        }
    }
    if !terms.is_empty() {
        if matches(
            terms,
            &[
                crate::navigation::module_label("/system/checks"),
                if crate::fleet_demo::center() {
                    "接管检查"
                } else {
                    "Agent 状态"
                },
                "首次使用 初始化 状态 检查 配置 主机体检 VPS 缺少权限",
            ],
        ) {
            results.push(link(
                "/system/checks",
                if crate::fleet_demo::center() {
                    "接管检查"
                } else {
                    "Agent 状态"
                },
                if crate::fleet_demo::center() {
                    "核对本机状态、权限与待配置项"
                } else {
                    "查看当前主机的连接身份"
                },
            ));
        }
        if matches(
            terms,
            &[
                "服务检查",
                "本机 HTTP 可用性 定时检查 接口异常 服务告警 网页 503 网站打不开",
            ],
        ) {
            results.push(link(
                "/system/availability",
                "服务检查",
                "本机 HTTP 响应与异常提醒",
            ));
        }
        for &(id, title, aliases) in CHARTS {
            if matches(terms, &[id, title, aliases, "图表"]) {
                results.push(link(&format!("/#{id}"), title, "主机概览 · 图表"));
            }
        }
    }
    results
}

// Use exactly the same name and PID filter as the full process list. Avoid
// collecting an entire process list or exposing a command line in the results.
fn process_results(host: &Host, term: &str, stopped: bool) -> Vec<Html> {
    const LIMIT: usize = 12;
    let mut results = Vec::new();
    for process in &host.processes {
        if process.pid == 0 || (stopped && process.name == "demo-worker") || !process.matches(term)
        {
            continue;
        }
        if results.len() == LIMIT {
            results.push(link(
                &format!("/system/processes?q={}", crate::ops::encode(term)),
                "查看全部匹配进程",
                "这里只显示前 12 个进程",
            ));
            break;
        }
        results.push(link(
            &format!("/system/processes/{}", process.pid),
            &process.name,
            &format!(
                "进程 · PID {} · 内存 {}",
                process.pid,
                crate::ui::size(process.memory)
            ),
        ));
    }
    results
}

pub async fn search(State(app): State<App>, Query(query): Query<SearchQuery>) -> Response {
    let q = query.q.trim();
    if q.chars().count() > 64 {
        return page(app.demo(), "search", "搜索", false, html! {
            section.panel { h2 { "搜索内容过长" } p.muted { "请将关键词缩短至 64 个字符以内。" } a.control href="/search" { "重新搜索" } }
        }).into_response();
    }
    if q.is_empty() {
        return page(app.demo(), "search", "搜索", false, search_start()).into_response();
    }
    let normalized = q.to_lowercase();
    let intent = [
        ("网站打不开", "网站打不开"),
        ("网页打不开", "网站打不开"),
        ("网站无法访问", "网站打不开"),
        ("内存不够", "进程管理"),
        ("谁占用了内存", "进程管理"),
        ("服务器很慢", "进程管理"),
        ("怎么备份", "备份恢复"),
        ("如何备份", "备份恢复"),
        ("安装软件", "部署应用"),
        ("安装应用", "部署应用"),
        ("搭建网站", "部署应用"),
        ("磁盘满了", "磁盘分析"),
    ]
    .into_iter()
    .find_map(|(phrase, target)| normalized.contains(phrase).then_some(target));
    let terms: Vec<_> = normalized.split_whitespace().collect();
    // Release the sampler's read lock before awaiting the local Docker API.
    let stopped = app.node.ops.demo_worker_stopped();
    let (mut results, processes, stale) = {
        let sample = app.node.reading.read().unwrap();
        let stale = !app.demo() && sample.sampled.elapsed() > Duration::from_secs(10);
        let processes = if stale {
            Vec::new()
        } else {
            process_results(&sample.host, &normalized, stopped)
        };
        let inputs = [intent.unwrap_or_default()];
        let lookup = if intent.is_some() {
            &inputs[..]
        } else {
            &terms[..]
        };
        (local_results(&sample.host, lookup), processes, stale)
    };
    let mut notice = None;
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
    results.extend(processes);
    page(
        app.demo(),
        "search",
        "搜索结果",
        false,
        html! {
            div.row.title {
                h1 { "搜索结果" }

            }
            (query_box(q))
            @if results.is_empty(){
                div.suggestions { "常用搜索"
                    @for example in ["网站打不开","内存不够","怎么备份","安装应用"] {
                        a href=(format!("/search?q={}",crate::ops::encode(example))){(example)}
                    }
                }
            }
            @if intent == Some("网站打不开"){
                p.search-advice{"先检查网站对应的服务有没有启动。服务运行正常时，再核对网站配置和外部访问。"}
            }
            section.panel.catalog {
                p.muted.appname { "“" (q) "” · " (results.len()) " 个入口" }
                @if results.is_empty() { p { "没有匹配的结果，试试主机名、内存、进程名或应用名称。" } }
                @for entry in results { (entry) }
            }
            @if stale { p.muted { "主机采样已过期，未搜索进程。" } }
            @if let Some(message) = notice { p.muted { (message) } }
        },
    )
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_is_unique_and_searchable() {
        let host = crate::demo::host(3);
        let mut urls = std::collections::HashSet::new();
        for group in groups(Some(&host)) {
            for (url, title, _, _) in group.entries {
                assert!(url.starts_with('/') && !url.starts_with("//") && urls.insert(url));
                assert!(
                    local_results(&host, &[&title.to_lowercase()])
                        .into_iter()
                        .any(|entry| entry.into_string().contains(&format!("href=\"{url}\"")))
                );
            }
        }
        assert_eq!(urls.len(), 24);
        assert!(urls.contains(crate::vpn::PATH));
        assert!(urls.contains("/center/access") && urls.contains("/system/services/history"));
        let results = local_results(&host, &["网站打不开"])
            .into_iter()
            .map(|m| m.into_string())
            .collect::<Vec<_>>();
        for href in ["/system/services", "/system/availability", "/sites"] {
            assert_eq!(
                results
                    .iter()
                    .filter(|r| r.contains(&format!("href=\"{href}\"")))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn process_lookup_is_bounded_escaped_and_links_to_the_full_list() {
        let mut host = crate::demo::host(1);
        assert!(process_results(&host, "315", false).is_empty());
        assert!(process_results(&host, "3155", true).is_empty());
        assert!(
            process_results(&host, "worker", false)
                .remove(0)
                .into_string()
                .contains("/system/processes/3155")
        );
        host.processes = (1..=20)
            .map(|pid| crate::host::Process {
                pid,
                name: "A&B<script>".into(),
                ..Default::default()
            })
            .collect();
        let mut rows = process_results(&host, "a&b", false);
        assert_eq!(rows.len(), 13);
        assert!(
            rows.pop()
                .unwrap()
                .into_string()
                .contains("/system/processes?q=a%26b")
        );
        assert!(
            rows.into_iter()
                .all(|row| row.into_string().contains("A&amp;B&lt;script&gt;"))
        );
    }

    #[test]
    fn quick_links_and_chart_search() {
        let h = Host {
            hostname: "Ubuntu-SG".into(),
            ..Default::default()
        };
        assert_eq!(local_results(&h, &[]).len(), 24);
        assert!(
            local_results(&h, &["systemd"])
                .remove(0)
                .into_string()
                .contains("/system/services")
        );
        let first = |terms: &[&str]| {
            local_results(&h, terms)
                .into_iter()
                .next()
                .unwrap()
                .into_string()
        };
        assert!(first(&["系统维护"]).contains("/system/maintenance"));
        assert!(first(&["p3.1"]).contains(crate::vpn::PATH));
        assert!(first(&["提权"]).contains("/center/access"));
        assert!(first(&["归档"]).contains("/system/services/history"));
        assert!(first(&["登录与安全"]).contains("/system/access"));
        assert!(first(&["ubuntu-sg"]).contains("Ubuntu-SG"));
        assert!(first(&["docker", "内存"]).contains("/#docker-memory"));
        assert!(first(&["kubernetes"]).contains("/k8s"));
        assert!(first(&["应用部署"]).contains("/docker/new"));
    }
}
