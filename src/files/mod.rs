//! File management stays disabled until the operator chooses a dedicated root.
mod archive;
pub(crate) mod backups;
mod compare;
mod retention;
mod store;
mod views;
pub(crate) mod volume;

use crate::{
    App,
    ops::encode,
    ui::{icon, page},
};
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::{Html as Markup, html};
use serde::Deserialize;
use std::sync::{Arc, Mutex, OnceLock};
use store::*;

type Result<T> = std::result::Result<T, &'static str>;
const MAX_FILE: usize = 16 * 1024 * 1024;
const MAX_EDIT: usize = 256 * 1024;
const DISABLED: &str = "尚未设置工作目录";
pub(crate) const BUSY: &str = "文件管理正忙，请稍后重试。";
const BINARY: &str = "在线编辑只支持不超过 256 KiB 的 UTF-8 文本。请下载后查看。";

type Storage = Mutex<Box<dyn Store>>;
struct Roots {
    backend: Option<Storage>,
    vault: Result<Option<Storage>>,
    managed: bool,
}
pub struct Files {
    // Publish a complete pair together. An explicit operator choice always wins.
    roots: OnceLock<Result<Roots>>,
    transfer: Arc<tokio::sync::Semaphore>,
    volume_import: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Workspace {
    Empty,
    Configured,
    Managed,
    Invalid(&'static str),
}
impl Files {
    pub fn new(demo: bool) -> Result<Self> {
        let files = Self {
            roots: OnceLock::new(),
            transfer: Arc::new(tokio::sync::Semaphore::new(1)),
            volume_import: demo
                || std::env::var_os("PERCH_VOLUME_IMPORT").is_some_and(|s| s == "on"),
        };
        if demo
            || std::env::var_os("PERCH_FILES_ROOT").is_some()
            || std::env::var_os("PERCH_BACKUP_ROOT").is_some()
        {
            let roots = Roots {
                backend: setup(demo)?.map(Mutex::new),
                vault: store::vault(demo).map(|v| v.map(Mutex::new)),
                managed: false,
            };
            let _ = files.roots.set(Ok(roots));
        }
        Ok(files)
    }
    pub(crate) fn workspace(&self) -> Workspace {
        match self.roots.get() {
            None => Workspace::Empty,
            Some(Err(msg)) => Workspace::Invalid(msg),
            Some(Ok(roots)) if roots.managed => Workspace::Managed,
            Some(Ok(_)) => Workspace::Configured,
        }
    }
    fn backend(&self) -> Option<&Storage> {
        self.roots.get()?.as_ref().ok()?.backend.as_ref()
    }
    fn vault(&self) -> Result<Option<&Storage>> {
        match self.roots.get() {
            Some(Ok(r)) => r.vault.as_ref().map(|v| v.as_ref()).map_err(|e| *e),
            Some(Err(msg)) => Err(msg),
            None => Ok(None),
        }
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn invalid(&self, error: &'static str) {
        let _ = self.roots.set(Err(error));
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn activate(
        &self,
        path: &std::path::Path,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let open = |sub: &str| -> Result<Storage> {
            let store = store::linux::Local::open(path.join(sub).into_os_string())?;
            if !store.private() {
                return Err(UNSAFE);
            }
            Ok(Mutex::new(Box::new(store)))
        };
        let roots = Roots {
            backend: Some(open("files")?),
            vault: Ok(Some(open("backups")?)),
            managed: true,
        };
        // The version lock serializes creation and persists the record before use.
        commit()?;
        self.roots.set(Ok(roots)).map_err(|_| BUSY)
    }
}
pub fn routes() -> Router<App> {
    Router::new()
        .merge(backups::routes())
        .route("/files", get(browse))
        .route("/files/item", get(item))
        .route(
            "/files/history",
            get(history)
                .post(retention::trim)
                .layer(DefaultBodyLimit::max(12 * 1024)),
        )
        .route(
            "/files/edit",
            get(editor)
                .post(save)
                .layer(DefaultBodyLimit::max(6 * MAX_EDIT + 8192)),
        )
        .route("/files/history/compare", get(compare::index))
        .route("/files/download", get(download))
        .route(
            "/files/change",
            post(change).layer(DefaultBodyLimit::max(12 * 1024)),
        )
        .route(
            "/files/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_FILE + 16 * 1024)),
        )
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Location {
    path: String,
    q: String,
    page: Option<usize>,
    rev: String,
}
fn url(route: &str, path: &str) -> String {
    format!("/files{route}?path={}", encode(path))
}
fn show(app: &App, title: &str, content: Markup) -> Response {
    page(app.demo(), "files", title, false, content).into_response()
}
fn problem_status(msg: &str) -> StatusCode {
    match msg {
        DISABLED => StatusCode::FORBIDDEN,
        MISSING => StatusCode::NOT_FOUND,
        CHANGED | EXISTS => StatusCode::CONFLICT,
        LARGE => StatusCode::PAYLOAD_TOO_LARGE,
        BUSY => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    }
}
fn problem(app: &App, msg: &str) -> Response {
    let status = problem_status(msg);
    let mut res = show(
        app,
        "文件管理",
        html! {
            section.panel.narrow{
                h1{"操作未完成"}
                p{(msg)}
                a.control href="/files"{(icon("back"))"返回文件管理"}
            }
        },
    );
    *res.status_mut() = status;
    res
}

// Directory walking, compression and fsync must never block the panel's async runtime.
async fn run<T: Send + 'static>(
    app: &App,
    action: Option<&'static str>,
    f: impl FnOnce(&mut dyn Store) -> Result<T> + Send + 'static,
) -> Result<T> {
    let node = app.node.clone();
    tokio::task::spawn_blocking(move || {
        let _active = node.control.activity().ok_or(BUSY)?;
        let fs = node.files.backend().ok_or(DISABLED)?;
        let mut guard = fs.try_lock().map_err(|_| BUSY)?;
        let result = f(guard.as_mut());
        if let Some(label) = action {
            node.ops
                .record(format!("文件管理 · {label}"), result.is_ok())
        }
        result
    })
    .await
    .map_err(|_| BUSY)?
}
fn valid_dir(path: &str) -> Result<()> {
    if !path.is_empty() && !valid(path) {
        return Err(UNSAFE);
    }
    Ok(())
}
async fn browse(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    if app.node.files.backend().is_none() {
        return show(
            &app,
            "文件管理",
            views::disabled(app.node.files.workspace()),
        );
    }
    match run(&app, None, move |s| views::directory(s, loc)).await {
        Ok(body) => show(&app, "文件管理", body),
        Err(msg) => problem(&app, msg),
    }
}
async fn item(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    match run(&app, None, move |s| {
        if !valid(&loc.path) {
            return Err(UNSAFE);
        }
        Ok(views::item(&loc.path, &s.info(&loc.path)?))
    })
    .await
    {
        Ok(body) => show(&app, "文件详情", body),
        Err(msg) => problem(&app, msg),
    }
}
async fn history(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    match run(&app, None, move |s| views::history(s, loc)).await {
        Ok(body) => show(&app, "历史版本", body),
        Err(msg) => problem(&app, msg),
    }
}
fn load(s: &dyn Store, path: &str) -> Result<(Entry, String)> {
    if !valid(path) {
        return Err(UNSAFE);
    }
    read_text(s, path)
}
// Only pass a validated public path or a checked snapshot_path here.
fn read_text(s: &dyn Store, path: &str) -> Result<(Entry, String)> {
    let it = s.info(path)?;
    if it.dir || it.bytes > MAX_EDIT as u64 {
        return Err(BINARY);
    }
    let bytes = s.read(path, MAX_EDIT)?;
    expected(s, path, &it.stamp)?;
    let text = String::from_utf8(bytes).map_err(|_| BINARY)?;
    if text.contains('\0') {
        return Err(BINARY);
    }
    Ok((it, text))
}
async fn editor(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    match run(&app, None, move |s| {
        let (it, content) = load(s, &loc.path)?;
        Ok(views::editor(&loc.path, &it, &content))
    })
    .await
    {
        Ok(body) => show(&app, "编辑文本", body),
        Err(msg) => problem(&app, msg),
    }
}
#[derive(Deserialize)]
struct Edit {
    path: String,
    stamp: String,
    content: String,
}
fn update(s: &mut dyn Store, form: &Edit) -> Result<String> {
    let (item, old) = load(s, &form.path)?;
    if item.stamp != form.stamp {
        return Err(CHANGED);
    }
    if form.content.contains('\0') {
        return Err(BINARY);
    }
    // HTML forms serialize line endings as CRLF. Preserve the old file if nothing changed.
    let mut content = form.content.replace("\r\n", "\n").replace('\r', "\n");
    if content != old.replace("\r\n", "\n").replace('\r', "\n") {
        if old.contains("\r\n") && !old.replace("\r\n", "").contains('\n') {
            content = content.replace('\n', "\r\n");
        }
        if content.len() > MAX_EDIT {
            return Err(LARGE);
        }
        s.write(&form.path, content.into_bytes(), Some(&form.stamp))?;
    }
    Ok(url("/item", &form.path))
}
async fn save(State(app): State<App>, Form(form): Form<Edit>) -> Response {
    let draft = Arc::new(form);
    let submitted = draft.clone();
    let result = run(&app, Some("保存文本"), move |s| update(s, &submitted)).await;
    if let Err(msg) = result
        && valid(&draft.path)
        && draft.content.len() <= 2 * MAX_EDIT
    {
        let mut response = show(
            &app,
            "保留草稿",
            html! {
                section.panel.os-panel.file-panel{
                    h1{"文件未能正常保存"}
                    p.warn{(msg)}
                    label for="draft"{"未提交的草稿 · "(&draft.path)}
                    textarea id="draft" rows="16" readonly spellcheck="false"{"\n"(&draft.content)}
                    p.muted{"草稿只保留在此页面，请先复制。可以打开新标签页对照磁盘上的文件，再合并修改。"}
                    a.more href=(url("/edit",&draft.path)) target="_blank" rel="noopener"{"查看当前文件"(icon("right"))}
                }
            },
        );
        *response.status_mut() = problem_status(msg);
        return response;
    }
    finish(&app, result)
}
fn finish(app: &App, result: Result<String>) -> Response {
    match result {
        Ok(dest) => Redirect::to(&dest).into_response(),
        Err(msg) => problem(app, msg),
    }
}
async fn download(State(app): State<App>, Query(loc): Query<Location>) -> Response {
    let download = run(&app, None, move |s| {
        let (path, name) = if loc.rev.is_empty() {
            if !valid(&loc.path) {
                return Err(UNSAFE);
            }
            (loc.path.clone(), split(&loc.path).1)
        } else {
            valid_dir(&loc.path)?;
            (
                snapshot_path(&loc.path, &loc.rev)?,
                original(&loc.rev).ok_or(UNSAFE)?,
            )
        };
        let disposition = format!(
            "attachment; filename*=UTF-8''{}",
            encode(name).replace('+', "%20")
        );
        Ok((disposition, s.read(&path, MAX_FILE)?))
    })
    .await;
    match download {
        Ok((name, bytes)) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, name.as_str()),
            ],
            bytes,
        )
            .into_response(),
        Err(msg) => problem(&app, msg),
    }
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Action {
    Folder,
    File,
    Copy,
    Move,
    Trash,
    Recover,
    Chmod,
    Pack,
    Extract,
}
impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::File => "新建文件",
            Self::Folder => "新建目录",
            Self::Move => "移动或重命名",
            Self::Copy => "复制文件",
            Self::Chmod => "更改权限",
            Self::Trash => "移入历史",
            Self::Recover => "恢复版本",
            Self::Pack => "创建压缩包",
            Self::Extract => "解压",
        }
    }
}
#[derive(Deserialize)]
struct Change {
    action: Action,
    path: String,
    #[serde(default)]
    stamp: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    rev: String,
    #[serde(default)]
    revision_stamp: String,
    #[serde(default)]
    confirm: String,
}
fn child(dir: &str, name: &str) -> Result<String> {
    let path = join(dir, name);
    if !leaf(name) || !valid(&path) {
        return Err(UNSAFE);
    }
    Ok(path)
}
fn apply(s: &mut dyn Store, change: Change) -> Result<String> {
    let Change {
        action,
        path,
        stamp,
        target,
        rev,
        revision_stamp,
        confirm,
    } = change;
    valid_dir(&path)?;
    if matches!(action, Action::Recover | Action::Trash | Action::Chmod) && confirm != "yes" {
        return Err("请先确认要执行的操作。");
    }
    match action {
        Action::File | Action::Folder => {
            let to = child(&path, &target)?;
            if matches!(action, Action::File) {
                s.write(&to, Vec::new(), None)?;
                return Ok(url("/edit", &to));
            }
            s.mkdir(&to)?;
            return Ok(url("", &to));
        }
        Action::Recover => {
            recover(s, &path, &rev, &stamp, &revision_stamp)?;
            return Ok(url("", &path));
        }
        _ => {}
    }
    if !valid(&path) {
        return Err(UNSAFE);
    }
    let item = expected(s, &path, &stamp)?;
    let dir = split(&path).0;
    match action {
        Action::Move | Action::Copy => {
            if !valid(&target) || target.starts_with(&format!("{path}/")) {
                return Err(UNSAFE);
            }
            if matches!(action, Action::Copy) {
                let data = s.read(&path, MAX_FILE)?;
                expected(s, &path, &stamp)?;
                s.write(&target, data, None)?;
            } else {
                s.rename(&path, &target)?
            }
            Ok(url("", split(&target).0))
        }
        Action::Chmod if !item.dir => {
            let mode = match target.as_str() {
                "600" => 0o600,
                "640" => 0o640,
                "644" => 0o644,
                _ => return Err(UNSAFE),
            };
            s.chmod(&path, mode)?;
            Ok(url("/item", &path))
        }
        Action::Trash => {
            trash(s, &path, &stamp)?;
            Ok(url("", dir))
        }
        Action::Pack => {
            let to = child(dir, &target)?;
            if !target.to_lowercase().ends_with(".zip") {
                return Err("请使用 .zip 文件名。");
            }
            archive::pack(s, &path, &to)?;
            Ok(url("", dir))
        }
        Action::Extract if !item.dir => {
            let to = child(dir, &target)?;
            archive::extract(s, &path, &to)?;
            Ok(url("", &to))
        }
        _ => Err(UNSAFE),
    }
}
async fn change(State(app): State<App>, Form(form): Form<Change>) -> Response {
    let result = run(&app, Some(form.action.label()), move |s| apply(s, form)).await;
    finish(&app, result)
}
async fn receive(mut input: Multipart) -> Result<(String, Vec<u8>)> {
    let invalid = "请一次选择一个文件上传。";
    let Some(field) = input.next_field().await.map_err(|_| LARGE)? else {
        return Err(invalid);
    };
    if field.name() != Some("file") {
        return Err(invalid);
    }
    let name = field
        .file_name()
        .filter(|name| leaf(name))
        .ok_or(UNSAFE)?
        .to_owned();
    let bytes = field.bytes().await.map_err(|_| LARGE)?;
    if bytes.len() > MAX_FILE {
        return Err(LARGE);
    }
    if input.next_field().await.map_err(|_| LARGE)?.is_some() {
        return Err(invalid);
    }
    Ok((name, bytes.to_vec()))
}
async fn upload(State(app): State<App>, Query(loc): Query<Location>, input: Multipart) -> Response {
    if app.node.files.backend().is_none() {
        return problem(&app, DISABLED);
    }
    if valid_dir(&loc.path).is_err() {
        return problem(&app, UNSAFE);
    }
    let Ok(_permit) = app.node.files.transfer.try_acquire() else {
        return problem(&app, BUSY);
    };
    let (name, bytes) =
        match tokio::time::timeout(std::time::Duration::from_secs(120), receive(input)).await {
            Ok(Ok(data)) => data,
            Ok(Err(msg)) => return problem(&app, msg),
            Err(_) => return problem(&app, "上传超时，请检查网络后重试。"),
        };
    let result = run(&app, Some("上传文件"), move |s| {
        s.write(&child(&loc.path, &name)?, bytes, None)?;
        Ok(url("", &loc.path))
    })
    .await;
    finish(&app, result)
}
