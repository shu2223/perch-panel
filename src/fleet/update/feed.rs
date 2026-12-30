//! The network and local release directory are transports, never trust anchors.
use super::*;
use rusqlite::OptionalExtension;

const BASE: &str = "https://github.com/shu2223/perch-panel/releases";
const INDEX: &str = "perch-stable.json";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalog {
    pub version: String,
    pub notes: String,
    pub releases: BTreeMap<String, Release>,
    #[serde(skip)]
    pub stamp: String,
}

pub(crate) fn number(v: &str) -> Result<i64> {
    let mut parts = v.split('.');
    let mut serial = 0;
    for _ in 0..3 {
        let part = parts.next().context("需要稳定版版本号")?;
        let n = part.parse::<u16>()?;
        ensure!(n < 10000 && n.to_string() == part, "版本号无效");
        serial = serial * 10000 + i64::from(n);
    }
    ensure!(parts.next().is_none() && serial > 0, "仅支持正式稳定版");
    Ok(serial)
}
pub(crate) fn key() -> Result<Vec<u8>> {
    let key = env::var("PERCH_UPDATE_PUBLIC_KEY")
        .ok()
        .or_else(|| option_env!("PERCH_OFFICIAL_UPDATE_KEY").map(str::to_owned))
        .filter(|s| !s.is_empty())
        .context("未配置信任的发布公钥，请按迁移说明接入更新")?;
    let bytes = B64.decode(key)?;
    ensure!(bytes.len() == 32, "发布公钥无效");
    Ok(bytes)
}
fn verify(raw: &str) -> Result<Catalog> {
    let doc: Envelope = serde_json::from_str(raw).context("无法解析稳定版清单")?;
    UnparsedPublicKey::new(&ED25519, key()?)
        .verify(
            format!("perch-stable-v1\n{}", doc.payload).as_bytes(),
            &B64.decode(doc.signature)?,
        )
        .map_err(|_| anyhow::anyhow!("稳定版清单签名无效"))?;
    let mut cat: Catalog = serde_json::from_str(&doc.payload)?;
    let serial = number(&cat.version)?;
    ensure!(
        !cat.releases.is_empty() && cat.notes.len() <= 8192,
        "更新说明或平台无效"
    );
    for (p, r) in &cat.releases {
        r.validate()?;
        ensure!(
            r.version.as_ref() == Some(&cat.version) && *p == r.platform && r.serial == serial,
            "平台或版本与签名包不一致"
        );
    }
    cat.stamp = digest(&doc.payload);
    Ok(cat)
}
fn fetch(name: &str, tag: Option<&str>, limit: u64, mut dest: impl Write) -> Result<()> {
    let mut copy = |input: &mut dyn Read| -> Result<()> {
        let n = std::io::copy(&mut input.take(limit + 1), &mut dest)?;
        ensure!(n > 0 && n <= limit, "下载为空或超过大小限制");
        Ok(())
    };
    if let Some(dir) = env::var_os("PERCH_FLEET_RELEASES") {
        return copy(
            &mut fs::File::open(PathBuf::from(dir).join(name))
                .context("本地发布目录缺少清单或更新包")?,
        );
    }
    let path = tag.map_or_else(
        || "latest/download".to_owned(),
        |v| format!("download/v{v}"),
    );
    let mut child = Command::new("curl")
        .args([
            "-q",
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "8",
            "--max-time",
            if tag.is_some() { "180" } else { "20" },
            "--max-filesize",
            &limit.to_string(),
            &format!("{BASE}/{path}/{name}"),
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("无法启动 curl，请检查安装")?;
    let result = copy(&mut child.stdout.take().unwrap());
    if result.is_err() {
        let _ = child.kill();
    }
    ensure!(
        child.wait()?.success(),
        "获取官方更新失败，请检查网络及发布文件后重试"
    );
    result
}

pub(crate) fn get(k: &str) -> Result<Option<String>> {
    Ok(table()?
        .query_row("SELECT val FROM preferences WHERE key=?", [k], |r| r.get(0))
        .optional()?)
}
pub(crate) fn put(k: &str, v: &str) -> Result<()> {
    table()?.execute("INSERT OR REPLACE INTO preferences VALUES(?,?)", [k, v])?;
    Ok(())
}
pub(crate) fn record(msg: &str) -> Result<()> {
    let db = table()?;
    db.execute(
        "INSERT INTO events(ts,note) VALUES(?,?)",
        rusqlite::params![now() as i64, msg],
    )?;
    db.execute(
        "DELETE FROM events WHERE seq<=(SELECT max(seq)-200 FROM events)",
        [],
    )?;
    Ok(())
}
pub(crate) fn pause() -> Result<()> {
    if get("schedule")?.is_some_and(|s| !s.is_empty()) {
        put("schedule", "")?;
        record("已关闭定时安装，请复查失败原因后重新启用")?;
    }
    Ok(())
}
pub(crate) fn events() -> Result<Vec<(u64, String)>> {
    let db = table()?;
    let mut stmt = db.prepare("SELECT ts,note FROM events ORDER BY seq DESC LIMIT 30")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
pub(crate) fn checked() -> u64 {
    get("checked")
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}
pub(crate) fn cached() -> Result<Catalog> {
    key()?;
    if let Some(err) = get("error")?.filter(|s| !s.is_empty()) {
        bail!("{err}")
    }
    let t = checked();
    ensure!(
        t > 0 && (t..=t + 86400).contains(&now()),
        "请先检查更新，签名清单有效期为 24 小时"
    );
    verify(&get("catalog")?.context("尚未检查更新")?)
}
fn refresh() -> Result<Catalog> {
    key()?;
    let mut bytes = Vec::new();
    fetch(INDEX, None, 65536, &mut bytes)?;
    let raw = String::from_utf8(bytes)?;
    let cat = verify(&raw)?;
    if let Some(old) = get("catalog")?.and_then(|s| verify(&s).ok()) {
        ensure!(
            number(&cat.version)? > number(&old.version)? || old.stamp == cat.stamp,
            "稳定版清单倒退或相同版本内容发生变化"
        );
    }
    put("catalog", &raw)?;
    Ok(cat)
}
pub(crate) async fn check() -> Result<Catalog> {
    tokio::task::spawn_blocking(|| {
        put("error", "检查中断，请重新检查")?;
        let result = refresh();
        put("checked", &now().to_string())?;
        put(
            "error",
            &result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default(),
        )?;
        result
    })
    .await?
}
pub(super) fn cache_file(r: &Release) -> Result<PathBuf> {
    Ok(root()?.join("downloads").join(&r.sha256))
}
pub(crate) async fn download(r: Release, version: String) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let path = cache_file(&r)?;
        fs::create_dir_all(path.parent().unwrap())?;
        if path.exists() {
            if r.check_file(&path).is_ok() {
                return Ok(path);
            }
            fs::rename(&path, path.with_file_name(format!("damaged-{}", random())))?;
            record("本地缓存校验未通过，已隔离并重新下载")?;
        }
        let tmp = path.with_file_name(random());
        let result = (|| {
            let mut file = fs::File::create_new(&tmp)?;
            fetch(&r.sha256, Some(&version), r.bytes, &mut file)?;
            file.sync_all()?;
            drop(file);
            r.check_file(&tmp)?;
            fs::rename(&tmp, &path)?;
            Ok(path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    })
    .await?
}
