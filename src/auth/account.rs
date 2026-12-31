//! One credential file per installation identity. Old binaries reject the
//! embedded space instead of treating an account record as a bearer token.
use super::*;
use serde::Serialize;
use std::{
    fs,
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
};
use subtle::ConstantTimeEq;

const PREFIX: &str = "PERCH ACCOUNT 1\n";
const STORAGE: &str = "登录文件不可安全更新。请检查绝对路径、文件归属、0600 权限和私有目录，核对服务器文件是否已变更。";
pub(super) const INVALID: &str = "用户名需为 3–32 位英文字母、数字或 . _ -。请重复输入相同的新密码，至少 15 个字符、最多 256 字节，不得全为空白或复用当前凭据。";
type ResultOf<T> = Result<T, &'static str>;

// V1 fixes all Argon2 parameters, so a damaged file cannot request unbounded work.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    pub username: String,
    salt: [u8; 16],
    argon2id: [u8; 32],
    pub recovery: Option<[u8; 32]>,
}
fn valid_name(s: &str) -> bool {
    (3..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn derive(password: &str, salt: &[u8; 16]) -> ResultOf<[u8; 32]> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let mut result = [0; 32];
    let params = Params::new(19456, 2, 1, Some(32)).map_err(|_| WAIT)?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut result)
        .map_err(|_| WAIT)?;
    Ok(result)
}
fn parse(raw: &str) -> ResultOf<Option<Account>> {
    if let Some(data) = raw.strip_prefix(PREFIX) {
        let a: Account = serde_json::from_str(data).map_err(|_| STORAGE)?;
        return valid_name(&a.username).then_some(Some(a)).ok_or(STORAGE);
    }
    if (32..=128).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(None)
    } else {
        Err(STORAGE)
    }
}
pub(crate) fn valid_file(raw: &str) -> bool {
    parse(raw).is_ok()
}

fn private(path: &Path) -> ResultOf<()> {
    let meta = path.symlink_metadata().map_err(|_| STORAGE)?;
    let parent = path.parent().ok_or(STORAGE)?;
    if !path.is_absolute() || !meta.is_file() || !parent.is_dir() {
        return Err(STORAGE);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let dir = parent.symlink_metadata().map_err(|_| STORAGE)?;
        let uid = rustix::process::geteuid().as_raw();
        if meta.uid() != uid
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
            || !dir.is_dir()
            || dir.uid() != uid
            || dir.mode() & 0o022 != 0
            || path.canonicalize().map_err(|_| STORAGE)? != path
        {
            return Err(STORAGE);
        }
    }
    Ok(())
}
fn replace(path: &Path, expected: [u8; 32], data: &str) -> ResultOf<()> {
    private(path)?;
    let mut old = fs::File::open(path).map_err(|_| STORAGE)?;
    old.try_lock().map_err(|_| STORAGE)?;
    private(path)?;
    let mut current = String::new();
    old.read_to_string(&mut current).map_err(|_| STORAGE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let before = old.metadata().map_err(|_| STORAGE)?;
        let now = path.symlink_metadata().map_err(|_| STORAGE)?;
        if before.ino() != now.ino() || before.dev() != now.dev() {
            return Err(CHANGED);
        }
    }
    if !bool::from(digest(current.trim()).ct_eq(&expected)) {
        return Err(CHANGED);
    }
    let dir = path.parent().ok_or(STORAGE)?;
    let tmp = dir.join(format!(".perch-login-{:032x}", rand::random::<u128>()));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|_| STORAGE)?;
    let result = f.write_all(data.as_bytes()).and_then(|_| f.sync_all());
    drop(f);
    if result.and_then(|_| fs::rename(&tmp, path)).is_err() {
        let _ = fs::remove_file(tmp);
        return Err(STORAGE);
    }
    #[cfg(unix)]
    if fs::File::open(dir).and_then(|d| d.sync_all()).is_err() {
        eprintln!("登录凭据已替换，但目录同步失败，请检查存储并核对备份。");
    }
    Ok(())
}

pub(crate) fn recover() -> Result<(), String> {
    let path = PathBuf::from(std::env::var_os("PERCH_TOKEN_FILE").ok_or(STORAGE)?);
    if std::io::stdin().is_terminal() {
        return Err("请先停止服务，再通过标准输入管道提供离线恢复密钥。".into());
    }
    private(&path)?;
    let raw = fs::read_to_string(&path).map_err(|_| STORAGE)?;
    let recovery = parse(raw.trim())?
        .and_then(|a| a.recovery)
        .ok_or("未启用离线恢复")?;
    let mut input = String::new();
    std::io::stdin()
        .take(131)
        .read_to_string(&mut input)
        .map_err(|_| INCORRECT)?;
    if input.len() > 130 {
        return Err(INCORRECT.into());
    }
    let token = input.trim();
    if !matches!(parse(token), Ok(None)) || !bool::from(digest(token).ct_eq(&recovery)) {
        return Err(INCORRECT.into());
    }
    replace(&path, digest(raw.trim()), token)?;
    println!("已恢复密钥登录，原账号失效。启动后请立即重新设置账号。");
    Ok(())
}

