//! Authenticated session management. Credentials never travel in URLs or hidden fields.
use super::*;
use crate::{
    panel,
    ui::{date, icon, page, uptime},
};
use axum::{
    Router,
    routing::{get, post},
};
use maud::{Html as Markup, html};

const MANUAL: &str =
    "当前安装需要在服务器上更换密钥。请核对密钥文件位置、所有者、0600 权限和用户服务配置。";
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/system/access", get(index).post(revoke))
        .route("/system/access/key", post(key))
        .route("/system/access/account", post(account::change))
}
fn render(app: &App, content: Markup) -> Response {
    page(
        app.demo(),
        "server",
        "登录与安全",
        false,
        html! {
            div.row.title{h1{"登录与安全"}a.control href="/system/access"{(icon("refresh"))"刷新"}}

            (content)
        },
    )
    .into_response()
}
pub(super) fn failure(app: &App, error: &'static str) -> Response {
    let mut response = render(
        app,
        html! {
            section.panel.narrow{
                h2{"操作未完成"}
                p{(error)}
                a.control href="/system/access"{"返回登录与安全"}
            }
        },
    );
    *response.status_mut() = match error {
        THROTTLED => StatusCode::TOO_MANY_REQUESTS,
        INCORRECT => StatusCode::UNAUTHORIZED,
        WAIT => StatusCode::SERVICE_UNAVAILABLE,
        MANUAL => StatusCode::FORBIDDEN,
        NOT_SAVED | account::INVALID => StatusCode::BAD_REQUEST,
        _ => StatusCode::CONFLICT,
    };
    response
}
fn identity<'a>(app: &App, headers: &'a HeaderMap) -> &'a str {
    if app.demo() {
        "demo"
    } else {
        session_id(headers).unwrap_or_default()
    }
}
fn revoke_form(tag: &str, generation: u64, confirm: bool) -> Markup {
    html! {
        form method="post" action="/system/access"{
            input type="hidden" name="tag" value=(tag);
            input type="hidden" name="generation" value=(generation);
            @if confirm{
                button.primary name="confirm" value="yes"{"确认撤销"}
            }@else{
                button.control{(if tag=="others"{"退出其他会话"}else{"撤销会话"})}
            }
        }
    }
}
async fn index(State(app): State<App>, headers: HeaderMap) -> Response {
    let managed = !app.demo() && panel::supports_key().await;
    let content = {
        let mut access = app.gate.access.lock().unwrap();
        if app.demo() {
            access.demo();
        }
        let Some(current) = access.lookup(identity(&app, &headers)) else {
            return failure(&app, CHANGED);
        };
        html! {
            @if !app.demo(){
                section.panel.os-panel{
                    h2{"管理员账号"}
                    @if app.gate.file.is_none(){
                        p{"临时启动未配置登录文件。请用 PERCH_TOKEN_FILE 启动持久服务后再设置账号。"}
                    }@else{
                        (account_form(access.account.as_ref()))
                    }
                }
            }
            section.panel.os-panel{
                div.row.os-head{
                    h2{"登录会话 · "(access.sessions.len())" / 8"}
                    @if access.sessions.len()>1{(revoke_form("others",access.generation,false))}
                }
                p.muted{"会话自登录起有效 12 小时。达到上限后，新登录会替换最早的会话。浏览器和系统名称仅供识别。"}
                @for (i,s) in access.sessions.iter().enumerate().rev(){
                    div.panel-version.access-item{
                        div{
                            b{(s.client.title())" · "(&s.tag[..8])}
                            small{"登录 "(date(s.created))" · 剩余 "(uptime(TTL.saturating_sub(s.started.elapsed()).as_secs().max(1)))}
                            small{"最近活动 "(date(s.last))}
                        }
                        @if i==current{span.status.good{"当前会话"}}
                        @else{(revoke_form(&s.tag,access.generation,false))}
                    }
                }
            }
            @if access.account.is_none(){section.panel.os-panel{
                h2{"更换访问密钥"}
                @if managed{
                    p.muted{"验证当前密钥后会生成一个新密钥。保存并确认后，所有浏览器都要重新登录。"}
                    form.os-filter method="post" action="/system/access/key"{
                        input type="password" name="key" required autocomplete="current-password" aria-label="当前访问密钥" placeholder="当前访问密钥";
                        button.control name="stage" value="prepare"{"验证并生成新密钥"}
                    }
                }@else if app.demo(){
                    p.muted{"演示模式仅模拟会话管理，不会生成或修改访问密钥。"}
                }@else{
                    p.muted{(MANUAL)}
                    a.control href="/system/panel"{"查看安装方式"}
                }
            }
            }
            section.panel.os-panel{
                h2{"最近登录记录"}
                p.muted{"最多保留 50 条。撤销时列出被退出的浏览器。"}
                (app.node.records.access.note())
                @for e in &access.events{
                    div.panel-version.access-item{
                        div{b{(e.action.title())}small{(e.client.title())}}
                        span.muted{(date(e.time))}
                    }
                }
            }
        }
    };
    app.gate.flush(&app.node.records.access).await;
    render(&app, content)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    tag: String,
    generation: u64,
    confirm: Option<String>,
}
async fn revoke(State(app): State<App>, headers: HeaderMap, Form(form): Form<Revoke>) -> Response {
    let confirmed = form.confirm.as_deref() == Some("yes");
    let result = app.gate.access.lock().unwrap().revoke(
        identity(&app, &headers),
        &form.tag,
        form.generation,
        confirmed,
    );
    app.gate.flush(&app.node.records.access).await;
    let clients = match result {
        Ok(_) if confirmed => return Redirect::to("/system/access").into_response(),
        Ok(clients) => clients,
        Err(reason) => return failure(&app, reason),
    };
    render(
        &app,
        html! {
            section.panel.narrow{
                h2{"撤销 "(clients.len())" 个登录会话"}
                p{"下列浏览器需要重新登录。当前会话将保留，已经开始的任务会继续运行。"}
                @for (client,tag) in clients{p{(client.title())" · "(tag)}}
                div.buttons.os-actions{
                    (revoke_form(&form.tag,form.generation,true))
                    a.control href="/system/access"{"取消"}
                }
            }
        },
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Prepare,
    Activate,
    Cancel,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rotation {
    stage: Stage,
    #[serde(default)]
    key: String,
}

fn challenge(app: &App, new: &str) -> Response {
    render(
        app,
        html! {
            section.panel.narrow{
                h2{"保存新密钥"}
                p{"请立即将新密钥存入密码管理器。它仅在此页显示，5 分钟内有效。确认前仍使用原密钥。"}
                code id="new-key"{(new)}
                p{"粘贴已保存的新密钥。确认后，所有会话将退出，原密钥立即失效。"}
                form.os-filter method="post" action="/system/access/key"{
                    input type="password" name="key" required minlength="64" maxlength="64" autocomplete="off" aria-label="已保存的新密钥" placeholder="已保存的新密钥";
                    button.primary name="stage" value="activate"{"确认更换并退出"}
                }
                form method="post" action="/system/access/key"{
                    button.control name="stage" value="cancel"{"取消更换"}
                }
            }
        },
    )
}
async fn key(State(app): State<App>, headers: HeaderMap, Form(form): Form<Rotation>) -> Response {
    if app.demo() || app.gate.has_account() {
        return failure(&app, MANUAL);
    }
    let secret = identity(&app, &headers);
    if matches!(form.stage, Stage::Cancel) {
        app.gate.access.lock().unwrap().cancel(secret);
        return Redirect::to("/system/access").into_response();
    }
    if !panel::supports_key().await {
        return failure(&app, MANUAL);
    }
    if matches!(form.stage, Stage::Prepare) {
        let result = app.gate.access.lock().unwrap().prepare(secret, &form.key);
        app.gate.flush(&app.node.records.access).await;
        return match result {
            Ok(new) => challenge(&app, &new),
            Err(reason) => failure(&app, reason),
        };
    }
    // Keep the service activity guard and finish the in-memory transition even
    // if the browser disconnects while the private file is being replaced.
    let worker = app.clone();
    let sid = secret.to_owned();
    let new = form.key.trim().to_owned();
    let task = tokio::spawn(async move {
        let _active = worker.node.control.activity().ok_or(WAIT)?;
        let gate = worker.gate.clone();
        let result = tokio::task::spawn_blocking(move || {
            let (previous, client) = gate.access.lock().unwrap().begin(&sid, &new)?;
            let result = panel::change_key(&previous, &new);
            gate.access
                .lock()
                .unwrap()
                .finish(client, result.is_ok().then_some(new.as_str()));
            result
        })
        .await
        .unwrap_or(Err(WAIT));
        worker
            .node
            .ops
            .record("登录 · 更换访问密钥".into(), result.is_ok());
        worker.gate.flush(&worker.node.records.access).await;
        result
    });
    match task.await.unwrap_or(Err(WAIT)) {
        Ok(()) => (
            [(header::SET_COOKIE, app.gate.cookie("", 0))],
            Redirect::to("/login"),
        )
            .into_response(),
        Err(reason) => failure(&app, reason),
    }
}

fn account_form(account: Option<&account::Account>) -> Markup {
    let enabled = account.is_some();
    html! {
        @if let Some(a)=account{
            p{"已启用 · " (&a.username) " · 密钥网页登录已关闭"}
        }@else{
            p{"当前使用访问密钥。请先将密钥离线保存，再设置唯一的面板管理员账号。"}
        }
        p.warn{"保存后所有浏览器退出，只能用新账号密码登录。原密钥和依赖它的脚本无法再登录。旧版程序无法读取新格式，请先备份并保留服务器控制台。"}
        p.muted{"仅修改本机面板登录，不改变系统用户、管理权限或节点配对。只读档位也可管理自己的登录凭据。"}
        form method="post" action="/system/access/account"{
            label{"用户名 · 3–32 位英文字母、数字或 . _ -"
                input name="username" autocomplete="username" required minlength="3" maxlength="32" value=(account.map_or("",|a|&a.username));}
            label{(if enabled{"当前密码"}else{"当前访问密钥"})
                input type="password" required autocomplete="current-password" name="current";}
            label{"新密码 · 至少 15 个字符，最多 256 字节，建议使用密码管理器"
                input type="password" required autocomplete="new-password" name="password" minlength="15";}
            label{"再次输入新密码"
                input type="password" required autocomplete="new-password" name="repeat" minlength="15";}
            @if account.is_none_or(|a|a.recovery.is_some()){
                p{"保留原密钥时，仅可停服后在服务器执行 --recover-login 恢复。若怀疑泄露，请撤销。"}
                label{input type="checkbox" name="revoke" value="yes";" 永久撤销原密钥的离线恢复资格（需自行保管备份）"}
            }@else{
                p{"原密钥恢复已撤销，请妥善保管新密码和私密备份。"}
            }
            div.buttons.os-actions{
                button.primary{(if enabled{"修改账号密码并退出全部会话"}else{"启用账号密码并退出全部会话"})}
                a.control href="/system/access"{"取消"}
            }
        }
    }
}
