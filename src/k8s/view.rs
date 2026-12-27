use super::{
    Change, Deployment, LIST_LIMIT, Listing, MAX_REPLICAS, Overview, Pod, Preview, Result, Service,
};
use crate::ui::{icon, pair};
use maud::{Html as Markup, html};

pub(super) fn url(ns: &str) -> String {
    format!("/k8s?ns={ns}")
}

pub(super) fn setup() -> Markup {
    html! {
        section.panel.narrow.kstudio {
            h1 { "K8s 工作室" }
            p { "连接已有的 Kubernetes 集群后，就能按命名空间查看工作负载、Pod 日志和服务，调整副本数或重启工作负载。" }
            h2 { "在服务器上选择一种连接方式" }
            p { "将 " code { "PERCH_KUBECONFIG" } " 设为可信配置文件的路径，面板使用其中的当前上下文。请使用 HTTPS 和有效证书。" }
            p { "如果面板在 Pod 内运行，可改设 " code { "PERCH_K8S_IN_CLUSTER=1" } "，使用 Pod 的服务账号。" }
            p.muted { "设置后重启 Perch。建议先授予指定命名空间的只读权限。面板无需安装 Docker 或 kubectl。" }
            a.control href="/" { (icon("back")) "返回主机概览" }
        }
    }
}

fn switcher(ns: &str, namespaces: &Result<Listing<String>>) -> Markup {
    html! {
        form.k-switch action="/k8s" {
            label for="ns" { "命名空间" }
            @if let Ok(list) = namespaces && !list.truncated && !list.items.is_empty() {
                select id="ns" name="ns" {
                    @if !list.items.iter().any(|s| s == ns) { option selected { (ns) } }
                    @for name in &list.items { option selected[name==ns] { (name) } }
                }
            } @else {
                input id="ns" name="ns" value=(ns) list="ns-list" required maxlength="63";
                @if let Ok(list) = namespaces {
                    datalist id="ns-list" { @for name in &list.items { option value=(name) {} } }
                }
            }
            button.control { "切换" }
            a.control.square href=(url(ns)) aria-label="刷新当前命名空间" title="刷新当前命名空间" { (icon("refresh")) }
        }
    }
}

pub(super) fn overview(
    context: &str,
    ns: &str,
    data: &Overview,
    submitted: Option<&str>,
) -> Markup {
    html! {
        div.kstudio {
            section.panel.k-head {
                div.k-id {
                    span.k-mark { (icon("k8s")) }
                    div {
                        h1 { "K8s 工作室" }
                        span.muted { "上下文 · " (context) }
                    }
                }
                (switcher(ns, &data.namespaces))
            }
            @if let Err(e) = data.namespaces {
                p.muted { "无法列出命名空间，可直接输入名称。" (e.1) }
            }
            @if let Some(name) = submitted {
                div.hint role="status" {
                    (icon("refresh")) "已提交 " (ns) "/" (name) " 的变更。请刷新查看副本和 Pod 的最新状态。"
                }
            }
            (section("deployments", "工作负载", "Deployment", &data.deployments,
                &["名称", "就绪 / 目标", "容器镜像", "调整副本数", "重启"], |d| deployment(ns,d)))
            (section("pods", "实例", "Pod", &data.pods,
                &["名称", "状态", "就绪容器", "重启次数", "节点", "容器日志"], |p| pod(ns,p)))
            (section("services", "服务", "Service", &data.services,
                &["名称", "类型", "集群 IP / 域名", "服务端口", "外部地址"], service))
        }
    }
}

fn section<T>(
    id: &str,
    title: &str,
    kind: &str,
    data: &Result<Listing<T>>,
    columns: &[&str],
    row: impl Fn(&T) -> Markup,
) -> Markup {
    html! {
        section.panel.k-section id=(id) {
            h2 { (title) span { (kind) @if let Ok(list) = data { " · " (list.items.len()) @if list.truncated { "+" } } } }
            @match data {
                Err(err) => div.warn { (icon("alert")) (err.1) },
                Ok(list) if list.items.is_empty() => p.muted { "当前命名空间没有 " (kind) "。" },
                Ok(list) => {
                    div.k-table {
                        div.k-row.k-keys { @for key in columns { span { (key) } } }
                        @for item in &list.items { div.k-row { (row(item)) } }
                    }
                    @if list.truncated { p.muted { "仅显示前 " (LIST_LIMIT) " 项。" } }
                },
            }
        }
    }
}

