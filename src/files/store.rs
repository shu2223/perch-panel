//! A private, explicitly configured data directory. Browser paths are always relative.
use super::{MAX_FILE, Result};
use std::collections::BTreeMap;

#[cfg(target_os = "linux")]
pub(super) mod linux;

pub(super) const MISSING: &str = "项目不存在或已移动，请刷新目录。";
pub(super) const EXISTS: &str = "目标已存在，请换一个名称。原文件已保留。";
pub(super) const UNSAFE: &str =
    "只接受工作目录内的普通文件和目录。不能使用隐藏路径、链接或特殊文件。";
pub(super) const LARGE: &str = "文件超过本次操作的大小上限。";
pub(super) const CHANGED: &str = "文件已修改，请重新打开并核对内容。";
pub(super) const HISTORY: &str = ".perch-history";
#[cfg(target_os = "linux")]
pub(super) const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub name: String,
    pub dir: bool,
    pub bytes: u64,
    pub stamp: String,
    pub modified: u64,
    pub mode: u32,
}
#[derive(Default)]
pub(super) struct Listing {
    pub entries: Vec<Entry>,
    pub skipped: usize,
}
pub(super) trait Store: Send {
    fn private(&self) -> bool {
        true
    }
    fn list(&self, dir: &str) -> Result<Listing>;
    fn info(&self, path: &str) -> Result<Entry>;
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>>;
    fn mkdir(&mut self, path: &str) -> Result<()>;
    fn write(&mut self, path: &str, bytes: Vec<u8>, expected: Option<&str>) -> Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()>;
    fn remove_archive(&mut self, name: &str, stamp: &str) -> Result<()>;
    fn remove_revision(&mut self, dir: &str, rev: &str, stamp: &str) -> Result<()>;
}
pub(super) fn setup(demo: bool) -> Result<Option<Box<dyn Store>>> {
    if demo {
        return Ok(Some(Box::new(Memory::demo())));
    }
    let Some(path) = std::env::var_os("PERCH_FILES_ROOT") else {
        return Ok(None);
    };
    #[cfg(target_os = "linux")]
    {
        Ok(Some(Box::new(linux::Local::open(path)?)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err("PERCH_FILES_ROOT 需要 Linux。")
    }
}

pub(super) fn leaf(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 180
        && !name.starts_with('.')
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c,'/'|'\\'|':'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}
pub(super) fn valid(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && path.split('/').count() <= 24
        && path.split('/').all(leaf)
}
pub(super) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.into()
    } else {
        format!("{dir}/{name}")
    }
}
pub(super) fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}
pub(super) fn revision(name: &str) -> String {
    format!(
        "{}-{:016x}-{name}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros(),
        rand::random::<u64>()
    )
}
pub(super) fn original(rev: &str) -> Option<&str> {
    let mut parts = rev.splitn(3, '-');
    parts.next()?.parse::<u64>().ok()?;
    let nonce = parts.next()?;
    let name = parts.next()?;
    (nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_hexdigit()) && leaf(name))
        .then_some(name)
}
pub(super) fn versions(dir: &str) -> String {
    join(dir, HISTORY)
}

pub(super) fn ensure_history(store: &mut dyn Store, dir: &str) -> Result<String> {
    let path = versions(dir);
    match store.info(&path) {
        Ok(item) if item.dir => Ok(path),
        Err(MISSING) => {
            store.mkdir(&path)?;
            Ok(path)
        }
        _ => Err("无法创建本地历史目录，已取消修改。"),
    }
}

pub(super) fn expected(store: &dyn Store, path: &str, stamp: &str) -> Result<Entry> {
    let item = store.info(path)?;
    if item.stamp != stamp {
        return Err(CHANGED);
    }
    Ok(item)
}

pub(super) fn snapshot_path(dir: &str, rev: &str) -> Result<String> {
    if original(rev).is_none() {
        return Err(UNSAFE);
    }
    Ok(join(&versions(dir), rev))
}

