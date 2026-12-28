//! Small, ordinary ZIP archives. Validate all paths and read sizes before creating a directory.
use super::{MAX_FILE, Result, store::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read, Write},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const LIMIT: usize = 256;
const INVALID: &str = "ZIP 无法读取。请使用普通的未加密 ZIP，不含注释、链接、重名项或隐藏路径。";
const TOO_MANY: &str = "压缩包最多包含 256 个文件和目录，总大小不能超过 16 MiB。";

pub(super) fn pack(s: &mut dyn Store, path: &str, target: &str) -> Result<()> {
    let data = pack_bytes(s, path)?;
    s.write(target, data, None)
}

pub(super) fn pack_bytes(s: &dyn Store, path: &str) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    visit(s, path, |name, data| {
        if let Some(data) = data {
            writer
                .start_file(name, SimpleFileOptions::default())
                .map_err(|_| INVALID)?;
            writer.write_all(data).map_err(|_| INVALID)?;
        } else {
            writer
                .add_directory(format!("{name}/"), SimpleFileOptions::default())
                .map_err(|_| INVALID)?;
        }
        Ok(())
    })?;
    let data = writer.finish().map_err(|_| INVALID)?.into_inner();
    if data.len() > MAX_FILE {
        return Err(LARGE);
    }
    Ok(data)
}

// Backups and comparisons must include the same files and enforce the same
// size, path and stability checks. Discard partial output when this fails.
pub(super) fn visit(
    s: &dyn Store,
    path: &str,
    mut accept: impl FnMut(&str, Option<&[u8]>) -> Result<()>,
) -> Result<()> {
    let mut original = Vec::new();
    let mut left = MAX_FILE;
    let mut n = 0;
    let mut stack = vec![(path.to_owned(), split(path).1.to_owned())];
    while let Some((source, name)) = stack.pop() {
        n += 1;
        if n > LIMIT {
            return Err(TOO_MANY);
        }
        let item = s.info(&source)?;
        original.push((source.clone(), item.stamp.clone()));
        if item.dir {
            accept(&name, None)?;
            let listing = s.list(&source)?;
            if listing.skipped > 0 {
                return Err("目录包含无法读取或不允许打包的项目。");
            }
            if n + stack.len() + listing.entries.len() > LIMIT {
                return Err(TOO_MANY);
            }
            for e in listing.entries {
                stack.push((join(&source, &e.name), join(&name, &e.name)));
            }
        } else {
            let data = s.read(&source, left)?;
            left -= data.len();
            accept(&name, Some(&data))?;
        }
    }
    for (source, stamp) in original {
        expected(s, &source, &stamp)?;
    }
    Ok(())
}

// Check the classic end record before constructing the library's per-member index.
// Reject ZIP64, multipart archives and comments, and compare the count after de-duplication.
fn entries(data: &[u8]) -> Result<usize> {
    let i = data.len().checked_sub(22).ok_or(INVALID)?;
    let end = &data[i..];
    if &end[..8] != b"PK\x05\x06\0\0\0\0"
        || end[8..10] != end[10..12]
        || end[20..] != [0; 2]
        || (i >= 20 && &data[i - 20..i - 16] == b"PK\x06\x07")
    {
        return Err(INVALID);
    }
    let count = u16::from_le_bytes([end[10], end[11]]) as usize;
    if count == 0 {
        return Err(INVALID);
    }
    if count > LIMIT {
        return Err(TOO_MANY);
    }
    Ok(count)
}
pub(super) fn unpack(data: &[u8], target: &str) -> Result<BTreeMap<String, Option<Vec<u8>>>> {
    let count = entries(data)?;
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|_| INVALID)?;
    if zip.len() != count || zip.has_overlapping_files().map_err(|_| INVALID)? {
        return Err(INVALID);
    }
    let mut seen = BTreeSet::new();
    let mut result = BTreeMap::new();
    let mut left = MAX_FILE;
    for i in 0..count {
        let file = zip.by_index(i).map_err(|_| INVALID)?;
        let dir = file.is_dir();
        let ty = file.unix_mode().unwrap_or_default() & 0o170000;
        if file.encrypted()
            || file.is_symlink()
            || (!dir && !file.is_file())
            || (ty != 0 && ty != if dir { 0o040000 } else { 0o100000 })
            || file.name().as_bytes() != file.name_raw()
        {
            return Err(INVALID);
        }
        let name = file.name().strip_suffix('/').unwrap_or(file.name());
        let dest = join(target, name);
        if !valid(&dest) || !seen.insert(dest.clone()) {
            return Err(INVALID);
        }
        let mut parent = split(&dest).0;
        while parent != target {
            if parent.is_empty() || result.entry(parent.to_owned()).or_insert(None).is_some() {
                return Err(INVALID);
            }
            parent = split(parent).0;
        }
        if dir {
            if file.size() != 0 || result.insert(dest, None).is_some_and(|e| e.is_some()) {
                return Err(INVALID);
            }
        } else {
            let expected = file.size();
            if expected > left as u64 {
                return Err(TOO_MANY);
            }
            let mut bytes = Vec::new();
            file.take(expected + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| INVALID)?;
            if bytes.len() as u64 != expected || result.contains_key(&dest) {
                return Err(INVALID);
            }
            left -= bytes.len();
            result.insert(dest, Some(bytes));
        }
        if result.len() > LIMIT {
            return Err(TOO_MANY);
        }
    }
    Ok(result)
}
pub(super) fn extract(s: &mut dyn Store, path: &str, target: &str) -> Result<()> {
    let items = unpack(&s.read(path, MAX_FILE)?, target)?;
    s.mkdir(target)?;
    for (name, content) in items {
        match content {
            Some(bytes) => s.write(&name, bytes, None),
            None => s.mkdir(&name),
        }
        .map_err(|_| "解压未完成，已保留新目录中的部分文件。请检查磁盘空间和目录权限。")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn make(files: &[&str]) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        for file in files {
            w.start_file(file, SimpleFileOptions::default()).unwrap();
            w.write_all(b"abc").unwrap()
        }
        w.finish().unwrap().into_inner()
    }
    #[test]
    fn paths_and_file_directory_conflicts_are_checked_before_writing() {
        for path in [
            "a/../b",
            "../outside",
            "a/.key",
            "/tmp/a",
            "d//file",
            "wrong\\file",
            "C:/x",
        ] {
            assert!(unpack(&make(&["normal", path]), "test").is_err(), "{path}")
        }
        for group in [["a", "a/c"], ["b/c", "b"]] {
            assert!(unpack(&make(&group), "test").is_err());
        }
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.add_symlink("link", "doc", SimpleFileOptions::default())
            .unwrap();
        assert!(unpack(&zip.finish().unwrap().into_inner(), "dst").is_err());
        assert!(unpack(b"not a zip", "dst").is_err());
        assert_eq!(
            unpack(&make(&["dir/a.txt"]), "test").unwrap()["test/dir/a.txt"].as_deref(),
            Some(&b"abc"[..])
        );
    }
    #[test]
    fn large_archive_is_refused() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for n in 0..=LIMIT {
            zip.start_file(n, SimpleFileOptions::default()).unwrap();
        }
        assert_eq!(
            unpack(&zip.finish().unwrap().into_inner(), "x"),
            Err(TOO_MANY)
        );
    }
}
