//! Only a fixed image and fixed paths ever reach Docker. Credentials live in
//! the container layer, never in inspect, process arguments or job receipts.
use super::{METHOD, NAME, NodeInfo, valid_host};
use crate::{
    engine::{Engine, explain, validate_id},
    jobs::Job,
    model::Action,
};
use bollard::{
    errors::Error,
    models::{
        ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum as State,
        HostConfig, PortBinding, PortMap, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{CreateContainerOptionsBuilder, UploadToContainerOptionsBuilder},
};
use serde_json::json;
#[cfg(test)]
mod tests;
use std::{collections::HashMap, io::Read, time::Duration};

const REPO: &str = "ghcr.io/shadowsocks/ssserver-rust";
// v1.25.0 multi-platform index (amd64, arm64 and 386).
pub(super) const DIGEST: &str =
    "sha256:22240c07d8ce3a36421ede770bd775dcc5fc56d5d829943196957b05452dc36f";
const LABEL: &str = "io.perch.shadowrocket.v1";
const CONFIG: &str = "/perch-ss.json";
const PORTS: [&str; 2] = ["8388/tcp", "8388/udp"];
const CONFLICT: &str =
    "同名容器或配置与 Perch 节点不符。请在应用管理中核对镜像、标签和端口，不会覆盖或接管它。";
const INVALID: &str = "无法核实节点配置，请核对容器和日志。未导出凭据。";
const ACL: &str = "[outbound_block_list]
0.0.0.0/8
10.0.0.0/8
100.64.0.0/10
127.0.0.0/8
169.254.0.0/16
172.16.0.0/12
192.168.0.0/16
198.18.0.0/15
224.0.0.0/3
::/128
::1/128
::ffff:0:0/96
fc00::/7
fe80::/10
ff00::/8
";

fn bindings(port: u16) -> PortMap {
    PORTS
        .into_iter()
        .map(|p| {
            (
                p.to_owned(),
                Some(vec![PortBinding {
                    host_ip: Some("0.0.0.0".into()),
                    host_port: Some(port.to_string()),
                }]),
            )
        })
        .collect()
}

fn container(host: &str, port: u16) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(format!("{REPO}@{DIGEST}")),
        labels: Some(HashMap::from([(LABEL.into(), format!("{host}:{port}"))])),
        user: Some("65534:65534".into()),
        entrypoint: Some(vec!["/usr/bin/ssserver".into()]),
        cmd: Some(
            ["-c", CONFIG, "--acl", "/perch-ss.acl"]
                .map(String::from)
                .to_vec(),
        ),
        exposed_ports: Some(PORTS.map(String::from).to_vec()),
        host_config: Some(HostConfig {
            port_bindings: Some(bindings(port)),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges=true".into()]),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn parse(info: ContainerInspectResponse) -> Option<NodeInfo> {
    let id = info.id?;
    validate_id(&id).ok()?;
    let cfg = info.config?;
    let labels = cfg.labels?;
    let (host, port) = labels.get(LABEL)?.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let expected = container(host, port);
    let settings = info.host_config?;
    if info.name? != format!("/{NAME}")
        || !valid_host(host)
        || port < 1024
        || cfg.image != expected.image
        || cfg.user != expected.user
        || cfg.entrypoint != expected.entrypoint
        || cfg.cmd != expected.cmd
        || settings.port_bindings? != bindings(port)
        || settings.auto_remove == Some(true)
        || settings.privileged == Some(true)
        || settings.binds.is_some_and(|v| !v.is_empty())
        || info.mounts.is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let state = info.state?.status?;
    let published = info
        .network_settings
        .and_then(|n| n.ports)
        .is_some_and(|p| p == bindings(port));
    Some(NodeInfo {
        id,
        host: host.to_owned(),
        port,
        state,
        published,
    })
}

pub(super) async fn inspect(engine: &Engine) -> Result<Option<NodeInfo>, String> {
    match engine.0.inspect_container(NAME, None).await {
        Err(Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok(None),
        Err(e) => Err(explain(e)),
        Ok(info) => parse(info).map(Some).ok_or_else(|| CONFLICT.into()),
    }
}

fn config(password: &str) -> serde_json::Value {
    json!({"server":"0.0.0.0","server_port":8388,"mode":"tcp_and_udp","method":METHOD,"password":password})
}

fn archive(password: &str) -> std::io::Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    let data = config(password).to_string();
    for (path, text) in [("perch-ss.json", data.as_str()), ("perch-ss.acl", ACL)] {
        let mut header = tar::Header::new_ustar();
        header.set_uid(65534);
        header.set_gid(65534);
        header.set_mode(0o400);
        header.set_size(text.len() as u64);
        header.set_cksum();
        tar.append_data(&mut header, path, text.as_bytes())?;
    }
    tar.into_inner()
}

fn extract(bytes: &[u8]) -> Option<String> {
    let mut tar = tar::Archive::new(bytes);
    let mut entries = tar.entries().ok()?;
    let mut file = entries.next()?.ok()?;
    if !file.header().entry_type().is_file()
        || file.path().ok()?.to_str()? != "perch-ss.json"
        || file.size() > 1024
    {
        return None;
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&data).ok()?;
    let pass = value["password"].as_str()?;
    (pass.len() == 32
        && pass
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && config(pass) == value)
        .then(|| pass.to_owned())
}

pub(super) async fn password(engine: &Engine, id: &str) -> Result<String, String> {
    let bytes = engine.read_volume(id, CONFIG).await?;
    extract(&bytes).ok_or_else(|| INVALID.into())
}

async fn initialize(engine: &Engine, id: &str, bytes: Vec<u8>) -> Result<(), String> {
    let opts = UploadToContainerOptionsBuilder::new()
        .path("/")
        .copy_uidgid("1")
        .no_overwrite_dir_non_dir("1")
        .build();
    engine
        .0
        .upload_to_container(id, Some(opts), bollard::body_full(bytes.into()))
        .await
        .map_err(explain)?;
    engine.act(id, Action::Start).await
}

pub(super) async fn deploy(
    app: &crate::App,
    engine: &Engine,
    host: &str,
    port: u16,
    job: &Job,
) -> Result<String, String> {
    if inspect(engine).await?.is_some() {
        return Err(super::CHANGED.into());
    }
    engine.pull_image(REPO, DIGEST, job).await?;
    let _guard = app.node.writes.lock().await;
    if app.node.ops.access.read_only() || inspect(engine).await?.is_some() {
        return Err(super::CHANGED.into());
    }
    job.step("创建非特权容器，写入随机密码和出站限制");
    let bytes = archive(&super::secret()).map_err(|_| "生成配置失败，未创建容器。")?;
    let opts = CreateContainerOptionsBuilder::new().name(NAME).build();
    let id = engine
        .0
        .create_container(Some(opts), container(host, port))
        .await
        .map_err(explain)?
        .id;
    validate_id(&id)?;
    if let Err(err) = initialize(engine, &id, bytes).await {
        // Never force-remove on an ambiguous timeout or touch a replacement by name.
        return if engine.remove_stopped(&id).await.is_ok() {
            Err(format!("{err} 已移除本次未启动的容器。"))
        } else {
            job.attach(&id);
            Err(format!("{err} 未确认清理完成，请先复查容器和端口。"))
        };
    }
    job.attach(&id);
    job.step("核对容器状态和 TCP、UDP 映射");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let node = inspect(engine).await?.ok_or(super::CHANGED)?;
    if node.id != id || node.state != State::RUNNING || !node.published {
        return Err("尚未确认容器稳定运行和双协议映射，请复查节点及容器日志。".into());
    }
    Ok("容器运行中，TCP、UDP 端口已映射。请导入手机并用移动网络测试。".into())
}
