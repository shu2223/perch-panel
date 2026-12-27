//! Local Docker Engine adapter. Never take a Docker URI, mount path or shell command from a request.
use std::{collections::HashMap, future::Future, time::Duration};

use bollard::{
    Docker,
    errors::Error,
    models::{
        ContainerCreateBody, ContainerSummary, HostConfig, Mount, MountType, PortBinding,
        RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, ListContainersOptionsBuilder,
        ListImagesOptions, ListNetworksOptions, ListVolumesOptions, LogsOptionsBuilder,
    },
};
use futures_util::TryStreamExt;
use tokio::time::timeout;

use crate::model::{Action, Plan, Resource, Service, Snapshot};

#[derive(Clone)]
pub struct Engine(pub(crate) Docker);

const TIMED_OUT: &str = "Docker 响应超时。操作可能还在进行，请先刷新状态，再决定是否重试。";
const LOG_LIMIT: usize = 64 * 1024;

async fn bounded<T>(
    seconds: u64,
    task: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    timeout(Duration::from_secs(seconds), task)
        .await
        .map_err(|_| TIMED_OUT.to_owned())?
}

// Daemon errors can contain registry URLs with credentials, host paths, or CLI arguments.
fn explain(error: Error) -> String {
    match error {
        Error::RequestTimeoutError => TIMED_OUT,
        Error::DockerResponseServerError { message, .. }
            if [
                "port is already allocated",
                "address already in use",
                "ports are not available",
                "failed to bind host port",
            ]
            .iter()
            .any(|part| message.to_ascii_lowercase().contains(part)) =>
        {
            "端口已被占用，请换一个端口，或先停止占用它的服务。"
        }
        Error::DockerResponseServerError {
            status_code: 404, ..
        } => "Docker 找不到指定的资源，请刷新后再试。",
        Error::DockerResponseServerError {
            status_code: 409, ..
        } => "名称已被使用，或容器状态已改变，请刷新后检查。",
        Error::DockerResponseServerError {
            status_code: 401 | 403,
            ..
        } => "Docker 拒绝了请求，请检查访问权限。",
        Error::DockerResponseServerError {
            status_code: 304, ..
        } => "容器已处于目标状态，请刷新。",
        Error::DockerResponseServerError { status_code, .. } => {
            return format!("Docker 无法完成请求（HTTP {status_code}），请检查 Docker 服务日志。");
        }
        Error::SocketNotFoundError(_) | Error::HyperLegacyError { .. } | Error::IOError { .. } => {
            "无法连接本机 Docker。请确认服务已启动，面板进程有权访问 Docker 接口。"
        }
        Error::DockerStreamError { .. } => "镜像仓库返回错误，请检查镜像版本、网络和仓库访问限制。",
        _ => "无法读取 Docker 响应，请检查引擎版本和运行状态。",
    }
    .to_owned()
}

// Bollard interpolates container IDs into an API path. Never pass arbitrary request text.
fn validate_id(id: &str) -> Result<(), String> {
    if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("容器 ID 无效，请刷新后重新选择。".to_owned())
    }
}

impl Engine {
    pub async fn connect() -> Result<Self, String> {
        #[cfg(unix)]
        let client =
            Docker::connect_with_unix("/var/run/docker.sock", 30, bollard::API_DEFAULT_VERSION);
        #[cfg(windows)]
        let client = Docker::connect_with_named_pipe(
            "//./pipe/docker_engine",
            30,
            bollard::API_DEFAULT_VERSION,
        );

        bounded(5, async {
            client
                .map_err(explain)?
                .negotiate_version()
                .await
                .map(Self)
                .map_err(explain)
        })
        .await
    }

    pub async fn logs(&self, id: &str) -> Result<String, String> {
        validate_id(id)?;
        let options = LogsOptionsBuilder::new()
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .tail("100")
            .build();
        bounded(10, async {
            let mut output = Vec::new();
            let mut stream = self.0.logs(id, Some(options));
            while let Some(frame) = stream.try_next().await.map_err(explain)? {
                let data = frame.as_ref();
                let available = LOG_LIMIT - output.len();
                if data.len() > available {
                    output.extend_from_slice(&data[..available]);
                    output.extend_from_slice("\n… 日志超过 64 KiB，已截断。".as_bytes());
                    break;
                }
                output.extend_from_slice(data);
            }
            Ok(String::from_utf8_lossy(&output).into_owned())
        })
        .await
    }

