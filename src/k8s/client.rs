//! Native, explicitly configured Kubernetes API access. No ambient kubeconfig or CLI.
use super::{Change, Error, LIST_LIMIT, Listing, Result};
use axum::http::StatusCode;
use futures_util::io::AsyncReadExt;
use k8s_openapi::{
    api::{
        apps::v1::Deployment,
        core::v1::{Namespace, Pod, Service},
    },
    jiff::Timestamp,
};
use kube::{
    Api, Client, Config,
    api::{ListParams, LogParams, Patch, PatchParams},
    config::Kubeconfig,
};
use serde::de::DeserializeOwned;
use serde_json::json;
use std::{env, ffi::OsString, fmt::Debug};

const LOG_LIMIT: usize = 64 * 1024;
const CONFIG_ERROR: Error = Error(
    StatusCode::SERVICE_UNAVAILABLE,
    "无法加载集群配置。请检查当前上下文、凭据和证书，修正后重启面板。",
);
const UNREACHABLE: Error = Error(
    StatusCode::BAD_GATEWAY,
    "无法读取 Kubernetes API 响应。请检查连接和证书，如已提交操作请先刷新状态。",
);

// The API server's Status, proxy responses and transport errors can contain credentials.
pub(super) fn explain(error: kube::Error) -> Error {
    use StatusCode as S;
    match error {
        kube::Error::Api(status) => match status.code {
            400 | 422 => Error(
                S::BAD_REQUEST,
                "Kubernetes 拒绝了请求，请核对资源状态和参数。",
            ),
            401 => Error(S::BAD_GATEWAY, "集群身份验证失败，请检查 Kubernetes 凭据。"),
            403 => Error(
                S::FORBIDDEN,
                "当前集群身份无此权限，请检查 Kubernetes RBAC 授权。",
            ),
            404 => Error(S::NOT_FOUND, "集群中找不到该资源，请刷新后再试。"),
            409 => Error(S::CONFLICT, "资源已变更，请刷新并重新确认。"),
            429 => Error(S::TOO_MANY_REQUESTS, "集群请求过多，请稍后再试。"),
            _ => UNREACHABLE,
        },
        kube::Error::Auth(_) => CONFIG_ERROR,
        _ => UNREACHABLE,
    }
}

#[derive(Clone)]
pub(super) struct Cluster {
    pub context: String,
    pub namespace: String,
    pub(super) client: Client,
}

pub(super) enum Source {
    File(OsString),
    InCluster,
}

impl Source {
    pub(super) fn from_env() -> Result<Option<Self>> {
        Self::select(
            env::var_os("PERCH_KUBECONFIG"),
            env::var_os("PERCH_K8S_IN_CLUSTER"),
        )
    }

    fn select(file: Option<OsString>, in_cluster: Option<OsString>) -> Result<Option<Self>> {
        let enabled = match in_cluster.as_deref() {
            None => false,
            Some(flag) if flag == "0" => false,
            Some(flag) if flag == "1" => true,
            _ => {
                return Err(Error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PERCH_K8S_IN_CLUSTER 仅支持 0 或 1。",
                ));
            }
        };
        match (file, enabled) {
            (None, false) => Ok(None),
            (Some(_), true) => Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "请仅选择 kubeconfig 或集群内身份中的一种。",
            )),
            (None, true) => Ok(Some(Self::InCluster)),
            (Some(path), false) if path.is_empty() => Err(CONFIG_ERROR),
            (Some(path), false) => Ok(Some(Self::File(path))),
        }
    }
}

impl Cluster {
    pub(super) async fn configured() -> Result<Option<Vec<Self>>> {
        let Some(source) = Source::from_env()? else {
            return Ok(None);
        };
        // Reading kubeconfig and its referenced files uses blocking I/O.
        tokio::task::spawn_blocking(move || Self::load(source))
            .await
            .map_err(|_| CONFIG_ERROR)?
            .map(Some)
    }

    fn load(source: Source) -> Result<Vec<Self>> {
        let extra = env::var_os("PERCH_K8S_CONTEXTS")
            .unwrap_or_default()
            .into_string()
            .map_err(|_| CONFIG_ERROR)?;
        match source {
            Source::InCluster if extra.is_empty() => Ok(vec![Self::connect(
                "集群内".into(),
                Config::incluster().map_err(|_| CONFIG_ERROR)?,
            )?]),
            Source::InCluster => Err(CONFIG_ERROR),
            Source::File(path) => Self::contexts(
                Kubeconfig::read_from(path).map_err(|_| CONFIG_ERROR)?,
                &extra,
            ),
        }
    }

    // Expose only the current context and names the administrator explicitly enabled.
    fn contexts(file: Kubeconfig, extra: &str) -> Result<Vec<Self>> {
        let current = file.current_context.as_deref().ok_or(CONFIG_ERROR)?;
        let mut clusters = Vec::<Self>::new();
        for name in std::iter::once(current)
            .chain(extra.split(',').map(str::trim).filter(|n| !n.is_empty()))
        {
            if clusters.iter().any(|c| c.context == name) {
                continue;
            }
            if name.is_empty()
                || name.len() > 256
                || name.chars().any(char::is_control)
                || clusters.len() >= 16
                || file.contexts.iter().filter(|c| c.name == name).count() != 1
            {
                return Err(CONFIG_ERROR);
            }
            let mut selected = file.clone();
            selected.current_context = Some(name.into());
            let config = Config::try_from(selected).map_err(|_| CONFIG_ERROR)?;
            clusters.push(Self::connect(name.into(), config)?);
        }
        Ok(clusters)
    }

