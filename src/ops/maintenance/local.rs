//! Read-only Ubuntu checks. No sudo, no shell, no refresh or install action.
use super::*;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
    process::Stdio,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
const FAILED: &str = "软件包模拟检查没有完成。请检查 APT 路径、配置、索引及当前用户权限。";
const LISTS: &str = "/var/lib/apt/lists";
const STATUS: &str = "/var/lib/dpkg/status";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

fn small(path: &str) -> Option<String> {
    let mut out = String::new();
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    file.take(16385).read_to_string(&mut out).ok()?;
    (out.len() <= 16384).then_some(out)
}
fn mtime(path: &str) -> Option<u64> {
    let time = fs::metadata(path).ok()?.mtime();
    u64::try_from(time).ok().filter(|t| *t != 0)
}
fn indexes() -> Option<(usize, u64)> {
    let mut n = 0;
    let mut latest = 0;
    for file in fs::read_dir(LISTS).ok()?.take(8192) {
        let file = file.ok()?;
        let name = file.file_name();
        let name = name.to_str()?;
        if (name.ends_with("_InRelease") || name.ends_with("_Release"))
            && file.file_type().ok()?.is_file()
        {
            n += 1;
            latest = latest.max(u64::try_from(file.metadata().ok()?.mtime()).ok()?);
        }
    }
    Some((n, latest))
}
pub(super) fn status() -> HostState {
    let ubuntu = small("/etc/os-release").is_some_and(|data| {
        data.lines()
            .any(|s| matches!(s, "ID=ubuntu" | "ID=\"ubuntu\""))
    });
    let reboot = Path::new("/run/reboot-required").try_exists().ok();
    let reasons = if reboot == Some(true) {
        small("/run/reboot-required.pkgs")
            .unwrap_or_default()
            .lines()
            .filter(|s| package_name(s))
            .take(12)
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    let mut disks = Vec::new();
    for path in ["/", "/boot"] {
        if let Ok(v) = rustix::fs::statvfs(path) {
            disks.push((path, v.f_bavail.saturating_mul(v.f_frsize)));
        }
    }
    HostState {
        ubuntu,
        reboot,
        reasons,
        disks,
        indexes: if ubuntu { indexes() } else { None },
        refreshed: mtime("/var/lib/apt/periodic/update-success-stamp"),
        dpkg: mtime(STATUS),
    }
}
async fn capture(binary: &'static str, args: &[&str]) -> Result<String> {
    let mut child = Command::new(binary)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C.UTF-8")
        .current_dir("/")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| FAILED)?;
    let mut stream = child.stdout.take().ok_or(FAILED)?.take(MAX_BYTES + 1);
    timeout(Duration::from_secs(120), async {
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.map_err(|_| FAILED)?;
        if out.len() as u64 > MAX_BYTES {
            return Err("检查结果超过 2 MiB，未能完整读取。");
        }
        if !child.wait().await.map_err(|_| FAILED)?.success() {
            return Err(FAILED);
        }
        String::from_utf8(out).map_err(|_| FAILED)
    })
    .await
    .map_err(|_| "系统检查已超时，请确认主机负载后再试。")?
}
fn stamp() -> Option<[(u64, i64, i64); 2]> {
    let one = |p: &str| {
        let m = fs::metadata(p).ok()?;
        Some((m.ino(), m.ctime(), m.ctime_nsec()))
    };
    Some([one(STATUS)?, one(LISTS)?])
}
pub(super) async fn inspect(mode: Mode) -> Result<Report> {
    let host = tokio::task::spawn_blocking(status)
        .await
        .map_err(|_| FAILED)?;
    host.ready()?;
    let start = stamp().ok_or(FAILED)?;
    let audit = capture("/usr/bin/dpkg", &["--audit"])
        .await
        .ok()
        .map(|s| s.trim().is_empty());
    let output = capture(
        "/usr/bin/apt-get",
        &[
            "--simulate",
            "-q",
            "-o",
            "Dir::Cache::pkgcache=",
            "-o",
            "Dir::Cache::srcpkgcache=",
            mode.operation(),
        ],
    )
    .await?;
    let list = parse(&output, mode)?;
    if Some(start) != stamp() {
        return Err("软件包或索引在检查过程中有变化，请等待其他维护完成后再检查。");
    }
    Ok(Report { list, audit })
}
