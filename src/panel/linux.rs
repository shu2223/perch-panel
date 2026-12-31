//! All binaries and metadata are provisioned by the same unprivileged user on the VPS.
pub(super) mod workspace;
use super::*;
use crate::host::unix_seconds;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const USER: &str =
    "请用拥有用户级 systemd 会话的普通用户运行。检查 HOME、路径、目录所有权和权限，不能使用链接。";
const STORAGE: &str = "无法核对或写入安装文件，请检查目录权限、已有文件和剩余空间。";
const UNKNOWN: &str = "运行程序与已登记的版本不符。请使用独立终端核对安装目录，未切换版本。";
const SERVICE: &str =
    "用户服务未能通过检查。请查看 systemctl --user status perch-panel 及用户日志。";
const MAX_BIN: usize = 64 * 1024 * 1024;
const UNIT: &str = "perch-panel.service";
const TICKET: &str = "switch.json";
const INDEX: &str = "versions.json";
fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map_err(|_| STORAGE)?;
    let file = File::from(fd);
    let meta = file.metadata().map_err(|_| STORAGE)?;
    if !meta.is_file()
        || meta.len() > limit as u64
        || meta.uid() != uid()
        || meta.nlink() != 1
        || meta.mode() & 0o7022 != 0
    {
        return Err(STORAGE);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STORAGE)?;
    if bytes.len() as u64 != meta.len() {
        return Err(STORAGE);
    }
    Ok(bytes)
}
fn check_dir(p: &Path, private: bool) -> Result<()> {
    let meta = p.symlink_metadata().map_err(|_| USER)?;
    if !meta.is_dir() || meta.uid() != uid() {
        return Err(USER);
    }
    if meta.mode() & (if private { 0o7077 } else { 0o7022 }) != 0 {
        eprintln!("请核对安装目录 {} 的所有者和权限。", p.display());
        return Err(
            "安装目录权限不符合要求。普通目录不能由组或其他用户写入，面板专用配置目录须为 0700。",
        );
    }
    Ok(())
}
fn subdir(base: &Path, name: &str, create: bool, private: bool) -> Result<PathBuf> {
    let mut dir = base.to_path_buf();
    for part in name.split('/') {
        dir.push(part);
        if create && !dir.try_exists().map_err(|_| USER)? {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|_| USER)?;
        }
        check_dir(&dir, private)?;
    }
    Ok(dir)
}
fn save(path: &Path, data: &[u8], replace: bool, executable: bool) -> Result<()> {
    let dir = path.parent().ok_or(USER)?;
    let temp = dir.join(format!(".perch-{:032x}.new", rand::random::<u128>()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o700 } else { 0o600 })
        .open(&temp)
        .map_err(|_| STORAGE)?;
    let result = (|| {
        f.write_all(data)
            .and_then(|_| f.sync_all())
            .map_err(|_| STORAGE)?;
        drop(f);
        if replace {
            fs::rename(&temp, path).map_err(|_| STORAGE)?;
        } else {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, &temp, CWD, path, RenameFlags::NOREPLACE).map_err(|_| STORAGE)?;
        }
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|_| STORAGE)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
struct Paths {
    binary: PathBuf,
    unit: PathBuf,
    conf: PathBuf,
    releases: PathBuf,
}
impl Paths {
    fn open(create: bool) -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or(USER)?);
        if uid() == 0
            || !home.is_absolute()
            || home == Path::new("/")
            || home.canonicalize().map_err(|_| USER)? != home
        {
            return Err(USER);
        }
        check_dir(&home, false)?;
        if !create && !home.join(".config/perch-panel/releases").is_dir() {
            return Err(MANUAL);
        }
        let binary = subdir(&home, ".local/bin", create, false)?.join("perch-panel");
        let config = subdir(&home, ".config", create, false)?;
        let unit = subdir(&config, "systemd/user", create, false)?.join(UNIT);
        let conf = subdir(&config, "perch-panel", create, true)?;
        let releases = subdir(&conf, "releases", create, true)?;
        Ok(Self {
            binary,
            unit,
            conf,
            releases,
        })
    }
    fn lock(&self) -> Result<File> {
        let path = self.releases.join("versions.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)
            .map_err(|_| STORAGE)?;
        if !lock
            .metadata()
            .is_ok_and(|m| m.is_file() && m.uid() == uid() && m.nlink() == 1)
        {
            return Err(STORAGE);
        }
        lock.try_lock().map_err(|_| BUSY)?;
        Ok(lock)
    }
    fn catalog(&self) -> Result<Catalog> {
        let path = self.releases.join(INDEX);
        if !path.is_file() {
            return Err(MANUAL);
        }
        let catalog: Catalog = serde_json::from_slice(&read(&path, 16384)?).map_err(|_| STORAGE)?;
        catalog.check()?;
        Ok(catalog)
    }
    fn record(&self, c: &Catalog, replace: bool) -> Result<()> {
        c.check()?;
        save(
            &self.releases.join(INDEX),
            &serde_json::to_vec(c).map_err(|_| STORAGE)?,
            replace,
            false,
        )
    }
    fn file(&self, item: &Release) -> Result<PathBuf> {
        if !item.valid() {
            return Err(STALE);
        }
        Ok(self
            .releases
            .join(format!("perch-{}-{}", item.version, item.sha256)))
    }
    fn stored(&self, item: &Release) -> Result<Vec<u8>> {
        let data = read(&self.file(item)?, MAX_BIN)?;
        if hash(&data) != item.sha256 {
            return Err(UNKNOWN);
        }
        Ok(data)
    }
    fn archive(&self, rel: &Release, data: &[u8]) -> Result<()> {
        let file = self.file(rel)?;
        if !file.try_exists().map_err(|_| STORAGE)? {
            save(&file, data, false, true)?;
        }
        self.stored(rel)?;
        Ok(())
    }
    fn verify(&self, release: &Release, pid: u32) -> Result<()> {
        if pid == 0 || !release.valid() {
            return Err(UNKNOWN);
        }
        let a = fs::symlink_metadata(&self.binary).map_err(|_| UNKNOWN)?;
        let active = fs::metadata(format!("/proc/{pid}/exe")).map_err(|_| UNKNOWN)?;
        if a.dev() != active.dev()
            || a.ino() != active.ino()
            || hash(&read(&self.binary, MAX_BIN)?) != release.sha256
        {
            return Err(UNKNOWN);
        }
        Ok(())
    }
}

