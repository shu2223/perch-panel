//! Cluster-scoped scheduling and independent Metrics API snapshots.
use super::*;
use crate::ui::{icon, pair};
use axum::http::Request;
use k8s_openapi::api::core::v1::Node;
use kube::{
    Api,
    api::{Patch, PatchParams},
};
use serde_json::{Value, json};

pub(super) struct Snapshot {
    pub nodes: Result<Listing<Node>>,
    pub node_usage: Result<Listing<Value>>,
    pub pod_usage: Result<Listing<Value>>,
}

impl client::Cluster {
    pub(super) async fn metrics(&self, ns: Option<&str>) -> Result<Listing<Value>> {
        let path = ns.map_or_else(|| "nodes".into(), |n| format!("namespaces/{n}/pods"));
        for version in ["v1", "v1beta1"] {
            let req = Request::get(format!(
                "/apis/metrics.k8s.io/{version}/{path}?limit={LIST_LIMIT}"
            ))
            .body(vec![])
            .unwrap();
            match self.client.request::<Value>(req).await {
                Err(kube::Error::Api(status)) if status.code == 404 => continue,
                Err(e) => return Err(client::explain(e)),
                Ok(mut data) => {
                    let mut items = data["items"]
                        .as_array_mut()
                        .map(std::mem::take)
                        .ok_or(Error(StatusCode::BAD_GATEWAY, "指标服务返回的列表无效。"))?;
                    let truncated = items.len() > LIST_LIMIT as usize
                        || data["metadata"]["continue"]
                            .as_str()
                            .is_some_and(|c| !c.is_empty());
                    items.truncate(LIST_LIMIT as usize);
                    return Ok(Listing { items, truncated });
                }
            }
        }
        Err(Error(
            StatusCode::NOT_FOUND,
            "集群未提供 Metrics API。请检查 metrics-server。",
        ))
    }

    pub(super) async fn schedule(&self, name: &str, version: &str, stop: bool) -> Result<()> {
        if version.is_empty() {
            return Err(STALE);
        }
        let patch = Patch::Merge(
            json!({"metadata":{"resourceVersion":version},"spec":{"unschedulable":stop}}),
        );
        Api::<Node>::all(self.client.clone())
            .patch(name, &PatchParams::default(), &patch)
            .await
            .map_err(client::explain)?;
        Ok(())
    }
}

impl Backend {
    async fn snapshot(&self, ns: &str) -> Snapshot {
        match self {
            Self::Demo(_, d) => d.lock().unwrap().snapshot(ns),
            Self::Live(c) => {
                let (nodes, node_usage, pod_usage) = tokio::join!(
                    timed(client::list(Api::all(c.client.clone()))),
                    timed(c.metrics(None)),
                    timed(c.metrics(Some(ns)))
                );
                Snapshot {
                    nodes,
                    node_usage,
                    pod_usage,
                }
            }
        }
    }
    async fn node(&self, name: &str) -> Result<Node> {
        match self {
            Self::Demo(_, d) => d.lock().unwrap().node(name),
            Self::Live(c) => {
                timed(async {
                    Api::<Node>::all(c.client.clone())
                        .get(name)
                        .await
                        .map_err(client::explain)
                })
                .await
            }
        }
    }
}

// Convert quantities into cores or bytes. An absent sample is never zero usage.
fn quantity(s: &str) -> Option<f64> {
    let units = [
        ("Ki", 1024.),
        ("Mi", 1024_f64.powi(2)),
        ("Gi", 1024_f64.powi(3)),
        ("Ti", 1024_f64.powi(4)),
        ("Pi", 1024_f64.powi(5)),
        ("Ei", 1024_f64.powi(6)),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let (number, unit) = units
        .iter()
        .find_map(|(suffix, factor)| s.strip_suffix(suffix).map(|v| (v, *factor)))
        .unwrap_or((s, 1.));
    let value = number.parse::<f64>().ok()? * unit;
    (value.is_finite() && value >= 0.).then_some(value)
}

fn usage(v: &Value, key: &str) -> Option<f64> {
    let get = |c: &Value| quantity(c["usage"][key].as_str()?);
    match v["containers"].as_array() {
        Some(rows) if !rows.is_empty() => rows.iter().map(get).sum(),
        _ => get(v),
    }
}

fn units(n: f64, key: &str) -> String {
    if key == "cpu" {
        if n > 0. && n < 0.001 {
            return "<1 m".into();
        }
        format!("{:.0} m", n * 1000.)
    } else if n >= 1073741824. {
        format!("{:.2} GiB", n / 1073741824.)
    } else {
        format!("{:.1} MiB", n / 1048576.)
    }
}

fn gauge(sample: &Value, node: Option<&Node>, key: &str) -> Markup {
    let value = usage(sample, key);
    let capacity = node
        .and_then(|n| n.status.as_ref()?.allocatable.as_ref()?.get(key))
        .and_then(|q| quantity(&q.0))
        .filter(|n| *n > 0.);
    html! {
        div.k-gauge {
            span { (value.map_or_else(||"—".into(),|n|units(n,key)))
                 @if let Some(max)=capacity { " / " (units(max,key)) } }
            @if let (Some(n),Some(max))=(value,capacity) {
                @let pct=100.*n/max;
                div { meter min="0" max="100" low="70" high="90" optimum="0" value=(pct.min(100.)) aria-label=(key) {} (format!("{pct:.0}%")) }
            }
        }
    }
}

fn ready(n: &Node) -> &'static str {
    match n
        .status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .and_then(|v| v.iter().find(|c| c.type_ == "Ready"))
        .map(|c| c.status.as_str())
    {
        Some("True") => "已就绪",
        Some("False") => "未就绪",
        _ => "状态未知",
    }
}

