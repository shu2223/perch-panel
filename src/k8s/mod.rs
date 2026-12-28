//! Optional, multi-context Kubernetes workspace. No cluster discovery on host requests.
mod client;
mod demo;
mod manifest;
mod resources;
mod view;

use crate::{App, auth, ui};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use k8s_openapi::api::{
    apps::v1::Deployment,
    core::v1::{Pod, Service},
};
use maud::{Html as Markup, html};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

const LIST_LIMIT: u32 = 200;
const MAX_REPLICAS: i32 = 100;
const PREVIEW_TTL: Duration = Duration::from_secs(300);
const STALE: Error = Error(
    StatusCode::CONFLICT,
    "资源已更新或确认已过期。请刷新列表后重新预览。",
);

#[derive(Clone, Copy, Debug)]
struct Error(StatusCode, &'static str);
type Result<T> = std::result::Result<T, Error>;

struct Listing<T> {
    items: Vec<T>,
    truncated: bool,
}

struct Overview {
    namespaces: Result<Listing<String>>,
    deployments: Result<Listing<Deployment>>,
    pods: Result<Listing<Pod>>,
    services: Result<Listing<Service>>,
}

#[derive(Clone, Copy)]
enum Change {
    Scale(i32),
    Restart,
}

// Only an opaque, one-use ticket crosses the browser on the second POST.
// The namespace, workload, resource version and operation stay together.
enum Operation {
    Workload(Change),
    Scheduling(bool),
    Manifest(Box<manifest::Plan>),
}

struct Preview {
    cluster: String,
    ticket: String,
    owner: String,
    created: Instant,
    ns: String,
    name: String,
    version: String,
    operation: Operation,
}

#[derive(PartialEq)]
enum Step {
    Confirm,
    Receipt,
}

enum Backend {
    Demo(&'static str, Mutex<demo::Demo>),
    Live(client::Cluster),
}
struct Catalog(Vec<Backend>);

impl Catalog {
    fn select(&self, name: Option<&str>) -> Result<&Backend> {
        match name {
            Some(name) => self.0.iter().find(|c| c.context() == name),
            None => self.0.first(),
        }
        .ok_or(Error(
            StatusCode::BAD_REQUEST,
            "此集群上下文未启用。请重新选择集群。",
        ))
    }
}

pub struct Studio {
    backend: OnceCell<Result<Option<Catalog>>>,
    pending: Mutex<VecDeque<(Step, Preview)>>,
}

pub(crate) enum Setup {
    Demo,
    Disabled,
    Pending,
    Invalid,
    Loaded,
}

impl Studio {
    /// Read only configuration presence and cached initialization state. The
    /// checks page must never contact a cluster or load credential files.
    pub(crate) fn setup(&self) -> Setup {
        match self.backend.get() {
            Some(Ok(Some(c))) if matches!(c.0.first(), Some(Backend::Demo(..))) => Setup::Demo,
            Some(Ok(Some(_))) => Setup::Loaded,
            Some(Err(_)) => Setup::Invalid,
            Some(Ok(None)) => Setup::Disabled,
            None => match client::Source::from_env() {
                Ok(None) => Setup::Disabled,
                Ok(Some(_)) => Setup::Pending,
                Err(_) => Setup::Invalid,
            },
        }
    }

    pub fn new(demo: bool) -> Self {
        Self {
            backend: if demo {
                OnceCell::new_with(Some(Ok(Some(Catalog(vec![
                    Backend::Demo("perch-demo", Mutex::default()),
                    Backend::Demo("perch-lab", Mutex::new(demo::Demo::lab())),
                ])))))
            } else {
                OnceCell::new()
            },
            pending: Mutex::default(),
        }
    }

    async fn catalog(&self) -> Result<Option<&Catalog>> {
        self.backend
            .get_or_init(|| async {
                Ok(timed(client::Cluster::configured())
                    .await?
                    .map(|v| Catalog(v.into_iter().map(Backend::Live).collect())))
            })
            .await
            .as_ref()
            .map(Option::as_ref)
            .map_err(|err| *err)
    }

    async fn backend(&self, name: Option<&str>) -> Result<&Backend> {
        self.catalog()
            .await?
            .ok_or(Error(StatusCode::SERVICE_UNAVAILABLE, "尚未连接集群。"))?
            .select(name)
    }

    fn remember(&self, step: Step, preview: Preview) {
        let mut queue = self.pending.lock().unwrap();
        queue.retain(|(_, p)| p.created.elapsed() < PREVIEW_TTL);
        if queue.len() >= 32 {
            queue.pop_front();
        }
        queue.push_back((step, preview));
    }

    fn consume(&self, step: Step, ticket: &str, owner: &str) -> Result<Preview> {
        let mut queue = self.pending.lock().unwrap();
        let index = queue
            .iter()
            .position(|(s, item)| *s == step && item.ticket == ticket && item.owner == owner)
            .ok_or(STALE)?;
        queue
            .remove(index)
            .map(|(_, item)| item)
            .filter(|item| item.created.elapsed() < PREVIEW_TTL)
            .ok_or(STALE)
    }
}

fn owner(app: &App, headers: &HeaderMap) -> Result<String> {
    if app.demo() {
        Ok("demo".into())
    } else {
        app.gate.session_tag(headers).ok_or(STALE)
    }
}

async fn timed<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(8), future)
        .await
        .map_err(|_| {
            Error(
                StatusCode::GATEWAY_TIMEOUT,
                "集群响应超时。若已提交操作，请先刷新核对结果。",
            )
        })?
}

