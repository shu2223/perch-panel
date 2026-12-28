//! A separate namespace in the private backup store for panel-created application archives.
use super::*;
use sha2::{Digest, Sha256};

pub(crate) const MAX: usize = 32 * 1024 * 1024;
const INVALID: &str = "卷备份不存在或文件名无效。";
const STALE: &str = "卷备份的大小或校验值有变化，已停止操作。";
const OFF: &str = "请在面板管理中创建备份库，或在服务器上指定 PERCH_BACKUP_ROOT。";

#[derive(Clone, Debug)]
pub(crate) struct Blob {
    pub version: u8,
    pub name: String,
    pub epoch: u64,
    pub app: String,
    pub kind: String,
    pub hash: String,
    pub bytes: u64,
    pub stamp: String,
}
impl Blob {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        if !leaf(name) {
            return None;
        }
        let (version, rest) = if let Some(v) = name.strip_prefix("pv2-") {
            (2, v)
        } else {
            (1, name.strip_prefix("pv1-")?)
        };
        let mut parts = rest.strip_suffix(".tar")?.splitn(4, '-');
        let epoch = parts.next()?.parse::<u64>().ok()?;
        let kind = parts.next()?;
        let hash = parts.next()?;
        let app = parts.next()?;
        if !matches!(kind, "fresh" | "kuma")
            || hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !(2..=40).contains(&app.len())
            || !app.as_bytes()[0].is_ascii_alphanumeric()
            || !app
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || epoch == 0
            || epoch > 253_402_300_799
            || name != format!("pv{version}-{epoch}-{kind}-{hash}-{app}.tar")
        {
            return None;
        }
        Some(Self {
            version,
            name: name.into(),
            epoch,
            app: app.into(),
            kind: kind.into(),
            hash: hash.into(),
            bytes: 0,
            stamp: String::new(),
        })
    }
    fn from_entry(info: Entry) -> Option<Self> {
        let mut blob = Self::parse(&info.name)?;
        if info.dir {
            return None;
        }
        blob.bytes = info.bytes;
        blob.stamp = info.stamp;
        Some(blob)
    }
    fn verify(&self, v: &dyn Store) -> Result<Vec<u8>> {
        if Self::parse(&self.name).is_none() {
            return Err(INVALID);
        }
        expected(v, &self.name, &self.stamp)?;
        let bytes = v.read(&self.name, MAX)?;
        expected(v, &self.name, &self.stamp)?;
        if format!("{:x}", Sha256::digest(&bytes)) != self.hash {
            return Err(STALE);
        }
        Ok(bytes)
    }
}
async fn vault<T: Send + 'static>(
    app: &App,
    f: impl FnOnce(&mut dyn Store) -> Result<T> + Send + 'static,
) -> Result<T> {
    let node = app.node.clone();
    tokio::task::spawn_blocking(move || {
        let _active = node.control.activity().ok_or(BUSY)?;
        let mut guard = node
            .files
            .vault()?
            .ok_or(OFF)?
            .try_lock()
            .map_err(|_| BUSY)?;
        if !guard.private() {
            return Err("请将备份库权限设为 0700。");
        }
        f(guard.as_mut())
    })
    .await
    .map_err(|_| BUSY)?
}
fn entries(store: &dyn Store) -> Result<Vec<Blob>> {
    let mut rows = store
        .list("")?
        .entries
        .into_iter()
        .filter_map(Blob::from_entry)
        .collect::<Vec<_>>();
    rows.sort_unstable_by(|a, b| b.epoch.cmp(&a.epoch).then_with(|| a.name.cmp(&b.name)));
    Ok(rows)
}
pub(crate) async fn list(app: &App) -> Result<Vec<Blob>> {
    vault(app, |v| entries(v)).await
}
pub(crate) async fn save(
    app: &App,
    kind: &'static str,
    owner: String,
    data: Vec<u8>,
) -> Result<Blob> {
    vault(app, move |v| {
        if data.len() > MAX {
            return Err(LARGE);
        }
        if entries(v)?.len() >= 16 {
            return Err("应用卷备份已达 16 份上限，请先保存独立副本再清理。");
        }
        let hash = format!("{:x}", Sha256::digest(&data));
        let name = format!(
            "pv2-{}-{kind}-{hash}-{owner}.tar",
            crate::host::unix_seconds()
        );
        Blob::parse(&name).ok_or(INVALID)?;
        v.write(&name, data, None)?;
        let record = Blob::from_entry(v.info(&name)?).ok_or(INVALID)?;
        record.verify(v)?;
        Ok(record)
    })
    .await
}
pub(crate) async fn load(app: &App, name: String) -> Result<Blob> {
    vault(app, move |v| {
        Blob::parse(&name).ok_or(INVALID)?;
        Blob::from_entry(v.info(&name)?).ok_or(INVALID)
    })
    .await
}
pub(crate) async fn read(app: &App, blob: Blob) -> Result<Vec<u8>> {
    vault(app, move |v| blob.verify(v)).await
}
pub(crate) async fn remove(app: &App, blob: Blob) -> Result<()> {
    vault(app, move |v| {
        if Blob::parse(&blob.name).is_none() {
            return Err(INVALID);
        }
        v.remove_archive(&blob.name, &blob.stamp)
    })
    .await
}

