//! The simulator reconciles each change immediately. No cluster configuration is read.
use super::{Change, Deployment, Error, LIST_LIMIT, Listing, MAX_REPLICAS, Pod, Result, Service};
use axum::http::StatusCode;
use k8s_openapi::{
    api::{
        apps::v1::{DeploymentSpec, DeploymentStatus},
        core::v1::{
            Container, ContainerState, ContainerStateWaiting, ContainerStatus, PodCondition,
            PodSpec, PodStatus, PodTemplateSpec, ServicePort, ServiceSpec,
        },
    },
    apimachinery::pkg::{
        apis::meta::v1::{LabelSelector, ObjectMeta},
        util::intstr::IntOrString,
    },
};

const NAMESPACES: [&str; 3] = ["default", "monitoring", "sandbox"];
const MISSING: Error = Error(StatusCode::NOT_FOUND, "演示资源不存在，请刷新列表。");

pub(super) struct Demo(Vec<Workload>);

struct Workload {
    ns: &'static str,
    name: &'static str,
    image: &'static str,
    port: i32,
    replicas: i32,
    id: usize,
    version: u64,
    rollout: u64,
}

impl Default for Demo {
    fn default() -> Self {
        let apps = [
            ("default", "web", "nginx:stable-alpine", 80, 2),
            ("default", "api", "ghcr.io/example/api:2.8", 8080, 2),
            ("default", "worker", "ghcr.io/example/worker:1.4", 0, 1),
            ("monitoring", "grafana", "grafana/grafana:12", 3000, 1),
            (
                "monitoring",
                "prometheus",
                "prom/prometheus:v3.5.0",
                9090,
                1,
            ),
        ];
        Self(
            apps.into_iter()
                .enumerate()
                .map(|(id, (ns, name, image, port, replicas))| Workload {
                    ns,
                    name,
                    image,
                    port,
                    replicas,
                    id,
                    version: 1201 + id as u64,
                    rollout: 0,
                })
                .collect(),
        )
    }
}

impl Workload {
    fn metadata(&self) -> ObjectMeta {
        ObjectMeta {
            name: Some(self.name.into()),
            namespace: Some(self.ns.into()),
            labels: Some([("app".into(), self.name.into())].into()),
            ..Default::default()
        }
    }

    fn pod_spec(&self) -> PodSpec {
        let container = |name: &str, image: &str| Container {
            name: name.into(),
            image: Some(image.into()),
            ..Default::default()
        };
        let containers = if self.name == "web" {
            vec![
                container("nginx", self.image),
                container("metrics", "nginx/nginx-prometheus-exporter:1.4"),
            ]
        } else {
            vec![container(self.name, self.image)]
        };
        PodSpec {
            containers,
            ..Default::default()
        }
    }

    fn failing(&self) -> bool {
        self.name == "worker" && self.rollout == 0
    }

    fn deployment(&self) -> Deployment {
        let mut metadata = self.metadata();
        metadata.resource_version = Some(self.version.to_string());
        let labels = metadata.labels.clone();
        let ready = if self.failing() { 0 } else { self.replicas };
        Deployment {
            metadata,
            spec: Some(DeploymentSpec {
                replicas: Some(self.replicas),
                selector: LabelSelector {
                    match_labels: labels.clone(),
                    ..Default::default()
                },
                template: PodTemplateSpec {
                    metadata: Some(ObjectMeta {
                        labels,
                        ..Default::default()
                    }),
                    spec: Some(self.pod_spec()),
                },
                ..Default::default()
            }),
            status: Some(DeploymentStatus {
                replicas: Some(self.replicas),
                ready_replicas: Some(ready),
                available_replicas: Some(ready),
                updated_replicas: Some(self.replicas),
                ..Default::default()
            }),
        }
    }

    fn pod(&self, ordinal: i32) -> Pod {
        let hash = 0x7b9fd68b54 + self.id as u64 + self.rollout * 11;
        let mut metadata = self.metadata();
        metadata.name = Some(format!("{}-{hash:x}-p4c{ordinal:02x}", self.name));
        let mut spec = self.pod_spec();
        spec.node_name = Some(format!("worker-0{}", 1 + (ordinal - 1) % 3));
        let ready = !self.failing();
        let statuses = spec
            .containers
            .iter()
            .map(|c| ContainerStatus {
                name: c.name.clone(),
                image: c.image.clone().unwrap_or_default(),
                ready,
                restart_count: if ready { 0 } else { 4 },
                state: Some(if ready {
                    ContainerState {
                        running: Some(Default::default()),
                        ..Default::default()
                    }
                } else {
                    ContainerState {
                        waiting: Some(ContainerStateWaiting {
                            reason: Some("CrashLoopBackOff".into()),
                            message: None,
                        }),
                        ..Default::default()
                    }
                }),
                ..Default::default()
            })
            .collect();
        Pod {
            metadata,
            spec: Some(spec),
            status: Some(PodStatus {
                phase: Some("Running".into()),
                conditions: Some(vec![PodCondition {
                    type_: "Ready".into(),
                    status: if ready { "True" } else { "False" }.into(),
                    ..Default::default()
                }]),
                pod_ip: Some(format!("10.42.{}.{}", self.id, ordinal + 10)),
                container_statuses: Some(statuses),
                ..Default::default()
            }),
        }
    }