fn own() -> Result<(Release, Vec<u8>)> {
    let file = File::open("/proc/self/exe").map_err(|_| STORAGE)?;
    let mut data = Vec::new();
    file.take(MAX_BIN as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| STORAGE)?;
    if data.len() > MAX_BIN || !data.starts_with(b"\x7fELF") {
        return Err(STORAGE);
    }
    Ok((
        Release {
            version: VERSION.into(),
            sha256: hash(&data),
        },
        data,
    ))
}
fn execute(cmd: &mut Command, timeout: Duration) -> Result<(bool, String)> {
    let runtime = format!("/run/user/{}", uid());
    let mut child = cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("HOME", std::env::var_os("HOME").ok_or(USER)?)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={runtime}/bus"),
        )
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| SERVICE)?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|_| SERVICE)? {
            let mut text = String::new();
            child
                .stdout
                .take()
                .ok_or(SERVICE)?
                .take(4096)
                .read_to_string(&mut text)
                .map_err(|_| SERVICE)?;
            return Ok((status.success(), text.trim().to_owned()));
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SERVICE);
        }
        thread::sleep(Duration::from_millis(50));
    }
}
fn system(args: &[&str]) -> Result<String> {
    let (ok, output) = execute(
        Command::new("/usr/bin/systemctl")
            .args(["--user", "--no-pager", "--no-ask-password"])
            .args(args),
        Duration::from_secs(
            if matches!(args, ["daemon-reload"] | ["enable", "--now", UNIT]) {
                75
            } else {
                15
            },
        ),
    )?;
    if !ok && output != "not-found" {
        return Err(SERVICE);
    }
    Ok(output)
}
fn main_pid() -> Result<u32> {
    system(&["show", "-p", "MainPID", "--value", UNIT])?
        .parse()
        .ok()
        .filter(|v| *v != 0)
        .ok_or(SERVICE)
}
fn check_service(p: &Paths, pid: u32) -> Result<()> {
    let fragment = system(&["show", "-p", "FragmentPath", "--value", UNIT])?;
    if Path::new(&fragment) != p.unit || main_pid()? != pid {
        return Err(SERVICE);
    }
    Ok(())
}
// This checkpoint belongs to the short window between writing all the new
// files and committing the version index. It never stores credentials.
const INITIAL: &str = "install.pending";
const DIFFERENT: &str =
    "首次安装的版本、端口、配置或文件已变化，未覆盖文件或重新启动服务。请核对原安装包和用户服务。";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    changed: (i64, i64),
}
fn stamp(path: &Path) -> Result<Option<FileStamp>> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.uid() == uid() && m.nlink() == 1 => Ok(Some(FileStamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            changed: (m.ctime(), m.ctime_nsec()),
        })),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(STORAGE),
    }
}
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pending {
    release: Release,
    port: u16,
    token: FileStamp,
    settings: Option<FileStamp>,
}
impl Pending {
    fn capture(p: &Paths, release: &Release, port: u16) -> Result<Self> {
        Ok(Self {
            release: release.clone(),
            port,
            token: stamp(&p.conf.join("token"))?.ok_or(DIFFERENT)?,
            settings: stamp(&p.conf.join("settings"))?,
        })
    }
    fn verify(&self, p: &Paths, release: &Release, port: u16, unit: &str) -> Result<()> {
        if self != &Self::capture(p, release, port)?
            || stamp(&p.releases.join(INDEX))?.is_some()
            || read(&p.unit, 16384)? != unit.as_bytes()
            || hash(&read(&p.binary, MAX_BIN)?) != release.sha256
            || p.binary.symlink_metadata().map_err(|_| DIFFERENT)?.mode() & 0o100 == 0
        {
            return Err(DIFFERENT);
        }
        p.stored(release)?;
        Ok(())
    }
}

