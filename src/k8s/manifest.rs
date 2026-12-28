//! One bounded, namespace-scoped document. Do not return the input, server responses
//! or credentials to the browser. The reviewed payload never travels in a ticket.
use super::*;
use crate::ui::{icon, pair};
use axum::http::Request;
use kube::Api;
use serde_json::Value;

const INVALID: Error = Error(
    StatusCode::BAD_REQUEST,
    "请检查名称、标签、选择器和容器镜像，或核对 Service 端口。",
);
const EXAMPLE: &str = r#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: hello
spec:
  replicas: 1
  selector:
    matchLabels:
      app: hello
  template:
    metadata:
      labels:
        app: hello
    spec:
      containers:
        - name: web
          image: nginx:stable-alpine
          ports:
            - containerPort: 80"#;

pub(super) struct Plan {
    pub doc: Value,
    pub name: String,
    pub ns: String,
    pub version: Option<String>,
    deployment: bool,
    summary: String,
}

impl Plan {
    pub(super) fn kind(&self) -> &'static str {
        if self.deployment {
            "Deployment"
        } else {
            "Service"
        }
    }
    pub(super) fn verb(&self) -> &'static str {
        if self.version.is_some() {
            "更新"
        } else {
            "创建"
        }
    }

    pub(super) fn parse(ns: &str, input: &str) -> Result<Self> {
        let mut doc =
            crate::document::parse(input, true).map_err(|m| Error(StatusCode::BAD_REQUEST, m))?;
        let deployment = match (doc["apiVersion"].as_str(), doc["kind"].as_str()) {
            (Some("apps/v1"), Some("Deployment")) => true,
            (Some("v1"), Some("Service")) => false,
            _ => {
                return Err(Error(
                    StatusCode::BAD_REQUEST,
                    "每次仅支持一个 apps/v1 Deployment 或 v1 Service。",
                ));
            }
        };
        let meta = doc["metadata"].as_object().ok_or(INVALID)?;
        if meta.get("namespace").is_some_and(|n| n != ns) || !valid_name(ns, false) {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "YAML 的命名空间必须与当前选择一致。",
            ));
        }
        if doc.get("status").is_some()
            || meta
                .keys()
                .any(|k| !matches!(k.as_str(), "name" | "namespace" | "labels" | "annotations"))
        {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "请移除 status 和服务器维护的元数据，仅保留名称、命名空间、标签及注解。",
            ));
        }
        let name = meta
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| valid_name(s, deployment))
            .ok_or(INVALID)?
            .to_owned();
        doc["metadata"]["namespace"] = Value::String(ns.into());
        let summary = if deployment {
            let d: Deployment = serde_json::from_value(doc.clone()).map_err(|_| INVALID)?;
            let spec = d.spec.ok_or(INVALID)?;
            let replicas = spec.replicas.unwrap_or(1);
            if !(0..=MAX_REPLICAS).contains(&replicas) {
                return Err(Error(StatusCode::BAD_REQUEST, "副本数须为 0 到 100。"));
            }
            let pod = spec.template.spec.ok_or(INVALID)?;
            let labels = spec
                .template
                .metadata
                .and_then(|m| m.labels)
                .unwrap_or_default();
            let selector = spec.selector.match_labels.unwrap_or_default();
            if (selector.is_empty() && spec.selector.match_expressions.is_none_or(|v| v.is_empty()))
                || selector.iter().any(|(k, v)| labels.get(k) != Some(v))
                || pod.containers.is_empty()
            {
                return Err(INVALID);
            }
            let mut names = std::collections::HashSet::new();
            let mut images = Vec::new();
            for c in pod
                .containers
                .iter()
                .chain(pod.init_containers.iter().flatten())
            {
                if !valid_name(&c.name, false) || !names.insert(&c.name) {
                    return Err(INVALID);
                }
                let image = c
                    .image
                    .as_deref()
                    .filter(|i| !i.is_empty() && !i.contains(char::is_whitespace))
                    .ok_or(INVALID)?;
                images.push(format!("{} · {image}", c.name));
            }
            format!(
                "{} · {}",
                spec.replicas
                    .map_or_else(|| "副本数未指定".into(), |n| format!("{n} 个副本")),
                images.join("，")
            )
        } else {
            let s: Service = serde_json::from_value(doc.clone()).map_err(|_| INVALID)?;
            let spec = s.spec.ok_or(INVALID)?;
            let ports = spec.ports.unwrap_or_default();
            if ports.is_empty() || ports.iter().any(|p| !(1..=65535).contains(&p.port)) {
                return Err(INVALID);
            }
            let ports = ports
                .iter()
                .map(|p| format!("{}/{}", p.port, p.protocol.as_deref().unwrap_or("TCP")))
                .collect::<Vec<_>>();
            format!(
                "{} · {}",
                spec.type_.as_deref().unwrap_or("ClusterIP"),
                ports.join("，")
            )
        };
        Ok(Self {
            doc,
            name,
            ns: ns.into(),
            deployment,
            version: None,
            summary,
        })
    }

    fn set_version(&mut self, v: Option<String>) -> Result<()> {
        if let Some(version) = v.as_ref() {
            if version.is_empty() {
                return Err(STALE);
            }
            self.doc["metadata"]["resourceVersion"] = Value::String(version.clone());
        }
        self.version = v;
        Ok(())
    }
}

