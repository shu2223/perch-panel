use super::*;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::process::Stdio;

const BASE: &str = "PERCH_SUPERVISOR_BASE";

// SIGALRM survives exec but is not inherited by a spawned worker. If the
// replacement supervisor hangs, systemd restarts the entry, which sees the
// uncommitted trial marker and restores the last committed pair.
pub(super) fn watchdog(seconds: u32) {
    if env::var_os("INVOCATION_ID").is_some() {
        // SAFETY: alarm takes a scalar and touches only this process's timer.
        unsafe {
            libc::alarm(seconds);
        }
    }
}

fn probe(cmd: &mut Command) -> Result<String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?;
    for _ in 0..100 {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "预检命令失败");
            let mut text = String::new();
            child
                .stdout
                .take()
                .context("缺少预检结果")?
                .take(256)
                .read_to_string(&mut text)?;
            return Ok(text.trim().to_owned());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("监督程序预检超时")
}

fn entry() -> Result<PathBuf> {
    let mut dir = root()?.canonicalize()?;
    if env::var_os("PERCH_AGENT_SYSTEM").is_some() {
        ensure!(dir.ends_with("state"), "未知 Agent 目录");
        dir.pop();
    }
    Ok(dir.join("perch-panel"))
}

fn checksum(file: &Path) -> Result<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut fs::File::open(file)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

pub(super) fn initial() -> Result<Option<PathBuf>> {
    if let Some(hash) = feed::get("initial_sha256")? {
        let saved = entry()?.with_extension("initial");
        ensure!(
            saved.symlink_metadata()?.is_file() && checksum(&saved)? == hash,
            "初始程序已变化，拒绝回退"
        );
        return Ok(Some(saved));
    }
    Ok(env::var_os(BASE).map(PathBuf::from))
}

pub(super) fn select(file: &Path, trial: i64) -> Result<()> {
    let running = env::current_exe()?;
    if file == running {
        return Ok(());
    }
    // The manifest was authenticated by verified(). Probe before relinquishing
    // the current image, so a damaged or incompatible executable cannot commit.
    let stdout = probe(Command::new(file).arg("--version"))?;
    let version = stdout
        .trim()
        .strip_prefix("perch-panel ")
        .context("无法识别监督程序")?;
    let serial = feed::number(version)?;
    if trial > 0 {
        let manifest = Release::parse(&fs::read_to_string(file.with_file_name("manifest.json"))?)?;
        ensure!(
            manifest.version.is_none_or(|v| v == version),
            "监督程序版本与清单不一致"
        );
    }
    if trial != 0 {
        feed::put("supervisor_trial", &trial.to_string())?;
        if serial >= PAIRED_SINCE {
            watchdog(70);
        }
    }
    // exec keeps the systemd MainPID and service identity. The fresh image
    // reacquires the exclusive lock and revalidates the selected release.
    let err = Command::new(file)
        .args(env::args_os().skip(1))
        .env(
            BASE,
            env::var_os(BASE).unwrap_or_else(|| running.into_os_string()),
        )
        .env(HANDOFF, trial.to_string())
        .exec();
    Err(err).context("切换监督程序失败")
}

// Older systemd units start the initial binary and have no handoff protocol.
// Migrate only a verified trial under the owning unit, retaining the original
// inode outside the signed release directories for serial-zero rollback.
pub(super) fn migrate() -> Result<()> {
    if env::var_os("INVOCATION_ID").is_none() || env::var_os("PERCH_FLEET_TRIAL").is_none() {
        return Ok(());
    }
    let trial: i64 = env::var("PERCH_FLEET_TRIAL")?.parse()?;
    ensure!(
        trial > 0 && verified(trial)? == env::current_exe()?,
        "无法确认签名候选程序"
    );
    let (unit, user) = if env::var_os("PERCH_AGENT_SYSTEM").is_some() {
        ("perch-agent.service", false)
    } else if env::var_os("PERCH_CENTER_SYSTEM").is_some() {
        ("perch-center.service", false)
    } else {
        ("perch-fleet.service", true)
    };
    let control = || {
        let mut cmd = Command::new("/usr/bin/systemctl");
        cmd.arg("--no-ask-password");
        if user {
            cmd.arg("--user");
        }
        cmd
    };
    let parent = rustix::process::getppid()
        .context("监督进程已退出")?
        .as_raw_nonzero()
        .get();
    let pid = probe(control().args(["show", "-p", "MainPID", "--value", unit]))?;
    ensure!(pid == parent.to_string(), "无法核实服务主进程");
    let base = entry()?;
    let dir = base.parent().context("缺少安装目录")?;
    let previous = base.with_extension("initial");
    let meta = base.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o022 == 0,
        "服务账号无权替换启动入口，需管理员迁移"
    );
    if feed::get("initial_sha256")?.is_none() {
        ensure!(
            fs::read_link(format!("/proc/{parent}/exe"))? == base,
            "未知启动入口"
        );
        let sha = checksum(&base)?;
        if !previous.try_exists()? {
            fs::hard_link(&base, &previous)?;
        }
        ensure!(
            previous.symlink_metadata()?.is_file() && checksum(&previous)? == sha,
            "已有不同的初始程序备份"
        );
        fs::File::open(dir)?.sync_all()?;
        feed::put("initial_sha256", &sha)?;
    }
    let saved = initial()?.context("缺少原程序")?;
    let restart = || -> Result<()> {
        feed::record("已保留初始程序，交由原 systemd 服务重启并验证监督程序和主程序")?;
        probe(control().args(["--no-block", "restart", unit]))
            .context("原服务不允许重启，需管理员迁移")?;
        // Never report readiness to the old parent. The new supervisor owns the trial.
        std::thread::sleep(Duration::from_secs(15));
        bail!("未观察到服务重启")
    };
    if meta.ino() != saved.metadata()?.ino() || meta.dev() != saved.metadata()?.dev() {
        // Upgrading again after a rollback to a legacy supervisor. The modern
        // entry is already installed and can dispatch to the new signed trial.
        ensure!(
            feed::get("bootstrap_sha256")? == Some(checksum(&base)?),
            "启动入口已变化，拒绝覆盖"
        );
        return restart();
    }
    let candidate = env::current_exe()?;
    let temp = dir.join(format!(".entry-{}", random()));
    let mut installed = false;
    let result = (|| -> Result<()> {
        let mut dest = fs::File::create_new(&temp)?;
        std::io::copy(&mut fs::File::open(&candidate)?, &mut dest)?;
        dest.set_permissions(meta.permissions())?;
        dest.sync_all()?;
        drop(dest);
        let manifest = Release::parse(&fs::read_to_string(
            candidate.with_file_name("manifest.json"),
        )?)?;
        manifest.check_file(&temp)?;
        feed::put("bootstrap_sha256", &manifest.sha256)?;
        fs::rename(&temp, &base)?;
        installed = true;
        fs::File::open(dir)?.sync_all()?;
        restart()
    })();
    if installed {
        fs::hard_link(&saved, &temp)?;
        fs::rename(&temp, &base).context("未能恢复原启动入口，请通过救援终端复查")?;
        fs::File::open(dir)?.sync_all()?;
    } else {
        let _ = fs::remove_file(&temp);
    }
    result
}