impl Backend {
    fn context(&self) -> &str {
        match self {
            Self::Live(c) => &c.context,
            Self::Demo(name, _) => name,
        }
    }

    async fn overview(&self, ns: &str) -> Overview {
        match self {
            Self::Live(c) => {
                // A namespace-scoped Role often cannot list namespaces or services.
                // Keep each successful section visible even if another API rejects us.
                let (namespaces, deployments, pods, services) = tokio::join!(
                    timed(c.namespaces()),
                    timed(c.deployments(ns)),
                    timed(c.pods(ns)),
                    timed(c.services(ns)),
                );
                Overview {
                    namespaces,
                    deployments,
                    pods,
                    services,
                }
            }
            Self::Demo(_, sim) => {
                let d = sim.lock().unwrap();
                Overview {
                    namespaces: d.namespaces(),
                    deployments: d.deployments(ns),
                    pods: d.pods(ns),
                    services: d.services(ns),
                }
            }
        }
    }

    async fn deployment(&self, ns: &str, name: &str) -> Result<Deployment> {
        match self {
            Self::Live(c) => timed(c.deployment(ns, name)).await,
            Self::Demo(_, sim) => sim.lock().unwrap().deployment(ns, name),
        }
    }

    async fn change(&self, p: &Preview) -> Result<()> {
        match (&p.operation, self) {
            (Operation::Workload(op), Self::Live(c)) => {
                timed(c.change(&p.ns, &p.name, &p.version, *op)).await
            }
            (Operation::Workload(op), Self::Demo(_, sim)) => {
                sim.lock().unwrap().change(&p.ns, &p.name, &p.version, *op)
            }
            (Operation::Scheduling(stop), Self::Live(c)) => {
                timed(c.schedule(&p.name, &p.version, *stop)).await
            }
            (Operation::Scheduling(stop), Self::Demo(_, sim)) => {
                sim.lock().unwrap().schedule(&p.name, &p.version, *stop)
            }
            (Operation::Manifest(plan), Self::Live(c)) => timed(c.submit(plan, false)).await,
            (Operation::Manifest(plan), Self::Demo(_, sim)) => sim.lock().unwrap().submit(plan),
        }
    }

    async fn logs(&self, ns: &str, pod: &str, container: &str, previous: bool) -> Result<String> {
        match self {
            Self::Live(c) => timed(c.logs(ns, pod, container, previous)).await,
            Self::Demo(_, sim) => sim.lock().unwrap().logs(ns, pod, container, previous),
        }
    }
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/k8s", get(index))
        .route("/k8s/{ns}/resources", get(resources::page))
        .route(
            "/k8s/{ns}/nodes/{name}/preview",
            get(back_to_namespace).post(resources::preview),
        )
        .route(
            "/k8s/{ns}/yaml",
            get(manifest::editor).post(manifest::preview).layer(
                axum::extract::DefaultBodyLimit::max(crate::document::MAX * 3 + 4096),
            ),
        )
        .route("/k8s/{ns}/pods/{pod}/logs/{container}", get(logs))
        .route(
            "/k8s/{ns}/deployments/{name}/preview",
            get(back_to_namespace).post(preview),
        )
        .route(
            "/k8s/confirm",
            get(|| async { Redirect::to("/k8s") }).post(confirm),
        )
}

// A theme change navigates back with GET even when the previous page was a POST.
async fn back_to_namespace(
    Path((ns, _)): Path<(String, String)>,
    Query(q): Query<Choice>,
) -> Redirect {
    if valid_name(&ns, false) {
        Redirect::to(&view::link(view::url(&ns), q.cluster.as_deref()))
    } else {
        Redirect::to("/k8s")
    }
}

