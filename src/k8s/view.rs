use super::{
    Change, Deployment, Filter, LIST_LIMIT, Listing, MAX_REPLICAS, Overview, Pod, Preview, Result,
    Service,
};
use crate::ui::{icon, pair};
use maud::{Html as Markup, html};

pub(super) fn url(ns: &str) -> String {
    format!("/k8s?ns={ns}")
}

pub(super) fn link(mut path: String, cluster: Option<&str>) -> String {
    if let Some(name) = cluster {
        path.push(if path.contains('?') { '&' } else { '?' });
        path.push_str(
            &form_urlencoded::Serializer::new(String::new())
                .append_pair("cluster", name)
                .finish(),
        );
    }
    path
}

pub(super) fn buttons(p: &Preview, title: &str, back: String) -> Markup {
    html! {
        p.muted { "本次确认 5 分钟内有效。资源发生变化后须重新预览。" }
        form.buttons method="post" action="/k8s/confirm" {
            input type="hidden" name="ticket" value=(&p.ticket);
            button.primary type="submit" name="confirm" value="yes" { (title) }
            a.control href=(link(back,Some(&p.cluster))) { "取消" }
        }
    }
}

pub(super) fn setup() -> Markup {
    html! {
        section.panel.narrow.kstudio {
            h1 { "K8s 工作室" }
            p { "连接已有的 Kubernetes 集群后，就能按命名空间查看工作负载、Pod 日志和服务，调整副本数或重启工作负载。" }
            h2 { "在服务器上选择一种连接方式" }
            p { "将 " code { "PERCH_KUBECONFIG" } " 设为可信配置文件的路径，默认使用当前上下文。通过 PERCH_K8S_CONTEXTS 可额外启用其他上下文（英文逗号分隔）。请使用 HTTPS 和有效证书。" }
            p { "如果面板在 Pod 内运行，可改设 " code { "PERCH_K8S_IN_CLUSTER=1" } "，使用 Pod 的服务账号。" }
            p.muted { "设置后重启 Perch。建议先授予指定命名空间的只读权限。面板无需安装 Docker 或 kubectl。" }
            a.control href="/" { (icon("back")) "返回主机概览" }
        }
    }
}

fn switcher(
    context: &str,
    ns: &str,
    namespaces: &Result<Listing<String>>,
    refresh: &str,
) -> Markup {
    html! {
        form.k-switch action="/k8s" {
            input type="hidden" name="cluster" value=(context);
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
            a.control.square href=(refresh) aria-label="刷新当前命名空间" title="刷新当前命名空间" { (icon("refresh")) }
        }
    }
}

impl Filter {
    fn url(&self, ns: &str) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("ns", ns);
        if !self.q.trim().is_empty() {
            query.append_pair("q", self.q.trim());
        }
        if self.attention {
            query.append_pair("attention", "true");
        }
        format!("/k8s?{}", query.finish())
    }

    fn apply(&self, data: &mut Overview) {
        let term = self.q.trim().to_lowercase();
        let matches = |s: &str| s.to_lowercase().contains(&term);
        let workload = |name: Option<&str>, spec: Option<&k8s_openapi::api::core::v1::PodSpec>| {
            term.is_empty()
                || name.is_some_and(matches)
                || spec.is_some_and(|s| {
                    s.containers
                        .iter()
                        .chain(s.init_containers.iter().flatten())
                        .any(|c| matches(&c.name) || c.image.as_deref().is_some_and(matches))
                })
        };
        if let Ok(list) = &mut data.deployments {
            list.items.retain(|d| {
                let (state, attention) = deployment_state(d);
                (!self.attention || attention)
                    && (matches(state)
                        || workload(
                            d.metadata.name.as_deref(),
                            d.spec.as_ref().and_then(|s| s.template.spec.as_ref()),
                        ))
            });
        }
        if let Ok(list) = &mut data.pods {
            list.items.retain(|p| {
                let (state, good) = pod_state(p);
                (!self.attention || !good)
                    && (matches(state)
                        || workload(p.metadata.name.as_deref(), p.spec.as_ref())
                        || p.spec
                            .as_ref()
                            .and_then(|s| s.node_name.as_deref())
                            .is_some_and(matches))
            });
        }
        if let Ok(list) = &mut data.services {
            list.items
                .retain(|s| s.metadata.name.as_deref().is_some_and(matches));
        }
    }
}

