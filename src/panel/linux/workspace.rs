//! Only the registered service can initialize two new directories. Neither an HTTP
//! parameter nor the on-disk record contains a filesystem path.
use super::*;
use crate::files::{Files, Workspace};

const EXISTS: &str = "已存在 ~/perch-data 或目录记录。未接入已有文件，请管理员核对后单独指定目录。";
const INVALID: &str = "专用目录记录、目录身份或权限不匹配，已暂停访问。请核对 ~/perch-data、两个子目录和 workspace.json。";
const RECORD: &str = "workspace.json";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    root: u64,
    files: u64,
    backups: u64,
}
impl Identity {
    fn inspect(path: &Path) -> Result<Self> {
        let dev = fs::symlink_metadata(path.parent().ok_or(INVALID)?)
            .map_err(|_| INVALID)?
            .dev();
        let id = |dir: &Path| -> Result<u64> {
            let meta = dir.symlink_metadata().map_err(|_| INVALID)?;
            if !meta.is_dir()
                || meta.uid() != uid()
                || meta.mode() & 0o7777 != 0o700
                || meta.dev() != dev
            {
                return Err(INVALID);
            }
            Ok(meta.ino())
        };
        let result = Self {
            root: id(path)?,
            files: id(&path.join("files"))?,
            backups: id(&path.join("backups"))?,
        };
        if result.files == result.backups
            || result.root == result.files
            || result.root == result.backups
        {
            return Err(INVALID);
        }
        Ok(result)
    }
}
fn root(p: &Paths) -> Result<PathBuf> {
    let home = p.conf.parent().and_then(Path::parent).ok_or(USER)?;
    Ok(home.join("perch-data"))
}
fn authorized(p: &Paths) -> Result<()> {
    let pid = std::process::id();
    let index = p.catalog()?;
    if index.current.version != VERSION {
        return Err(UNKNOWN);
    }
    p.verify(&index.current, pid)?;
    check_service(p, pid)
}
pub(in crate::panel) fn create(app: &App) -> Result<()> {
    let node = &app.node;
    let _active = node.control.activity().ok_or(BUSY)?;
    let p = Paths::open(false)?;
    let _lock = p.lock()?;
    if node.files.workspace() != Workspace::Empty || app.demo() {
        return Err(STALE);
    }
    authorized(&p)?;
    let data = root(&p)?;
    let marker = p.conf.join(RECORD);
    if marker.symlink_metadata().is_ok() {
        return Err(EXISTS);
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&data)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                EXISTS
            } else {
                STORAGE
            }
        })?;
    let files = data.join("files");
    let backups = data.join("backups");
    let mut made = vec![data.clone()];
    let result = (|| {
        for path in [&files, &backups] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|_| STORAGE)?;
            made.push(path.clone());
        }
        let identity = Identity::inspect(&data)?;
        let bytes = serde_json::to_vec(&identity).map_err(|_| STORAGE)?;
        for dir in [&data, data.parent().ok_or(USER)?] {
            File::open(dir)
                .and_then(|f| f.sync_all())
                .map_err(|_| STORAGE)?;
        }
        node.files.activate(&data, || {
            if Identity::inspect(&data)? != identity {
                return Err(INVALID);
            }
            save(&marker, &bytes, false, false)
        })
    })();
    if result.is_err()
        && marker
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        // Never recursively remove any content.
        for dir in made.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
    result?;
    crate::files::backups::start(app);
    Ok(())
}
fn restore(files: &Files) -> Result<()> {
    let p = Paths::open(false)?;
    let marker = p.conf.join(RECORD);
    let meta = marker.symlink_metadata().map_err(|_| INVALID)?;
    if meta.mode() & 0o7777 != 0o600 {
        return Err(INVALID);
    }
    let identity: Identity = serde_json::from_slice(&read(&marker, 2048)?).map_err(|_| INVALID)?;
    authorized(&p)?;
    let data = root(&p)?;
    if Identity::inspect(&data)? != identity {
        return Err(INVALID);
    }
    files.activate(&data, || Ok(()))
}
fn initialize(app: &App) {
    let files = &app.node.files;
    if files.workspace() == Workspace::Empty
        && std::env::var_os("HOME").is_some_and(|home| {
            PathBuf::from(home)
                .join(".config/perch-panel")
                .join(RECORD)
                .symlink_metadata()
                .is_ok()
        })
        && restore(files).is_err()
    {
        files.invalid(INVALID);
        eprintln!("{INVALID}");
    }
    crate::files::backups::start(app);
}

fn switching() -> bool {
    Paths::open(false)
        .is_ok_and(|p| p.releases.join("versions.lock").is_file() && matches!(p.lock(), Err(BUSY)))
}
pub(in crate::panel) fn startup(app: &App) {
    use std::sync::atomic::Ordering;
    if !switching() {
        initialize(app);
        return;
    }
    // The switching helper commits the catalog only after our login route is healthy.
    // Remain responsive but do not process changes or scheduled work before that.
    app.node.control.restarting.store(true, Ordering::Release);
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        while switching() {
            thread::sleep(Duration::from_millis(350));
        }
        initialize(&app);
        app.node.control.restarting.store(false, Ordering::Release);
    });
}