fn valid_name(value: &str, dotted: bool) -> bool {
    let allowed_end = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.len() <= if dotted { 253 } else { 63 }
        && value.split('.').all(|part| {
            let bytes = part.as_bytes();
            !part.is_empty()
                && allowed_end(bytes[0])
                && allowed_end(bytes[bytes.len() - 1])
                && bytes.iter().all(|&b| b == b'-' || allowed_end(b))
        })
        && (dotted || !value.contains('.'))
}

fn render(app: &App, content: Markup) -> Response {
    ui::page(app.demo(), "k8s", "K8s 工作室", false, content).into_response()
}

fn failure(app: &App, err: Error, ns: Option<&str>) -> Response {
    failed_in(app, err, ns, None)
}
fn failed_in(app: &App, err: Error, ns: Option<&str>, cluster: Option<&str>) -> Response {
    let url = ns
        .filter(|v| valid_name(v, false))
        .map_or_else(|| "/k8s".to_owned(), view::url);
    let url = view::link(url, cluster);
    let content = html! {
        section.panel.narrow {
            h1 { "Kubernetes 请求未完成" }
            p { (err.1) }
            a.control href=(url) { (ui::icon("back")) "返回工作室" }
        }
    };
    (err.0, render(app, content)).into_response()
}

#[derive(Default, Deserialize)]
struct Filter {
    cluster: Option<String>,
    ns: Option<String>,
    receipt: Option<String>,
    #[serde(default)]
    q: String,
    #[serde(default)]
    attention: bool,
}

async fn index(
    State(app): State<App>,
    Query(filter): Query<Filter>,
    headers: HeaderMap,
) -> Response {
    if filter.q.chars().count() > 64 {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "筛选词不能超过 64 个字符。"),
            filter.ns.as_deref(),
        );
    }
    let catalog = match app.studio.catalog().await {
        Ok(Some(c)) => c,
        Ok(None) => return render(&app, view::setup()),
        Err(err) => {
            return (
                err.0,
                render(
                    &app,
                    html! {
                        div.warn { (ui::icon("alert")) (err.1) }
                        (view::setup())
                    },
                ),
            )
                .into_response();
        }
    };
    let cluster = match catalog.select(filter.cluster.as_deref()) {
        Ok(c) => c,
        Err(e) => return failure(&app, e, None),
    };
    let ns = filter.ns.as_deref().unwrap_or_else(|| match cluster {
        Backend::Demo(..) => "default",
        Backend::Live(c) => &c.namespace,
    });
    if !valid_name(ns, false) {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "命名空间名称无效。"),
            None,
        );
    }
    let data = cluster.overview(ns).await;
    let receipt = filter
        .receipt
        .as_deref()
        .and_then(|id| {
            app.studio
                .consume(Step::Receipt, id, &owner(&app, &headers).ok()?)
                .ok()
        })
        .filter(|p| p.ns == ns && p.cluster == cluster.context());
    let content = view::overview(
        cluster.context(),
        ns,
        data,
        &filter,
        receipt.as_ref().map(|p| p.name.as_str()),
        &catalog.0.iter().map(Backend::context).collect::<Vec<_>>(),
    );
    render(&app, content)
}

#[derive(Deserialize)]
struct Choice {
    cluster: Option<String>,
}

#[derive(Deserialize)]
struct LogQuery {
    cluster: Option<String>,
    #[serde(default)]
    previous: bool,
}

async fn logs(
    State(app): State<App>,
    Path((ns, pod, container)): Path<(String, String, String)>,
    Query(query): Query<LogQuery>,
) -> Response {
    if !valid_name(&ns, false) || !valid_name(&pod, true) || !valid_name(&container, false) {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "命名空间、Pod 或容器名无效。"),
            None,
        );
    }
    let result = async {
        let c = app.studio.backend(query.cluster.as_deref()).await?;
        let text = c.logs(&ns, &pod, &container, query.previous).await?;
        Ok(view::logs(
            c.context(),
            &ns,
            &pod,
            &container,
            &text,
            query.previous,
        ))
    }
    .await;
    match result {
        Ok(content) => render(&app, content),
        Err(err) => failed_in(&app, err, Some(&ns), query.cluster.as_deref()),
    }
}

#[derive(Deserialize)]
struct Edit {
    op: String,
    replicas: Option<i32>,
    version: String,
}

