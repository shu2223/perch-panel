//! Center access belongs to this host. Fleet grants never select a Unix identity.
use crate::{App, fleet::Level, ui};
use axum::{
    Form, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use maud::{Html as Markup, html};
use std::{env, path::PathBuf, sync::RwLock};

pub(crate) struct Access {
    current: RwLock<Level>,
    path: Option<PathBuf>,
}
pub(crate) fn directory() -> Option<PathBuf> {
    env::var_os("PERCH_FLEET_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("PERCH_TOKEN_FILE")
                .and_then(|p| PathBuf::from(p).parent().map(|p| p.to_owned()))
        })
        .filter(|p| p.is_absolute())
}
pub(crate) fn root() -> bool {
    #[cfg(target_os = "linux")]
    {
        rustix::process::geteuid().is_root()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}
impl Access {
    pub fn new(demo: bool) -> Self {
        let path = (!demo)
            .then(directory)
            .flatten()
            .map(|p| p.join("center-access"));
        let level = if !demo && std::env::var_os("PERCH_AGENT_SYSTEM").is_some() {
            match std::env::var("PERCH_FLEET_LEVEL").as_deref() {
                Ok("full") if root() => Level::Full,
                Ok("standard") if !root() => Level::Standard,
                _ => Level::Read,
            }
        } else if !demo && root() {
            Level::Full
        } else if let Some(path) = &path {
            match std::fs::read_to_string(path) {
                Ok(v) if v.trim() == "standard" => Level::Standard,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Level::Standard,
                _ => Level::Read,
            }
        } else {
            Level::Standard
        };
        Self {
            current: RwLock::new(level),
            path,
        }
    }
    pub fn level(&self) -> Level {
        *self.current.read().unwrap()
    }
    pub fn read_only(&self) -> bool {
        self.level() == Level::Read
    }
    fn persist(&self, level: Level) -> std::io::Result<()> {
        let path = self.path.as_ref().ok_or(std::io::ErrorKind::NotFound)?;
        let tmp = path.with_extension(format!("{}.tmp", rand::random::<u64>()));
        use std::io::Write;
        let mut file = std::fs::File::create_new(&tmp)?;
        file.write_all(key(level).as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(tmp, path)
    }
}
fn key(l: Level) -> &'static str {
    match l {
        Level::Read => "read",
        Level::Standard => "standard",
        Level::Full => "full",
    }
}
fn label(l: Level) -> &'static str {
    match l {
        Level::Read => "只读权限",
        Level::Standard => "标准权限",
        Level::Full => "完全权限 · root",
    }
}
tokio::task_local! {pub(crate) static CURRENT: Level;}
pub fn badge(level: Level) -> Markup {
    html! {a.control.access-link.root[level==Level::Full] href="/center/access" title="管理中心主机 · 调整权限"{
        (ui::icon("lock")) span{"管理权限 · " (label(level))}
    }}
}
pub fn mast() -> Markup {
    if !crate::fleet_demo::center() || crate::fleet::remote_name().is_some() {
        return html! {};
    }
    CURRENT.try_with(|l| badge(*l)).unwrap_or_else(|_| html! {})
}
pub fn routes() -> Router<App> {
    Router::new().route("/center/access", get(show).post(change))
}
fn render(app: &App, status: StatusCode, note: &str, grant: bool) -> Response {
    let current = app.node.ops.access.level();
    let managed = env::var_os("PERCH_FLEET_DIR").is_some();
    let content = html! {
        div.row.title{h1{"管理中心主机权限"} a.control href="/?local=1"{"返回概览"}}
        section.panel.os-panel{
            h2{(crate::navigation::hostname())" · "(label(current))}
            @if app.demo(){p.warn{"演示模式 · 仅在内存模拟权限，退出后还原。"}}
            @else {
                p{"当前进程 · "(if root(){"Linux root（UID 0）"}else{"普通账户"})"。切换系统身份时面板会短暂中断，需要重新登录。"}
            }
            p{"仅影响管理中心本机。Agent 的授权上限单独管理。已执行的操作不会撤销，切换前请等待任务结束。"}
            @if env::var_os("PERCH_FLEET_DIR").is_some_and(|dir| std::path::Path::new(&dir).join("tunnels").read_dir().is_ok_and(|mut entries| entries.next().is_some())) {
                p.warn{"本中心有自动 SSH 隧道。切换 Linux 运行账号不会迁移隧道私钥，相关主机会离线。请先确保有独立 SSH 入口，按文档迁移隧道或保留原账号。"}
            }
            @if !note.is_empty(){p.warn{(note)}}
            @if grant {
                h3{"等待服务器管理员授权"}
                @if managed {
                    p{"在服务器上以原安装用户进入已核验的本版 Linux 安装包目录，核对程序及来源后执行。"}
                    pre{(format!("sudo /usr/bin/python3 -I ./center-access.py full --user \"$(id -un)\" --port {}",app.port))}
                    p{"原用户服务会停止，系统服务使用独立凭据接管本机，原账号不迁移。请在私密终端查看新的登录密钥，返回本页核对 UID 0。若启动失败，按终端说明恢复原服务。"}
                    p.warn{"请使用可信安装包，保留原账户和独立救援终端。普通用户的工作目录、网站、更新配置和其他专用授权不自动带入 root 环境。"}
                } @else {p{"当前未使用管理中心安装方式。请先核对迁移和备份，不能直接接管独立运行的进程。"}}
            }
            @for (l,desc) in [
                (Level::Read,"查看主机状态、配置与有权读取的日志。暂停本机管理写入、自动更新和定时备份。"),
                (Level::Standard,"普通账户运行，管理已授权的服务、容器和文件。实际能力受 Linux 及各模块配置限制。"),
                (Level::Full,"面板持续以 root 运行，重启后仍生效。面板失陷可能导致整台服务器失陷。降权会停止 root 服务，恢复普通账户。")
            ] {
                form.stack.access-option method="post" action="/center/access"{
                    h3{(label(l)) @if l==current{" · 当前"}}
                    p class=(if l==Level::Full{"lost"}else{"muted"}){(desc)}
                    @if l!=current{
                        input type="hidden" name="from" value=(key(current));
                        input type="hidden" name="level" value=(key(l));
                        label{input type="checkbox" name="confirm" value="yes" required; " 已核对本机和权限变化"}
                        div.buttons{button.control{(if l==Level::Full{"申请完全权限"}else if l<current{"降为"}else{"切换至"})@if l!=Level::Full{(label(l))}}}
                    }
                }
            }
        }
    };
    (
        status,
        ui::page(app.demo(), "server", "管理权限", false, content),
    )
        .into_response()
}
async fn show(State(app): State<App>) -> Response {
    if !crate::fleet_demo::center() {
        return StatusCode::FORBIDDEN.into_response();
    }
    render(&app, StatusCode::OK, "", false)
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    from: Level,
    level: Level,
    confirm: String,
}
async fn change(State(app): State<App>, Form(c): Form<Change>) -> Response {
    if !crate::fleet_demo::center() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let access = &app.node.ops.access;
    let Ok(_exclusive) = app.node.control.changes.try_write() else {
        return render(
            &app,
            StatusCode::CONFLICT,
            "有操作尚未结束，请稍后重试。",
            false,
        );
    };
    let Ok(_guard) = app.node.writes.try_lock() else {
        return StatusCode::CONFLICT.into_response();
    };
    if c.confirm != "yes" || c.from != access.level() || c.from == c.level || app.node.jobs.busy() {
        return render(
            &app,
            StatusCode::CONFLICT,
            "状态已变化、未确认或仍有任务运行，请复查。",
            false,
        );
    }
    if !app.demo() {
        if c.level == Level::Full {
            return render(
                &app,
                StatusCode::OK,
                "尚未提权。每次从普通账户进入 root 都需要管理员批准。",
                true,
            );
        }
        if root() {
            let action = format!("perch-lower@{}.service", key(c.level));
            if env::var("PERCH_CENTER_SYSTEM").as_deref() != Ok("1")
                || !tokio::process::Command::new("/usr/bin/systemctl")
                    .args(["--no-ask-password", "--no-block", "start", &action])
                    .status()
                    .await
                    .is_ok_and(|s| s.success())
            {
                return render(
                    &app,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "未能启动降权服务，请通过管理员终端检查系统服务。当前仍为 root。",
                    false,
                );
            }
            return render(
                &app,
                StatusCode::ACCEPTED,
                "已提交降权，尚未验证。请稍后用原普通用户服务的账号密码或密钥重新登录并复查。若仍为 root，请登录原安装账户并检查 perch-lower 服务日志。",
                false,
            );
        }
        if access.persist(c.level).is_err() {
            return render(
                &app,
                StatusCode::SERVICE_UNAVAILABLE,
                "权限设置未能保存，请检查配置目录权限。",
                false,
            );
        }
    }
    *access.current.write().unwrap() = c.level;
    app.node
        .ops
        .record(format!("管理中心权限 · {}", label(c.level)), true);
    Redirect::to("/center/access").into_response()
}
