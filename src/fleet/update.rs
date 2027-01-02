//! The publisher's public key is provisioned locally. The peer can only
//! transport a signed artifact, never a URL, shell program or install path.
use super::*;
use ring::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::Command,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) mod feed;
pub(super) mod supervisor;
mod trial;
pub(super) use trial::{previous, probe, rollback, stage_center};

pub const UPDATE: &str = "/@update";
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    pub serial: i64,
    pub platform: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    signature: String,
}

pub(super) fn root() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("PERCH_FLEET_DIR").context("缺少目录")?,
    ))
}
fn source() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("PERCH_FLEET_RELEASES").context("中心未配置发布目录")?,
    ))
}

// An offline deployment can include a signed, same-version companion for
// another CPU. Only a fixed platform allowlist may select a local file.
pub(super) fn enrollment_binary(arch: &str) -> Result<Option<fs::File>> {
    let platform = match arch {
        "aarch64" => "linux-aarch64",
        "x86_64" => "linux-x86_64",
        _ => return Ok(None),
    };
    let dir = root()?.join(format!("enroll-{}", feed::number(feed::VERSION)?));
    let doc = dir.join(format!("{platform}.json"));
    if !doc.try_exists()? {
        return Ok(None);
    }
    let r = Release::parse(&fs::read_to_string(doc)?)?;
    ensure!(
        r.platform == platform && r.version.as_deref() == Some(feed::VERSION),
        "安装包版本或架构不符"
    );
    let mut file = fs::File::open(dir.join(&r.sha256))?;
    let mut hash = Sha256::new();
    let n = std::io::copy(&mut Read::by_ref(&mut file).take(r.bytes + 1), &mut hash)?;
    ensure!(
        n == r.bytes && format!("{:x}", hash.finalize()) == r.sha256,
        "安装包校验失败"
    );
    std::io::Seek::rewind(&mut file)?;
    Ok(Some(file))
}
pub(super) fn platform() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}
fn table() -> Result<rusqlite::Connection> {
    let db = rusqlite::Connection::open(root()?.join("upgrade.sqlite"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS preferences(key TEXT PRIMARY KEY,val TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT,ts INTEGER,note TEXT);
 CREATE TABLE IF NOT EXISTS versions(id INTEGER PRIMARY KEY CHECK(id=1),current INTEGER,trial INTEGER,ready INTEGER,result TEXT);
 INSERT OR IGNORE INTO versions VALUES(1,0,0,0,'original');")?;
    Ok(db)
}
impl Release {
    fn parse(doc: &str) -> Result<Self> {
        let r: Release = serde_json::from_str(doc)?;
        r.validate()?;
        Ok(r)
    }
    fn validate(&self) -> Result<()> {
        let r = self;
        if let Some(v) = &self.version {
            ensure!(feed::number(v)? == self.serial, "版本序号无效");
        }
        ensure!(
            r.serial > 0
                && (1..=256 * 1024 * 1024).contains(&r.bytes)
                && r.platform.len() < 64
                && r.platform
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                && r.sha256.len() == 64
                && r.sha256.bytes().all(|c| c.is_ascii_hexdigit()),
            "发布清单无效"
        );
        let key = feed::key()?;
        let header = match &self.version {
            Some(v) => format!("perch-update-v2\n{v}"),
            None => "perch-update-v1".to_owned(),
        };
        let text = format!(
            "{header}\n{}\n{}\n{}\n{}\n",
            r.serial, r.platform, r.bytes, r.sha256
        );
        UnparsedPublicKey::new(&ED25519, key)
            .verify(text.as_bytes(), &B64.decode(&r.signature)?)
            .map_err(|_| anyhow::anyhow!("更新签名不匹配"))?;
        Ok(())
    }
    fn check_file(&self, path: &std::path::Path) -> Result<()> {
        let mut hash = Sha256::new();
        let len = std::io::copy(&mut fs::File::open(path)?.take(self.bytes + 1), &mut hash)?;
        ensure!(
            len == self.bytes && format!("{:x}", hash.finalize()) == self.sha256,
            "程序长度或 SHA-256 不符"
        );
        Ok(())
    }
    pub(super) fn stable_call(&self, v: &str) -> Result<Call> {
        let mut release = self.clone();
        release.version = Some(v.to_owned());
        release.validate()?;
        Ok(Call {
            path: UPDATE.into(),
            form: Some(serde_json::to_string(&release)?),
            multipart: None,
            boundary: None,
        })
    }
    fn binary(&self) -> Result<PathBuf> {
        if self.version.is_some() {
            return feed::cache_file(self);
        }
        Ok(source()?.join(&self.sha256))
    }
}
pub(super) fn package(platform: &str) -> Result<Call> {
    ensure!(
        !platform.is_empty()
            && platform.len() < 64
            && platform
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        "平台无效"
    );
    let doc = fs::read_to_string(source()?.join(format!("{platform}.json")))?;
    let r = Release::parse(&doc)?;
    ensure!(
        r.platform == platform && r.binary()?.metadata()?.len() == r.bytes,
        "更新文件与清单不符"
    );
    Ok(Call {
        path: UPDATE.into(),
        form: Some(doc),
        multipart: None,
        boundary: None,
    })
}
pub(super) async fn send(socket: &mut (impl AsyncWriteExt + Unpin), job: &Job) -> Result<()> {
    let r = Release::parse(job.call.form.as_deref().context("缺失清单")?)?;
    let mut file = fs::File::open(r.binary()?)?.take(r.bytes);
    let mut chunk = vec![0u8; 65536];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        socket.write_all(&chunk[..n]).await?;
    }
    ensure!(file.limit() == 0, "包不完整");
    socket.flush().await?;
    Ok(())
}
pub(super) async fn receive(
    socket: &mut (impl AsyncReadExt + Unpin),
    shared: &Shared,
    job: &Job,
    level: Level,
) -> Result<()> {
    {
        let db = shared.lock().unwrap();
        ensure!(
            level == Level::Full
                && db.state.id == job.target
                && db.state.epoch == job.epoch
                && job.expires >= now()
                && !db.state.primary(),
            "未授权或更新请求已过期"
        );
    }
    ensure!(
        env::var_os("PERCH_FLEET_SUPERVISED").is_some(),
        "需要监督进程"
    );
    let doc = job.call.form.as_deref().context("缺失清单")?;
    let r = Release::parse(doc)?;
    ensure!(r.platform == platform(), "目标平台不符");
    if r.version.is_some() {
        ensure!(
            r.serial > feed::number(feed::VERSION)?,
            "安装版本已相同或更高"
        );
    }
    let db = table()?;
    ensure!(
        db.query_row(
            "SELECT trial=0 AND current<? FROM versions",
            [r.serial],
            |r| r.get::<_, bool>(0)
        )?,
        "禁止降级或重复更新"
    );
    let scratch = root()?.join(format!("stage-{}", random()));
    fs::create_dir(&scratch)?;
    let result = async {
        let path = scratch.join("perch-panel.exe");
        let mut f = fs::File::create(&path)?;
        let mut hash = Sha256::new();
        let mut left = r.bytes;
        let mut buf = vec![0; 65536];
        while left > 0 {
            let n = (left as usize).min(buf.len());
            socket.read_exact(&mut buf[..n]).await?;
            f.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        f.sync_all()?;
        drop(f);
        ensure!(
            format!("{:x}", hash.finalize()) == r.sha256,
            "更新包校验失败"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        fs::write(scratch.join("manifest.json"), doc)?;
        trial::stage(&scratch, &r)?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(scratch.join("perch-panel.exe"));
        let _ = fs::remove_file(scratch.join("manifest.json"));
        let _ = fs::remove_dir(scratch);
    }
    result
}
pub(super) fn status() -> Value {
    if env::var_os("PERCH_FLEET_SUPERVISED").is_none() {
        return Value::Null;
    }
    let publisher = feed::key().ok().map(|k| digest(&B64.encode(k)));
    let supervisor = env::var(supervisor::VERSION_ENV).ok();
    let Ok(db) = table() else { return Value::Null };
    db.query_row("SELECT current,trial,result FROM versions", [], |row| {
        Ok(json!({
            "publisher": publisher,
            "current": row.get::<_,i64>(0)?,
            "trial": row.get::<_,i64>(1)?,
            "result": row.get::<_,String>(2)?,
            "supervisor": supervisor,
            "compatibility": env::var_os(supervisor::BRIDGE_ENV).is_some()
        }))
    })
    .unwrap_or(Value::Null)
}
pub(super) fn needs_restart() -> bool {
    let pending = status()["trial"].as_i64().unwrap_or(0);
    pending > 0
        && env::var("PERCH_FLEET_TRIAL")
            .ok()
            .and_then(|n| n.parse::<i64>().ok())
            != Some(pending)
}
pub(super) fn healthy() -> Result<()> {
    static CONFIRMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if let Ok(serial) = env::var("PERCH_FLEET_TRIAL")
        && CONFIRMED.get().is_none()
    {
        trial::validate_version()?;
        table()?.execute(
            "UPDATE versions SET ready=1 WHERE trial=? AND ready=0",
            [serial.parse::<i64>()?],
        )?;
        let _ = CONFIRMED.set(());
    }
    Ok(())
}
fn verified(serial: i64) -> Result<PathBuf> {
    if serial == 0 {
        return supervisor::original();
    }
    let dir = root()?.join(format!("release-{serial}"));
    let r = Release::parse(&fs::read_to_string(dir.join("manifest.json"))?)?;
    let file = dir.join("perch-panel.exe");
    ensure!(
        serial == r.serial && r.platform == platform(),
        "已安装版本校验失败"
    );
    r.check_file(&file)?;
    Ok(file)
}
pub(super) fn supervise() -> Result<()> {
    drop(Store::open()?);
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root()?.join("supervisor.lock"))?;
    lock.try_lock()?;
    let db = table()?;
    supervisor::recover_interruption(&db)?;
    loop {
        let (current, trial) = db.query_row("SELECT current,trial FROM versions", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut child = if trial != 0 {
            let ok = || -> Result<_> {
                db.execute("UPDATE versions SET ready=0", [])?;
                let file = verified(trial.max(0)).context("程序校验失败")?;
                supervisor::select(&file, trial)?;
                trial::prepare(current, trial).context("管理配置备份失败")?;
                supervisor::worker(file)
                    .env("PERCH_FLEET_TRIAL", trial.to_string())
                    .spawn()
                    .context("启动候选程序失败")
            };
            let mut reason = String::from("等待健康检查超时");
            let mut candidate = match ok() {
                Ok(c) => Some(c),
                Err(e) => {
                    eprintln!("版本切换中断：{e:#}");
                    reason = e.to_string();
                    None
                }
            };
            let mut success = false;
            if let Some(c) = candidate.as_mut() {
                for _ in 0..90 {
                    std::thread::sleep(Duration::from_millis(500));
                    if let Some(status) = c.try_wait()? {
                        reason = format!("候选程序提前退出 {status}");
                        break;
                    }
                    if db.query_row("SELECT ready FROM versions", [], |r| r.get::<_, bool>(0))? {
                        success = true;
                        break;
                    }
                }
            }
            if !success {
                if let Some(mut c) = candidate {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                supervisor::reject(&db, &reason)?;
                continue;
            }
            let tx = db.unchecked_transaction()?;
            tx.execute("DELETE FROM preferences WHERE key='supervisor_trial'", [])?;
            tx.execute(
                "INSERT OR REPLACE INTO preferences VALUES('previous',?)",
                [current.to_string()],
            )?;
            tx.execute(
                "UPDATE versions SET current=max(0,trial),trial=0,ready=0,result='connected'",
                [],
            )?;
            tx.commit()?;
            supervisor::disarm();
            let outcome = if trial < current {
                "回退成功"
            } else {
                "更新成功"
            };
            let _ = feed::record(&format!(
                "{outcome} · 已通过启动检查 · 序号 {}",
                trial.max(0)
            ));
            candidate.unwrap()
        } else {
            let file = verified(current)?;
            supervisor::select(&file, 0)?;
            supervisor::worker(file).spawn()?
        };
        let status = child.wait()?;
        if status.code() != Some(42) {
            ensure!(status.success(), "服务退出 {status}");
            return Ok(());
        }
    }
}