fn valid_token(key: &Path) -> Result<()> {
    let meta = key.symlink_metadata().map_err(|_| STORAGE)?;
    let data = read(key, 2048)?;
    let text = std::str::from_utf8(&data).map_err(|_| STORAGE)?.trim();
    if meta.mode() & 0o077 != 0 || !crate::auth::valid_file(text) {
        return Err("已有密钥文件不符合要求，未覆盖。请检查格式与权限。");
    }
    Ok(())
}
fn install(port: u16) -> Result<()> {
    let p = Paths::open(true)?;
    let _lock = p.lock()?;
    let marker = p.releases.join(INITIAL);
    let key = p.conf.join("token");
    let retry = stamp(&marker)?.is_some();
    if stamp(&p.releases.join(INDEX))?.is_some()
        || (!retry
            && (stamp(&p.binary)?.is_some()
                || stamp(&p.unit)?.is_some()
                || system(&["show", "-p", "LoadState", "--value", UNIT])? != "not-found"))
    {
        return Err(
            "已有程序、用户服务或版本记录。首次安装不会覆盖它们。已手动安装本版时可使用 --adopt。",
        );
    }
    let (release, bin) = own()?;
    let unit = include_str!("../../deploy/perch-panel.service").replace(
        "ExecStart=%h/.local/bin/perch-panel",
        &format!("ExecStart=%h/.local/bin/perch-panel --port {port}"),
    );
    let pending = if retry {
        let previous: Pending =
            serde_json::from_slice(&read(&marker, 4096)?).map_err(|_| DIFFERENT)?;
        previous.verify(&p, &release, port, &unit)?;
        valid_token(&key)?;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
            let pid = main_pid().map_err(|_| "原端口已被占用，请先检查端口对应的进程。")?;
            check_service(&p, pid)?;
            p.verify(&release, pid)?;
        }
        println!("已核对未完成安装的程序、端口、配置和用户服务。保留原文件，继续启动检查。");
        previous
    } else {
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
            return Err("该回环端口不可用，请通过 --port 选择其他端口。");
        }
        stamp(&p.conf.join("settings"))?;
        if stamp(&key)?.is_some() {
            valid_token(&key)?;
        } else {
            save(&key, crate::auth::random_key().as_bytes(), false, false)?;
        }
        let pending = Pending::capture(&p, &release, port)?;
        p.archive(&release, &bin)?;
        save(&p.binary, &bin, false, true)?;
        save(&p.unit, unit.as_bytes(), false, false)?;
        save(
            &marker,
            &serde_json::to_vec(&pending).map_err(|_| STORAGE)?,
            false,
            false,
        )?;
        pending
    };
    drop(bin);
    let finish = || -> Result<()> {
        system(&["daemon-reload"])?;
        let fragment = system(&["show", "-p", "FragmentPath", "--value", UNIT])?;
        if Path::new(&fragment) != p.unit {
            return Err(DIFFERENT);
        }
        pending.verify(&p, &release, port, &unit)?;
        system(&["enable", "--now", UNIT])?;
        if pending.settings.is_none() {
            healthy(&p, &release, port, &format!("127.0.0.1:{port}"))?;
        } else {
            thread::sleep(Duration::from_secs(2));
            let pid = main_pid()?;
            check_service(&p, pid)?;
            p.verify(&release, pid)?;
            println!("检测到已有 settings，已核对运行进程。请通过已配置的入口确认能够登录。");
        }
        if pending != Pending::capture(&p, &release, port)? {
            return Err(DIFFERENT);
        }
        p.record(
            &Catalog {
                current: release,
                next: None,
                previous: None,
                result: Some((unix_seconds(), Outcome::Installed)),
            },
            false,
        )
    };
    if let Err(msg) = finish() {
        eprintln!(
            "首次安装尚未确认完成。请检查用户服务和端口。排除故障后，可用原安装包重新执行 ./perch-panel --install --port {port}。"
        );
        return Err(msg);
    }
    let _ = fs::remove_file(&marker);
    println!("已安装 Perch {VERSION}。回环端口 {port}，请通过 SSH 转发或已配置的 HTTPS 入口登录。");
    println!(
        "首次安装请在私密终端查看 ~/.config/perch-panel/token，用密钥登录后到「登录与安全」设置管理员账号。已有账号请直接登录。未更改用户的 linger 设置。"
    );
    Ok(())
}
fn adopt() -> Result<()> {
    let p = Paths::open(true)?;
    let _lock = p.lock()?;
    if p.releases.join(INDEX).symlink_metadata().is_ok() {
        return Err("已有版本记录，未重复接入。");
    }
    let (current, bytes) = own()?;
    let pid = main_pid()?;
    check_service(&p, pid)?;
    p.verify(&current, pid)?;
    p.archive(&current, &bytes)?;
    p.record(
        &Catalog {
            current,
            next: None,
            previous: None,
            result: Some((unix_seconds(), Outcome::Adopted)),
        },
        false,
    )?;
    println!("已将现有用户服务接入版本管理，程序、密钥、配置和服务文件均未替换。");
    Ok(())
}
fn stage() -> Result<()> {
    let p = Paths::open(false)?;
    let _lock = p.lock()?;
    let mut index = p.catalog()?;
    let pid = main_pid()?;
    check_service(&p, pid)?;
    p.verify(&index.current, pid)?;
    p.stored(&index.current)?;
    let (candidate, bin) = own()?;
    if number(&candidate.version) <= number(&index.current.version) {
        return Err("仅可准备比正在使用的版本更新的安装包。");
    }
    p.archive(&candidate, &bin)?;
    let fingerprint = candidate.sha256.clone();
    index.next = Some(candidate);
    p.record(&index, true)?;
    println!("已准备 Perch {VERSION}。程序 SHA-256 {fingerprint}。在面板管理中核对并切换。");
    Ok(())
}
pub(super) fn autostart_status() -> autostart::Report {
    let Ok(paths) = Paths::open(false) else {
        return autostart::Report::default();
    };
    let query = |program: &str, args: &[&str]| {
        execute(Command::new(program).args(args), Duration::from_secs(4))
            .ok()
            .and_then(|(ok, raw)| ok.then_some(raw))
    };
    let linger = query(
        "/usr/bin/loginctl",
        &[
            "show-user",
            "--no-pager",
            "--property=Linger",
            "--value",
            &uid().to_string(),
        ],
    );
    let service = query(
        "/usr/bin/systemctl",
        &[
            "--user",
            "--no-pager",
            "--no-ask-password",
            "show",
            "--property=MainPID,LoadState,ActiveState,SubState,UnitFileState,NeedDaemonReload,FragmentPath",
            UNIT,
        ],
    );
    autostart::Report::from_status(
        linger.as_deref(),
        service.as_deref(),
        std::process::id(),
        &paths.unit,
    )
}

