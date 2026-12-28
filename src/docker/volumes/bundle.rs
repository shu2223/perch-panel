//! Inspect each file and emit fresh ordinary TAR headers. Never unpack an archive on the host.
use crate::{engine::Platform, files::volume::MAX};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
};
use tar::{Archive, Builder, EntryType, Header};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "卷备份含有不支持的路径、文件类型或元数据。请检查数据卷。";
const LARGE: &str = "卷备份上限为 32 MiB、2048 项，包含归档开销。";
const META: &str = "perch-volume.json";
const COUNT: usize = 2048;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub version: u8,
    pub kind: String,
    pub name: String,
    pub image_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
}
impl Manifest {
    fn valid(&self) -> bool {
        matches!((self.version, self.platform), (1, None) | (2, Some(_)))
            && matches!(self.kind.as_str(), "kuma" | "fresh")
            && self
                .image_id
                .strip_prefix("sha256:")
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

#[derive(Debug, Clone)]
struct Item {
    uid: u64,
    gid: u64,
    mode: u32,
    mtime: u64,
    contents: Option<Vec<u8>>,
}
#[derive(Debug)]
pub(super) struct Tree(BTreeMap<String, Item>);

fn clean(path: &str) -> bool {
    (path == "data" || path.starts_with("data/"))
        && path.len() <= 1024
        && path.split('/').count() <= 40
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part.len() <= 255
                && !part
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\\' | ':'))
        })
}
fn append(tar: &mut Builder<Vec<u8>>, name: &str, item: &Item) -> Result<()> {
    let bytes = item.contents.as_deref().unwrap_or_default();
    let mut h = Header::new_gnu();
    h.set_entry_type(if item.contents.is_none() {
        EntryType::Directory
    } else {
        EntryType::Regular
    });
    h.set_uid(item.uid);
    h.set_gid(item.gid);
    h.set_mode(item.mode);
    h.set_mtime(item.mtime);
    h.set_size(bytes.len() as u64);
    h.set_cksum();
    tar.append_data(&mut h, name, bytes).map_err(|_| INVALID)
}
impl Tree {
    pub(super) fn example() -> Result<Vec<u8>> {
        let item = |data| Item {
            uid: 1000,
            gid: 1000,
            mode: 0o700,
            mtime: 0,
            contents: data,
        };
        Self(BTreeMap::from([
            ("data".into(), item(None)),
            (
                "data/example.txt".into(),
                item(Some(b"Perch demo volume".to_vec())),
            ),
        ]))
        .encode(None)
    }
    fn parse(bytes: &[u8], stored: bool) -> Result<(Self, Option<Manifest>)> {
        if bytes.len() > MAX {
            return Err(LARGE);
        }
        if bytes.len() < 1024
            || !bytes.len().is_multiple_of(512)
            || !bytes[bytes.len() - 1024..].iter().all(|b| *b == 0)
        {
            return Err(INVALID);
        }
        let mut archive = Archive::new(Cursor::new(bytes));
        let mut items = BTreeMap::new();
        let mut meta = None;
        let mut left = MAX;
        for entry in archive.entries().map_err(|_| INVALID)? {
            let entry = entry.map_err(|_| INVALID)?;
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(INVALID);
            }
            let path = String::from_utf8(entry.path_bytes().into_owned()).map_err(|_| INVALID)?;
            let name = if kind.is_dir() {
                path.strip_suffix('/').unwrap_or(&path)
            } else {
                &path
            };
            let size = entry.size();
            if size > left as u64 {
                return Err(LARGE);
            }
            if name == META && stored && meta.is_none() && kind.is_file() && size <= 1024 {
                let mut json = Vec::new();
                entry
                    .take(size + 1)
                    .read_to_end(&mut json)
                    .map_err(|_| INVALID)?;
                let m: Manifest = serde_json::from_slice(&json).map_err(|_| INVALID)?;
                if !m.valid() {
                    return Err(INVALID);
                }
                meta = Some(m);
                continue;
            }
            if items.len() >= COUNT {
                return Err(LARGE);
            }
            if !clean(name) || items.contains_key(name) {
                return Err(INVALID);
            }
            let h = entry.header();
            let mode = h.mode().map_err(|_| INVALID)?;
            let uid = h.uid().map_err(|_| INVALID)?;
            let gid = h.gid().map_err(|_| INVALID)?;
            let mtime = h.mtime().map_err(|_| INVALID)?;
            if mode & 0o7000 != 0
                || uid >= u32::MAX as u64
                || gid >= u32::MAX as u64
                || h.link_name_bytes().is_some()
            {
                return Err(INVALID);
            }
            let contents = if kind.is_dir() {
                if size != 0 {
                    return Err(INVALID);
                }
                None
            } else {
                let mut data = Vec::new();
                entry
                    .take(size + 1)
                    .read_to_end(&mut data)
                    .map_err(|_| INVALID)?;
                if data.len() as u64 != size {
                    return Err(INVALID);
                }
                left -= data.len();
                Some(data)
            };
            items.insert(
                name.to_owned(),
                Item {
                    uid,
                    gid,
                    mode: mode & 0o777,
                    mtime,
                    contents,
                },
            );
        }
        if meta.is_some() != stored || !items.get("data").is_some_and(|v| v.contents.is_none()) {
            return Err(INVALID);
        }
        for child in items.keys() {
            if let Some((parent, _)) = child.rsplit_once('/')
                && !items.get(parent).is_some_and(|v| v.contents.is_none())
            {
                return Err(INVALID);
            }
        }
        Ok((Tree(items), meta))
    }
    pub(super) fn from_docker(bytes: &[u8]) -> Result<Self> {
        Ok(Self::parse(bytes, false)?.0)
    }
    pub(super) fn from_copy(bytes: &[u8]) -> Result<(Self, Manifest)> {
        let (tree, meta) = Self::parse(bytes, true)?;
        Ok((tree, meta.ok_or(INVALID)?))
    }
    pub(super) fn count(&self) -> usize {
        self.0.len()
    }
    pub(super) fn compare(&self, other: &Self) -> Result<()> {
        if self.count() != other.count()
            || self.0.iter().any(|(path, expected)| {
                !other.0.get(path).is_some_and(|found| {
                    expected.contents == found.contents
                        && expected.uid == found.uid
                        && expected.gid == found.gid
                        && expected.mode == found.mode
                })
            })
        {
            return Err("新卷回读与备份不一致，未启动新应用。请检查容器和新卷。");
        }
        Ok(())
    }
    pub(super) fn encode(&self, meta: Option<&Manifest>) -> Result<Vec<u8>> {
        let mut tar = Builder::new(Vec::new());
        if let Some(record) = meta {
            if !record.valid() {
                return Err(INVALID);
            }
            let data = serde_json::to_vec(record).map_err(|_| INVALID)?;
            append(
                &mut tar,
                META,
                &Item {
                    uid: 0,
                    gid: 0,
                    mode: 0o600,
                    mtime: 0,
                    contents: Some(data),
                },
            )?;
        }
        for (path, item) in &self.0 {
            append(&mut tar, path, item)?;
        }
        let raw = tar.into_inner().map_err(|_| INVALID)?;
        if raw.len() > MAX {
            return Err(LARGE);
        }
        Ok(raw)
    }
}

