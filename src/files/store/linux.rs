use super::*;
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat},
    io::Errno,
    process::geteuid,
};
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const SETUP: &str = "PERCH_FILES_ROOT 需要独立数据目录。请使用普通用户，选用本人拥有且其他用户不可写的 /srv、/opt 或个人主目录下的非隐藏子目录。";
const IO: &str = "文件操作未完成，请检查目录权限、磁盘空间和文件系统支持。";
fn message(err: Errno) -> &'static str {
    match err {
        Errno::NOENT => MISSING,
        Errno::EXIST => EXISTS,
        Errno::LOOP | Errno::XDEV | Errno::NOTDIR => UNSAFE,
        _ => IO,
    }
}
const SAFE: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_XDEV);
const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::RDONLY)
    .union(OFlags::CLOEXEC);
pub(in crate::files) struct Local {
    root: OwnedFd,
}
fn to_entry(name: &str, s: &Stat) -> Result<Entry> {
    let dir = match FileType::from_raw_mode(s.st_mode) {
        FileType::Directory if s.st_mode & 0o022 == 0 => true,
        FileType::RegularFile if s.st_nlink == 1 && s.st_mode & 0o7022 == 0 => false,
        _ => return Err(UNSAFE),
    };
    if s.st_uid != geteuid().as_raw() {
        return Err(UNSAFE);
    }
    Ok(Entry {
        name: name.to_owned(),
        dir,
        mode: s.st_mode & 0o777,
        bytes: s.st_size.max(0) as u64,
        stamp: format!(
            "{}-{}-{}-{}-{}",
            s.st_dev, s.st_ino, s.st_ctime, s.st_ctime_nsec, s.st_size
        ),
        modified: s.st_mtime.max(0) as u64,
    })
}
// Keep the directory (including version history) browsable after our own writes.
fn check_room(dir: &OwnedFd) -> Result<()> {
    let mut rows = Dir::read_from(dir).map_err(message)?;
    let mut count = 0;
    while let Some(entry) = rows.read() {
        if !matches!(
            entry.map_err(message)?.file_name().to_bytes(),
            b"." | b".." | b".perch-history"
        ) {
            count += 1;
            if count >= MAX_ENTRIES {
                return Err("目录已达 5000 项上限，请先整理目录或历史版本。");
            }
        }
    }
    Ok(())
}
impl Local {
    pub(in crate::files) fn open(path: OsString) -> Result<Self> {
        let path = PathBuf::from(path);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let allowed = [Path::new("/srv"), Path::new("/opt"), home.as_path()]
            .iter()
            .any(|base| {
                base.is_absolute()
                    && *base != Path::new("/")
                    && path
                        .strip_prefix(base)
                        .ok()
                        .and_then(Path::to_str)
                        .is_some_and(valid)
            });
        if !allowed || !path.is_absolute() || geteuid().is_root() || path == home {
            return Err(SETUP);
        }
        if let Some(key) = std::env::var_os("PERCH_TOKEN_FILE")
            && std::fs::canonicalize(key)
                .map_err(|_| SETUP)?
                .starts_with(&path)
        {
            return Err("访问密钥必须位于文件管理目录之外。");
        }
        if let Some(secret) = std::env::var_os("PERCH_NOTIFY_FILE") {
            let endpoint = PathBuf::from(secret);
            if endpoint.starts_with(&path)
                || endpoint.canonicalize().is_ok_and(|p| p.starts_with(&path))
            {
                return Err("Webhook 地址文件必须放在工作目录与备份库之外。");
            }
        }
        // Keep the trusted root open for the lifetime of this process. Never follow a link.
        let root = fs::openat2(
            fs::CWD,
            path.as_path(),
            DIR,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|_| SETUP)?;
        to_entry("", &fs::fstat(&root).map_err(|_| SETUP)?).map_err(|_| SETUP)?;
        Ok(Self { root })
    }
    fn directory(&self, path: &str) -> Result<OwnedFd> {
        let mut fd = fs::openat2(&self.root, ".", DIR, Mode::empty(), SAFE).map_err(message)?;
        to_entry("", &fs::fstat(&fd).map_err(message)?)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            fd = fs::openat2(&fd, part, DIR, Mode::empty(), SAFE).map_err(message)?;
            let meta = to_entry(part, &fs::fstat(&fd).map_err(message)?)?;
            if part == HISTORY && meta.mode & 0o077 != 0 {
                return Err(UNSAFE);
            }
        }
        Ok(fd)
    }
    fn regular(&self, path: &str) -> Result<(File, Entry)> {
        let (dir, name) = split(path);
        let base = self.directory(dir)?;
        let meta = to_entry(
            name,
            &fs::statat(&base, name, AtFlags::SYMLINK_NOFOLLOW).map_err(message)?,
        )?;
        if meta.dir {
            return Err(UNSAFE);
        }
        let fd = fs::openat2(
            &base,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
            SAFE,
        )
        .map_err(message)?;
        let confirmed = to_entry(name, &fs::fstat(&fd).map_err(message)?)?;
        if confirmed.stamp != meta.stamp {
            return Err(CHANGED);
        }
        Ok((File::from(fd), confirmed))
    }
}

