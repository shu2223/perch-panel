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

pub const UPDATE: &str = "/@update";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    serial: i64,
    platform: String,
    bytes: u64,
    sha256: String,
    signature: String,
}

fn root() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("PERCH_FLEET_DIR").context("缺少目录")?,
    ))
}
fn source() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("PERCH_FLEET_RELEASES").context("中心未配置发布目录")?,
    ))
}
pub(super) fn platform() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}
fn table() -> Result<rusqlite::Connection> {
    let db = rusqlite::Connection::open(root()?.join("upgrade.sqlite"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS versions(id INTEGER PRIMARY KEY CHECK(id=1),current INTEGER,trial INTEGER,ready INTEGER,result TEXT);
 INSERT OR IGNORE INTO versions VALUES(1,0,0,0,'original');")?;
    Ok(db)
}
impl Release {
    fn parse(doc: &str) -> Result<Self> {
        let r: Release = serde_json::from_str(doc)?;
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
        let key =
            B64.decode(env::var("PERCH_UPDATE_PUBLIC_KEY").context("未配置本地发布者公钥")?)?;
        let text = format!(
            "perch-update-v1\n{}\n{}\n{}\n{}\n",
            r.serial, r.platform, r.bytes, r.sha256
        );
        UnparsedPublicKey::new(&ED25519, key)
            .verify(text.as_bytes(), &B64.decode(&r.signature)?)
            .map_err(|_| anyhow::anyhow!("更新签名不匹配"))?;
        Ok(r)
    }
    fn binary(&self) -> Result<PathBuf> {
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
        let final_path = root()?.join(format!("release-{}", r.serial));
        ensure!(!final_path.exists(), "该版本已暂存，请核对上次结果");
        fs::rename(&scratch, final_path)?;
        table()?.execute(
            "UPDATE versions SET trial=?,ready=0,result='staged'",
            [r.serial],
        )?;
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
    table().and_then(|db|Ok(db.query_row("SELECT current,trial,result FROM versions",[],|r|Ok(json!({"current":r.get::<_,i64>(0)?,"trial":r.get::<_,i64>(1)?,"result":r.get::<_,String>(2)?})))?)).unwrap_or(Value::Null)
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
    if let Ok(serial) = env::var("PERCH_FLEET_TRIAL") {
        table()?.execute(
            "UPDATE versions SET ready=1 WHERE trial=? AND ready=0",
            [serial.parse::<i64>()?],
        )?;
    }
    Ok(())
}
fn verified(serial: i64) -> Result<PathBuf> {
    if serial == 0 {
        return Ok(env::current_exe()?);
    }
    let dir = root()?.join(format!("release-{serial}"));
    let r = Release::parse(&fs::read_to_string(dir.join("manifest.json"))?)?;
    let file = dir.join("perch-panel.exe");
    let mut hash = Sha256::new();
    let bytes = std::io::copy(&mut fs::File::open(&file)?, &mut hash)?;
    ensure!(
        serial == r.serial
            && r.platform == platform()
            && r.bytes == bytes
            && format!("{:x}", hash.finalize()) == r.sha256,
        "已安装版本校验失败"
    );
    Ok(file)
}
pub(super) fn supervise() -> Result<()> {
    let _instance = Store::open()?;
    drop(_instance);
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root()?.join("supervisor.lock"))?;
    lock.try_lock()?;
    let db = table()?;
    loop {
        let (current, trial) = db.query_row("SELECT current,trial FROM versions", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut child = if trial > 0 {
            let ok = || -> Result<_> {
                Ok(Command::new(verified(trial)?)
                    .args(env::args().skip(2))
                    .env("PERCH_FLEET_SUPERVISED", "1")
                    .env("PERCH_FLEET_TRIAL", trial.to_string())
                    .spawn()?)
            };
            let mut candidate = ok().ok();
            let mut success = false;
            if let Some(c) = candidate.as_mut() {
                for _ in 0..90 {
                    std::thread::sleep(Duration::from_millis(500));
                    if c.try_wait()?.is_some() {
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
                db.execute(
                    "UPDATE versions SET trial=0,ready=0,result='rolled_back'",
                    [],
                )?;
                continue;
            }
            db.execute(
                "UPDATE versions SET current=trial,trial=0,ready=0,result='connected'",
                [],
            )?;
            candidate.unwrap()
        } else {
            Command::new(verified(current)?)
                .args(env::args().skip(2))
                .env("PERCH_FLEET_SUPERVISED", "1")
                .spawn()?
        };
        let status = child.wait()?;
        if status.code() != Some(42) {
            ensure!(status.success(), "服务退出 {status}");
            return Ok(());
        }
    }
}
