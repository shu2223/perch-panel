//! Local Docker Engine adapter. Never take a Docker URI, mount path or shell command from a request.
mod platform;
pub(crate) use platform::{LocalImage, Platform};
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

use crate::{
    jobs::Job,
    model::{Action, Installation, Plan, Resource, ResourceLimits, SavedVolume, Service, Snapshot},
};
use bollard::models::{Volume, VolumeCreateRequest};

#[derive(Clone)]
pub struct Engine(pub(crate) Docker);

/// The process view only needs these three labels. Drop inspect metadata here.
pub(crate) struct ProcessOwner {
    pub name: String,
    pub image: String,
    pub project: Option<String>,
}

fn owner_labels(id: &str, info: bollard::models::ContainerInspectResponse) -> Option<ProcessOwner> {
    use bollard::models::ContainerStateStatusEnum::{PAUSED, RUNNING};
    let state = info.state?;
    if info.id.as_deref() != Some(id)
        || state.running != Some(true)
        || !matches!(state.status, Some(PAUSED | RUNNING))
    {
        return None;
    }
    let config = info.config?;
    let name = info.name?;
    let name = name.trim_start_matches('/');
    let image = config.image?;
    if name.is_empty() || image.is_empty() {
        return None;
    }
    Some(ProcessOwner {
        name: name.to_owned(),
        image,
        project: config
            .labels
            .and_then(|mut labels| labels.remove("com.docker.compose.project")),
    })
}

pub(crate) const DENIED: &str = "Docker 访问权限不足。请在目标主机核对 Agent 运行身份和接口授权。";
pub(crate) const STOPPED: &str =
    "Docker 接口未监听。请检查 docker.service 和 docker.socket 的运行状态。";
pub(crate) const MISSING: &str =
    "未检测到 Docker Engine。可能未安装或使用了其他套接字，默认检查 /var/run/docker.sock。";
pub(crate) const TIMED_OUT: &str =
    "Docker 响应超时。操作可能还在进行，请先刷新状态，再决定是否重试。";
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
pub(crate) fn explain(error: Error) -> String {
    #[cfg(unix)]
    {
        let mut cause: Option<&dyn std::error::Error> = Some(&error);
        while let Some(e) = cause {
            if let Some(io) = e.downcast_ref::<std::io::Error>() {
                match io.kind() {
                    std::io::ErrorKind::PermissionDenied => return DENIED.into(),
                    std::io::ErrorKind::ConnectionRefused => return STOPPED.into(),
                    std::io::ErrorKind::TimedOut => return TIMED_OUT.into(),
                    _ => {}
                }
            }
            cause = e.source();
        }
    }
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
        } => DENIED,
        Error::DockerResponseServerError {
            status_code: 504, ..
        } => TIMED_OUT,
        Error::DockerResponseServerError {
            status_code: 503, ..
        } if read_gateway() => STOPPED,
        Error::DockerResponseServerError {
            status_code: 502, ..
        } if read_gateway() => MISSING,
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
pub(crate) fn validate_id(id: &str) -> Result<(), String> {
    if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("容器 ID 无效，请刷新后重新选择。".to_owned())
    }
}

pub(crate) fn valid_image_id(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .is_some_and(|h| validate_id(h).is_ok())
}

fn limits_match(host: &HostConfig, limits: ResourceLimits) -> bool {
    host.nano_cpus.unwrap_or_default() == limits.nano_cpus().unwrap_or_default()
        && host.memory.unwrap_or_default() == limits.bytes().unwrap_or_default()
        && host.cpu_quota.unwrap_or_default() <= 0
}
fn read_gateway() -> bool {
    std::env::var_os("PERCH_AGENT_SYSTEM").is_some()
        && std::env::var("PERCH_FLEET_LEVEL").as_deref() == Ok("read")
}