fn stopped(n: &Node) -> bool {
    n.spec
        .as_ref()
        .and_then(|s| s.unschedulable)
        .unwrap_or(false)
}
pub(super) fn action(stop: bool) -> &'static str {
    if stop { "暂停调度" } else { "恢复调度" }
}

fn message<T>(list: &Result<Listing<T>>, what: &str) -> Markup {
    html! {
        @match list {
            Err(e)=>p.warn { (what) "不可用。" (e.1) },
            Ok(v) if v.items.is_empty()=>p.muted { "暂无" (what) "。" },
            Ok(v) if v.truncated=>p.muted { (what) "仅加载前 " (LIST_LIMIT) " 项。" },
            _=>{},
        }
    }
}

fn sample_time(v: &Value) -> Markup {
    html! {
        @if let Some(stamp)=v["timestamp"].as_str() { @let display=stamp.parse::<k8s_openapi::jiff::Timestamp>().map(|t| t.strftime("%Y-%m-%d %H:%M:%S UTC").to_string()).unwrap_or_else(|_|stamp.into());
            small title=(stamp) { (display) " · " (v["window"].as_str().unwrap_or("—")) } }
    }
}

fn tables(s: &Snapshot, ns: &str, context: &str) -> Markup {
    html! {
        section.panel.k-section #nodes {
            h2 { "节点" span { "集群范围 · 用量 / 可分配" } }
            (message(&s.nodes,"节点列表"))
            (message(&s.node_usage,"节点指标"))
            @if s.nodes.is_err() && let Ok(samples)=&s.node_usage && !samples.items.is_empty() {
                div.k-table {
                    @for v in &samples.items {
                        div.k-row {
                            div{b{(v["metadata"]["name"].as_str().unwrap_or("—"))}(sample_time(v))}
                            div data-label="状态" {"仅指标"}
                            div data-label="CPU" {"CPU" (gauge(v,None,"cpu"))}
                            div data-label="内存" {"内存" (gauge(v,None,"memory"))}
                        }
                    }
                }
            }
            @if let Ok(nodes)=&s.nodes && !nodes.items.is_empty() {
                div.k-table {
                    div.k-row.k-keys { @for t in ["节点 / 采样时间","状态","CPU","内存","调度"] { span { (t) } } }
                    @for n in &nodes.items {
                        @let name=n.metadata.name.as_deref().unwrap_or_default();
                        @let version=n.metadata.resource_version.as_deref().unwrap_or_default();
                        @let sample=s.node_usage.as_ref().ok().and_then(|list|list.items.iter().find(|v|v["metadata"]["name"]==name)).unwrap_or(&Value::Null);
                        @let state=ready(n);
                        @let stop=!stopped(n);
                        div.k-row{
                            div { b{(name)} (sample_time(sample)) }
                            div data-label="状态" {
                                span.status.caution[state!="已就绪"] { i{} (state) }
                                small { @if stop { "允许调度" } @else { "已暂停调度" } }
                            }
                            div data-label="CPU" { (gauge(sample,Some(n),"cpu")) }
                            div data-label="内存" { (gauge(sample,Some(n),"memory")) }
                            div data-label="调度" {
                                form method="post" action=(view::link(format!("/k8s/{ns}/nodes/{name}/preview"),Some(context))) {
                                    input type="hidden" name="version" value=(version);
                                    button.control name="stop" value=(stop.to_string()) disabled[version.is_empty() || n.metadata.deletion_timestamp.is_some()] { (action(stop)) }
                                }
                            }
                        }
                    }
                }
            }
        }
        section.panel.k-section #pod-usage {
            h2 { "Pod 用量" span { (ns) " · 容器合计" } }
            (message(&s.pod_usage,"Pod 指标"))
            @if let Ok(metrics)=&s.pod_usage && !metrics.items.is_empty() {
                div.k-table{
                    div.k-row.k-keys { @for t in ["Pod / 采样时间","容器数","CPU","内存"] { span{(t)} } }
                    @for v in &metrics.items {
                        div.k-row {
                            div{ b{(v["metadata"]["name"].as_str().unwrap_or("—"))} (sample_time(v)) }
                            div data-label="容器数"{(v["containers"].as_array().map_or(0,Vec::len))}
                            div data-label="CPU"{ (gauge(v,None,"cpu")) }
                            div data-label="内存"{ (gauge(v,None,"memory")) }
                        }
                    }
                }
            }
        }
        p.muted { "CPU 以毫核显示，1000 m 为 1 核。采样时间后为统计窗口。缺少读数时显示 —。" }
    }
}