pub(super) fn status() -> Result<Catalog> {
    let paths = Paths::open(false)?;
    let index = paths.catalog()?;
    if index.current.version != VERSION {
        return Err(UNKNOWN);
    }
    paths.verify(&index.current, std::process::id())?;
    Ok(index)
}
pub(super) fn cli(args: &[String]) -> Result<()> {
    match (args[0].as_str(), args.len()) {
        ("--install", 1) => install(8787),
        ("--install", 3) if args[1] == "--port" => install(
            args[2]
                .parse::<u16>()
                .ok()
                .filter(|p| *p >= 1024)
                .ok_or("请选择 1024–65535 范围内的端口。")?,
        ),
        ("--adopt", 1) => adopt(),
        ("--stage", 1) => stage(),
        ("--recover", 1) => recover(),
        ("--perform-switch", 2) => perform(&args[1]),
        _ => Err("安装参数无效。请查看 --help。"),
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    nonce: String,
    when: u64,
    pid: u32,
    choice: Choice,
    from: String,
    target: String,
    port: u16,
    authority: String,
}

pub(super) fn launch(index: &Catalog, choice: Choice, port: u16, authority: String) -> Result<()> {
    let p = Paths::open(false)?;
    let _lock = p.lock()?;
    if &p.catalog()? != index || index.current.version != VERSION {
        return Err(STALE);
    }
    let pid = std::process::id();
    check_service(&p, pid)?;
    p.verify(&index.current, pid)?;
    p.stored(&index.current)?;
    let t = index.selected(choice)?;
    p.stored(t)?;
    if !login(port, &authority) {
        return Err(SERVICE);
    }
    let nonce = format!("{:032x}", rand::random::<u128>());
    let ticket = Ticket {
        nonce: nonce.clone(),
        when: unix_seconds(),
        pid,
        choice,
        from: index.current.sha256.clone(),
        target: t.sha256.clone(),
        port,
        authority,
    };
    save(
        &p.releases.join(TICKET),
        &serde_json::to_vec(&ticket).map_err(|_| STORAGE)?,
        true,
        false,
    )?;
    let (launched, _) = execute(
        Command::new("/usr/bin/systemd-run")
            .args([
                "--user",
                "--collect",
                "--quiet",
                "--service-type=exec",
                "--unit=perch-panel-switch.service",
                "--property=NoNewPrivileges=yes",
                "--property=UMask=0077",
                "--",
            ])
            .arg(&p.binary)
            .args(["--perform-switch", &nonce]),
        Duration::from_secs(15),
    )?;
    if !launched {
        return Err("无法启动独立的切换任务，请检查 systemd 用户会话。");
    }
    Ok(())
}

fn login(port: u16, host: &str) -> bool {
    if host.parse::<axum::http::uri::Authority>().is_err() || host.contains('@') {
        return false;
    }
    let run = || -> std::io::Result<bool> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut conn = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        conn.set_read_timeout(Some(Duration::from_secs(2)))?;
        conn.set_write_timeout(Some(Duration::from_secs(2)))?;
        write!(
            conn,
            "GET /login HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )?;
        let mut raw = Vec::new();
        conn.take(64 * 1024).read_to_end(&mut raw)?;
        let body = String::from_utf8_lossy(&raw);
        Ok(body.starts_with("HTTP/1.1 200 ")
            && (body.contains("name=\"token\"") || body.contains("name=\"username\"")))
    };
    run().unwrap_or(false)
}
fn restart(p: &Paths, release: &Release, ticket: &Ticket) -> Result<()> {
    system(&["restart", UNIT])?;
    healthy(p, release, ticket.port, &ticket.authority)
}
fn healthy(p: &Paths, release: &Release, port: u16, authority: &str) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(25) {
        thread::sleep(Duration::from_millis(550));
        if login(port, authority)
            && let Ok(pid) = main_pid()
            && check_service(p, pid).is_ok()
            && p.verify(release, pid).is_ok()
        {
            thread::sleep(Duration::from_secs(1));
            if main_pid() == Ok(pid) && login(port, authority) {
                return Ok(());
            }
        }
    }
    Err(SERVICE)
}
// A power interruption may leave the new executable in place before the
// catalog commit. Recover only this precise, operator-approved transition.
fn recover() -> Result<()> {
    let paths = Paths::open(false)?;
    let _lock = paths.lock()?;
    let mut index = paths.catalog()?;
    let current = hash(&read(&paths.binary, MAX_BIN)?);
    if current == index.current.sha256 {
        return Err("磁盘程序已是登记版本，无需恢复。请检查配置和用户服务状态。");
    }
    let ticket: Ticket =
        serde_json::from_slice(&read(&paths.releases.join(TICKET), 8192)?).map_err(|_| STALE)?;
    let expected = index.switch(ticket.choice, &ticket.from, &ticket.target)?;
    if current != expected.current.sha256
        || ticket.port == 0
        || ticket
            .authority
            .parse::<axum::http::uri::Authority>()
            .is_err()
        || ticket.authority.contains('@')
    {
        return Err(UNKNOWN);
    }
    let before = paths.stored(&index.current)?;
    let stopped = system(&["show", "-p", "ActiveState", "--value", UNIT])?;
    let fragment = system(&["show", "-p", "FragmentPath", "--value", UNIT])?;
    if !matches!(stopped.as_str(), "inactive" | "failed")
        || system(&["show", "-p", "MainPID", "--value", UNIT])? != "0"
        || Path::new(&fragment) != paths.unit
    {
        return Err("请先确认没有运行中的操作，并停止已登记的面板用户服务。");
    }
    if hash(&read(&paths.binary, MAX_BIN)?) != current {
        return Err(UNKNOWN);
    }
    save(&paths.binary, &before, true, true)?;
    let success = restart(&paths, &index.current, &ticket).is_ok();
    index.result = Some((
        unix_seconds(),
        if success {
            Outcome::Recovered
        } else {
            Outcome::Failed
        },
    ));
    paths.record(&index, true)?;
    if !success {
        return Err(SERVICE);
    }
    println!(
        "已恢复到上次登记的 Perch {}，本机登录页检查通过。",
        index.current.version
    );
    Ok(())
}
fn perform(nonce: &str) -> Result<()> {
    // Give systemd-run time to return and let the original request release its lock.
    thread::sleep(Duration::from_secs(2));
    let paths = Paths::open(false)?;
    let _lock = paths.lock()?;
    let ticket: Ticket =
        serde_json::from_slice(&read(&paths.releases.join(TICKET), 8192)?).map_err(|_| STALE)?;
    if ticket.nonce != nonce || unix_seconds().abs_diff(ticket.when) > 90 || ticket.pid == 0 {
        return Err(STALE);
    }
    let mut old = paths.catalog()?;
    if old.current.version != VERSION {
        return Err(STALE);
    }
    let mut new = old.switch(ticket.choice, &ticket.from, &ticket.target)?;
    check_service(&paths, ticket.pid)?;
    paths.verify(&old.current, ticket.pid)?;
    let previous = paths.stored(&old.current)?;
    let desired = paths.stored(&new.current)?;
    if !login(ticket.port, &ticket.authority) {
        return Err(SERVICE);
    }
    save(&paths.binary, &desired, true, true)?;
    if restart(&paths, &new.current, &ticket).is_ok() {
        if let Some((ref mut time, _)) = new.result {
            *time = unix_seconds();
        }
        if paths.record(&new, true).is_ok() {
            return Ok(());
        }
    }
    // An administrator's independent replacement always takes priority.
    if hash(&read(&paths.binary, MAX_BIN)?) != new.current.sha256 {
        return Err(UNKNOWN);
    }
    save(&paths.binary, &previous, true, true)?;
    let healthy = restart(&paths, &old.current, &ticket).is_ok();
    old.result = Some((
        unix_seconds(),
        if healthy {
            Outcome::Recovered
        } else {
            Outcome::Failed
        },
    ));
    paths.record(&old, true)?;
    if healthy {
        eprintln!("目标版本未通过验证，已恢复切换前的面板。");
        Ok(())
    } else {
        Err(SERVICE)
    }
}

