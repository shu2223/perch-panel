//! One SSH reverse forward per installation, supervised only by the active center.
//! No user login credentials enter this directory. A server never chooses the
//! forwarding destination: it is always the actual local fleet TLS listener.
use super::*;
use std::{
    fs,
    net::{IpAddr, SocketAddr},
    path::Path,
    process::Stdio,
};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
};

#[derive(Deserialize)]
struct Route {
    host: IpAddr,
    port: u16,
    listen: u16,
    algorithms: String,
}

fn start(dir: &Path, local: SocketAddr, job: &str) -> Result<Child> {
    let route: Route = serde_json::from_slice(&fs::read(dir.join("route"))?)?;
    ensure!(route.listen >= 1024 && route.port != 0, "隧道端口无效");
    let socket = format!("{:024x}", rand::random::<u128>() >> 32);
    let child = Command::new("/usr/bin/ssh")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-F",
            "/dev/null",
            "-T",
            "-oBatchMode=yes",
            "-oIdentitiesOnly=yes",
            "-oIdentityAgent=none",
            "-oPreferredAuthentications=publickey",
            "-oStrictHostKeyChecking=yes",
            "-oHostKeyAlias=perch-target",
            "-oUserKnownHostsFile=known_hosts",
            "-oGlobalKnownHostsFile=/dev/null",
            "-oUpdateHostKeys=no",
            "-oExitOnForwardFailure=yes",
            "-oConnectTimeout=12",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
            "-i",
            "identity",
            "-l",
            "perch-tunnel",
        ])
        .arg(format!("-oHostKeyAlgorithms={}", route.algorithms))
        .args([
            "-p",
            &route.port.to_string(),
            "-R",
            &format!("/var/lib/perch-tunnel/run/{socket}:{local}"),
            &route.host.to_string(),
            job,
            &socket,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(child)
}

pub(super) fn exists(job: &str) -> bool {
    update::root().is_ok_and(|base| base.join("tunnels").join(job).join("route").is_file())
}

struct Link {
    child: Option<Child>,
    next: Instant,
}

impl Link {
    async fn tick(&mut self, dir: &Path, local: SocketAddr, job: &str) {
        if self.next > Instant::now() {
            return;
        }
        self.next = Instant::now() + Duration::from_secs(8);
        if let Some(child) = &mut self.child
            && !matches!(child.try_wait(), Ok(None))
        {
            self.child = None;
        }
        let child = match &mut self.child {
            Some(child) => child,
            slot => match start(dir, local, job) {
                Ok(child) => slot.insert(child),
                Err(_) => return,
            },
        };
        if let Some(input) = child.stdin.as_mut()
            && input.write_all(b".").await.is_err()
        {
            self.child = None;
        }
    }

    async fn retire(mut self) {
        // The fixed remote login program removes only its own provisioned
        // public key. Even when offline, the local private key is destroyed.
        if let Some(mut child) = self.child.take() {
            if let Some(mut input) = child.stdin.take() {
                let _ = input.write_all(b"x").await;
            }
            let _ = timeout(Duration::from_secs(4), child.wait()).await;
        }
    }
}

pub(super) async fn supervise(shared: Shared, mut local: SocketAddr) {
    if local.ip().is_unspecified() {
        local.set_ip(if local.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    let Ok(base) = update::root() else { return };
    let root = base.join("tunnels");
    let mut links: HashMap<String, Link> = HashMap::new();
    loop {
        sleep(Duration::from_secs(1)).await;
        if links.is_empty() && !root.is_dir() {
            continue;
        }
        let wanted = {
            let db = shared.lock().unwrap();
            let s = &db.state;
            if !s.primary() {
                return;
            }
            s.directory
                .members
                .values()
                .filter_map(|m| m.installation.clone())
                .chain(
                    s.permits
                        .values()
                        .filter(|p| p.until >= now())
                        .filter_map(|p| p.installation.clone()),
                )
                .collect::<std::collections::HashSet<_>>()
        };
        links.retain(|job, _| wanted.contains(job) || root.join(job).exists());
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let job = entry.file_name().to_string_lossy().into_owned();
            if job.len() != 64
                || !job.bytes().all(|b| b.is_ascii_hexdigit())
                || !entry.file_type().is_ok_and(|t| t.is_dir())
            {
                continue;
            }
            if !wanted.contains(&job) {
                // Recheck after enumeration: an installation can start after
                // the snapshot but before its new directory is observed.
                {
                    let db = shared.lock().unwrap();
                    if !db.state.primary() {
                        return;
                    }
                    if db
                        .state
                        .permits
                        .values()
                        .any(|p| p.until >= now() && p.installation.as_ref() == Some(&job))
                        || db
                            .state
                            .directory
                            .members
                            .values()
                            .any(|m| m.installation.as_ref() == Some(&job))
                    {
                        continue;
                    }
                }
                if let Some(link) = links.remove(&job) {
                    tokio::spawn(link.retire());
                }
                if fs::remove_dir_all(&dir).is_err() {
                    eprintln!("无法清理已终止的 Perch 自动隧道，请检查中心状态目录权限");
                }
            } else if dir.join("route").is_file() {
                links
                    .entry(job.clone())
                    .or_insert_with(|| Link {
                        child: None,
                        next: Instant::now(),
                    })
                    .tick(&dir, local, &job)
                    .await;
            }
        }
    }
}