#[derive(Deserialize)]
pub(super) struct QueryOptions {
    cluster: Option<String>,
    receipt: Option<String>,
    #[serde(default)]
    auto: bool,
}

pub(super) async fn page(
    State(app): State<App>,
    Path(ns): Path<String>,
    Query(q): Query<QueryOptions>,
    headers: HeaderMap,
) -> Response {
    if !valid_name(&ns, false) {
        return failure(&app, Error(StatusCode::BAD_REQUEST, "命名空间无效。"), None);
    }
    let c = match app.studio.backend(q.cluster.as_deref()).await {
        Ok(c) => c,
        Err(e) => return failure(&app, e, None),
    };
    let context = c.context();
    let data = c.snapshot(&ns).await;
    let receipt = q
        .receipt
        .as_deref()
        .and_then(|ticket| {
            app.studio
                .consume(Step::Receipt, ticket, &owner(&app, &headers).ok()?)
                .ok()
        })
        .filter(|p| {
            p.ns == ns && p.cluster == context && matches!(p.operation, Operation::Scheduling(_))
        });
    let link = |auto: bool| view::link(format!("/k8s/{ns}/resources?auto={auto}"), Some(context));
    let mut response = render(
        &app,
        html! {
            div.kstudio{
                a.back href=(view::link(view::url(&ns),Some(context))){(icon("back")) "返回工作室"}
                section.panel.k-head{
                    div.k-id{span.k-mark{(icon("server"))} div{h1{"节点与用量"} span.muted{(context) " · " (&ns)}}}
                    div.buttons{
                        a.control href=(link(!q.auto)){ @if q.auto {"停止自动刷新"} @else {"每 30 秒刷新"} }
                        a.control href=(link(q.auto)){(icon("refresh")) "刷新"}
                    }
                }
                @if let Some(p)=receipt { div.hint role="status" { "已提交节点 " (p.name) " 的调度变更。请核对调度状态。" } }
                (tables(&data,&ns,context))
            }
        },
    );
    if q.auto {
        response
            .headers_mut()
            .insert("refresh", "30".parse().unwrap());
    }
    response
}

#[derive(Deserialize)]
pub(super) struct EditNode {
    version: String,
    stop: bool,
}

pub(super) async fn preview(
    State(app): State<App>,
    Path((ns, name)): Path<(String, String)>,
    Query(q): Query<Choice>,
    headers: HeaderMap,
    Form(edit): Form<EditNode>,
) -> Response {
    if !valid_name(&ns, false) || !valid_name(&name, true) {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "节点或命名空间无效。"),
            None,
        );
    }
    let result=async{
        let c=app.studio.backend(q.cluster.as_deref()).await?;
        let node=c.node(&name).await?;
        if edit.version.is_empty() || node.metadata.resource_version.as_ref()!=Some(&edit.version)
            || node.metadata.deletion_timestamp.is_some() || stopped(&node)==edit.stop {return Err(STALE)}
        let p=Preview{owner:owner(&app,&headers)?,created:Instant::now(),ticket:auth::random_key(),cluster:c.context().into(), ns:ns.clone(),name,
            version:edit.version,operation:Operation::Scheduling(edit.stop)};
        let title=format!("确认{}",action(edit.stop));
        let content=html!{
            section.panel.narrow.kstudio{
                h1{(&title)}
                dl{(pair("集群上下文",c.context()))(pair("节点",&p.name))(pair("状态",ready(&node)))(pair("范围","整个集群"))}
                @if edit.stop{div.warn{"暂停后调度器通常不会再分配新 Pod。现有 Pod 不会被驱逐。"}}
                @else{p{"恢复后调度器可以再次选择此节点。实际分配仍取决于就绪状态、污点和可用资源。"}}
                (view::buttons(&p,&title,format!("/k8s/{ns}/resources")))
            }
        };
        app.studio.remember(Step::Confirm,p);
        Ok(content)
    }.await;
    match result {
        Ok(m) => render(&app, m),
        Err(e) => failed_in(&app, e, Some(&ns), q.cluster.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metric_units_and_incomplete_samples() {
        assert_eq!(quantity("12000000n"), Some(0.012));
        assert_eq!(quantity("250m"), Some(0.25));
        assert_eq!(quantity("4Gi"), Some(4294967296.));
        for s in ["-1", "nan", "oops", "1Q", "inf"] {
            assert_eq!(quantity(s), None)
        }
        let v = json!({"containers":[{"usage":{"cpu":"10m","memory":"15Mi"}},{"usage":{"cpu":"15000u"}}]});
        assert_eq!(usage(&v, "cpu"), Some(0.025));
        assert_eq!(usage(&v, "memory"), None);
    }
}
