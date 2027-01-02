//! A full-access Linux host can supervise the gateway without Docker.
//! Only fixed operations cross the process boundary. Keys go through pipes.
use super::*;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};

const DIR: &str = "/var/lib/perch-aerop31";
pub(super) const DENIED: &str =
    "原生部署需要 Linux、完全管理授权和以 root 运行的面板或 Agent。不会自动提权。";
pub(super) fn allowed(app: &App) -> bool {
    app.demo()
        || (crate::access::root()
            && app.node.ops.access.level() == crate::fleet::Level::Full
            && (!crate::fleet::remote() || crate::fleet::full_agent_request()))
}
pub(super) fn exists() -> bool {
    cfg!(target_os = "linux")
        && [DIR, "/etc/systemd/system/perch-aerop31.service"]
            .iter()
            .any(|p| Path::new(p).symlink_metadata().is_ok())
}
async fn call(op: &str, data: Value) -> Result<Value, String> {
    if !crate::access::root() {
        return Err(DENIED.into());
    }
    let mut child = Command::new("/usr/bin/python3")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C.UTF-8")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("native.py"),
            op,
            &std::process::id().to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "无法启动系统 Python 3，请核对 /usr/bin/python3。")?;
    let mut input = child.stdin.take().ok_or(CHANGED)?;
    input
        .write_all(data.to_string().as_bytes())
        .await
        .map_err(|_| "无法传递原生节点参数。")?;
    drop(input);
    let out = child
        .wait_with_output()
        .await
        .map_err(|_| "原生节点检查中断，请刷新。")?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| "原生节点未返回结果，请检查 Python 3、systemd 和主机日志。")?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_owned());
    }
    if !out.status.success() {
        return Err(CHANGED.into());
    }
    Ok(v)
}
pub(super) async fn check(app: &App, docker: Option<&str>) -> Result<String, String> {
    if app.demo() {
        return Ok("演示 · 模拟无 Docker 也可部署的 Linux 主机，无实际系统变更。".into());
    }
    if !allowed(app) {
        return Err(DENIED.into());
    }
    if docker.is_some_and(|e| e != crate::engine::MISSING) {
        return Err("无法排除已有 Docker 节点，请先恢复 Docker 检查，避免重复部署。".into());
    }
    Ok(call("check", Value::Null).await?["message"]
        .as_str()
        .ok_or(CHANGED)?
        .into())
}
pub(super) async fn current() -> Result<NodeInfo, String> {
    let v = call("status", Value::Null).await?;
    let live = v["active"] == true;
    Ok(NodeInfo {
        native: true,
        failed: v["failed"] == true,
        id: v["id"].as_str().ok_or(CHANGED)?.into(),
        host: v["host"].as_str().ok_or(CHANGED)?.into(),
        port: serde_json::from_value(v["port"].clone()).map_err(|_| CHANGED)?,
        state: if live {
            Status::RUNNING
        } else {
            Status::EXITED
        },
        connected: v["connected"] == true,
        healthy: v["ready"] == true,
        published: v["ready"] == true,
        restart_expected: v["enabled"] == true,
        fingerprint: String::new(),
    })
}
pub(super) async fn deploy(
    host: &str,
    port: u16,
    pair: Pair,
    job: &jobs::Job,
) -> Result<String, String> {
    job.step("复核 systemd、TUN、网络与端口，按需安装 iproute2 和 nftables");
    call("prepare", json!({"port":port})).await?;
    job.step("保存独立身份，按 IPv4 路由启动网关，确认监听后启用自启");
    let v = call(
        "deploy",
        json!({"host":host,"port":port,"server":pair.server,"client":pair.client}),
    )
    .await?;
    job.attach(v["id"].as_str().ok_or(CHANGED)?);
    Ok("原生网关已监听。下载配置连接后，请在客户端核对 DNS 和公网出口。".into())
}
pub(super) async fn operate(id: &str, op: Operation) -> Result<Option<Client>, String> {
    let action = match op {
        Operation::Start => "start",
        Operation::Stop => "stop",
        Operation::Remove => "remove",
        Operation::Restart => "restart",
        Operation::Export { .. } => "export",
    };
    let v = call(action, json!({"id":id})).await?;
    if action == "export" {
        Ok(Some(serde_json::from_value(v).map_err(|_| CHANGED)?))
    } else {
        Ok(None)
    }
}