impl Engine {
    pub async fn connect() -> Result<Self, String> {
        #[cfg(unix)]
        let client = {
            let path = if read_gateway() {
                "/run/perch-agent-read.sock"
            } else {
                "/var/run/docker.sock"
            };
            if let Err(err) = std::fs::metadata(path) {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    return Err(DENIED.into());
                }
                if read_gateway() {
                    return Err("Docker 只读接口不可用，请检查 perch-agent-read.socket。".into());
                }
                let detected = [
                    "/usr/bin/dockerd",
                    "/usr/local/bin/dockerd",
                    "/lib/systemd/system/docker.service",
                    "/etc/systemd/system/docker.service",
                ]
                .iter()
                .any(|file| std::path::Path::new(file).exists());
                return Err(if detected { STOPPED } else { MISSING }.into());
            }
            Docker::connect_with_unix(path, 30, bollard::API_DEFAULT_VERSION)
        };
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

    pub async fn rename(&self, id: &str, name: &str) -> Result<(), String> {
        validate_id(id)?;
        let opt = bollard::query_parameters::RenameContainerOptionsBuilder::new()
            .name(name)
            .build();
        bounded(30, async {
            self.0.rename_container(id, opt).await.map_err(explain)
        })
        .await
    }
    pub async fn remove_stopped(&self, id: &str) -> Result<(), String> {
        validate_id(id)?;
        let options = bollard::query_parameters::RemoveContainerOptionsBuilder::new()
            .force(false)
            .v(false)
            .build();
        bounded(30, async {
            self.0
                .remove_container(id, Some(options))
                .await
                .map_err(explain)
        })
        .await
    }
    pub async fn digest(&self, plan: &Plan) -> Result<String, String> {
        self.image_id(plan.image).await
    }
    async fn image_details(&self, name: &str) -> Result<bollard::models::ImageInspect, String> {
        bounded(10, async {
            self.0
                .inspect_image(name, None::<bollard::query_parameters::InspectImageOptions>)
                .await
                .map_err(explain)
        })
        .await
    }
    pub(crate) async fn image_id(&self, name: &str) -> Result<String, String> {
        self.image_details(name)
            .await?
            .id
            .filter(|v| valid_image_id(v))
            .ok_or_else(|| "未能核对本地镜像标识。".into())
    }
    pub async fn limits_match(&self, id: &str, limits: ResourceLimits) -> Result<bool, String> {
        validate_id(id)?;
        let actual = bounded(8, async {
            self.0.inspect_container(id, None).await.map_err(explain)
        })
        .await?;
        let host = actual
            .host_config
            .filter(|_| actual.id.as_deref() == Some(id))
            .ok_or("无法读取容器资源设置。")?;
        Ok(limits_match(&host, limits))
    }
    pub async fn verify_limits(&self, id: &str, plan: &Plan) -> Result<(), String> {
        if !self.limits_match(id, plan.limits).await? {
            return Err("Docker 当前的 CPU 或内存上限与模板不符。已停止操作，请核对外部修改和主机资源限制支持情况。".into());
        }
        Ok(())
    }
    pub async fn verify_template(&self, id: &str, plan: &Plan) -> Result<(), String> {
        self.verify_instance(id, plan, None).await
    }
    pub async fn verify_instance(
        &self,
        id: &str,
        plan: &Plan,
        expected_image: Option<&str>,
    ) -> Result<(), String> {
        validate_id(id)?;
        let container = bounded(10, async {
            self.0.inspect_container(id, None).await.map_err(explain)
        })
        .await?;
        let invalid = "容器与原部署模板不一致，已取消切换。请人工核查端口、挂载与运行配置。";
        if let Some(image) = expected_image
            && (!valid_image_id(image) || container.image.as_deref() != Some(image))
        {
            return Err("无法确认容器实际使用的镜像 ID，已取消切换。".into());
        }
        let host = container.host_config.ok_or(invalid)?;
        let ports = host.port_bindings.ok_or(invalid)?;
        let bindings = ports
            .get(&format!("{}/tcp", plan.internal))
            .and_then(|p| p.as_deref())
            .ok_or(invalid)?;
        if container.id.as_deref() != Some(id)
            || ports.len() != 1
            || bindings.len() != 1
            || bindings[0].host_ip.as_deref() != Some("127.0.0.1")
            || bindings[0].host_port.as_ref().and_then(|p| p.parse().ok()) != Some(plan.port)
            || host.auto_remove == Some(true)
            || host.privileged == Some(true)
            || host.binds.is_some_and(|v| !v.is_empty())
        {
            return Err(invalid.into());
        }
        let mounts = container.mounts.unwrap_or_default();
        match (&plan.volume, plan.data_path) {
            (None, None) if mounts.is_empty() => Ok(()),
            (Some(name), Some(path))
                if mounts.len() == 1
                    && mounts[0].name.as_ref() == Some(name)
                    && mounts[0].destination.as_deref() == Some(path)
                    && mounts[0].rw == Some(true) =>
            {
                Ok(())
            }
            _ => Err(invalid.into()),
        }
    }

