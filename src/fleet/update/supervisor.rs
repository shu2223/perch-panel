//! The service entry is a recovery point. On Linux the selected executable
//! takes over the supervisor PID before starting its own worker.
use super::*;
use rusqlite::Connection;
use std::path::Path;

#[cfg(target_os = "linux")]
mod linux;

pub(super) const VERSION_ENV: &str = "PERCH_SUPERVISOR_VERSION";
pub(super) const BRIDGE_ENV: &str = "PERCH_SUPERVISOR_BRIDGE";
pub(in crate::fleet) const PAIRED_SINCE: i64 = 260000;
const HANDOFF: &str = "PERCH_SUPERVISOR_HANDOFF";

pub(super) fn original() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(path) = linux::initial()? {
        return Ok(path);
    }
    Ok(env::current_exe()?)
}

pub(super) fn worker(file: PathBuf) -> Command {
    let mut cmd = Command::new(file);
    cmd.args(env::args_os().skip(2))
        .env_remove("PERCH_FLEET_TRIAL")
        .env_remove(BRIDGE_ENV)
        .env("PERCH_FLEET_SUPERVISED", "1")
        .env(VERSION_ENV, feed::VERSION);
    cmd
}

pub(super) fn reject(db: &Connection, reason: &str) -> Result<()> {
    disarm();
    let tx = db.unchecked_transaction()?;
    tx.execute("DELETE FROM preferences WHERE key='supervisor_trial'", [])?;
    tx.execute(
        "UPDATE versions SET trial=0,ready=0,result='rolled_back'",
        [],
    )?;
    tx.execute("UPDATE preferences SET val='' WHERE key='schedule'", [])?;
    tx.commit()?;
    let _ = feed::record(&format!("切换失败 · {reason} · 尝试恢复原监督程序和主程序"));
    Ok(())
}

pub(super) fn recover_interruption(db: &Connection) -> Result<()> {
    let trial: i64 = db.query_row("SELECT trial FROM versions", [], |r| r.get(0))?;
    if trial != 0
        && feed::get("supervisor_trial")? == Some(trial.to_string())
        && env::var(HANDOFF).ok() != Some(trial.to_string())
    {
        reject(db, "监督程序试运行中断")?;
    }
    Ok(())
}

pub(super) fn disarm() {
    #[cfg(target_os = "linux")]
    linux::watchdog(0);
}

pub(super) fn select(file: &Path, trial: i64) -> Result<()> {
    #[cfg(target_os = "linux")]
    linux::select(file, trial)?;
    #[cfg(not(target_os = "linux"))]
    let _ = (file, trial);
    Ok(())
}

// Pre-0.26 parents know only the worker protocol. Prefer a one-time handoff
// through the existing systemd unit. Otherwise leave that recovery parent in
// place and supervise the service here, without changing its permissions.
pub(crate) fn enter_service() -> Result<()> {
    if env::var_os("PERCH_FLEET_SUPERVISED").is_none()
        || env::var(VERSION_ENV).as_deref() == Ok(feed::VERSION)
    {
        return Ok(());
    }
    trial::validate_version()?;
    #[cfg(target_os = "linux")]
    if let Err(e) = linux::migrate() {
        let _ = feed::record(&format!(
            "监督程序迁移失败 · {e} · 请核对服务入口和目录权限"
        ));
        return Err(e);
    }
    let mut child = Command::new(env::current_exe()?)
        .args(env::args_os().skip(1))
        .env(VERSION_ENV, feed::VERSION)
        .env(BRIDGE_ENV, "1")
        .spawn()?;
    if env::var_os("PERCH_FLEET_TRIAL").is_some() {
        // Leave time for the legacy parent's 45-second recovery deadline.
        for _ in 0..75 {
            if let Some(exit) = child.try_wait()? {
                std::process::exit(exit.code().unwrap_or(1));
            }
            if status()["trial"] == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if status()["trial"] != 0 {
            let _ = child.kill();
            let _ = child.wait();
            bail!("兼容启动未通过检查，等待原程序恢复");
        }
    }
    std::process::exit(child.wait()?.code().unwrap_or(1))
}