pub(super) fn overview(
    context: &str,
    ns: &str,
    mut data: Overview,
    filter: &Filter,
    submitted: Option<&str>,
    contexts: &[&str],
) -> Markup {
    let filtered = filter.attention || !filter.q.trim().is_empty();
    if filtered {
        filter.apply(&mut data);
    }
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
                @if contexts.len()>1 {
                    form.k-switch action="/k8s" {
                        label for="cluster" { "集群" }
                        select id="cluster" name="cluster" { @for c in contexts { option selected[*c==context] value=(c) { (c) } } }
                        button.control { "切换集群" }
                    }
                }
                (switcher(context,ns, &data.namespaces, &link(filter.url(ns),Some(context))))
            }
            @if let Err(e) = data.namespaces {
                p.muted { "无法列出命名空间，可直接输入名称。" (e.1) }
            }
            @if let Some(name) = submitted {
                div.hint role="status" {
                    (icon("refresh")) "已提交 " (ns) "/" (name) " 的变更。请刷新核对资源和就绪状态。"
                }
            }
            nav.k-tabs aria-label="集群管理" {
                a.active href=(link(url(ns),Some(context))) { (icon("k8s")) "工作负载" }
                a href=(link(format!("/k8s/{ns}/resources"), Some(context))) { (icon("server")) "节点与用量" }
                a href=(link(format!("/k8s/{ns}/yaml"), Some(context))) { (icon("file")) "YAML 部署" }
            }
            div.k-toolbar {
                form action="/k8s" role="search" {
                    input type="hidden" name="cluster" value=(context);
                    input type="hidden" name="ns" value=(ns);
                    input type="search" name="q" placeholder="名称、镜像、节点或状态" aria-label="筛选集群资源" maxlength="64" value=(filter.q.trim());
                    label.tick { input type="checkbox" name="attention" value="true" checked[filter.attention]; "只看需关注的工作负载和 Pod" }
                    button.control { (icon("search")) "筛选" }
                    @if filtered { a.control href=(link(url(ns),Some(context))) { "清除" } }
                }
                a.more href="/system/logs?source=panel&q=K8s" { (icon("history")) "操作记录" }
            }
            (section("deployments", "工作负载", "Deployment", &data.deployments, filtered,
                &["名称", "就绪 / 目标", "容器镜像", "调整副本数", "重启"], |d| deployment(context,ns,d)))
            (section("pods", "实例", "Pod", &data.pods, filtered,
                &["名称", "状态", "就绪容器", "重启次数", "节点", "容器日志"], |p| pod(context,ns,p)))
            @if !filter.attention {
                (section("services", "服务", "Service", &data.services, filtered,
                    &["名称", "类型", "集群 IP / 域名", "服务端口", "外部地址"], service))
            }
        }
    }
}

fn section<T>(
    id: &str,
    title: &str,
    kind: &str,
    data: &Result<Listing<T>>,
    filtered: bool,
    columns: &[&str],
    row: impl Fn(&T) -> Markup,
) -> Markup {
    html! {
        section.panel.k-section id=(id) {
            h2 { (title) span { (kind) @if let Ok(list) = data { " · " (list.items.len()) @if list.truncated && !filtered { "+" } } } }
            @match data {
                Err(err) => div.warn { (icon("alert")) (err.1) },
                Ok(list) if list.items.is_empty() => p.muted {
                    @if filtered { "已加载的 " (kind) " 中没有匹配项。" }
                    @else { "当前命名空间没有 " (kind) "。" }
                },
                Ok(list) => {
                    div.k-table {
                        div.k-row.k-keys { @for key in columns { span { (key) } } }
                        @for item in &list.items { div.k-row { (row(item)) } }
                    }
                },
            }
            @if let Ok(list) = data && list.truncated { p.muted { "仅加载前 " (LIST_LIMIT) " 项，筛选范围限于已加载的资源。" } }
        }
    }
}