impl client::Cluster {
    pub(super) async fn review(&self, plan: &mut Plan) -> Result<()> {
        let meta = if plan.deployment {
            Api::<Deployment>::namespaced(self.client.clone(), &plan.ns)
                .get_opt(&plan.name)
                .await
                .map_err(client::explain)?
                .map(|v| v.metadata)
        } else {
            Api::<Service>::namespaced(self.client.clone(), &plan.ns)
                .get_opt(&plan.name)
                .await
                .map_err(client::explain)?
                .map(|v| v.metadata)
        };
        let version = match meta {
            Some(m) if m.deletion_timestamp.is_none() => Some(m.resource_version.ok_or(STALE)?),
            Some(_) => return Err(STALE),
            None => None,
        };
        plan.set_version(version)?;
        self.submit(plan, true).await
    }

    // POST for create-only semantics. For updates use server-side apply without
    // force and with the reviewed resourceVersion. Both paths request strict validation.
    pub(super) async fn submit(&self, plan: &Plan, dry: bool) -> Result<()> {
        let mut path = if plan.deployment {
            format!("/apis/apps/v1/namespaces/{}/deployments", plan.ns)
        } else {
            format!("/api/v1/namespaces/{}/services", plan.ns)
        };
        let (method, content) = if plan.version.is_some() {
            path.push('/');
            path.push_str(&plan.name);
            ("PATCH", "application/apply-patch+yaml")
        } else {
            ("POST", "application/json")
        };
        path.push_str("?fieldManager=perch-panel&fieldValidation=Strict");
        if dry {
            path.push_str("&dryRun=All")
        }
        let req = Request::builder()
            .uri(path)
            .method(method)
            .header("Content-Type", content)
            .body(serde_json::to_vec(&plan.doc).map_err(|_| INVALID)?)
            .map_err(|_| INVALID)?;
        let _: Value = self.client.request(req).await.map_err(client::explain)?;
        Ok(())
    }
}

pub(super) async fn editor(
    State(app): State<App>,
    Path(ns): Path<String>,
    Query(q): Query<Choice>,
) -> Response {
    if !valid_name(&ns, false) {
        return failure(&app, INVALID, None);
    }
    let c = match app.studio.backend(q.cluster.as_deref()).await {
        Ok(c) => c,
        Err(e) => return failure(&app, e, None),
    };
    let context = c.context();
    render(
        &app,
        html! {
            div.kstudio {
                a.back href=(view::link(view::url(&ns),Some(context))){(icon("back")) "返回工作室"}
                section.panel.file-panel.k-yaml{
                    h1{"YAML 部署"}
                    p.muted{"集群 " (context) " · 命名空间 " (&ns)}
                    p{"粘贴一份 Deployment 或 Service。省略 namespace 时使用当前命名空间。请勿粘贴密钥或明文凭据。"}
                    form method="post" action=(view::link(format!("/k8s/{ns}/yaml"),Some(context))) {
                        label for="manifest"{"资源清单 · 最多 64 KiB"}
                        textarea id="manifest" name="manifest" spellcheck="false" autocomplete="off" rows="19" required maxlength="65536"{(EXAMPLE)}
                        div.buttons{
                            button.primary type="submit"{"验证并预览"}
                            a.control href=(view::link(view::url(&ns),Some(context))){"取消"}
                        }
                    }
                    p.muted{ @if matches!(c,Backend::Demo(..)) {"演示模式仅在内存中校验和模拟部署。"}
                        @else {"预览会将清单发送给当前集群试运行。确认后才会提交。"} }
                }
            }
        },
    )
}