pub(super) fn records_directory() -> Result<Option<PathBuf>> {
    if std::env::var_os("INVOCATION_ID").is_none() {
        return Ok(None);
    }
    let p = match Paths::open(false) {
        Ok(p) => p,
        Err(MANUAL) => return Ok(None),
        Err(m) => return Err(m),
    };
    if std::env::current_exe().ok().as_ref() != Some(&p.binary)
        || !(p.releases.join(INDEX).is_file() || matches!(p.lock(), Err(BUSY)))
    {
        return Ok(None);
    }
    check_service(&p, std::process::id())?;
    Ok(Some(subdir(&p.conf, "records", true, true)?))
}
pub(super) fn read_record(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let p = Paths::open(false)?;
    let dir = subdir(&p.conf, "records", false, true)?;
    if path.parent() != Some(&dir) {
        return Err(STORAGE);
    }
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(meta) if meta.is_file() && meta.mode() & 0o7777 == 0o600 => read(path, limit).map(Some),
        _ => Err(STORAGE),
    }
}
pub(super) fn write_record(
    path: &Path,
    bytes: &[u8],
    previous: Option<&[u8; 32]>,
    limit: usize,
) -> Result<()> {
    let current = read_record(path, limit)?;
    if current
        .as_ref()
        .map(|b| <[u8; 32]>::from(Sha256::digest(b)))
        .as_ref()
        != previous
    {
        return Err(STORAGE);
    }
    save(path, bytes, previous.is_some(), false)
}