fn deployment_state(d: &Deployment) -> (&str, bool) {
    if d.metadata.deletion_timestamp.is_some() {
        return ("终止中", true);
    }
    let Some(spec) = &d.spec else {
        return ("状态未知", true);
    };
    let Some(status) = &d.status else {
        return ("等待同步", true);
    };
    let desired = spec.replicas.unwrap_or(1);
    if d.metadata.generation > status.observed_generation {
        return ("等待同步", true);
    }
    for c in status.conditions.iter().flatten() {
        if (c.type_ == "ReplicaFailure" && c.status == "True")
            || (c.type_ == "Progressing" && c.status == "False")
        {
            return (c.reason.as_deref().unwrap_or("更新失败"), true);
        }
    }
    let ready = status.ready_replicas.unwrap_or_default();
    if spec.paused == Some(true) {
        return ("已暂停", ready < desired);
    }
    if status.updated_replicas.unwrap_or_default() != desired
        || status.replicas.unwrap_or_default() != desired
    {
        return ("更新中", true);
    }
    if desired == 0 {
        return ("已缩至零", false);
    }
    if ready < desired {
        return ("未就绪", true);
    }
    if status.available_replicas.unwrap_or_default() < desired {
        return ("等待可用", true);
    }
    ("已就绪", false)
}