    pub async fn act(&self, id: &str, action: Action) -> Result<(), String> {
        validate_id(id)?;
        bounded(30, async {
            match action {
                Action::Start => self.0.start_container(id, None).await.map(|_| ()),
                Action::Stop => self.0.stop_container(id, None).await.map(|_| ()),
                Action::Restart => self.0.restart_container(id, None).await,
            }
            .map_err(explain)
        })
        .await
    }

    pub async fn snapshot(&self) -> Result<Snapshot, String> {
        let containers = ListContainersOptionsBuilder::new().all(true).build();
        let (version, containers, images, volumes, networks) = bounded(12, async {
            tokio::try_join!(
                self.0.version(),
                self.0.list_containers(Some(containers)),
                self.0.list_images(None::<ListImagesOptions>),
                self.0.list_volumes(None::<ListVolumesOptions>),
                self.0.list_networks(None::<ListNetworksOptions>),
            )
            .map_err(explain)
        })
        .await?;

        Ok(Snapshot {
            version: version.version.unwrap_or_default(),
            services: containers.into_iter().map(service).collect(),
            images: images
                .into_iter()
                .map(|image| {
                    let name = if image.repo_tags.is_empty() {
                        image
                            .id
                            .trim_start_matches("sha256:")
                            .chars()
                            .take(12)
                            .collect()
                    } else {
                        image.repo_tags.join(", ")
                    };
                    Resource {
                        name,
                        detail: format!("{:.1} MiB", image.size as f64 / 1_048_576.0),
                    }
                })
                .collect(),
            volumes: volumes
                .volumes
                .unwrap_or_default()
                .into_iter()
                .map(|volume| Resource {
                    name: volume.name,
                    detail: volume.driver,
                })
                .collect(),
            networks: networks
                .into_iter()
                .map(|network| Resource {
                    name: network.name.unwrap_or_default(),
                    detail: network.driver.unwrap_or_default(),
                })
                .collect(),
        })
    }

    pub async fn deploy(&self, plan: &Plan) -> Result<String, String> {
        let (image, tag) = plan
            .image
            .rsplit_once(':')
            .filter(|(image, tag)| !image.is_empty() && !tag.is_empty() && !tag.contains('/'))
            .ok_or("部署模板未指定镜像标签。")?;
        let options = CreateImageOptionsBuilder::new()
            .from_image(image)
            .tag(tag)
            .build();

        // Consume the entire stream. Docker may report a registry failure after its HTTP 200.
        bounded(300, async {
            let mut stream = self.0.create_image(Some(options), None, None);
            while let Some(progress) = stream.try_next().await.map_err(explain)? {
                if progress.error_detail.is_some() {
                    return Err("镜像仓库拒绝拉取，请检查镜像版本和仓库限制。".to_owned());
                }
            }
            Ok(())
        })
        .await
        .map_err(|err| format!("拉取 {} 失败。{err}", plan.image))?;

        let options = CreateContainerOptionsBuilder::new()
            .name(&plan.name)
            .build();
        let created = bounded(30, async {
            self.0
                .create_container(Some(options), config(plan))
                .await
                .map_err(explain)
        })
        .await?;
        // Leave the new container and volume intact for diagnosis on a start failure.
        self.act(&created.id, Action::Start).await.map_err(|err| {
            format!(
                "已创建容器 {}，但未确认启动成功。容器和数据已保留，请先查看状态。{err}",
                plan.name
            )
        })?;
        Ok(created.id)
    }
}