impl Store for Local {
    fn remove_revision(&mut self, dir: &str, rev: &str, stamp: &str) -> Result<()> {
        crate::files::valid_dir(dir)?;
        if original(rev).is_none() {
            return Err(UNSAFE);
        }
        let base = self.directory(&versions(dir))?;
        let entry = to_entry(
            rev,
            &fs::statat(&base, rev, AtFlags::SYMLINK_NOFOLLOW).map_err(message)?,
        )?;
        if entry.dir || entry.stamp != stamp {
            return Err(CHANGED);
        }
        fs::unlinkat(&base, rev, AtFlags::empty()).map_err(message)?;
        fs::fsync(&base).map_err(message)
    }
    fn private(&self) -> bool {
        fs::fstat(&self.root)
            .is_ok_and(|s| s.st_uid == geteuid().as_raw() && s.st_mode & 0o7777 == 0o700)
    }
    fn remove_archive(&mut self, name: &str, stamp: &str) -> Result<()> {
        if !leaf(name) || !self.private() || expected(self, name, stamp)?.dir {
            return Err(UNSAFE);
        }
        fs::unlinkat(&self.root, name, AtFlags::empty()).map_err(message)?;
        fs::fsync(&self.root).map_err(message)
    }
    fn list(&self, dir: &str) -> Result<Listing> {
        let base = self.directory(dir)?;
        let mut output = Listing::default();
        let mut items = Dir::read_from(&base).map_err(message)?;
        let history = split(dir).1 == HISTORY;
        while let Some(row) = items.read() {
            let row = row.map_err(message)?;
            if matches!(row.file_name().to_bytes(), b"." | b".." | b".perch-history") {
                continue;
            }
            if output.entries.len() + output.skipped >= MAX_ENTRIES {
                return Err("目录超过 5000 项，暂不支持浏览。");
            }
            let Ok(name) = row.file_name().to_str() else {
                output.skipped += 1;
                continue;
            };
            if !(if history {
                original(name).is_some()
            } else {
                valid(&join(dir, name))
            }) {
                output.skipped += 1;
                continue;
            }
            match fs::statat(&base, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(message)
                .and_then(|s| to_entry(name, &s))
            {
                Ok(meta) if !history || !meta.dir => output.entries.push(meta),
                _ => output.skipped += 1,
            }
        }
        Ok(output)
    }
    fn info(&self, path: &str) -> Result<Entry> {
        let (dir, name) = split(path);
        let base = self.directory(dir)?;
        to_entry(
            name,
            &fs::statat(&base, name, AtFlags::SYMLINK_NOFOLLOW).map_err(message)?,
        )
    }
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let (file, entry) = self.regular(path)?;
        if entry.bytes > limit as u64 {
            return Err(LARGE);
        }
        let mut data = Vec::new();
        file.take((limit + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|_| IO)?;
        if data.len() > limit {
            return Err(LARGE);
        }
        Ok(data)
    }
    fn mkdir(&mut self, path: &str) -> Result<()> {
        let (dir, name) = split(path);
        let base = self.directory(dir)?;
        if name != HISTORY {
            check_room(&base)?;
        }
        fs::mkdirat(&base, name, Mode::RWXU).map_err(message)?;
        fs::fsync(base).map_err(|_| "目录已创建，但同步失败，请检查存储状态。")
    }
    fn write(&mut self, path: &str, bytes: Vec<u8>, stamp: Option<&str>) -> Result<()> {
        let (dir, name) = split(path);
        let dest = self.directory(dir)?;
        let (stage, temp, mode, flags) = if let Some(s) = stamp {
            let old = expected(self, path, s)?;
            if old.dir || old.bytes > MAX_FILE as u64 {
                return Err(UNSAFE);
            }
            let folder = ensure_history(self, dir)?;
            (
                self.directory(&folder)?,
                revision(name),
                old.mode,
                RenameFlags::EXCHANGE,
            )
        } else {
            (
                self.directory(dir)?,
                format!(".perch-{:016x}.tmp", rand::random::<u64>()),
                0o600,
                RenameFlags::NOREPLACE,
            )
        };
        check_room(&stage)?;
        // Create a private file, sync before publishing. EXCHANGE leaves the original in history.
        let fd = fs::openat2(
            &stage,
            temp.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
            SAFE,
        )
        .map_err(message)?;
        let mut out = File::from(fd);
        let result = (|| {
            out.write_all(&bytes).map_err(|_| IO)?;
            fs::fchmod(&out, Mode::from_raw_mode(mode)).map_err(message)?;
            out.sync_all().map_err(|_| IO)?;
            if let Some(stamp) = stamp {
                let current = to_entry(
                    name,
                    &fs::statat(&dest, name, AtFlags::SYMLINK_NOFOLLOW).map_err(message)?,
                )?;
                if current.stamp != stamp {
                    return Err(CHANGED);
                }
            }
            fs::renameat_with(&stage, temp.as_str(), &dest, name, flags).map_err(message)
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&stage, temp.as_str(), AtFlags::empty());
        }
        result?;
        fs::fsync(stage)
            .and_then(|_| fs::fsync(dest))
            .map_err(|_| "文件已写入，但同步目录失败，请检查存储状态。")
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.info(from)?;
        let (src, name) = split(from);
        let (dest, new_name) = split(to);
        let source = self.directory(src)?;
        let target = self.directory(dest)?;
        if src != dest {
            check_room(&target)?
        }
        fs::renameat_with(&source, name, &target, new_name, RenameFlags::NOREPLACE)
            .map_err(message)?;
        fs::fsync(source)
            .and_then(|_| fs::fsync(target))
            .map_err(|_| "移动已完成，但同步失败，请检查存储状态。")
    }
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let (file, _) = self.regular(path)?;
        fs::fchmod(&file, Mode::from_raw_mode(mode)).map_err(message)
    }
}