// Imported copies must match the exact canonical output of this encoder.
// Reject arbitrary extension records before the general TAR reader sees them.
// GNU long paths emitted by Builder::append_data are bounded independently.
fn check_layout(raw: &[u8]) -> Result<()> {
    if raw.len() > MAX {
        return Err(LARGE);
    }
    if raw.len() < 1024 || !raw.len().is_multiple_of(512) {
        return Err(INVALID);
    }
    let mut pos = 0;
    for _ in 0..=COUNT * 2 + 1 {
        let block = raw.get(pos..pos + 512).ok_or(INVALID)?;
        if block.iter().all(|b| *b == 0) {
            return if raw.len() - pos == 1024 && raw[pos + 512..].iter().all(|b| *b == 0) {
                Ok(())
            } else {
                Err(INVALID)
            };
        }
        let header = Header::from_byte_slice(block);
        if header.as_gnu().is_none() {
            return Err(INVALID);
        }
        let size = header.entry_size().map_err(|_| INVALID)?;
        match block[156] {
            b'0' if size <= MAX as u64 => {}
            b'5' if size == 0 => {}
            b'L' if (1..=1025).contains(&size) => {}
            _ => return Err(INVALID),
        }
        pos += 512 + (size as usize).div_ceil(512) * 512;
    }
    Err(LARGE)
}
pub(super) fn verified_copy(bytes: &[u8], kind: &str, name: &str) -> Result<(Manifest, usize)> {
    check_layout(bytes)?;
    let (tree, meta) = Tree::from_copy(bytes)?;
    if meta.kind != kind || meta.name != name || tree.encode(Some(&meta))? != bytes {
        return Err("卷备份与原面板导出格式或应用信息不一致。");
    }
    Ok((meta, tree.count()))
}