#[derive(Deserialize)]
pub(super) struct Input {
    manifest: String,
}

pub(super) async fn preview(
    State(app): State<App>,
    Path(ns): Path<String>,
    Query(q): Query<Choice>,
    headers: HeaderMap,
    Form(input): Form<Input>,
) -> Response {
    let result=async{
        let c=app.studio.backend(q.cluster.as_deref()).await?;
        let mut plan=Plan::parse(&ns,&input.manifest)?;
        match c {
            Backend::Live(c)=>timed(c.review(&mut plan)).await?,
            Backend::Demo(_,d)=>plan.set_version(d.lock().unwrap().version(&plan)?)?,
        }
        let p=Preview{owner:owner(&app,&headers)?,created:Instant::now(),ticket:auth::random_key(),cluster:c.context().into(),
            ns:ns.clone(),name:plan.name.clone(),version:plan.version.clone().unwrap_or_default(),operation:Operation::Manifest(Box::new(plan))};
        let Operation::Manifest(plan)=&p.operation else{unreachable!()};
        let content=html!{
            section.panel.narrow.kstudio{
                h1{ "确认 YAML 部署" }
                dl{
                    (pair("集群上下文",c.context()))(pair("命名空间",&ns))
                    (pair(plan.kind(),&plan.name))(pair("操作",plan.verb()))(pair("清单摘要",&plan.summary))
                    @if let Some(v)=&plan.version{(pair("资源版本",v))}
                }
                @if matches!(c,Backend::Demo(..)){p{"演示清单检查通过。仅更改本次演示数据。"}}
                @else {p{"集群试运行通过。请确认清单中所有配置均可信，包括权限、挂载和网络设置。"}}
                @if plan.doc["spec"]["replicas"]==0{div.warn{"目标为零副本，所有实例将停止。"}}
                @if plan.version.is_some(){div.warn{"将更新同名资源，可能替换 Pod 或中断流量。遇到字段管理冲突时不会强制覆盖。"}}
                @if !plan.deployment && matches!(plan.doc["spec"]["type"].as_str(),Some("LoadBalancer"|"NodePort")){
                    div.warn{"该服务类型可能向集群外开放端口或产生云资源费用。"}
                }
                (view::buttons(&p,"确认部署",view::url(&ns)))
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
    fn validates_scope_kind_scalars_bounds_and_selectors() {
        let plan = Plan::parse("dev", EXAMPLE).unwrap();
        assert_eq!(plan.doc["metadata"]["namespace"], "dev");
        assert_eq!(plan.doc["spec"]["replicas"], 1);
        for bad in [
            EXAMPLE.replace("apps/v1", "v1"),
            EXAMPLE.replace("name: hello", "name: hello\n  namespace: other"),
            EXAMPLE.replace("replicas: 1", "replicas: 101"),
            EXAMPLE.replace("replicas: 1", "replicas: '2'"),
            EXAMPLE.replace("name: hello", "name: ../x"),
            EXAMPLE.replace("name: hello", "name: old\n  name: new"),
            EXAMPLE.replace("labels:\n        app: hello", "labels:\n        app: other"),
            format!("{EXAMPLE}\n---\n{EXAMPLE}"),
            "kind: Secret\napiVersion: v1".into(),
        ] {
            assert!(Plan::parse("dev", &bad).is_err(), "{bad}");
        }
    }
}