impl Gate {
    pub(crate) fn configure(&mut self, path: PathBuf, raw: &str) -> ResultOf<()> {
        let account = parse(raw)?;
        if account.is_some() {
            private(&path)?
        }
        self.access.get_mut().unwrap().account = account;
        self.file = Some(path);
        Ok(())
    }
    pub(crate) fn has_account(&self) -> bool {
        self.access.lock().unwrap().account.is_some()
    }
}
pub(super) async fn authenticate(
    app: &App,
    form: Login,
    client: Client,
    prior: Option<String>,
) -> ResultOf<String> {
    let gate = app.gate.clone();
    let (account, generation) = {
        let mut access = gate.access.lock().unwrap();
        access.available()?;
        let Some(account) = access.account.clone() else {
            let token = if form.username.is_empty() && form.password.is_empty() {
                &form.token
            } else {
                ""
            };
            return access.sign_in(token, client, prior.as_deref());
        };
        (account, access.generation)
    };
    let permit = gate.hashing.clone().try_lock_owned().map_err(|_| WAIT)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let hash = derive(&form.password, &account.salt)?;
        let valid = bool::from(hash.ct_eq(&account.argon2id))
            && form.username == account.username
            && form.token.is_empty();
        let mut access = gate.access.lock().unwrap();
        if access.generation != generation || access.account.as_ref() != Some(&account) {
            return Err(WAIT);
        }
        access.checked(valid, client, Action::Rejected)?;
        Ok(access.login_session(client, prior.as_deref()))
    })
    .await
    .map_err(|_| WAIT)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    username: String,
    current: String,
    password: String,
    repeat: String,
    revoke: Option<String>,
}
fn update(gate: &Gate, session: &str, form: Change) -> ResultOf<()> {
    let path = gate.file.as_deref().ok_or(STORAGE)?;
    let (old, expected, client) = {
        let mut access = gate.access.lock().unwrap();
        let i = access.lookup(session).ok_or(CHANGED)?;
        access.available()?;
        (
            access.account.clone(),
            access.key,
            access.sessions[i].client,
        )
    };
    if !valid_name(&form.username)
        || form.password.chars().count() < 15
        || form.password.len() > 256
        || form.password.trim().is_empty()
        || form.password != form.repeat
        || form.password == form.current
        || (old.is_none() && form.password == form.current.trim())
        || form.password.contains(['\r', '\n', '\0'])
    {
        return Err(INVALID);
    }
    let valid = if let Some(a) = &old {
        bool::from(derive(&form.current, &a.salt)?.ct_eq(&a.argon2id))
    } else {
        bool::from(digest(form.current.trim()).ct_eq(&expected))
    };
    {
        let mut access = gate.access.lock().unwrap();
        access.lookup(session).ok_or(CHANGED)?;
        access.checked(valid, client, Action::KeyCheckFailed)?;
    }
    let recovery = if form.revoke.is_some() {
        None
    } else {
        old.map_or(Some(expected), |a| a.recovery)
    };
    let salt = rand::random();
    let account = Account {
        username: form.username,
        salt,
        argon2id: derive(&form.password, &salt)?,
        recovery,
    };
    let data = format!(
        "{PREFIX}{}",
        serde_json::to_string(&account).map_err(|_| STORAGE)?
    );
    {
        let mut access = gate.access.lock().unwrap();
        access.lookup(session).ok_or(CHANGED)?;
        access.rotating = true;
    }
    let result = replace(path, expected, &data);
    let mut access = gate.access.lock().unwrap();
    access.rotating = false;
    if result.is_ok() {
        access.key = digest(&data);
        access.account = Some(account);
        access.sessions.clear();
        access.generation = access.generation.wrapping_add(1);
        access.record(client, Action::AccountChanged);
    } else {
        access.record(client, Action::KeyFailed)
    }
    result
}
pub(super) async fn change(
    State(app): State<App>,
    headers: HeaderMap,
    form: Result<Form<Change>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(Form(form)) = form else {
        return (StatusCode::BAD_REQUEST, "账号表单无效，请刷新后重试。").into_response();
    };
    if app.demo() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let session = session_id(&headers).unwrap_or_default().to_owned();
    let worker = app.clone();
    let task = tokio::spawn(async move {
        let _activity = worker.node.control.activity().ok_or(WAIT)?;
        let gate = worker.gate.clone();
        let permit = gate.hashing.clone().try_lock_owned().map_err(|_| WAIT)?;
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            update(&gate, &session, form)
        })
        .await
        .unwrap_or(Err(WAIT));
        worker.gate.flush(&worker.node.records.access).await;
        result
    });
    match task.await.unwrap_or(Err(WAIT)) {
        Ok(()) => (
            [(header::SET_COOKIE, app.gate.cookie("", 0))],
            Redirect::to("/login"),
        )
            .into_response(),
        Err(reason) => manage::failure(&app, reason),
    }
}