pub(super) fn recover(
    store: &mut dyn Store,
    dir: &str,
    rev: &str,
    stamp: &str,
    revision_stamp: &str,
) -> Result<()> {
    let target = join(dir, original(rev).ok_or(UNSAFE)?);
    if !valid(&target) {
        return Err(UNSAFE);
    }
    let copy = snapshot_path(dir, rev)?;
    if expected(store, &copy, revision_stamp)?.dir {
        return Err(UNSAFE);
    }
    if stamp == "absent" {
        return store.rename(&copy, &target);
    }
    let data = store.read(&copy, MAX_FILE)?;
    expected(store, &copy, revision_stamp)?;
    store.write(&target, data, Some(stamp))
}

pub(super) fn trash(store: &mut dyn Store, path: &str, stamp: &str) -> Result<()> {
    let (dir, name) = split(path);
    if expected(store, path, stamp)?.dir {
        return Err(UNSAFE);
    }
    let history = ensure_history(store, dir)?;
    store.rename(path, &join(&history, &revision(name)))
}

struct Memory {
    items: BTreeMap<String, (Entry, Vec<u8>)>,
    counter: u64,
}
impl Memory {
    fn demo() -> Self {
        let mut fs = Self {
            items: Default::default(),
            counter: 0,
        };
        for d in ["website", "reports", "uploads"] {
            fs.mkdir(d).unwrap()
        }
        for (path, text) in [
            (
                "welcome.txt",
                "欢迎使用 Perch。\n\n这里的文件仅用于演示，重启面板后重置。\n",
            ),
            (
                "website/index.html",
                "<!doctype html>\n<html lang=\"zh-CN\">\n  <title>My site</title>\n  <h1>Hello, Perch</h1>\n</html>\n",
            ),
            (
                "reports/weekly.csv",
                "day,visits\nMonday,216\nTuesday,302\n",
            ),
            ("app.conf", "[server]\nport = 8080\nlog_level = info\n"),
        ] {
            fs.write(path, text.as_bytes().to_vec(), None).unwrap()
        }
        fs
    }
    fn reserve(&self, path: &str, bytes: usize) -> Result<()> {
        if self.items.len() >= 1000
            || bytes
                + self
                    .items
                    .values()
                    .map(|(e, _)| e.bytes as usize)
                    .sum::<usize>()
                > 32 * 1024 * 1024
        {
            return Err("演示文件空间已满，请重新启动演示。");
        }
        let parent = split(path).0;
        if !parent.is_empty() && !self.info(parent)?.dir {
            return Err(MISSING);
        }
        if self.items.contains_key(path) {
            return Err(EXISTS);
        }
        Ok(())
    }
    fn add(&mut self, path: &str, bytes: Vec<u8>, dir: bool, mode: u32) {
        self.counter += 1;
        self.items.insert(
            path.to_owned(),
            (
                Entry {
                    name: split(path).1.to_owned(),
                    dir,
                    bytes: bytes.len() as u64,
                    stamp: self.counter.to_string(),
                    mode,
                    modified: crate::host::unix_seconds(),
                },
                bytes,
            ),
        );
    }
}
impl Store for Memory {
    fn remove_revision(&mut self, dir: &str, rev: &str, stamp: &str) -> Result<()> {
        super::valid_dir(dir)?;
        let path = snapshot_path(dir, rev)?;
        if expected(self, &path, stamp)?.dir {
            return Err(UNSAFE);
        }
        self.items.remove(&path);
        Ok(())
    }
    fn remove_archive(&mut self, name: &str, stamp: &str) -> Result<()> {
        if !leaf(name) || expected(self, name, stamp)?.dir {
            return Err(UNSAFE);
        }
        self.items.remove(name);
        Ok(())
    }
    fn list(&self, dir: &str) -> Result<Listing> {
        if !dir.is_empty() && !self.info(dir)?.dir {
            return Err(MISSING);
        }
        let entries = self
            .items
            .iter()
            .filter(|(p, _)| split(p).0 == dir && split(p).1 != HISTORY)
            .map(|(_, (item, _))| item.clone())
            .collect();
        Ok(Listing {
            entries,
            skipped: 0,
        })
    }
    fn info(&self, path: &str) -> Result<Entry> {
        self.items.get(path).map(|(m, _)| m.clone()).ok_or(MISSING)
    }
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let (meta, data) = self.items.get(path).ok_or(MISSING)?;
        if meta.dir {
            return Err(UNSAFE);
        }
        if data.len() > limit {
            return Err(LARGE);
        }
        Ok(data.clone())
    }
    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.reserve(path, 0)?;
        self.add(path, Vec::new(), true, 0o700);
        Ok(())
    }
    fn write(&mut self, path: &str, bytes: Vec<u8>, stamp: Option<&str>) -> Result<()> {
        let mut mode = 0o600;
        if let Some(stamp) = stamp {
            let item = expected(self, path, stamp)?;
            let (dir, name) = split(path);
            if item.dir {
                return Err(UNSAFE);
            }
            let dest = join(&ensure_history(self, dir)?, &revision(name));
            self.reserve(&dest, bytes.len())?;
            self.rename(path, &dest)?;
            mode = item.mode;
        } else {
            self.reserve(path, bytes.len())?
        }
        self.add(path, bytes, false, mode);
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.reserve(to, 0)?;
        let prefix = format!("{from}/");
        if to.starts_with(&prefix) {
            return Err(UNSAFE);
        }
        self.info(from)?;
        let keys: Vec<_> = self
            .items
            .keys()
            .filter(|s| s.as_str() == from || s.starts_with(&prefix))
            .cloned()
            .collect();
        for key in keys {
            let (mut entry, bytes) = self.items.remove(&key).unwrap();
            let target = format!("{to}{}", &key[from.len()..]);
            entry.name = split(&target).1.into();
            self.items.insert(target, (entry, bytes));
        }
        Ok(())
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let (entry, _) = self.items.get_mut(path).ok_or(MISSING)?;
        self.counter += 1;
        entry.stamp = self.counter.to_string();
        entry.mode = mode;
        Ok(())
    }
}