    fn service(&self) -> Service {
        let metadata = self.metadata();
        Service {
            spec: Some(ServiceSpec {
                type_: Some("ClusterIP".into()),
                cluster_ip: Some(format!("10.43.0.{}", self.id + 20)),
                selector: metadata.labels.clone(),
                ports: Some(vec![ServicePort {
                    port: self.port,
                    protocol: Some("TCP".into()),
                    target_port: Some(IntOrString::Int(self.port)),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            metadata,
            ..Default::default()
        }
    }
}

fn listing<T>(items: impl Iterator<Item = T>) -> Result<Listing<T>> {
    let limit = LIST_LIMIT as usize;
    let mut items: Vec<_> = items.take(limit + 1).collect();
    let truncated = items.len() > limit;
    items.truncate(limit);
    Ok(Listing { items, truncated })
}

impl Demo {
    fn apps<'a>(&'a self, ns: &'a str) -> Result<impl Iterator<Item = &'a Workload>> {
        if !NAMESPACES.contains(&ns) {
            return Err(MISSING);
        }
        Ok(self.0.iter().filter(move |w| w.ns == ns))
    }

    pub(super) fn namespaces(&self) -> Result<Listing<String>> {
        listing(NAMESPACES.into_iter().map(String::from))
    }

    pub(super) fn deployments(&self, ns: &str) -> Result<Listing<Deployment>> {
        listing(self.apps(ns)?.map(Workload::deployment))
    }

    pub(super) fn pods(&self, ns: &str) -> Result<Listing<Pod>> {
        listing(
            self.apps(ns)?
                .flat_map(|w| (1..=w.replicas).map(|i| w.pod(i))),
        )
    }

    pub(super) fn services(&self, ns: &str) -> Result<Listing<Service>> {
        listing(
            self.apps(ns)?
                .filter(|w| w.port != 0)
                .map(Workload::service),
        )
    }

    pub(super) fn deployment(&self, ns: &str, name: &str) -> Result<Deployment> {
        self.apps(ns)?
            .find(|w| w.name == name)
            .map(Workload::deployment)
            .ok_or(MISSING)
    }

    pub(super) fn logs(
        &self,
        ns: &str,
        pod: &str,
        container: &str,
        previous: bool,
    ) -> Result<String> {
        let target = self
            .pods(ns)?
            .items
            .into_iter()
            .find(|p| p.metadata.name.as_deref() == Some(pod))
            .ok_or(MISSING)?;
        let status = target
            .status
            .and_then(|s| s.container_statuses)
            .unwrap_or_default()
            .into_iter()
            .find(|c| c.name == container)
            .ok_or(MISSING)?;
        if previous && status.restart_count == 0 {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "容器尚未重启，没有上一次日志。",
            ));
        }
        let message = match container {
            "worker" if previous => {
                "[ERROR] queue unavailable: connection refused\n[ERROR] previous worker exited with code 1"
            }
            "worker" if !status.ready => {
                "[ERROR] queue unavailable: connection refused\n[ERROR] exiting with code 1"
            }
            "worker" => "[INFO] connected to queue\n[INFO] waiting for jobs",
            "metrics" => "[INFO] listening on :9113\n[INFO] GET /metrics 200",
            "nginx" => {
                "[notice] start worker processes\nGET / HTTP/1.1 200\nGET /healthz HTTP/1.1 200"
            }
            _ => "[INFO] configuration loaded\n[INFO] service ready",
        };
        Ok(format!("[演示] {ns}/{pod} · {container}\n{message}"))
    }

    pub(super) fn change(
        &mut self,
        ns: &str,
        name: &str,
        version: &str,
        change: Change,
    ) -> Result<()> {
        let w = self
            .0
            .iter_mut()
            .find(|w| w.ns == ns && w.name == name)
            .ok_or(MISSING)?;
        if version != w.version.to_string() {
            return Err(Error(
                StatusCode::CONFLICT,
                "工作负载已变化，请刷新后重试。",
            ));
        }
        match change {
            Change::Scale(n @ 0..=MAX_REPLICAS) => w.replicas = n,
            Change::Scale(_) => {
                return Err(Error(StatusCode::BAD_REQUEST, "副本数必须为 0 到 100。"));
            }
            Change::Restart => w.rollout += 1,
        }
        w.version += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_rollout_replaces_pods_and_rejects_stale_writes() {
        let mut demo = Demo::default();
        let ns = "default";
        let pod = "web-7b9fd68b54-p4c01";
        assert!(
            demo.logs(ns, pod, "metrics", false)
                .unwrap()
                .contains("/metrics")
        );
        assert!(demo.logs(ns, pod, "api", false).is_err());
        assert!(demo.logs("monitoring", pod, "nginx", false).is_err());
        demo.change(ns, "web", "1201", Change::Restart).unwrap();
        assert!(demo.logs(ns, pod, "nginx", false).is_err());
        assert_eq!(
            demo.change(ns, "web", "1201", Change::Scale(0))
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(demo.pods(ns).unwrap().items.len(), 5);
        demo.change(ns, "web", "1202", Change::Scale(0)).unwrap();
        assert_eq!(demo.pods(ns).unwrap().items.len(), 3);
        assert_eq!(demo.services(ns).unwrap().items.len(), 2);
        assert!(demo.deployments("sandbox").unwrap().items.is_empty());
    }
}