    pub async fn running(&self) -> Result<Vec<Service>, String> {
        let opts = ListContainersOptionsBuilder::new().all(false).build();
        self.0
            .list_containers(Some(opts))
            .await
            .map_err(explain)
            .map(|items| items.into_iter().map(service).collect())
    }

    async fn selected(&self, key: &str, values: Vec<&str>) -> Result<Vec<Service>, String> {
        let opts = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&HashMap::from([(key, values)]))
            .build();
        bounded(12, async {
            self.0
                .list_containers(Some(opts))
                .await
                .map_err(explain)
                .map(|rows| rows.into_iter().map(service).collect())
        })
        .await
    }

    /// Project navigation needs only its containers, including stopped members.
    pub(crate) async fn compose_project(&self, project: &str) -> Result<Snapshot, String> {
        let tag = format!("com.docker.compose.project={project}");
        let mut services = self.selected("label", vec![&tag]).await?;
        services.retain(|s| s.project.as_deref() == Some(project));
        Ok(Snapshot {
            services,
            ..Default::default()
        })
    }

    /// Avoid listing the whole inventory to verify the owner of one PID.
    pub(crate) async fn process_owner(&self, id: &str) -> Option<ProcessOwner> {
        validate_id(id).ok()?;
        let info = self.0.inspect_container(id, None).await.ok()?;
        owner_labels(id, info)
    }

    // Recheck the exact ID even when the daemon supports prefix filters.
    pub async fn by_id(&self, id: &str) -> Result<Option<Service>, String> {
        validate_id(id)?;
        Ok(self
            .selected("id", vec![id])
            .await?
            .into_iter()
            .find(|row| row.id == id))
    }

    pub async fn by_ids(&self, first: &str, second: Option<&str>) -> Result<Vec<Service>, String> {
        validate_id(first)?;
        let mut ids = vec![first];
        if let Some(id) = second {
            validate_id(id)?;
            ids.push(id);
        }
        self.selected("id", ids).await
    }

    // A volume check must include *every* container using the volume, even a
    // stopped one outside Perch. An incomplete result never authorizes a swap.
    pub async fn replacement_snapshot(
        &self,
        source: &str,
        other: Option<&str>,
        plan: &Plan,
    ) -> Result<Snapshot, String> {
        let Some(volume) = plan.volume.as_deref() else {
            return Ok(Snapshot {
                services: self.by_ids(source, other).await?,
                ..Default::default()
            });
        };
        validate_id(source)?;
        if volume.len() > 80
            || !volume.starts_with("perch-")
            || !volume
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err("无法确认数据卷名称，已取消切换。".into());
        }
        let (services, detail) = tokio::try_join!(
            self.selected("volume", vec![volume]),
            bounded(10, async {
                self.0.inspect_volume(volume).await.map_err(explain)
            }),
        )?;
        let existing = saved_volume(&detail)
            .filter(|v| v.name == volume)
            .ok_or("数据卷与模板不符，已取消切换。")?;
        Ok(Snapshot {
            services,
            saved: vec![existing],
            ..Default::default()
        })
    }

    // Operations need current container and volume ownership. An unrelated
    // image or network catalog error must not interrupt those checks.
    pub async fn snapshot(&self) -> Result<Snapshot, String> {
        let containers = ListContainersOptionsBuilder::new().all(true).build();
        let (containers, volumes) = bounded(18, async {
            tokio::try_join!(
                self.0.list_containers(Some(containers)),
                self.0.list_volumes(None::<ListVolumesOptions>),
            )
            .map_err(explain)
        })
        .await?;

        let volume_warnings = volumes.warnings.is_some_and(|list| !list.is_empty());
        let volumes = volumes.volumes.unwrap_or_default();
        Ok(Snapshot {
            volume_warnings,
            saved: volumes.iter().filter_map(saved_volume).collect(),
            services: containers.into_iter().map(service).collect(),
            volumes: volumes
                .into_iter()
                .map(|volume| Resource {
                    name: volume.name,
                    detail: volume.driver,
                    project: volume.labels.get("com.docker.compose.project").cloned(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
    }

    pub async fn catalog(&self) -> Result<Snapshot, String> {
        let (inventory, (version, images, networks)) = tokio::try_join!(
            self.snapshot(),
            bounded(18, async {
                tokio::try_join!(
                    self.0.version(),
                    self.0.list_images(None::<ListImagesOptions>),
                    self.0.list_networks(None::<ListNetworksOptions>),
                )
                .map_err(explain)
            }),
        )?;
        Ok(Snapshot {
            version: version.version.unwrap_or_default(),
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
                        id: image.id,
                        project: image.labels.get("com.docker.compose.project").cloned(),
                        detail: format!("{:.1} MiB", image.size as f64 / 1_048_576.0),
                    }
                })
                .collect(),
            networks: networks
                .into_iter()
                .map(|network| Resource {
                    name: network.name.unwrap_or_default(),
                    id: network.id.unwrap_or_default(),
                    project: network
                        .labels
                        .and_then(|m| m.get("com.docker.compose.project").cloned()),
                    detail: network.driver.unwrap_or_default(),
                })
                .collect(),
            ..inventory
        })
    }

    pub async fn pull(&self, plan: &Plan, job: &Job) -> Result<(), String> {
        let (image, tag) = plan
            .image
            .rsplit_once(':')
            .filter(|(image, tag)| !image.is_empty() && !tag.is_empty() && !tag.contains('/'))
            .ok_or("部署模板未指定镜像标签。")?;
        self.pull_image(image, tag, job).await
    }

    pub(crate) async fn pull_image(&self, image: &str, tag: &str, job: &Job) -> Result<(), String> {
        job.step("拉取镜像");
        let options = CreateImageOptionsBuilder::new()
            .from_image(image)
            .tag(tag)
            .build();

        // Consume the entire stream. Docker may report a registry failure after its HTTP 200.
        let client = self.0.clone().with_timeout(Duration::from_secs(1200));
        bounded(1200, async {
            let mut stream = client.create_image(Some(options), None, None);
            while let Some(progress) = stream.try_next().await.map_err(explain)? {
                job.progress(&progress);
                if progress.error_detail.is_some() {
                    return Err("镜像仓库拒绝拉取，请检查镜像版本和仓库限制。".to_owned());
                }
            }
            Ok(())
        })
        .await
        .map_err(|err| {
            format!(
                "拉取 {image}{}{tag} 失败。{err}",
                if tag.starts_with("sha256:") { "@" } else { ":" }
            )
        })?;
        job.pulled();
        Ok(())
    }

    pub async fn create(
        &self,
        plan: &Plan,
        name: &str,
        previous: Option<&str>,
        digest: Option<&str>,
    ) -> Result<String, String> {
        self.create_with_volume(plan, name, previous, digest, false)
            .await
    }
    pub async fn empty_container(&self, plan: &Plan, digest: &str) -> Result<String, String> {
        if plan.volume.is_some() || plan.data_path.is_none() {
            return Err("恢复必须使用独立的新数据卷。".into());
        }
        self.create_with_volume(plan, &plan.name, None, Some(digest), true)
            .await
    }
    async fn create_with_volume(
        &self,
        plan: &Plan,
        name: &str,
        previous: Option<&str>,
        digest: Option<&str>,
        empty: bool,
    ) -> Result<String, String> {
        let mut body = config(plan);
        if empty {
            let mount = body
                .host_config
                .as_mut()
                .and_then(|h| h.mounts.as_mut())
                .and_then(|m| m.first_mut())
                .ok_or("未找到挂载设置。")?;
            mount.volume_options = Some(bollard::models::MountVolumeOptions {
                no_copy: Some(true),
                ..Default::default()
            });
        }
        if let Some(id) = previous {
            validate_id(id)?;
            body.labels
                .get_or_insert_default()
                .insert(PREVIOUS.into(), id.into());
        }
        if let Some(id) = digest {
            if !valid_image_id(id) {
                return Err("未能核对本地镜像标识。".into());
            }
            body.image = Some(id.into())
        }
        if let Some(volume) = body.labels.as_ref().and_then(|l| l.get(VOLUME)) {
            let actual = bounded(20, async {
                if plan.volume.is_some() {
                    self.0.inspect_volume(volume).await.map_err(explain)
                } else {
                    self.0
                        .create_volume(VolumeCreateRequest {
                            name: Some(volume.clone()),
                            driver: Some("local".into()),
                            labels: body.labels.clone(),
                            ..Default::default()
                        })
                        .await
                        .map_err(explain)
                }
            })
            .await?;
            if !saved_volume(&actual).is_some_and(|v| {
                v.name == *volume && v.app.image == plan.image && v.app.original == plan.name
            }) {
                return Err("数据卷标记与应用不符，已取消创建。".into());
            }
        }
        let options = CreateContainerOptionsBuilder::new().name(name).build();
        let created = bounded(30, async {
            self.0
                .create_container(Some(options), body)
                .await
                .map_err(explain)
        })
        .await?;
        validate_id(&created.id)?;
        Ok(created.id)
    }
    pub async fn read_volume(&self, id: &str, path: &'static str) -> Result<Vec<u8>, String> {
        validate_id(id)?;
        let opts = bollard::query_parameters::DownloadFromContainerOptionsBuilder::new()
            .path(path)
            .build();
        bounded(90, async {
            let mut stream = self.0.download_from_container(id, Some(opts));
            let mut raw = Vec::new();
            while let Some(chunk) = stream.try_next().await.map_err(explain)? {
                if raw.len().saturating_add(chunk.len()) > crate::files::volume::MAX {
                    return Err("数据卷归档超过 32 MiB。".into());
                }
                raw.extend_from_slice(&chunk);
            }
            Ok(raw)
        })
        .await
    }
    pub async fn write_new_volume(
        &self,
        id: &str,
        path: &'static str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        validate_id(id)?;
        let parent = match path {
            "/app/data" => "/app",
            "/var/www/FreshRSS/data" => "/var/www/FreshRSS",
            _ => return Err("不支持该挂载位置。".into()),
        };
        let opts = bollard::query_parameters::UploadToContainerOptionsBuilder::new()
            .path(parent)
            .copy_uidgid("1")
            .no_overwrite_dir_non_dir("1")
            .build();
        bounded(90, async {
            self.0
                .upload_to_container(id, Some(opts), bollard::body_full(bytes.into()))
                .await
                .map_err(explain)
        })
        .await
    }
    pub async fn launch(&self, plan: &Plan, job: &Job) -> Result<String, String> {
        job.step("创建容器和数据挂载");
        let id = self.create(plan, &plan.name, None, None).await?;
        job.attach(&id);
        if plan.limits != ResourceLimits::default() {
            job.step("核对 Docker 中的 CPU 和内存上限");
            self.verify_limits(&id, plan)
                .await
                .map_err(|msg| format!("{msg} 新容器尚未启动，数据卷已保留。"))?;
        }
        job.step("启动容器");
        // Leave the new container and volume intact for diagnosis on a start failure.
        self.act(&id, Action::Start).await.map_err(|err| {
            format!(
                "已创建容器 {}，但未确认启动成功。容器和数据已保留，请先查看状态。{err}",
                plan.name
            )
        })?;
        Ok(id)
    }
}

const APP: &str = "io.perch-panel.image";
const NAME: &str = "io.perch-panel.name";
const CPU: &str = "io.perch-panel.cpu-percent";
const MEMORY: &str = "io.perch-panel.memory-mib";
const PORT: &str = "io.perch-panel.port";
const VOLUME: &str = "io.perch-panel.data";
const PREVIOUS: &str = "io.perch-panel.previous";
fn installation(labels: &HashMap<String, String>) -> Option<Installation> {
    let name = labels.get(NAME)?;
    let volume = labels.get(VOLUME).cloned();
    if let Some(volume) = &volume {
        let nonce = volume.strip_prefix(&format!("perch-{name}-"))?;
        if nonce.len() != 16 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
    }
    let previous = labels.get(PREVIOUS).cloned();
    if let Some(id) = &previous {
        validate_id(id).ok()?
    }
    let limits = match (labels.get(CPU), labels.get(MEMORY)) {
        (None, None) => ResourceLimits::default(),
        (Some(cpu), Some(memory)) => {
            let limits = ResourceLimits::checked(cpu.parse().ok()?, memory.parse().ok()?)?;
            if &limits.cpu.to_string() != cpu || &limits.memory.to_string() != memory {
                return None;
            }
            limits
        }
        _ => return None,
    };
    Some(Installation {
        limits,
        original: name.clone(),
        image: labels.get(APP)?.clone(),
        port: labels.get(PORT)?.parse().ok()?,
        volume,
        previous,
    })
}
fn saved_volume(volume: &Volume) -> Option<SavedVolume> {
    let app = installation(&volume.labels)?;
    if volume.driver != "local"
        || !volume.options.is_empty()
        || app.volume.as_deref() != Some(&volume.name)
    {
        return None;
    }
    Some(SavedVolume {
        name: volume.name.clone(),
        app,
    })
}
fn config(plan: &Plan) -> ContainerCreateBody {
    let port = format!("{}/tcp", plan.internal);
    let mapping = PortBinding {
        host_ip: Some("127.0.0.1".into()),
        host_port: Some(plan.port.to_string()),
    };
    // A new installation must not silently reuse data from a previous one with the same name.
    let mut labels = HashMap::from([
        (APP.into(), plan.image.into()),
        (NAME.into(), plan.name.clone()),
        (PORT.into(), plan.port.to_string()),
    ]);
    if plan.limits != ResourceLimits::default() {
        labels.insert(CPU.into(), plan.limits.cpu.to_string());
        labels.insert(MEMORY.into(), plan.limits.memory.to_string());
    }
    let mounts = plan.data_path.map(|target| {
        let source = plan
            .volume
            .clone()
            .unwrap_or_else(|| format!("perch-{}-{:016x}", plan.name, rand::random::<u64>()));
        labels.insert(VOLUME.into(), source.clone());
        vec![Mount {
            typ: Some(MountType::VOLUME),
            source: Some(source),
            target: Some(target.into()),
            ..Default::default()
        }]
    });
    ContainerCreateBody {
        labels: Some(labels),
        image: Some(plan.image.into()),
        exposed_ports: Some(vec![port.clone()]),
        host_config: Some(HostConfig {
            nano_cpus: plan.limits.nano_cpus(),
            memory: plan.limits.bytes(),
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
    let volume_names = summary
        .mounts
        .iter()
        .flatten()
        .filter_map(|m| m.name.clone())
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
    let mut labels = summary.labels.unwrap_or_default();
    Service {
        volume_names,
        installed: installation(&labels),
        image_id: summary.image_id.unwrap_or_default(),
        one_off: labels
            .get("com.docker.compose.oneoff")
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1"),
        compose_service: labels.remove("com.docker.compose.service"),
        depends_on: labels
            .get("com.docker.compose.depends_on")
            .into_iter()
            .flat_map(|s| s.split(','))
            .filter_map(|raw| {
                raw.split(':')
                    .next()
                    .filter(|v| !v.is_empty())
                    .map(String::from)
            })
            .collect(),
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
        project: labels.remove("com.docker.compose.project"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{MountPoint, PortSummary, PortSummaryTypeEnum};

    #[test]
    fn process_owner_uses_exact_id_and_live_state_with_or_without_labels() {
        let id = "45".repeat(32);
        let mut item: bollard::models::ContainerInspectResponse =
            serde_json::from_value(serde_json::json!({
                "Id": id, "Name": "/web", "State":{"Status":"running","Running":true},
                "Config":{"Image":"web:2","Env":["TOKEN=private-demo"]}
            }))
            .unwrap();
        let owner = owner_labels(&id, item.clone()).unwrap();
        assert_eq!(
            (owner.name.as_str(), owner.image.as_str()),
            ("web", "web:2")
        );
        assert!(owner.project.is_none());
        assert!(owner_labels(&"00".repeat(32), item.clone()).is_none());
        item.config.as_mut().unwrap().labels =
            Some([("com.docker.compose.project".to_owned(), "blog".to_owned())].into());
        use bollard::models::ContainerStateStatusEnum::{PAUSED, RESTARTING};
        item.state.as_mut().unwrap().status = Some(PAUSED);
        assert_eq!(
            owner_labels(&id, item.clone()).unwrap().project.as_deref(),
            Some("blog")
        );
        item.state.as_mut().unwrap().running = Some(false);
        assert!(owner_labels(&id, item.clone()).is_none());
        item.state.as_mut().unwrap().running = Some(true);
        item.state.as_mut().unwrap().status = Some(RESTARTING);
        assert!(owner_labels(&id, item).is_none());
    }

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
            limits: Default::default(),
            volume: None,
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
    fn cpu_and_ram_limits_round_trip_through_docker_and_old_templates_stay_unlimited() {
        let mut plan = Plan {
            name: "small".into(),
            volume: None,
            image: "nginx:stable-alpine",
            internal: 80,
            port: 8220,
            data_path: None,
            limits: ResourceLimits::default(),
        };
        let old = config(&plan);
        let host = old.host_config.unwrap();
        assert!(host.nano_cpus.is_none() && host.memory.is_none() && host.memory_swap.is_none());
        assert_eq!(
            installation(&old.labels.unwrap()).unwrap().limits,
            ResourceLimits::default()
        );
        plan.limits = ResourceLimits::checked(25, 384).unwrap();
        let body = config(&plan);
        let mut host = body.host_config.unwrap();
        assert_eq!(host.memory, Some(384 * 1024 * 1024));
        assert_eq!(host.nano_cpus, Some(250_000_000));
        assert!(host.memory_swap.is_none() && limits_match(&host, plan.limits));
        host.memory = Some(0);
        assert!(!limits_match(&host, plan.limits));
        host.memory = plan.limits.bytes();
        host.cpu_quota = Some(50000);
        assert!(!limits_match(&host, plan.limits));
        let mut labels = body.labels.unwrap();
        assert_eq!(installation(&labels).unwrap().limits, plan.limits);
        labels.remove(CPU);
        assert!(installation(&labels).is_none());
        for value in ["NaN", "225", "-1", "050", "99999"] {
            labels.insert(CPU.into(), value.into());
            assert!(installation(&labels).is_none());
        }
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

    #[tokio::test]
    async fn filtered_inventory_checks_exact_ids_and_all_volume_users_without_a_catalog() {
        use axum::{
            Router,
            http::{StatusCode, Uri},
        };
        use serde_json::json;
        const VOL: &str = "perch-news-0123456789abcdef";
        async fn fake(uri: Uri) -> (StatusCode, String) {
            let query = uri.query().unwrap_or_default();
            let id = "a".repeat(64);
            let other = "b".repeat(64);
            let payload = if uri.path().ends_with("/containers/json") && query.contains("all=true")
            {
                if query.contains("filters=") && query.contains("volume") && query.contains(VOL) {
                    json!([
                        {"Id":id,"Names":["/news"],"State":"running","Mounts":[{"Name":VOL}]},
                        {"Id":other,"Names":["/another"],"State":"exited","Mounts":[{"Name":VOL}]}
                    ])
                } else if query.contains("filters=")
                    && query.contains("label")
                    && query.contains("com.docker.compose.project")
                    && query.contains("demo19")
                {
                    json!([
                        {"Id":id, "State":"exited","Labels":{"com.docker.compose.project":"demo19"}},
                        {"Id":other, "Labels":{"com.docker.compose.project":"demo19-old"}}
                    ])
                } else if query.contains("filters=") && query.contains(&id) {
                    // An extra prefix match from the server is never the target.
                    json!([{"Id":other,"Names":["/unrelated"]},{"Id":id,"Names":["/news"]}])
                } else {
                    json!([])
                }
            } else if uri.path().ends_with(&format!("/volumes/{VOL}")) {
                json!({"Name":VOL,"Driver":"local","Mountpoint":"/ignored","Scope":"local","Options":{},
                     "Labels":{(VOLUME):VOL,(NAME):"news",(PORT):"8055",(APP):"freshrss/freshrss:1"}})
            } else if uri.path().ends_with("/volumes") {
                json!({"Volumes":[]})
            } else {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    r#"{"message":"catalog-private"}"#.to_owned(),
                );
            };
            (StatusCode::OK, payload.to_string())
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(fake))
                .await
                .unwrap()
        });
        let e = Engine(Docker::connect_with_http(&addr, 3, bollard::API_DEFAULT_VERSION).unwrap());
        assert!(e.catalog().await.is_err());
        assert!(e.snapshot().await.is_ok());
        let project = e.compose_project("demo19").await.unwrap();
        assert_eq!(project.services.len(), 1);
        assert_eq!(project.services[0].state, "exited");
        let id = "a".repeat(64);
        let other = "b".repeat(64);
        assert_eq!(e.by_id(&id).await.unwrap().unwrap().name, "news");
        assert!(e.by_id(&other).await.unwrap().is_none());
        assert!(e.by_id("../other").await.is_err());
        assert!(e.by_ids(&id, Some("short")).await.is_err());
        let mut plan = Plan {
            name: "news".into(),
            image: "freshrss/freshrss:1",
            data_path: Some("/var/www/FreshRSS/data"),
            port: 8055,
            internal: 80,
            volume: Some(VOL.into()),
            limits: Default::default(),
        };
        let snap = e.replacement_snapshot(&id, None, &plan).await.unwrap();
        assert_eq!(snap.services.len(), 2);
        assert_eq!(snap.saved[0].name, VOL);
        assert_eq!(snap.services[1].volume_names, [VOL]);
        assert_eq!(snap.services[1].state, "exited");
        plan.volume = Some("perch-invalid/path".into());
        assert!(e.replacement_snapshot(&id, None, &plan).await.is_err());
        server.abort();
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
            limits: Default::default(),
            volume: None,
            name: "demo".into(),
            image: "nginx:alpine",
            internal: 80,
            port: 8080,
            data_path: None,
        };
        let job = Job::new("部署", plan.name.clone());
        engine.pull(&plan, &job).await.unwrap();
        let id = engine.launch(&plan, &job).await.unwrap();
        assert_eq!(id, ID);
        let snapshot = engine.catalog().await.unwrap();
        assert_eq!(snapshot.services[0].name, "demo");
        assert_eq!(snapshot.networks[0].name, "bridge");
        assert_eq!(engine.logs(&id).await.unwrap(), "OK\n");
        engine.act(&id, Action::Restart).await.unwrap();
        engine.act(&id, Action::Stop).await.unwrap();
        plan.image = "nginx:missing";
        assert!(engine.pull(&plan, &job).await.unwrap_err().contains("拉取"));
        server.abort();
    }
}