pub(super) fn vault(demo: bool) -> Result<Option<Box<dyn Store>>> {
    if demo {
        return Ok(Some(Box::new(Memory {
            items: Default::default(),
            counter: 0,
        })));
    }
    let Some(path) = std::env::var_os("PERCH_BACKUP_ROOT") else {
        return Ok(None);
    };
    #[cfg(target_os = "linux")]
    {
        let bad = "请为 PERCH_BACKUP_ROOT 准备独立的私有目录，权限 0700，不能与工作目录重叠。";
        let canonical = std::fs::canonicalize(&path).map_err(|_| bad)?;
        if let Some(files) = std::env::var_os("PERCH_FILES_ROOT") {
            let root = std::fs::canonicalize(files).map_err(|_| bad)?;
            if root.starts_with(&canonical) || canonical.starts_with(root) {
                return Err(bad);
            }
        }
        let vault = linux::Local::open(path).map_err(|_| bad)?;
        if !vault.private() {
            return Err(bad);
        }
        Ok(Some(Box::new(vault)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err("PERCH_BACKUP_ROOT 需要 Linux。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_are_relative_and_history_is_not_a_public_folder() {
        for p in [
            "",
            ".",
            "/etc",
            "a//b",
            "a/../b",
            "a/.perch-history/f",
            "b\\x",
            "file\n",
            "a/.key",
            "./",
            "C:abc",
        ] {
            assert!(!valid(p), "{p}")
        }
        assert!(valid("项目 A/说明.md"));
        assert_eq!(original(&revision("foo-bar")), Some("foo-bar"));
        assert!(snapshot_path("x", "../../secret").is_err());
    }
    #[test]
    fn edits_and_recovery_preserve_both_versions() {
        let mut s = Memory::demo();
        let first = s.info("app.conf").unwrap();
        let bytes = s.read("app.conf", MAX_FILE).unwrap();
        s.write("app.conf", b"changed".to_vec(), Some(&first.stamp))
            .unwrap();
        assert_eq!(
            s.write("app.conf", Vec::new(), Some(&first.stamp)),
            Err(CHANGED)
        );
        let rev = s.list(HISTORY).unwrap().entries.remove(0).name;
        let second = s.info("app.conf").unwrap();
        let original = s.info(&snapshot_path("", &rev).unwrap()).unwrap();
        assert_eq!(
            recover(&mut s, "", &rev, &second.stamp, "wrong"),
            Err(CHANGED)
        );
        recover(&mut s, "", &rev, &second.stamp, &original.stamp).unwrap();
        assert_eq!(s.read("app.conf", MAX_FILE).unwrap(), bytes);
        assert_eq!(s.list(HISTORY).unwrap().entries.len(), 2);
    }
}
