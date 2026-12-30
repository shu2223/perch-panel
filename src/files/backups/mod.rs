//! Small, verifiable working-directory backups. The backup store is never browsable via /files.
mod inspect;
mod inventory;
#[cfg(test)]
pub(crate) use inventory::Schedule;
pub(crate) use inventory::{Inventory, VaultInfo, inventory};
mod schedule;
mod storage;
mod trim;
mod views;
use super::*;
use crate::host::unix_seconds;
use std::time::Duration;
use storage::Record;
const OFF: &str = "请先设置工作目录和独立的备份目录。";
const STALE: &str = "备份或计划已变更，请刷新备份列表后重新核对。";

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/backups", get(index).post(action))
        .route("/backups/download", get(download))
        .route("/backups/inspect", post(inspect::check))
        .route("/backups/trim", post(trim::trim))
        .route(
            "/backups/import",
            post(import).layer(DefaultBodyLimit::max(MAX_FILE + 16 * 1024)),
        )
}
async fn work<T: Send + 'static>(
    app: &App,
    job: impl FnOnce(&mut dyn Store, &mut dyn Store) -> Result<T> + Send + 'static,
) -> Result<T> {
    let node = app.node.clone();
    tokio::task::spawn_blocking(move || {
        let _active = node.control.activity().ok_or(BUSY)?;
        let mut vault = node
            .files
            .vault()?
            .ok_or(OFF)?
            .try_lock()
            .map_err(|_| BUSY)?;
        if !vault.private() {
            return Err("备份目录权限已变化，需要当前用户拥有且权限为 0700。");
        }
        let mut files = node
            .files
            .backend()
            .ok_or(OFF)?
            .try_lock()
            .map_err(|_| BUSY)?;
        job(files.as_mut(), vault.as_mut())
    })
    .await
    .map_err(|_| BUSY)?
}
pub(crate) fn start(app: &App) {
    if !matches!(app.node.files.vault(), Ok(Some(_))) || app.node.files.backend().is_none() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let mut failed = false;
        loop {
            if app.node.ops.access.read_only() {
                tokio::time::sleep(Duration::from_secs(15)).await;
                continue;
            }
            match work(&app, |files, vault| {
                schedule::tick(files, vault, unix_seconds())
            })
            .await
            {
                Ok(Some(success)) => {
                    app.node.ops.record("备份 · 定时任务".into(), success);
                    app.node.notices.backup(success);
                    failed = false;
                }
                Err(BUSY) => (),
                Err(_) if !failed => {
                    failed = true;
                    app.node.ops.record("备份 · 定时任务检查".into(), false);
                    app.node.notices.backup(false);
                }
                Ok(None) => failed = false,
                _ => (),
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

fn error(app: &App, msg: &str) -> Response {
    let mut result = show(
        app,
        "备份恢复",
        html! {section.panel.narrow{
            h1{"操作未完成"}p.warn{(msg)}
            a.control href="/backups"{(icon("back"))"返回备份"}
        }},
    );
    *result.status_mut() = match msg {
        OFF => StatusCode::FORBIDDEN,
        STALE => StatusCode::CONFLICT,
        trim::PARTIAL => StatusCode::INTERNAL_SERVER_ERROR,
        _ => problem_status(msg),
    };
    result
}
async fn index(State(app): State<App>) -> Response {
    let result = work(&app, |s, v| views::index(s, v)).await;
    let markup = match result {
        Ok(content) => content,
        Err(BUSY) => return error(&app, BUSY),
        Err(reason) => views::disabled(reason),
    };
    show(&app, "备份恢复", markup)
}
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Create,
    Restore,
    Schedule,
    Cancel,
    Delete,
}
impl Op {
    fn id(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Restore => "restore",
            Self::Schedule => "schedule",
            Self::Cancel => "cancel",
            Self::Delete => "delete",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Create => "创建备份",
            Self::Restore => "恢复到新目录",
            Self::Schedule => "保存定时计划",
            Self::Cancel => "停用定时计划",
            Self::Delete => "永久删除备份",
        }
    }
}
#[derive(Deserialize)]
struct FormData {
    op: Op,
    #[serde(default)]
    source: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    stamp: String,
    #[serde(default)]
    at: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    verify: String,
}

enum Outcome {
    Preview(Markup),
    Done(String),
}

fn apply(files: &mut dyn Store, vault: &mut dyn Store, mut form: FormData) -> Result<Outcome> {
    let commit = form.confirm == "yes";
    let mut dest = "/backups".to_string();
    let note = match form.op {
        Op::Create => {
            if !storage::valid_source(&form.source) {
                return Err(storage::SRC);
            }
            let entry = files.info(&form.source)?;
            if commit {
                if entry.stamp != form.stamp {
                    return Err(CHANGED);
                }
                storage::create(files, vault, &form.source, None, unix_seconds())?;
            }
            form.stamp = entry.stamp;
            format!(
                "将 {} 存入独立的备份库，写入后重新读取并核对 SHA-256。",
                form.source
            )
        }
        Op::Schedule | Op::Cancel => {
            let mut plan = schedule::State::read(vault)?;
            if plan.stamp != form.stamp {
                return Err(STALE);
            }
            // A new selection has no run of its own. Keep prior outcomes in the notification inbox.
            plan.last = None;
            let note = if form.op == Op::Schedule {
                if !storage::valid_source(&form.source) {
                    return Err(storage::SRC);
                }
                files.info(&form.source)?;
                let next = schedule::next(unix_seconds(), &form.at)?;
                plan.daily = Some(schedule::Daily {
                    source: form.source.clone(),
                    next,
                });
                format!(
                    "每天 {} UTC 备份 {}。将替换现有的每日计划，已有备份会保留。",
                    form.at, form.source
                )
            } else {
                if plan.daily.take().is_none() {
                    return Err(STALE);
                }
                "停用每日计划。已创建的备份会继续保留。".into()
            };
            if commit {
                plan.write(vault)?
            }
            note
        }
        Op::Restore | Op::Delete => {
            let record = Record::load(vault, &form.name)?;
            if form.stamp != record.stamp {
                return Err(STALE);
            }
            if form.op == Op::Restore {
                storage::target(files, &form.target)?;
                if commit {
                    storage::restore(files, vault, &record, &form.target)?;
                    dest = url("", &form.target);
                } else {
                    record.verified(vault)?;
                }
                format!(
                    "将 {} 的 {} 备份恢复到工作目录下的新目录 {}。原内容保留，文件按私有权限写入。",
                    record.source,
                    crate::ui::date(record.created),
                    form.target
                )
            } else {
                if commit {
                    if form.verify != record.digest[..8] {
                        return Err("校验码不匹配，未删除任何文件。");
                    }
                    vault.remove_archive(&record.name, &record.stamp)?;
                }
                format!(
                    "永久删除 {} 于 {} 保存的单份备份，操作无法撤回。请先保存独立副本。",
                    record.source,
                    crate::ui::date(record.created)
                )
            }
        }
    };
    if commit {
        Ok(Outcome::Done(dest))
    } else {
        Ok(Outcome::Preview(views::confirm(&form, &note)))
    }
}
async fn action(State(app): State<App>, Form(form): Form<FormData>) -> Response {
    let commit = form.confirm == "yes";
    let op = form.op;
    let node = app.node.clone();
    let result = work(&app, move |files, vault| {
        let result = apply(files, vault, form);
        if commit {
            node.ops
                .record(format!("备份 · {}", op.label()), result.is_ok());
        }
        result
    })
    .await;
    match result {
        Ok(Outcome::Preview(body)) => show(&app, "核对备份操作", body),
        Ok(Outcome::Done(url)) => Redirect::to(&url).into_response(),
        Err(msg) => error(&app, msg),
    }
}
#[derive(Deserialize)]
struct Download {
    name: String,
}
async fn download(State(app): State<App>, Query(request): Query<Download>) -> Response {
    let name = request.name;
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        encode(&name).replace('+', "%20")
    );
    match work(&app, move |_, v| Record::load(v, &name)?.verified(v)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, disposition.as_str()),
            ],
            bytes,
        )
            .into_response(),
        Err(msg) => error(&app, msg),
    }
}
async fn import(State(app): State<App>, input: Multipart) -> Response {
    let Ok(_permit) = app.node.files.transfer.try_acquire() else {
        return error(&app, BUSY);
    };
    let (name, data) = match tokio::time::timeout(Duration::from_secs(120), receive(input)).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(msg)) => return error(&app, msg),
        Err(_) => return error(&app, "上传超时。"),
    };
    let ops = app.node.ops.clone();
    let result = work(&app, move |_, v| {
        let result = storage::import(v, &name, data);
        ops.record("备份 · 导入副本".into(), result.is_ok());
        result
    })
    .await;
    match result {
        Ok(()) => Redirect::to("/backups").into_response(),
        Err(msg) => error(&app, msg),
    }
}