fn deployment(ns: &str, d: &Deployment) -> Markup {
    let name = d.metadata.name.as_deref().unwrap_or("—");
    let version = d.metadata.resource_version.as_deref().unwrap_or_default();
    let spec = d.spec.as_ref();
    let desired = spec.and_then(|s| s.replicas).unwrap_or(1);
    let ready = d
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or_default();
    let paused = spec.is_some_and(|s| s.paused == Some(true));
    let disabled = version.is_empty() || spec.is_none() || d.metadata.deletion_timestamp.is_some();
    let path = format!("/k8s/{ns}/deployments/{name}/preview");
    let outdated = d.status.as_ref().is_none_or(|s| {
        s.updated_replicas.unwrap_or_default() != desired
            || s.replicas.unwrap_or_default() != desired
            || d.metadata.generation > s.observed_generation
    });
    html! {
        div { b { (name) } @if paused { small { "已暂停" } } @else if disabled { small { "不可操作" } } }
        div data-label="就绪 / 目标" {
            span.status.idle[desired==0 || paused].caution[ready!=desired || outdated] {
                i{} (ready) " / " (desired)
                @if outdated && !paused && !disabled { " · 更新中" }
            }
        }
        div.k-images data-label="容器镜像" {
            @if let Some(pod) = spec.and_then(|s|s.template.spec.as_ref()) {
                @for c in &pod.containers {
                    span title=(&c.name) { (c.image.as_deref().unwrap_or("—")) }
                }
            }
        }
        div data-label="调整副本数" {
            form.k-scale action=(&path) method="post" {
                input type="hidden" name="version" value=(version);
                input type="number" name="replicas" aria-label=(format!("{name} 目标副本数")) min="0" max=(MAX_REPLICAS) value=(desired) required disabled[disabled];
                button.control type="submit" name="op" value="scale" disabled[disabled] title="预览副本数变更" { "扩缩容" }
            }
        }
        div data-label="重启" {
            form action=(&path) method="post" {
                input type="hidden" name="version" value=(version);
                button.control type="submit" name="op" value="restart" disabled[disabled || paused || desired == 0] title=(format!("预览重启 {name}")) {
                    (icon("refresh")) "重启"
                }
            }
        }
    }
}

fn pod_state(p: &Pod) -> (&str, bool) {
    if p.metadata.deletion_timestamp.is_some() {
        return ("终止中", false);
    }
    let Some(status) = &p.status else {
        return ("未知", false);
    };
    let phase = status.phase.as_deref().unwrap_or("Unknown");
    if phase == "Succeeded" {
        return ("已完成", true);
    }
    let waiting = status
        .init_container_statuses
        .iter()
        .chain(&status.container_statuses)
        .flatten()
        .filter_map(|s| s.state.as_ref()?.waiting.as_ref()?.reason.as_deref())
        .next();
    if let Some(reason) = waiting.or(status.reason.as_deref()) {
        return (reason, false);
    }
    let ready = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True");
    match phase {
        "Running" if ready => ("已就绪", true),
        "Running" => ("未就绪", false),
        "Pending" => ("等待中", false),
        "Failed" => ("失败", false),
        _ => ("未知", false),
    }
}

fn pod(ns: &str, p: &Pod) -> Markup {
    let name = p.metadata.name.as_deref().unwrap_or("—");
    let spec = p.spec.as_ref();
    let (state, good) = pod_state(p);
    let status = p.status.as_ref();
    let containers = status
        .and_then(|s| s.container_statuses.as_deref())
        .unwrap_or_default();
    let ready = containers.iter().filter(|c| c.ready).count();
    let total = spec.map_or(0, |s| s.containers.len());
    let restarts: i64 = containers
        .iter()
        .chain(
            status
                .and_then(|s| s.init_container_statuses.as_deref())
                .unwrap_or_default(),
        )
        .map(|c| i64::from(c.restart_count))
        .sum();
    html! {
        div { b { (name) } }
        div data-label="状态" { span.status.caution[!good] { i{} (state) } }
        div data-label="就绪容器" { (ready) " / " (total) }
        div data-label="重启次数" { (restarts) }
        div data-label="节点" { (spec.and_then(|s|s.node_name.as_deref()).unwrap_or("—")) }
        div data-label="容器日志" {
            div.k-links {
                @if let Some(spec) = spec {
                    @for c in spec.containers.iter().chain(spec.init_containers.iter().flatten()) {
                        a href=(format!("/k8s/{ns}/pods/{name}/logs/{}",c.name)) title=(format!("查看 {name} · {} 日志",c.name)) {
                            (icon("list")) (&c.name)
                        }
                    }
                }
            }
        }
    }
}