#[cfg(test)]
mod canonical_tests {
    use super::*;
    #[test]
    fn full_canonical_copy_with_long_paths_only_and_matching_manifest() {
        let meta = Manifest {
            version: 1,
            platform: None,
            kind: "fresh".into(),
            name: "web".into(),
            image_id: format!("sha256:{}", "f".repeat(64)),
        };
        let mut tree = Tree::from_docker(&Tree::example().unwrap()).unwrap();
        tree.0.insert(
            format!("data/{}", "a".repeat(234)),
            tree.0["data/example.txt"].clone(),
        );
        let raw = tree.encode(Some(&meta)).unwrap();
        assert_eq!(verified_copy(&raw, "fresh", "web").unwrap(), (meta, 3));
        assert!(verified_copy(&raw, "kuma", "web").is_err());
        assert!(verified_copy(&raw, "fresh", "other").is_err());
        let mut extra = raw.clone();
        extra.extend([0u8; 512]);
        assert!(verified_copy(&extra, "fresh", "web").is_err());
        assert!(verified_copy(&raw[..raw.len() - 512], "fresh", "web").is_err());
        for flag in b"xg21SK" {
            let mut other = raw.clone();
            other[156] = *flag;
            assert!(check_layout(&other).is_err());
        }
        let mut changed = raw;
        changed[511] = 1;
        assert!(verified_copy(&changed, "fresh", "web").is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(text: Option<&[u8]>) -> Item {
        Item {
            uid: 1000,
            gid: 33,
            mode: 0o750,
            mtime: 17,
            contents: text.map(<[u8]>::to_vec),
        }
    }
    #[test]
    fn files_round_trip_through_canonical_tar_and_preserve_ownership() {
        let tree = Tree(BTreeMap::from([
            ("data".into(), item(None)),
            ("data/.config".into(), item(Some(b"A\0B"))),
            ("data/empty".into(), item(None)),
        ]));
        let meta = Manifest {
            version: 1,
            platform: None,
            kind: "fresh".into(),
            name: "testing".into(),
            image_id: format!("sha256:{}", "1".repeat(64)),
        };
        let stored = tree.encode(Some(&meta)).unwrap();
        assert!(Tree::from_docker(&stored).is_err());
        let (loaded, m) = Tree::from_copy(&stored).unwrap();
        assert_eq!(m, meta);
        tree.compare(&loaded).unwrap();
        let packet = loaded.encode(None).unwrap();
        let mut restored = Tree::from_docker(&packet).unwrap();
        restored.compare(&loaded).unwrap();
        restored.0.get_mut("data").unwrap().gid = 0;
        assert!(restored.compare(&loaded).is_err());
        assert!(Tree::from_copy(&packet).is_err());
    }
    #[test]
    fn only_volume_contents_can_be_forwarded_to_a_new_container() {
        for path in [
            "/etc",
            "data/a/../b",
            "a",
            "data/./file",
            "data//file",
            "data/..",
            "data/x\\a",
            "data/\n",
        ] {
            assert!(!clean(path))
        }
        let mut tar = Builder::new(Vec::new());
        append(&mut tar, "data", &item(None)).unwrap();
        let mut h = Header::new_gnu();
        h.set_entry_type(EntryType::Symlink);
        h.set_size(0);
        tar.append_link(&mut h, "data/link", "/tmp").unwrap();
        assert!(Tree::from_docker(&tar.into_inner().unwrap()).is_err());
        let mut tar = Builder::new(Vec::new());
        append(&mut tar, "data", &item(None)).unwrap();
        append(&mut tar, "data/a/b", &item(Some(b"no parent"))).unwrap();
        assert!(Tree::from_docker(&tar.into_inner().unwrap()).is_err());
    }
}