fn deployment(context: &str, ns: &str, d: &Deployment) -> Markup {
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
    let path = link(
        format!("/k8s/{ns}/deployments/{name}/preview"),
        Some(context),
    );
    let (state, attention) = deployment_state(d);
    html! {
        div { b { (name) } @if disabled { small { "不可操作" } } }
        div data-label="就绪 / 目标" {
            span.status.idle[(desired==0 || paused) && !attention].caution[attention] {
                i{} (ready) " / " (desired) " · " (state)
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
        .find_map(|s| {
            let state = s.state.as_ref()?;
            if let Some(waiting) = &state.waiting {
                return waiting.reason.as_deref();
            }
            state
                .terminated
                .as_ref()
                .filter(|t| t.exit_code != 0)
                .map(|t| t.reason.as_deref().unwrap_or("异常退出"))
        });
    if let Some(reason) = waiting.or(status.reason.as_deref()) {
        return (reason, false);
    }
    if let Some(reason) = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False")
        .and_then(|c| c.reason.as_deref())
    {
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

fn pod(context: &str, ns: &str, p: &Pod) -> Markup {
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
                        @let path = format!("/k8s/{ns}/pods/{name}/logs/{}",c.name);
                        a href=(link(path.clone(),Some(context))) title=(format!("查看 {name} · {} 日志",c.name)) {
                            (icon("list")) (&c.name)
                        }
                        @if status.is_some_and(|s| s.container_statuses.iter().chain(&s.init_container_statuses).flatten()
                                .any(|item| item.name == c.name && item.restart_count > 0)) {
                            a href=(link(format!("{path}?previous=true"),Some(context))) title=(format!("查看 {} 上一次运行的日志",c.name)) { (icon("history")) "上一次" }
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

pub(super) fn logs(
    context: &str,
    ns: &str,
    pod: &str,
    container: &str,
    text: &str,
    previous: bool,
) -> Markup {
    let path = format!("/k8s/{ns}/pods/{pod}/logs/{container}");
    html! {
        a.back href=(format!("{}#pods",link(url(ns),Some(context)))) { (icon("back")) "返回 Pod 列表" }
        section.panel.kstudio {
            div.row.title {
                h1 { @if previous { "上一次运行日志 · " } @else { "容器日志 · " } (container) }
                div.buttons {
                    @if previous { a.control href=(link(path.clone(),Some(context))) { "当前日志" } }
                    a.control href=(link(format!("{path}?previous={previous}"),Some(context))) { (icon("refresh")) "刷新" }
                }
            }
            p.muted { (context) " / " (ns) " / " (pod) }
            @if text.is_empty() { p { "暂时没有日志。" } } @else { pre { (text) } }
            p.muted { "最近 100 行，最多 64 KiB。日志可能包含敏感信息。" }
        }
    }
}

pub(super) fn preview(context: &str, p: &Preview, d: &Deployment, change: Change) -> Markup {
    let spec = d.spec.as_ref().expect("validated deployment");
    let strategy = spec
        .strategy
        .as_ref()
        .and_then(|s| s.type_.as_deref())
        .unwrap_or("RollingUpdate");
    let current = spec.replicas.unwrap_or(1);
    let title = match change {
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
                @match change {
                    Change::Scale(n) => (pair("目标副本数",format!("{current} → {n}"))),
                    Change::Restart => {
                        (pair("副本数", current))
                        (pair("更新策略", strategy))
                    },
                }
            }
            @match change {
                Change::Scale(0) => div.warn { (icon("alert")) "缩容到零将停止所有副本，依赖这些 Pod 的服务可能中断。" },
                Change::Scale(n) if n < current => p { "缩容会终止部分 Pod。请检查正在执行的任务。" },
                Change::Scale(_) => p { "新增副本会占用集群资源，自动扩缩容策略可能再次调整数量。" },
                Change::Restart if strategy == "Recreate" => div.warn { (icon("alert")) "当前策略会先停止旧 Pod，再创建新 Pod。服务可能中断。" },
                Change::Restart => p { "将更新 Pod 模板的重启时间，按当前策略滚动替换 Pod。请确认可用副本足够。" },
            }
            (buttons(p,title,url(&p.ns)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k8s::{Error, demo::Demo};
    use axum::http::StatusCode;

    #[test]
    fn failed_rollouts_and_unschedulable_pods_explain_why_they_need_attention() {
        let deployment: Deployment = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"web","generation":3},
            "spec":{"replicas":1,"selector":{},"template":{}},
            "status":{"observedGeneration":3, "conditions":[
                 {"type":"Progressing","status":"False","reason":"ProgressDeadlineExceeded"}
            ]}
        }))
        .unwrap();
        assert_eq!(
            deployment_state(&deployment),
            ("ProgressDeadlineExceeded", true)
        );
        let pod: Pod = serde_json::from_value(serde_json::json!({
            "status":{"phase":"Pending","conditions":[
                {"type":"PodScheduled","status":"False","reason":"Unschedulable"}
            ]}
        }))
        .unwrap();
        assert_eq!(pod_state(&pod), ("Unschedulable", false));
    }

    #[test]
    fn filtered_partial_lists_disclose_the_limit_even_when_no_item_matches() {
        let d = Demo::default();
        let mut data = Overview {
            namespaces: d.namespaces(),
            deployments: d.deployments("default"),
            pods: d.pods("default"),
            services: d.services("default"),
        };
        data.pods.as_mut().unwrap().truncated = true;
        let filter = Filter {
            q: "missing&<unsafe>".into(),
            ..Default::default()
        };
        let page = overview("demo", "default", data, &filter, None, &["demo"]).into_string();
        assert!(page.contains("仅加载前 200 项") && page.contains("已加载的 Pod 中没有匹配项"));
        assert!(page.contains("missing%26%3Cunsafe%3E") && !page.contains("<unsafe>"));
    }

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
        let page = overview(
            "<untrusted>",
            "default",
            data,
            &Filter::default(),
            None,
            &[],
        )
        .into_string();
        assert!(page.contains("&lt;untrusted&gt;") && page.contains("input id=\"ns\""));
        assert!(page.contains("权限不足") && page.contains("CrashLoopBackOff"));
        assert!(!page.contains("当前命名空间没有 Service"));
        let log = logs(
            "local",
            "test",
            "pod",
            "app",
            "<script>alert(1)</script>",
            false,
        )
        .into_string();
        assert!(log.contains("&lt;script&gt;") && !log.contains("<script>"));
    }
}