    fn connect(context: String, mut config: Config) -> Result<Self> {
        if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
            return Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "集群必须使用 HTTPS 并验证服务器证书。",
            ));
        }
        // Check the selected identity before building any authentication middleware.
        if config.auth_info.exec.is_some() || config.auth_info.auth_provider.is_some() {
            return Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "不支持 exec 或 auth-provider 插件，请使用令牌或客户端证书。",
            ));
        }
        config.default_retry = false;
        let namespace = config.default_namespace.clone();
        let client = Client::try_from(config).map_err(|error| match error {
            kube::Error::ProxyProtocolDisabled { .. }
            | kube::Error::ProxyProtocolUnsupported { .. } => Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Kubernetes 代理协议不受支持，请检查代理配置。",
            ),
            _ => CONFIG_ERROR,
        })?;
        Ok(Self {
            context,
            namespace,
            client,
        })
    }

    pub(super) async fn namespaces(&self) -> Result<Listing<String>> {
        let list = list(Api::<Namespace>::all(self.client.clone())).await?;
        Ok(Listing {
            items: list
                .items
                .into_iter()
                .filter_map(|ns| ns.metadata.name)
                .collect(),
            truncated: list.truncated,
        })
    }

    pub(super) async fn deployments(&self, ns: &str) -> Result<Listing<Deployment>> {
        list(Api::namespaced(self.client.clone(), ns)).await
    }

    pub(super) async fn pods(&self, ns: &str) -> Result<Listing<Pod>> {
        list(Api::namespaced(self.client.clone(), ns)).await
    }

    pub(super) async fn services(&self, ns: &str) -> Result<Listing<Service>> {
        list(Api::namespaced(self.client.clone(), ns)).await
    }

    pub(super) async fn deployment(&self, ns: &str, name: &str) -> Result<Deployment> {
        Api::namespaced(self.client.clone(), ns)
            .get(name)
            .await
            .map_err(explain)
    }

    pub(super) async fn logs(
        &self,
        ns: &str,
        pod: &str,
        container: &str,
        previous: bool,
    ) -> Result<String> {
        let params = LogParams {
            container: Some(container.to_owned()),
            tail_lines: Some(100),
            limit_bytes: Some(LOG_LIMIT as i64),
            timestamps: true,
            previous,
            ..Default::default()
        };
        let pods = Api::<Pod>::namespaced(self.client.clone(), ns);
        let stream = pods.log_stream(pod, &params).await.map_err(|e| match &e {
            kube::Error::Api(status) if previous && status.code == 400 => Error(
                StatusCode::BAD_REQUEST,
                "没有可用的上一次容器日志，请核对 Pod 和容器的重启情况。",
            ),
            _ => explain(e),
        })?;
        // Kubelet's limitBytes is approximate, so also cap the stream locally.
        let mut bytes = Vec::new();
        stream
            .take(LOG_LIMIT as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| UNREACHABLE)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(super) async fn change(
        &self,
        ns: &str,
        name: &str,
        version: &str,
        change: Change,
    ) -> Result<()> {
        if version.is_empty() {
            return Err(Error(
                StatusCode::CONFLICT,
                "缺少资源版本，请刷新并重新确认。",
            ));
        }
        let api = Api::<Deployment>::namespaced(self.client.clone(), ns);
        let params = PatchParams::default();
        // Both operations are conditional on the exact version the user reviewed.
        match change {
            Change::Scale(count) => {
                let patch = Patch::Merge(json!({
                    "metadata": { "resourceVersion": version },
                    "spec": { "replicas": count }
                }));
                api.patch_scale(name, &params, &patch)
                    .await
                    .map_err(explain)?;
            }
            Change::Restart => {
                let patch = Patch::Merge(json!({
                    "metadata": { "resourceVersion": version },
                    "spec": { "template": { "metadata": { "annotations": {
                        "kubectl.kubernetes.io/restartedAt": Timestamp::now().to_string()
                    }}}}
                }));
                api.patch(name, &params, &patch).await.map_err(explain)?;
            }
        }
        Ok(())
    }
}

pub(super) async fn list<T: Clone + DeserializeOwned + Debug>(api: Api<T>) -> Result<Listing<T>> {
    let mut list = api
        .list(&ListParams::default().limit(LIST_LIMIT))
        .await
        .map_err(explain)?;
    let truncated = list
        .metadata
        .continue_
        .is_some_and(|token| !token.is_empty())
        || list.items.len() > LIST_LIMIT as usize;
    list.items.truncate(LIST_LIMIT as usize);
    Ok(Listing {
        items: list.items,
        truncated,
    })
}

#[cfg(test)]
mod tests;