fn config(plan: &Plan) -> ContainerCreateBody {
    let port = format!("{}/tcp", plan.internal);
    let mapping = PortBinding {
        host_ip: Some("127.0.0.1".into()),
        host_port: Some(plan.port.to_string()),
    };
    // A new installation must not silently reuse data from a previous one with the same name.
    let mounts = plan.data_path.map(|target| {
        vec![Mount {
            typ: Some(MountType::VOLUME),
            source: Some(format!(
                "perch-{}-{:016x}",
                plan.name,
                rand::random::<u64>()
            )),
            target: Some(target.into()),
            ..Default::default()
        }]
    });
    ContainerCreateBody {
        image: Some(plan.image.into()),
        exposed_ports: Some(vec![port.clone()]),
        host_config: Some(HostConfig {
            port_bindings: Some(HashMap::from([(port, Some(vec![mapping]))])),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
                ..Default::default()
            }),
            mounts,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn service(summary: ContainerSummary) -> Service {
    let id = summary.id.unwrap_or_default();
    let name = summary
        .names
        .unwrap_or_default()
        .into_iter()
        .next()
        .map(|name| name.trim_start_matches('/').to_owned())
        .unwrap_or_else(|| id.chars().take(12).collect());
    let ports = summary
        .ports
        .unwrap_or_default()
        .into_iter()
        .filter_map(|port| {
            let public = port.public_port?;
            let ip = port
                .ip
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "0.0.0.0".into());
            let host = if ip.contains(':') {
                format!("[{ip}]")
            } else {
                ip
            };
            let protocol = port
                .typ
                .unwrap_or(bollard::models::PortSummaryTypeEnum::TCP);
            Some(format!(
                "{host}:{public} → {}/{protocol}",
                port.private_port
            ))
        })
        .collect();
    let mounts = summary
        .mounts
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mount| {
            let from = mount
                .name
                .filter(|s| !s.is_empty())
                .or_else(|| mount.source.filter(|s| !s.is_empty()))
                .or_else(|| mount.typ.map(|kind| kind.to_string()))?;
            let to = mount.destination?;
            let access = if mount.rw == Some(false) {
                "（只读）"
            } else {
                ""
            };
            Some(format!("{from} → {to}{access}"))
        })
        .collect();
    let mut networks: Vec<_> = summary
        .network_settings
        .and_then(|s| s.networks)
        .unwrap_or_default()
        .into_keys()
        .collect();
    networks.sort_unstable();
    Service {
        id,
        name,
        image: summary.image.unwrap_or_default(),
        state: summary
            .state
            .map(|state| state.to_string())
            .unwrap_or_default(),
        status: summary.status.unwrap_or_default(),
        ports,
        mounts,
        networks,
        project: summary
            .labels
            .and_then(|mut labels| labels.remove("com.docker.compose.project")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{MountPoint, PortSummary, PortSummaryTypeEnum};

    #[test]
    fn only_full_container_ids_can_be_used_as_paths() {
        assert!(validate_id(&"a1".repeat(32)).is_ok());
        for invalid in [
            "",
            "my-service",
            "abc123",
            &"/".repeat(64),
            "../images/json",
        ] {
            assert!(validate_id(invalid).is_err());
        }
    }

    #[test]
    fn deployment_has_loopback_only_and_new_docker_managed_storage() {
        let plan = Plan {
            name: "site".into(),
            image: "nginx:alpine",
            internal: 80,
            port: 8080,
            data_path: Some("/usr/share/nginx/html"),
        };
        let host = config(&plan).host_config.unwrap();
        let ports = host.port_bindings.unwrap();
        assert_eq!(ports.len(), 1);
        let mapping = ports["80/tcp"].as_ref().unwrap();
        assert_eq!(mapping.len(), 1);
        assert_eq!(mapping[0].host_ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(mapping[0].host_port.as_deref(), Some("8080"));
        assert_eq!(
            host.restart_policy.unwrap().name,
            Some(RestartPolicyNameEnum::UNLESS_STOPPED)
        );
        assert!(host.binds.is_none());
        assert!(!host.privileged.unwrap_or(false));
        let mounts = host.mounts.unwrap();
        assert_eq!(mounts[0].typ, Some(MountType::VOLUME));
        assert_eq!(mounts[0].target.as_deref(), plan.data_path);
        assert!(
            mounts[0]
                .source
                .as_deref()
                .unwrap()
                .starts_with("perch-site-")
        );
        let other = config(&plan).host_config.unwrap().mounts.unwrap();
        assert_ne!(mounts[0].source, other[0].source);
        let transient = Plan {
            data_path: None,
            ..plan
        };
        assert!(config(&transient).host_config.unwrap().mounts.is_none());
    }

    #[test]
    fn summary_omits_unpublished_ports_and_private_labels() {
        let result = service(ContainerSummary {
            names: Some(vec!["/demo".to_owned()]),
            labels: Some(HashMap::from([
                ("com.docker.compose.project".into(), "blog".into()),
                ("private".into(), "sensitive".into()),
            ])),
            ports: Some(vec![
                PortSummary {
                    private_port: 22,
                    ..Default::default()
                },
                PortSummary {
                    ip: Some("127.0.0.1".into()),
                    private_port: 80,
                    public_port: Some(8080),
                    typ: Some(PortSummaryTypeEnum::TCP),
                },
                PortSummary {
                    ip: Some("::".into()),
                    private_port: 53,
                    public_port: Some(1053),
                    typ: Some(PortSummaryTypeEnum::UDP),
                },
            ]),
            mounts: Some(vec![MountPoint {
                name: Some("files".into()),
                source: Some("/var/lib/docker/volumes/files/_data".into()),
                destination: Some("/data".into()),
                rw: Some(false),
                ..Default::default()
            }]),
            ..Default::default()
        });
        assert_eq!(result.name, "demo");
        assert_eq!(result.project.as_deref(), Some("blog"));
        assert_eq!(
            result.ports,
            ["127.0.0.1:8080 → 80/tcp", "[::]:1053 → 53/udp"]
        );
        assert_eq!(result.mounts, ["files → /data（只读）"]);
    }

    #[test]
    fn port_conflict_is_explained_without_repeating_daemon_details() {
        let result = explain(Error::DockerResponseServerError {
            status_code: 500,
            message: "private-data: bind: address already in use".into(),
        });
        assert!(result.contains("端口"));
        assert!(!result.contains("private-data"));
    }

    // Test-only loopback transport. No local Docker instance is needed or contacted.
    #[tokio::test(flavor = "current_thread")]
    async fn negotiated_api_can_deploy_inspect_and_control() {
        use axum::{
            Router,
            http::{Method, StatusCode, Uri},
        };

        const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        async fn fake(method: Method, uri: Uri, body: String) -> (StatusCode, String) {
            let path = uri.path().replace(ID, "id");
            let query = uri.query().unwrap_or_default();
            let payload = match (method.as_str(), path.as_str()) {
                ("GET", "/version" | "/v1.49/version") => {
                    r#"{"Version":"28.2.1","ApiVersion":"1.49"}"#
                }
                ("GET", "/v1.49/containers/json") if query.contains("all=true") => {
                    r#"[{"Names":["/demo"],"Image":"nginx:alpine","State":"running"}]"#
                }
                ("GET", "/v1.49/images/json") => "[]",
                ("GET", "/v1.49/volumes") => r#"{"Volumes":[]}"#,
                ("GET", "/v1.49/networks") => r#"[{"Name":"bridge","Driver":"bridge"}]"#,
                ("GET", "/v1.49/containers/id/json") => r#"{"Config":{"Tty":false}}"#,
                ("GET", "/v1.49/containers/id/logs") if query.contains("tail=100") => {
                    "\x01\0\0\0\0\0\0\x03OK\n"
                }
                ("POST", "/v1.49/images/create") if query.contains("tag=missing") => {
                    "{\"errorDetail\":{\"message\":\"denied\"}}\n"
                }
                ("POST", "/v1.49/images/create") if query.contains("tag=alpine") => {
                    "{\"status\":\"Pulled\"}\n"
                }
                ("POST", "/v1.49/containers/create")
                    if body.contains(r#""HostIp":"127.0.0.1""#) =>
                {
                    return (
                        StatusCode::CREATED,
                        format!(r#"{{"Id":"{ID}","Warnings":[]}}"#),
                    );
                }
                (
                    "POST",
                    "/v1.49/containers/id/start"
                    | "/v1.49/containers/id/restart"
                    | "/v1.49/containers/id/stop",
                ) => return (StatusCode::NO_CONTENT, String::new()),
                _ => return (StatusCode::BAD_REQUEST, "unexpected request".into()),
            };
            (StatusCode::OK, payload.to_owned())
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(fake);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Docker::connect_with_http(&addr, 3, bollard::API_DEFAULT_VERSION).unwrap();
        let engine = Engine(client.negotiate_version().await.unwrap());
        let mut plan = Plan {
            name: "demo".into(),
            image: "nginx:alpine",
            internal: 80,
            port: 8080,
            data_path: None,
        };
        let id = engine.deploy(&plan).await.unwrap();
        assert_eq!(id, ID);
        let snapshot = engine.snapshot().await.unwrap();
        assert_eq!(snapshot.services[0].name, "demo");
        assert_eq!(snapshot.networks[0].name, "bridge");
        assert_eq!(engine.logs(&id).await.unwrap(), "OK\n");
        engine.act(&id, Action::Restart).await.unwrap();
        engine.act(&id, Action::Stop).await.unwrap();
        plan.image = "nginx:missing";
        assert!(engine.deploy(&plan).await.unwrap_err().contains("拉取"));
        server.abort();
    }
}
