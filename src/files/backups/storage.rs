//! Backups live under an independent directory. Check for damage by comparing the
//! stored file name's SHA-256 to the exact bytes read, not by trusting a ZIP member listing.
use super::*;
use sha2::{Digest, Sha256};

pub(super) const MAX_COPIES: usize = 64;
pub(super) const FULL: &str = "备份库已达 64 份上限。请先下载需要保留的副本，再确认清理旧备份。";
pub(super) const BAD: &str = "备份名称或内容不符合要求。请使用原文件名并核对 SHA-256。";
pub(super) const BROKEN: &str = "备份内容与 SHA-256 不一致，已停止操作。请检查存储或使用独立副本。";
pub(super) const SRC: &str =
    "只支持工作目录下的一级文件或文件夹，名称最多 72 字节，不能包含 Windows 文件名禁用字符。";

pub(super) fn valid_source(s: &str) -> bool {
    leaf(s) && s.len() <= 72 && !s.chars().any(|c| r#""*?<>|"#.contains(c))
}

#[derive(Clone, Debug)]
pub(super) struct Record {
    pub name: String,
    pub source: String,
    pub created: u64,
    pub digest: String,
    pub tag: String,
    pub bytes: u64,
    pub stamp: String,
}

impl Record {
    pub fn from_name(name: &str) -> Option<Self> {
        if !leaf(name) {
            return None;
        }
        let mut parts = name
            .strip_prefix("pf1-")?
            .strip_suffix(".zip")?
            .splitn(4, '-');
        let created = parts.next()?.parse::<u64>().ok()?;
        let tag = parts.next()?;
        let digest = parts.next()?;
        let source = parts.next()?;
        if tag.len() != 17
            || !matches!(tag.as_bytes()[0], b'm' | b's')
            || !tag[1..].bytes().all(|c| c.is_ascii_hexdigit())
            || digest.len() != 64
            || !digest.bytes().all(|c| c.is_ascii_hexdigit())
            || !valid_source(source)
            || created > 253_402_300_799
            || created == 0
            || name != format!("pf1-{created}-{tag}-{digest}-{source}.zip")
        {
            return None;
        }
        Some(Self {
            name: name.into(),
            source: source.into(),
            created,
            tag: tag.into(),
            digest: digest.into(),
            bytes: 0,
            stamp: String::new(),
        })
    }
    pub fn load(vault: &dyn Store, name: &str) -> Result<Self> {
        let mut r = Self::from_name(name).ok_or(BAD)?;
        let info = vault.info(name)?;
        if info.dir {
            return Err(BAD);
        }
        r.bytes = info.bytes;
        r.stamp = info.stamp;
        Ok(r)
    }
    pub fn verified(&self, vault: &dyn Store) -> Result<Vec<u8>> {
        let data = vault.read(&self.name, MAX_FILE)?;
        expected(vault, &self.name, &self.stamp)?;
        if digest(&data) != self.digest {
            return Err(BROKEN);
        }
        Ok(data)
    }
    pub fn scheduled(&self) -> bool {
        self.tag.starts_with('s')
    }
}

pub(super) fn list(vault: &dyn Store) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    for entry in vault.list("")?.entries {
        if !entry.dir
            && let Some(mut r) = Record::from_name(&entry.name)
        {
            r.bytes = entry.bytes;
            r.stamp = entry.stamp;
            records.push(r);
        }
    }
    records.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
    Ok(records)
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub(super) type Contents = std::collections::BTreeMap<String, Option<Vec<u8>>>;
pub(super) fn checked_items(record: &Record, data: &[u8], dir: &str) -> Result<Contents> {
    let items = archive::unpack(data, dir)?;
    let base = join(dir, &record.source);
    let prefix = format!("{base}/");
    if !items.contains_key(&base) || items.keys().any(|n| *n != base && !n.starts_with(&prefix)) {
        return Err(BAD);
    }
    Ok(items)
}

pub(super) fn create(
    source: &dyn Store,
    vault: &mut dyn Store,
    path: &str,
    slot: Option<u64>,
    now: u64,
) -> Result<String> {
    if !valid_source(path) {
        return Err(SRC);
    }
    let records = list(vault)?;
    let tag = slot.map_or_else(
        || format!("m{:016x}", rand::random::<u64>()),
        |v| format!("s{v:016x}"),
    );
    if let Some(done) = records.iter().find(|r| r.tag == tag && r.source == path) {
        done.verified(vault)?;
        return Ok(done.name.clone());
    }
    if records.len() >= MAX_COPIES {
        return Err(FULL);
    }
    let bytes = archive::pack_bytes(source, path)?;
    let name = format!("pf1-{now}-{tag}-{}-{path}.zip", digest(&bytes));
    let record = Record::from_name(&name).ok_or(BAD)?;
    checked_items(&record, &bytes, "check")?;
    vault.write(&name, bytes, None)?;
    Record::load(vault, &name)?.verified(vault)?;
    Ok(name)
}

pub(super) fn import(vault: &mut dyn Store, name: &str, data: Vec<u8>) -> Result<()> {
    let record = Record::from_name(name).ok_or(BAD)?;
    if data.len() > MAX_FILE || record.digest != digest(&data) {
        return Err(BROKEN);
    }
    if list(vault)?.len() >= MAX_COPIES {
        return Err(FULL);
    }
    checked_items(&record, &data, "check")?;
    // Import as a manual copy. It can never stand in for a scheduled run.
    let dest = if record.scheduled() {
        format!(
            "pf1-{}-m{}-{}-{}.zip",
            record.created,
            &record.tag[1..],
            record.digest,
            record.source
        )
    } else {
        record.name
    };
    vault.write(&dest, data, None)?;
    Record::load(vault, &dest)?.verified(vault)?;
    Ok(())
}

pub(super) fn target(files: &dyn Store, name: &str) -> Result<()> {
    if !leaf(name) || name.len() > 96 {
        return Err("请选择新的一级目录，目录名最多 96 字节。");
    }
    match files.info(name) {
        Err(MISSING) => Ok(()),
        Ok(_) => Err(EXISTS),
        Err(msg) => Err(msg),
    }
}
pub(super) fn restore(
    files: &mut dyn Store,
    vault: &dyn Store,
    r: &Record,
    destination: &str,
) -> Result<()> {
    target(files, destination)?;
    let bytes = r.verified(vault)?;
    let items = checked_items(r, &bytes, destination)?;
    drop(bytes);
    let stage = format!("perch-restore-{:016x}", rand::random::<u64>());
    let prefix = format!("{destination}/");
    let source = |name: &str| join(&stage, name.strip_prefix(&prefix).unwrap_or_default());
    if items
        .keys()
        .any(|name| !name.starts_with(&prefix) || !valid(&source(name)))
    {
        return Err(UNSAFE);
    }
    files.mkdir(&stage)?;
    let partial =
        "未能完成恢复或核对。原文件未覆盖，请检查磁盘空间和工作目录中的 perch-restore- 临时目录。";
    for (path, data) in &items {
        let staged = source(path);
        if let Some(value) = data {
            files
                .write(&staged, value.clone(), None)
                .map_err(|_| partial)?;
        } else {
            files.mkdir(&staged).map_err(|_| partial)?;
        }
    }
    for (path, data) in &items {
        let staged = source(path);
        if let Some(value) = data {
            if files.read(&staged, value.len()).map_err(|_| partial)? != *value {
                return Err(partial);
            }
        } else if !files.info(&staged).map_err(|_| partial)?.dir {
            return Err(partial);
        }
    }
    files.rename(&stage, destination).map_err(|_| partial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::store::{setup, vault};
    #[test]
    fn restored_bytes_are_independent_and_a_second_restore_never_overwrites() {
        let mut data = setup(true).unwrap().unwrap();
        let mut store = vault(true).unwrap().unwrap();
        let (files, v) = (data.as_mut(), store.as_mut());
        let original = files.read("website/index.html", MAX_FILE).unwrap();
        files.mkdir("website/empty").unwrap();
        let name = create(files, v, "website", None, 1800000000).unwrap();
        let r = Record::load(v, &name).unwrap();
        let before = files.info("website/index.html").unwrap();
        files
            .write(
                "website/index.html",
                b"current".to_vec(),
                Some(&before.stamp),
            )
            .unwrap();
        restore(files, v, &r, "copy").unwrap();
        assert_eq!(
            files.read("copy/website/index.html", MAX_FILE).unwrap(),
            original
        );
        assert!(files.info("copy/website/empty").unwrap().dir);
        assert_eq!(
            files.read("website/index.html", MAX_FILE).unwrap(),
            b"current"
        );
        assert_eq!(restore(files, v, &r, "copy"), Err(EXISTS));
        assert_eq!(
            restore(files, v, &r, "../outside"),
            Err("请选择新的一级目录，目录名最多 96 字节。")
        );
    }
    #[test]
    fn an_unverified_or_damaged_copy_never_creates_a_restore_target() {
        let mut files = setup(true).unwrap().unwrap();
        let mut store = vault(true).unwrap().unwrap();
        let v = store.as_mut();
        let name = create(files.as_ref(), v, "app.conf", None, 1800000004).unwrap();
        let original = Record::load(v, &name).unwrap();
        let bytes = original.verified(v).unwrap();
        let mut changed = bytes.clone();
        changed[8] ^= 1;
        v.write(&name, changed.clone(), Some(&original.stamp))
            .unwrap();
        let broken = Record::load(v, &name).unwrap();
        assert_eq!(
            restore(files.as_mut(), v, &broken, "recovered"),
            Err(BROKEN)
        );
        assert!(files.info("recovered").is_err());
        assert!(v.remove_archive(&name, &original.stamp).is_err());
        v.remove_archive(&name, &broken.stamp).unwrap();
        assert_eq!(import(v, &name, changed), Err(BROKEN));
        assert_eq!(
            import(v, &name.replace("app.conf", "website"), bytes.clone()),
            Err(BAD)
        );
        import(v, &name, bytes.clone()).unwrap();
        assert_eq!(import(v, &name, bytes), Err(EXISTS));
        assert!(Record::from_name("../perch-daily-v1.json").is_none());
        assert_eq!(list(v).unwrap().len(), 1);
    }
}