type Permit = tokio::sync::OwnedSemaphorePermit;
pub(crate) fn accepts_import(app: &App) -> bool {
    app.node.files.volume_import
}
pub(crate) fn transfer(app: &App) -> Result<Permit> {
    app.node
        .files
        .transfer
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)
}

/// Only a canonical, independently verified panel archive can be inserted.
/// Preserve the original name and never replace or edit an existing copy.
pub(crate) async fn import(
    app: &App,
    permit: Permit,
    name: String,
    checksum: String,
    data: Vec<u8>,
    inspect: impl FnOnce(&Blob, &[u8]) -> Result<()> + Send + 'static,
) -> Result<Blob> {
    if !accepts_import(app) {
        return Err("管理员尚未允许导入卷备份。");
    }
    let ops = app.node.ops.clone();
    vault(app, move |v| {
        let _permit = permit;
        let result = insert(v, &name, &checksum, data, inspect);
        ops.record("应用卷 · 导入独立副本".into(), result.is_ok());
        result
    })
    .await
}
fn insert(
    v: &mut dyn Store,
    name: &str,
    checksum: &str,
    data: Vec<u8>,
    inspect: impl FnOnce(&Blob, &[u8]) -> Result<()>,
) -> Result<Blob> {
    if data.len() > MAX {
        return Err("卷备份超过 32 MiB 上限。");
    }
    let parsed = Blob::parse(name).ok_or("文件名不符合卷备份格式，请使用原始下载文件名。")?;
    if !parsed.hash.eq_ignore_ascii_case(checksum.trim())
        || parsed.hash != format!("{:x}", Sha256::digest(&data))
    {
        return Err("SHA-256 不一致，未导入。请核对原面板的完整摘要和下载文件。");
    }
    let rows = entries(v)?;
    if rows.iter().any(|r| r.hash == parsed.hash) {
        return Err("备份库已包含相同内容，请直接检查现有副本。");
    }
    if rows.len() >= 16 {
        return Err("应用卷备份已达 16 份上限，请先保存独立副本再清理。");
    }
    inspect(&parsed, &data)?;
    if !v.private() {
        return Err("备份目录权限有变化，请核对权限。");
    }
    v.write(name, data, None)?;
    let stored = Blob::from_entry(v.info(name)?).ok_or(INVALID)?;
    stored.verify(v)?;
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_requires_an_independent_digest_valid_payload_and_unused_name() {
        let mut vault = store::vault(true).unwrap().unwrap();
        let v = vault.as_mut();
        let source = b"independent sample".to_vec();
        let digest = format!("{:x}", Sha256::digest(&source));
        let name = format!("pv1-800-fresh-{digest}-sample.tar");
        assert!(insert(v, &name, "bad", source.clone(), |_, _| Ok(())).is_err());
        assert!(insert(v, &name, &digest, b"changed".to_vec(), |_, _| Ok(())).is_err());
        assert!(
            insert(v, &name, &digest, source.clone(), |_, _| Err(
                "not a valid archive"
            ))
            .is_err()
        );
        assert!(entries(v).unwrap().is_empty());
        let first = insert(v, &name, &digest.to_uppercase(), source.clone(), |_, _| {
            Ok(())
        })
        .unwrap();
        assert!(
            insert(
                v,
                &name.replace("800-", "801-"),
                &digest,
                source.clone(),
                |_, _| Ok(())
            )
            .is_err()
        );
        assert_eq!(first.verify(v).unwrap(), source);
        assert_eq!(entries(v).unwrap().len(), 1);
    }
}