const KEY_SETUP: &str = "仅支持已接入版本管理、使用默认私有密钥文件的用户服务。请核对 ~/.config/perch-panel/token 的归属及 0600 权限。";
fn key_path(p: &Paths) -> Result<PathBuf> {
    let path = p.conf.join("token");
    if std::env::var_os("PERCH_TOKEN_FILE")
        .map(PathBuf::from)
        .as_ref()
        != Some(&path)
    {
        return Err(KEY_SETUP);
    }
    let meta = path.symlink_metadata().map_err(|_| KEY_SETUP)?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o600 || meta.nlink() != 1 || meta.uid() != uid()
    {
        return Err(KEY_SETUP);
    }
    Ok(path)
}
pub(super) fn supports_key() -> bool {
    Paths::open(false).is_ok_and(|p| {
        key_path(&p).is_ok()
            && p.releases.join(INDEX).is_file()
            && std::env::current_exe().ok().as_ref() == Some(&p.binary)
    })
}
pub(super) fn change_key(previous: &[u8; 32], next: &str) -> Result<()> {
    use subtle::ConstantTimeEq;
    let p = Paths::open(false)?;
    let _lock = p.lock()?;
    let index = p.catalog()?;
    if index.current.version != VERSION {
        return Err(STALE);
    }
    check_service(&p, std::process::id())?;
    p.verify(&index.current, std::process::id())?;
    let file = key_path(&p)?;
    let data = read(&file, 512)?;
    let old = std::str::from_utf8(&data).map_err(|_| KEY_SETUP)?.trim();
    if !bool::from(crate::auth::digest(old).ct_eq(previous)) {
        return Err("服务器上的密钥已经改变。没有覆盖它，请核对文件并重新启动面板。");
    }
    if next.len() != 64 || !next.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err(STALE);
    }
    if let Err(error) = save(&file, next.as_bytes(), true, false) {
        // rename may already have committed even when a directory fsync fails.
        if !read(&file, 512).is_ok_and(|v| v == next.as_bytes()) {
            return Err(error);
        }
        eprintln!("密钥已替换，但目录同步异常。请核对文件系统和备份。");
    }
    Ok(())
}
