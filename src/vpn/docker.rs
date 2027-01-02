//! Only a fixed image and fixed paths ever reach Docker. Credentials live in
//! the container layer, never in inspect, process arguments or job receipts.
use super::{Client, NAME, NodeInfo, Pair, pair::FILES, valid_host};
use crate::{
    engine::{Engine, explain, validate_id},
    jobs::Job,
    model::Action,
};
use bollard::models::{DeviceMapping, HealthConfig, HealthStatusEnum};
use bollard::{
    errors::Error,
    models::{
        ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum as State,
        HostConfig, PortBinding, PortMap, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{CreateContainerOptionsBuilder, UploadToContainerOptionsBuilder},
};
use sha2::{Digest, Sha256};
#[cfg(test)]
mod tests;
use std::{collections::HashMap, io::Read, time::Duration};

pub(super) const REPO: &str = "nicolaka/netshoot";
// v0.17, multi-platform index. Supplies iproute2, nftables and the health probe.
pub(super) const DIGEST: &str =
    "sha256:7c6d613e96cbd29bc74f2d1d35035eeb2ec5e7b1cfbbc3277bd697bc3db7b40a";
const LABEL: &str = "io.perch.aerop.v31";
const FINGERPRINT: &str = "io.perch.client.sha256";
const CLIENT: &str = "/perch-client.json";
fn ports(port: u16) -> [String; 2] {
    [format!("{port}/tcp"), format!("{port}/udp")]
}
const CONFLICT: &str =
    "同名容器或配置与 Perch 节点不符。请在应用管理中核对镜像、标签和端口，不会覆盖或接管它。";
const INVALID: &str = "无法核实节点配置，请核对容器和日志。未导出凭据。";
fn bindings(port: u16) -> PortMap {
    ports(port)
        .into_iter()
        .map(|p| {
            (
                p,
                Some(vec![PortBinding {
                    host_ip: Some("0.0.0.0".into()),
                    host_port: Some(port.to_string()),
                }]),
            )
        })
        .collect()
}

fn container(host: &str, port: u16, fingerprint: &str) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(format!("{REPO}@{DIGEST}")),
        labels: Some(HashMap::from([
            (LABEL.into(), format!("{host}:{port}")),
            (FINGERPRINT.into(), fingerprint.into()),
        ])),
        user: Some("0:0".into()),
        working_dir: Some("/".into()),
        entrypoint: Some(vec!["/perch-node".into()]),
        cmd: Some(vec!["--aerop31-node".into()]),
        healthcheck: Some(HealthConfig {
            test: Some(vec![
                "CMD-SHELL".into(),
                format!(
                    "if test -e /sys/class/net/ap31 && nft list table inet aerop3_link_ap31 >/dev/null 2>&1; then echo connected; else ss -H -4 -ltn 'sport = :{port}' | grep -q . && echo listening; fi"
                ),
            ]),
            interval: Some(5_000_000_000),
            timeout: Some(2_000_000_000),
            retries: Some(2),
            ..Default::default()
        }),
        exposed_ports: Some(ports(port).to_vec()),
        host_config: Some(HostConfig {
            port_bindings: Some(bindings(port)),
            network_mode: Some("bridge".into()),
            devices: Some(vec![DeviceMapping {
                path_on_host: Some("/dev/net/tun".into()),
                path_in_container: Some("/dev/net/tun".into()),
                cgroup_permissions: Some("rw".into()),
            }]),
            // A forced restart loses the TUN and nft state. Discard its ownership
            // markers too, without touching the paired identities.
            tmpfs: Some(HashMap::from([(
                "/run".into(),
                "nosuid,nodev,noexec,size=1m".into(),
            )])),
            sysctls: Some(HashMap::from([
                ("net.ipv4.ip_forward".into(), "1".into()),
                ("net.ipv6.conf.default.disable_ipv6".into(), "0".into()),
                ("net.ipv6.conf.all.disable_ipv6".into(), "0".into()),
                ("net.ipv6.conf.all.forwarding".into(), "1".into()),
                ("net.ipv6.conf.default.accept_ra".into(), "2".into()),
            ])),
            cap_add: Some(vec!["NET_ADMIN".into()]),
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
    let fingerprint = labels.get(FINGERPRINT)?.clone();
    validate_id(&fingerprint).ok()?;
    let expected = container(host, port, &fingerprint);
    let settings = info.host_config?;
    let policy = expected.host_config?;
    if info.name? != format!("/{NAME}")
        || !valid_host(host, false)
        || port < 1024
        || cfg.image != expected.image
        || cfg.user != expected.user
        || cfg.entrypoint != expected.entrypoint
        || cfg.cmd != expected.cmd
        || cfg.healthcheck?.test != expected.healthcheck?.test
        || settings.network_mode != policy.network_mode
        || settings.devices != policy.devices
        || settings.cap_add != policy.cap_add
        || settings.cap_drop != policy.cap_drop
        || settings.tmpfs != policy.tmpfs
        || settings.sysctls != policy.sysctls
        || settings.security_opt != policy.security_opt
        || settings.publish_all_ports == Some(true)
        || settings.port_bindings? != bindings(port)
        || settings.auto_remove == Some(true)
        || settings.privileged == Some(true)
        || settings.binds.is_some_and(|v| !v.is_empty())
        || settings.mounts.is_some_and(|v| !v.is_empty())
        || info.mounts.is_some_and(|v| {
            v.iter().any(|m| {
                m.typ.as_deref() != Some("tmpfs") || m.destination.as_deref() != Some("/run")
            })
        })
    {
        return None;
    }
    let status = info.state?;
    let state = status.status?;
    let healthy = state == State::RUNNING
        && status.health.as_ref().and_then(|v| v.status) == Some(HealthStatusEnum::HEALTHY);
    let connected = healthy
        && status
            .health
            .and_then(|h| h.log)
            .and_then(|l| l.into_iter().last())
            .and_then(|l| l.output)
            .is_some_and(|m| m.trim() == "connected");
    let published = info
        .network_settings
        .and_then(|n| n.ports)
        .is_some_and(|p| p == bindings(port));
    Some(NodeInfo {
        native: false,
        failed: false,
        id,
        host: host.to_owned(),
        port,
        state,
        published,
        healthy,
        connected,
        fingerprint,
        restart_expected: settings.restart_policy.and_then(|v| v.name)
            == Some(RestartPolicyNameEnum::UNLESS_STOPPED),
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

fn archive(pair: &Pair, executable: &[u8]) -> std::io::Result<(Vec<u8>, String)> {
    let mut tar = tar::Builder::new(Vec::new());
    let client = serde_json::to_vec(&pair.client)?;
    let fingerprint = format!("{:x}", Sha256::digest(&client));
    let mut append = |path: &str, data: &[u8], mode: u32| -> std::io::Result<()> {
        let mut h = tar::Header::new_ustar();
        h.set_uid(0);
        h.set_gid(0);
        h.set_mode(mode);
        h.set_size(data.len() as u64);
        tar.append_data(&mut h, path, data)
    };
    append(&CLIENT[1..], &client, 0o400)?;
    append("perch-node", executable, 0o500)?;
    for (name, data) in FILES.iter().zip(&pair.server) {
        append(&format!("perch-server/{name}"), data, 0o400)?;
    }
    Ok((tar.into_inner()?, fingerprint))
}

fn extract(bytes: &[u8], fingerprint: &str) -> Option<Client> {
    let mut tar = tar::Archive::new(bytes);
    let mut entries = tar.entries().ok()?;
    let mut f = entries.next()?.ok()?;
    if !f.header().entry_type().is_file()
        || f.path().ok()?.to_str()? != &CLIENT[1..]
        || f.size() > 65536
    {
        return None;
    }
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    if format!("{:x}", Sha256::digest(&data)) != fingerprint {
        return None;
    }
    serde_json::from_slice(&data).ok()
}
pub(super) async fn client(engine: &Engine, node: &NodeInfo) -> Result<Client, String> {
    let bytes = engine.read_volume(&node.id, CLIENT).await?;
    extract(&bytes, &node.fingerprint).ok_or_else(|| INVALID.into())
}

// The release binary is static musl and already matches the managed host's CPU.
// Read the running inode, not a possibly replaced filesystem path.
fn payload(pair: Pair) -> Result<(Vec<u8>, String), String> {
    #[cfg(test)]
    let binary = b"test-fixture".to_vec();
    #[cfg(all(not(test), target_os = "linux", target_env = "musl"))]
    let binary = std::fs::read("/proc/self/exe").map_err(|_| "无法读取本机 Perch 程序。")?;
    #[cfg(all(not(test), not(all(target_os = "linux", target_env = "musl"))))]
    let binary = Err::<Vec<u8>, _>("需要 Linux musl 版 Perch，未部署节点。")?;
    archive(&pair, &binary).map_err(|_| "生成 P3.1 配置失败，未创建容器。".into())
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
    pair: Pair,
    job: &Job,
) -> Result<String, String> {
    if inspect(engine).await?.is_some() {
        return Err(super::CHANGED.into());
    }
    let (bytes, fingerprint) = tokio::task::spawn_blocking(move || payload(pair))
        .await
        .map_err(|_| "生成部署包失败。")??;
    engine.pull_image(REPO, DIGEST, job).await?;
    let _guard = app.node.writes.lock().await;
    if super::native::exists()
        || app.node.ops.access.read_only()
        || inspect(engine).await?.is_some()
    {
        return Err(super::CHANGED.into());
    }
    job.step("创建独立网络容器，写入 P3.1 程序与独立身份");
    let opts = CreateContainerOptionsBuilder::new().name(NAME).build();
    let id = engine
        .0
        .create_container(Some(opts), container(host, port, &fingerprint))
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
    job.step("核对 P3.1 监听及 TCP、UDP 映射");
    for _ in 0..15 {
        let node = inspect(engine)
            .await?
            .filter(|node| node.id == id)
            .ok_or(super::CHANGED)?;
        if node.ready() {
            return Ok(
                "P3.1 网关已就绪，TCP 和 UDP 已映射。请下载客户端配置，连接后核对公网出口。".into(),
            );
        }
        if node.state != State::RUNNING {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(
        "尚未确认 P3.1 网关就绪。容器已保留，请复查日志、TUN、nftables 和端口，停用并移除后可重试。"
            .into(),
    )
}