fn service(s: &Service) -> Markup {
    let spec = s.spec.as_ref();
    let external = s
        .status
        .as_ref()
        .and_then(|s| s.load_balancer.as_ref())
        .and_then(|lb| lb.ingress.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ip.as_ref().or(entry.hostname.as_ref()))
        .chain(
            spec.and_then(|s| s.external_ips.as_ref())
                .into_iter()
                .flatten(),
        )
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    html! {
        div { b { (s.metadata.name.as_deref().unwrap_or("—")) } }
        div data-label="类型" { (spec.and_then(|s|s.type_.as_deref()).unwrap_or("—")) }
        div data-label="集群 IP / 域名" { (spec.and_then(|s|s.external_name.as_ref().or(s.cluster_ip.as_ref())).map_or("—", String::as_str)) }
        div data-label="服务端口" {
            @for port in spec.and_then(|s|s.ports.as_ref()).into_iter().flatten() {
                span { (port.port) @if let Some(node_port) = port.node_port { ":" (node_port) } "/" (port.protocol.as_deref().unwrap_or("TCP")) " " }
            }
        }
        div data-label="外部地址" { @if external.is_empty() { "—" } @else { (external) } }
    }
}

pub(super) fn logs(context: &str, ns: &str, pod: &str, container: &str, text: &str) -> Markup {
    html! {
        a.back href=(format!("{}#pods",url(ns))) { (icon("back")) "返回 Pod 列表" }
        section.panel.kstudio {
            div.row.title {
                h1 { "容器日志 · " (container) }
                a.control href=(format!("/k8s/{ns}/pods/{pod}/logs/{container}")) { (icon("refresh")) "刷新" }
            }
            p.muted { (context) " / " (ns) " / " (pod) }
            @if text.is_empty() { p { "暂时没有日志。" } } @else { pre { (text) } }
            p.muted { "最近 100 行，最多 64 KiB。日志可能包含敏感信息。" }
        }
    }
}

pub(super) fn preview(context: &str, p: &Preview, d: &Deployment) -> Markup {
    let spec = d.spec.as_ref().expect("validated deployment");
    let strategy = spec
        .strategy
        .as_ref()
        .and_then(|s| s.type_.as_deref())
        .unwrap_or("RollingUpdate");
    let current = spec.replicas.unwrap_or(1);
    let title = match p.change {
        Change::Restart => "确认重启",
        Change::Scale(_) => "确认扩缩容",
    };
    html! {
        section.panel.narrow.kstudio {
            h1 { (title) }
            dl {
                (pair("集群上下文",context))
                (pair("命名空间",&p.ns))
                (pair("Deployment",&p.name))
                @match p.change {
                    Change::Scale(n) => (pair("目标副本数",format!("{current} → {n}"))),
                    Change::Restart => {
                        (pair("副本数", current))
                        (pair("更新策略", strategy))
                    },
                }
            }
            @match p.change {
                Change::Scale(0) => div.warn { (icon("alert")) "缩容到零将停止所有副本，依赖这些 Pod 的服务可能中断。" },
                Change::Scale(n) if n < current => p { "缩容会终止部分 Pod。请检查正在执行的任务。" },
                Change::Scale(_) => p { "新增副本会占用集群资源，自动扩缩容策略可能再次调整数量。" },
                Change::Restart if strategy == "Recreate" => div.warn { (icon("alert")) "当前策略会先停止旧 Pod，再创建新 Pod。服务可能中断。" },
                Change::Restart => p { "将更新 Pod 模板的重启时间，按当前策略滚动替换 Pod。请确认可用副本足够。" },
            }
            p.muted { "本次确认 5 分钟内有效。资源发生变化后须重新预览。" }
            form.buttons method="post" action="/k8s/confirm" {
                input type="hidden" name="ticket" value=(&p.ticket);
                button.primary type="submit" name="confirm" value="yes" { (title) }
                a.control href=(url(&p.ns)) { "取消" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k8s::{Error, demo::Demo};
    use axum::http::StatusCode;

    #[test]
    fn limited_role_can_enter_namespace_and_read_permitted_sections() {
        let d = Demo::default();
        let denied = Error(StatusCode::FORBIDDEN, "权限不足");
        let data = Overview {
            namespaces: Err(denied),
            deployments: d.deployments("default"),
            pods: d.pods("default"),
            services: Err(denied),
        };
        let page = overview("<untrusted>", "default", &data, None).into_string();
        assert!(page.contains("&lt;untrusted&gt;") && page.contains("input id=\"ns\""));
        assert!(page.contains("权限不足") && page.contains("CrashLoopBackOff"));
        assert!(!page.contains("当前命名空间没有 Service"));
        let log = logs("local", "test", "pod", "app", "<script>alert(1)</script>").into_string();
        assert!(log.contains("&lt;script&gt;") && !log.contains("<script>"));
    }
}