impl Edit {
    fn change(&self, deployment: &Deployment) -> Result<Change> {
        if self.version.is_empty()
            || Some(&self.version) != deployment.metadata.resource_version.as_ref()
            || deployment.metadata.deletion_timestamp.is_some()
        {
            return Err(STALE);
        }
        let spec = deployment.spec.as_ref().ok_or(STALE)?;
        match (self.op.as_str(), self.replicas) {
            ("scale", Some(n)) if (0..=MAX_REPLICAS).contains(&n) => {
                if n == spec.replicas.unwrap_or(1) {
                    return Err(Error(
                        StatusCode::BAD_REQUEST,
                        "目标副本数与当前设置相同，无需调整。",
                    ));
                }
                Ok(Change::Scale(n))
            }
            ("restart", None) => {
                if spec.paused == Some(true) || spec.replicas == Some(0) {
                    return Err(Error(
                        StatusCode::CONFLICT,
                        "此工作负载已暂停或副本数为零，无法立即重启。",
                    ));
                }
                Ok(Change::Restart)
            }
            _ => Err(Error(
                StatusCode::BAD_REQUEST,
                "操作无效，目标副本数须为 0–100。",
            )),
        }
    }
}

async fn preview(
    State(app): State<App>,
    Path((ns, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(q): Query<Choice>,
    Form(edit): Form<Edit>,
) -> Response {
    if !valid_name(&ns, false) || !valid_name(&name, true) {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "命名空间或工作负载名称无效。"),
            None,
        );
    }
    let result = async {
        let c = app.studio.backend(q.cluster.as_deref()).await?;
        let workload = c.deployment(&ns, &name).await?;
        let change = edit.change(&workload)?;
        let p = Preview {
            ticket: auth::random_key(),
            owner: owner(&app, &headers)?,
            created: Instant::now(),
            ns: ns.clone(),
            name,
            version: edit.version,
            operation: Operation::Workload(change),
            cluster: c.context().into(),
        };
        let content = view::preview(c.context(), &p, &workload, change);
        app.studio.remember(Step::Confirm, p);
        Ok(content)
    }
    .await;
    match result {
        Ok(content) => render(&app, content),
        Err(err) => failed_in(&app, err, Some(&ns), q.cluster.as_deref()),
    }
}

#[derive(Deserialize)]
struct Confirmation {
    ticket: String,
    confirm: Option<String>,
}

async fn confirm(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<Confirmation>,
) -> Response {
    if form.confirm.as_deref() != Some("yes") {
        return failure(
            &app,
            Error(StatusCode::BAD_REQUEST, "请先预览并确认本次变更。"),
            None,
        );
    }
    let mut p = match owner(&app, &headers)
        .and_then(|tag| app.studio.consume(Step::Confirm, &form.ticket, &tag))
    {
        Ok(p) => p,
        Err(err) => return failure(&app, err, None),
    };
    let result = async { app.studio.backend(Some(&p.cluster)).await?.change(&p).await }.await;
    let (kind, target, action) = match &p.operation {
        Operation::Workload(op) => (
            "Deployment",
            format!("{}/{}", p.ns, p.name),
            match op {
                Change::Scale(n) => format!("调整至 {n} 个副本"),
                Change::Restart => "重启".to_string(),
            },
        ),
        Operation::Scheduling(stop) => ("Node", p.name.clone(), resources::action(*stop).into()),
        Operation::Manifest(plan) => (
            plan.kind(),
            format!("{}/{}", p.ns, p.name),
            format!("YAML {}", plan.verb()),
        ),
    };
    app.node.ops.record(
        format!(
            "K8s · {} · {kind} {target} · 提交变更（{action}）",
            p.cluster
        ),
        result.is_ok(),
    );
    if let Err(err) = result {
        return failed_in(&app, err, Some(&p.ns), Some(&p.cluster));
    }
    // A URL alone cannot manufacture a successful write, or be used to repeat one.
    p.ticket = auth::random_key();
    p.created = Instant::now();
    let dest = if matches!(p.operation, Operation::Scheduling(_)) {
        format!("/k8s/{}/resources?receipt={}", p.ns, p.ticket)
    } else {
        format!("{}&receipt={}", view::url(&p.ns), p.ticket)
    };
    let dest = view::link(dest, Some(&p.cluster));
    if let Operation::Manifest(plan) = &mut p.operation {
        // Receipts only need the scope and name, never the reviewed document.
        plan.doc = serde_json::Value::Null;
    }
    app.studio.remember(Step::Receipt, p);
    Redirect::to(&dest).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_tickets_cannot_be_redeemed() {
        let studio = Studio::new(true);
        studio.remember(
            Step::Confirm,
            Preview {
                ticket: "expired".into(),
                owner: "demo".into(),
                ns: "default".into(),
                name: "web".into(),
                version: "1".into(),
                operation: Operation::Workload(Change::Restart),
                cluster: "perch-demo".into(),
                created: Instant::now() - PREVIEW_TTL,
            },
        );
        assert!(studio.consume(Step::Confirm, "expired", "demo").is_err());
    }
}
