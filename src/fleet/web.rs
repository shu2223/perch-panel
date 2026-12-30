//! Management pages share the API's target checks, activity barrier and audit.
use super::{
    api::{Op, process},
    *,
};
use crate::{fleet_demo::NAV, navigation, ui};
use axum::{
    Extension,
    extract::{Query, State as WebState},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::post,
};
use maud::{Html, html};

mod remote;
mod updates;
pub(crate) use updates::notice;
tokio::task_local! {pub(crate) static SELECTED:(String,String);}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/fleet/action",
            post(action).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .merge(remote::routes())
        .route(
            "/fleet/updates",
            get(updates::show)
                .post(updates::submit)
                .layer(DefaultBodyLimit::max(32768)),
        )
        .route("/fleet", get(index))
        .route("/fleet/servers", get(index))
        .route("/fleet/alerts", get(index))
        .route("/fleet/jobs", get(index))
        .route("/fleet/settings", get(index))
}

fn page(i: usize, content: Html) -> Response {
    let (url, title, _) = NAV[i];
    ui::shell(
        false,
        "fleet",
        title,
        None,
        navigation::menu(NAV, url),
        content,
    )
    .into_response()
}
fn error(e: impl std::fmt::Display) -> Response {
    let mut res = page(
        0,
        html! {h1{"请复查群集状态"}div.warn{(e.to_string())}
        p{"先确认目标主机、连接和任务结果，再决定是否重试。"}
        div.buttons{a.control href="/fleet/jobs"{"任务记录"}a.control href="/fleet"{"返回群集"}}},
    );
    *res.status_mut() = StatusCode::BAD_REQUEST;
    res
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn key(id: &str) -> String {
    id.replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}
fn host(n: &Value) -> String {
    if n["center"] == true {
        "/?local=1".into()
    } else {
        format!("/nodes/{}/", key(text(n, "id")))
    }
}
fn metrics(info: &Value, live: bool) -> Html {
    let ratio = |a: &str, b: &str| {
        info[a]
            .as_f64()
            .zip(info[b].as_f64())
            .filter(|(_, t)| *t > 0.)
            .map(|(u, t)| 100. * u / t)
    };
    html! {@for value in [info["cpu"].as_f64(),ratio("mem_used","mem_total"),ratio("disk_used","disk_total")] {
        span.fleet-metric{@if live && info["ready"]==true && let Some(v)=value{(ui::blocks(v,9)) b{(format!("{v:.1}%"))}}@else{"—"}}
    }}
}
fn roster(nodes: &[&Value], query: &str) -> Html {
    let q = query.trim().to_lowercase();
    let matches = nodes
        .iter()
        .filter(|n| {
            let status = if n["online"] == true {
                "在线"
            } else {
                "离线"
            };
            let role = if n["center"] == true {
                "管理中心"
            } else {
                "Agent"
            };
            format!(
                "{} {role} {status} {} {} {}",
                text(n, "name"),
                text(&n["info"], "os"),
                text(n, "group"),
                tags(n)
            )
            .to_lowercase()
            .contains(&q)
        })
        .collect::<Vec<_>>();
    html! {
        div.fleet-section{
            div.node-line.node-head{span{"服务器"}span{"连接"}span{"CPU"}span{"内存"}span{"系统盘"}span{}}
            @for &&n in &matches {
                @let name=text(n,"name");
                @let status=if n["online"]==true{"在线"}else{"离线"};
                @let role=if n["center"]==true{"管理中心"}else{"Agent"};
                @let os=text(&n["info"],"os");
                @let group=text(n,"group");

                    a.node-line href=(host(n)){
                        div{strong{(name)}@if n["center"]==true{span.role-tag{(role)}}small{(os) @if !group.is_empty(){" · "(group)}" "(tags(n))}}
                        span class=(if n["online"]==true{"online"}else{"lost"}){(status)}
                        (metrics(&n["info"],n["online"]==true))(ui::icon("right"))
                    }
            }
            @if matches.is_empty(){p.muted{"没有匹配的服务器。"}}
        }
    }
}
fn tags(n: &Value) -> String {
    rows(&n["tags"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}
fn alerts(nodes: &[&Value]) -> Html {
    html! {
        @for &n in nodes {
            @if n["online"]!=true{
                a.item href=(host(n)){b{(text(n,"name"))}span.lost{"Agent 失联 · 检查连接"}}
            }@else if n["info"]["failed_services"]==true{
                a.item href=(if n["center"]==true{"/system/services?state=failed".into()}else{format!("{}system/services?state=failed",host(n))}){b{(text(n,"name"))}span.lost{"系统服务失败 · 查看服务"}}
            }
        }
        @let unknown=nodes.iter().filter(|n|n["online"]==true && !n["info"]["failed_services"].is_boolean()).count();
        @if unknown>0{p.muted{(unknown)" 台在线主机尚无有效服务检查结果。"}}
        @if nodes.iter().all(|n|n["online"]==true && n["info"]["failed_services"]!=true){p{"当前没有已报告的离线或服务失败。"}}
    }
}
type Params = HashMap<String, String>;
async fn index(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    uri: axum::http::Uri,
    Query(params): Query<Params>,
) -> Response {
    render(&app, &f, uri.path(), &params)
        .await
        .unwrap_or_else(error)
}
async fn render(app: &App, f: &Fleet, path: &str, params: &Params) -> Result<Response> {
    let data = process(app, &f.0, Op::List).await?;
    let all = rows(&data["nodes"]);
    let nodes = all
        .iter()
        .filter(|n| n["pending"] != true)
        .collect::<Vec<_>>();
    let online = nodes.iter().filter(|n| n["online"] == true).count();
    let failed = nodes
        .iter()
        .filter(|n| n["online"] == true && n["info"]["failed_services"] == true)
        .count();
    let i = NAV
        .iter()
        .position(|item| item.0 == path)
        .context("未知入口")?;
    let q = params.get("q").map_or("", String::as_str);
    let body = match i {
        0 => html! {
            (updates::notice(&nodes))
            div.fleet-stats{
                @for (label,n,url) in [("已接入",nodes.len(),"/fleet/servers"),("在线",online,"/fleet/servers?q=%E5%9C%A8%E7%BA%BF"),("离线",nodes.len()-online,"/fleet/servers?q=%E7%A6%BB%E7%BA%BF"),("服务异常主机",failed,"/fleet/alerts")]{
                    a href=(url){span{(label)}b{(n)}}
                }
            }
            div.row{h2{"服务器状态"}a.control href="/fleet/servers"{"接入与管理"}}
            (roster(&nodes,""))
            h2{"需要处理"}(alerts(&nodes))
        },
        1 => {
            html! {form.os-filter method="get"{input name="q" value=(q) placeholder="主机名、分组、标签或状态";button.control{"查找"}}(roster(&nodes,q))(enrollment(all))}
        }
        2 => {
            html! {p{"失联不代表业务已中断。请通过服务商控制台核对网络和 Agent 进程，重连后复查任务。"}(alerts(&nodes))}
        }
        3 => jobs(app, f, &nodes).await?,
        _ => settings(app, f, &data, &nodes).await?,
    };
    Ok(page(
        i,
        html! {
            div.row.title{h1{(NAV[i].1)}a.control href=(path){(ui::icon("refresh"))"刷新"}}
            @if all.len()>nodes.len(){a.item href="/fleet/servers#pending"{(all.len()-nodes.len())" 台待核对公钥"}}
            (body)
        },
    ))
}

fn levels(current: &str) -> Html {
    html! {select name="level" aria-label="授权上限"{
        @for (key,label) in [("read","只读"),("standard","标准"),("full","完全管理")]{
            option value=(key) selected[current==key]{(label)}
        }
    }}
}
fn grant(n: &Value) -> &'static str {
    if n["online"] != true {
        return "未知";
    }
    match text(n, "level") {
        "read" => "只读",
        "standard" => "标准",
        "full" => "完全管理",
        _ => "未知",
    }
}
fn confirm(note: &str) -> Html {
    html! {label.tick{input type="checkbox" required name="confirm" value="yes";(note)}}
}
fn enrollment(all: &[Value]) -> Html {
    html! {
        section.panel.live-panel id="pending"{
            h2{"核对接入申请"}
            @if !all.iter().any(|n|n["pending"]==true){p.muted{"暂无待审批主机。安装 Agent 后刷新此页。"}}
            @for n in all.iter().filter(|n|n["pending"]==true){
                form.stack method="post" action="/fleet/action"{
                    strong{(text(n,"name"))" · "(text(n,"policy"))}
                    code{(text(n,"id"))}
                    input type="hidden" name="id" value=(text(n,"id"));
                    (confirm("已通过独立渠道核对目标和完整公钥"))
                    div.buttons{button.primary name="op" value="approve"{"批准接入"} button.control name="op" value="revoke"{"拒绝接入"}}
                }
            }
        }
        section.panel.live-panel{
            h2{"接入服务器"}
            p{"先用只读查看状态。标准允许配置已授权业务，完全管理还允许进程控制、系统维护和永久删除备份。实际权限取中心与主机本地授权的交集。"}
            form.stack id="invite" method="post" action="/fleet/action"{
                label{"主机名称" input name="name" required maxlength="128" placeholder="例如 东京应用服务器";}
                label{"授权上限"(levels("read"))}
                button.primary name="op" value="invite"{"生成一次性邀请"}
            }
        }
        section.panel.live-panel{
            h2{"Agent 权限与接入"}
            p{"降低权限只影响后续操作。撤销会断开管理连接，保留远端业务，恢复接入需重新配对。"}
            @for n in all.iter().filter(|n|n["pending"]!=true && n["center"]!=true){
                form.stack method="post" action="/fleet/action"{
                    strong{(text(n,"name"))" · 当前 "(grant(n))}code{(text(n,"id"))}
                    input type="hidden" name="id" value=(text(n,"id"));
                    label{"中心上限"(levels(text(n,"policy")))}
                    (confirm("已核对主机和本次变更的影响"))
                    div.buttons{button.control name="op" value="policy"{"保存上限"}button.control name="op" value="revoke"{"撤销接入"}}
                }
            }
        }
    }
}
async fn action(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    axum::Form(input): axum::Form<Vec<(String, String)>>,
) -> Response {
    submit(app, f, input).await.unwrap_or_else(error)
}
async fn submit(app: App, f: Fleet, input: Vec<(String, String)>) -> Result<Response> {
    let field = |key: &str| {
        input
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    };
    let command = field("op");
    let id = field("id").to_owned();
    let level = || serde_json::from_value(json!(field("level")));
    ensure!(
        matches!(command, "invite" | "lookup") || field("confirm") == "yes",
        "请核对操作影响并确认"
    );
    let ids: Vec<_> = input
        .iter()
        .filter(|(k, _)| k == "ids")
        .map(|(_, v)| v.clone())
        .collect();
    let stop_on_error = field("stop") == "yes";
    let op = match command {
        "lookup" => {
            let job = field("job");
            let target_exists = {
                let db = f.0.lock().unwrap();
                db.state
                    .directory
                    .receipts
                    .iter()
                    .any(|r| r["target"] == id && r["job"] == job)
            };
            ensure!(target_exists, "回执已过期或与所选主机不符");
            Op::Batch {
                ids: vec![id],
                call: Some(Call::get(&format!("/@result/{job}"))),
                calls: Default::default(),
                confirm: false,
                stop_on_error: true,
            }
        }
        "label" => Op::Label {
            ids,
            group: field("group").trim().into(),
            tags: field("tags")
                .split([',', '，'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        "batch" => {
            let spec = field("calls").trim();
            let (call, calls) = if spec.is_empty() {
                (Some(Call::get(field("path"))), BTreeMap::new())
            } else {
                (
                    None,
                    serde_json::from_str(spec)
                        .context("逐机请求需要以完整主机公钥为键的 JSON 对象")?,
                )
            };
            Op::Batch {
                ids,
                call,
                calls,
                confirm: true,
                stop_on_error,
            }
        }
        "retention" => Op::Retention {
            days: field("days").parse()?,
            mib: field("mib").parse()?,
        },
        "standby" => Op::Standby {
            id: Some(id),
            expected: None,
        },
        "cancel" => Op::Standby {
            id: None,
            expected: Some(id),
        },
        "migrate" => Op::Migrate { id, confirm: true },
        "invite" => Op::Invite {
            name: field("name").trim().into(),
            level: level()?,
        },
        "approve" => Op::Approve { id },
        "revoke" => Op::Revoke { id },
        "policy" => Op::Policy {
            id,
            level: level()?,
        },
        _ => bail!("不支持的操作"),
    };
    let res = api::handle(WebState(app), Extension(f), axum::Json(op)).await;
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 40 * 1024 * 1024).await?;
    if !status.is_success() {
        let detail = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        bail!(
            "{}",
            detail["error"]
                .as_str()
                .unwrap_or(&String::from_utf8_lossy(&bytes))
        )
    }
    let v: Value = serde_json::from_slice(&bytes)?;
    if matches!(command, "batch" | "lookup") {
        return Ok(page(
            3,
            html! {
                h1{"逐台核对结果"}
                p{"收到响应不代表业务成功。先核对主机状态和任务记录，结果未知时不要重复提交。"}
                @for row in rows(&v["outcomes"]){
                    @let r=&row["result"];
                    section.panel.live-panel{
                        h2{(stage(text(r,"stage")))" · HTTP "(r["status"].as_u64().map_or_else(||"—".into(),|v|v.to_string()))}
                        code{(text(row,"id"))}
                        @if r.get("response_status").is_some(){
                            p{"原任务响应码 "(r["response_status"].as_u64().map_or_else(||"未知，请核对实际状态".into(),|code|code.to_string()))}
                            code{(text(r,"operation"))}
                        }
                        @if !r["error"].is_null(){p.warn{(text(r,"error"))}}
                        @if r["truncated"]==true {p{"响应过大，正文已省略。"}}
                        @if let Some(body)=r["body64"].as_str() && let Ok(bytes)=B64.decode(body){
                            details{summary{"查看响应文本"}pre{(String::from_utf8_lossy(&bytes[..bytes.len().min(32768)]))}}
                        }
                    }
                }
                a.control href="/fleet/jobs"{"返回任务记录"}
            },
        ));
    }
    if command == "migrate" {
        return Ok(page(
            4,
            html! {h1{"旧中心已交权"}p{"请前往新中心登录，复查新任期、各主机连接与任务回执。"}code{(text(&v,"leader"))}},
        ));
    }
    if matches!(command, "retention" | "standby" | "cancel") {
        return Ok(Redirect::to("/fleet/settings").into_response());
    }
    if command == "label" {
        return Ok(Redirect::to("/fleet/jobs").into_response());
    }
    if command == "invite" {
        return Ok(page(
            1,
            html! {
                h1{"接入 "(field("name"))}
                div.warn{"邀请含密钥，仅可使用一次，10 分钟有效。请私密传递，使用后清空剪贴板，切勿放进命令行参数。"}
                section.panel.live-panel{
                    h2{"在目标服务器上安装 Agent"}
                    p{"用独立普通用户运行随包安装器，按提示粘贴下方整行内容。默认只读，需要更高权限时在目标机单独授权。"}
                    pre{"python3 fleet-install.py agent --level "(field("level"))}
                    textarea readonly rows="6" aria-label="一次性邀请"{(v.to_string())}
                    p{"保留安装器返回的完整公钥，返回服务器列表逐字核对后再批准。"}
                    a.control href="/fleet/servers#pending"{"核对接入申请"}
                }
            },
        ));
    }
    Ok(Redirect::to("/fleet/servers").into_response())
}

fn stage(s: &str) -> &str {
    match s {
        "unknown" => "结果未知",
        "rejected" => "已拒绝或失败",
        "review" => "需复核",
        "skipped" => "已跳过",
        "submitted" => "任务已提交",
        "staged" => "更新包已暂存",
        "connected" => "已重连并验证版本序号",
        "response" => "已收到响应",
        _ => s,
    }
}

async fn jobs(app: &App, f: &Fleet, nodes: &[&Value]) -> Result<Html> {
    let receipts = process(app, &f.0, Op::Receipts).await?;
    let events = process(app, &f.0, Op::Audit).await?;
    Ok(html! {
        section.panel.live-panel{
            h2{"批量任务"}
            p{"逐台执行，最多选择 128 台。离线主机不排队，后续失败不会撤销已完成的操作。管理中心本机请从主机概览单独操作。"}
            form.stack method="post" action="/fleet/action" id="batch"{
                @for &n in nodes.iter().filter(|n|n["center"]!=true){
                    label.tick{input type="checkbox" name="ids" value=(text(n,"id"));
                        span{strong{(text(n,"name"))} " · "(text(n,"group"))" "(tags(n))" · "(grant(n))
                            @if n["online"]!=true{" · 离线"}br;small{(text(n,"id"))}}
                    }
                }
                @if nodes.len()==1{a.more href="/fleet/servers"{"先接入一台 Agent"}}
                label{"读取主机信息" select name="path"{
                    @for (url,label) in [("/system","系统信息"),("/system/services","系统服务"),("/system/network","网络"),("/docker","Docker"),("/notifications","消息通知")]{
                        option value=(url){(label)}
                    }
                }}
                details{summary{"高级 · 逐台指定请求"}p{"填写后覆盖上方读取选项。用完整主机公钥对应各自的 path 和 form。先在目标机预览，逐台核对最新 revision 或 stamp。"}
                    textarea rows="5" name="calls" aria-label="逐台请求 JSON" placeholder=r#"{"主机公钥":{"path":"/system"}}"#{}
                }
                label.tick{input type="checkbox" name="stop" value="yes" checked;"失败、未知或需复核时暂停后续主机"}
                div.warn{"逐机表单可立即写入。批量升级请使用更新中心。请先备份并核对版本、平台和恢复条件。"}
                (confirm("已核对所选主机、权限、参数及影响"))
                div.buttons{button.primary name="op" value="batch"{"执行任务"}a.control href="/fleet/updates"{"打开更新中心"}}
                details{summary{"设置分组和标签"}
                    p{"替换所有选中主机的分组与标签。留空会清除原值。"}
                    label{"分组" input name="group" maxlength="128";}label{"标签，用逗号分隔" input name="tags";}
                    button.control name="op" value="label"{"保存分组与标签"}
                }
            }
        }
        section.panel.live-panel{
            h2{"最近回执"}
            p{"响应码仅表示主机返回的结果。异步任务要进入原主机复查。超时后按任务编号核对，避免重复写入。"}
            @if rows(&receipts).is_empty(){p.muted{"还没有群集任务。"}}
            @for r in rows(&receipts){
                @let n=nodes.iter().find(|n|n["id"]==r["target"]);
                div.live-row{
                    @if let Some(n)=n{
                        a.more href=(host(n)){(text(n,"name"))}
                        @if !text(r,"job").is_empty(){
                            form method="post" action="/fleet/action"{
                                input type="hidden" name="id" value=(text(n,"id"));
                                input type="hidden" name="job" value=(text(r,"job"));
                                button.control name="op" value="lookup"{"复查原任务"}
                            }
                        }
                        @if n["center"]!=true && text(r,"location").starts_with("/docker/jobs/") && let Some(url)=remote::scoped(host(n).trim_end_matches('/'),text(r,"location")){
                            a.more href=(url){"查看部署"}
                        }
                    }@else{"已移除主机"}
                    strong{(stage(text(r,"stage")))}
                    @if r["status"]!=0{"HTTP "(r["status"])}
                    span{(ui::date(r["ts"].as_u64().unwrap_or(0)))}
                    details{summary{"回执详情"}pre{(r.to_string())}}
                }
            }
        }
        details.panel.live-panel{summary{"中心审计 · 最近 200 条"}@for e in rows(&events){pre{(e.to_string())}}}
    })
}
async fn settings(app: &App, f: &Fleet, data: &Value, nodes: &[&Value]) -> Result<Html> {
    let stats = process(app, &f.0, Op::Storage).await?;
    Ok(html! {
        section.panel.live-panel{
            h2{"本机管理 · 任期 "(data["epoch"])}
            code{(text(data,"leader"))}
            p{"管理中心也是受管主机。停机或重启将中断整个群集的管理入口，先确认服务商控制台可用。"}
            div.buttons{
                a.control href="/?local=1"{"本机概览"}a.control href="/system/access"{"登录与安全"}
                a.control href="/system/panel"{"面板管理"}a.control href="/fleet/servers"{"接入服务器"}
            }
        }
        section.panel.live-panel{
            h2{"监控记录"}
            p{"当前占用 "(ui::size(stats["used"].as_u64().unwrap_or(0)))" · 待同步 "(stats["pending"])" · 已丢弃 "(stats["dropped"])}
            p{"默认保留 7 天、256 MiB。历史越长越便于对照周期变化。容量优先限制实际可保留的记录，降低限额可能立即清除旧样本，无法撤销。"}
            form.stack id="retention" method="post" action="/fleet/action"{
                label{"保留天数" input type="number" required min="1" max="3650" name="days" value=(stats["days"]);}
                label{"容量上限（MiB）" input type="number" required min="4" max="1048576" name="mib" value=(stats["limit"].as_u64().unwrap_or(0)/1048576);}
                (confirm("已核对记录清理范围"))
                button.control name="op" value="retention"{"保存监控设置"}
            }
        }
        section.panel.live-panel{
            h2{"备用中心与管理权交接"}
            p{"备用机需要完全管理、本地恢复凭据和可用的接入地址。仅在授权且可信的主机上启用。同步状态不能证明公网可达或零数据损失。"}
            @if !data["retiring"].is_null(){p.warn{"原备用机正在退出，等待确认后再更换。"}}
            div.warn{"移交会使当前入口退出、取消未使用的邀请。先检查新入口和救援方式。所有主机需在线、空闲并已确认新地址，移交后到新中心重新登录复查。"}
            @for &n in nodes.iter().filter(|n|n["center"]!=true){
                @let standby=data["standby"]==n["id"];
                form.stack method="post" action="/fleet/action"{
                    strong{(text(n,"name"))" · "(if standby{"当前备用"}else if n["candidate"]==true{"可候选"}else{"未满足候选条件"})}
                    code{(text(n,"id"))}
                    p{(if n["following"]==true{"已确认备用地址"}else{"未确认备用地址"}) @if standby{(if n["synchronized"]==true{" · 已同步"}else{" · 尚未同步"})}}
                    input type="hidden" name="id" value=(text(n,"id"));
                    @if standby || (n["candidate"]==true && data["standby"].is_null()){
                        (confirm("已核对目标、接入地址和中断影响"))
                        div.buttons{
                            @if standby{
                                button.control name="op" value="cancel"{"取消备用"}
                                @if n["synchronized"]==true{button.primary name="op" value="migrate"{"移交管理权"}}
                            }@else{button.control name="op" value="standby"{"设为备用"}}
                        }
                    }
                }
            }
        }
        section.panel.live-panel{
            h2{"紧急恢复"}
            div.warn{"必须先在服务商控制台关闭并隔离旧中心。无法确认隔离时禁止接管，否则两个中心可能同时下发任务。"}
            p{"确认备用机已同步后，在备用机执行 systemctl --user stop perch-fleet。使用原服务账户和环境运行 perch-panel --fleet-takeover-fenced，通过标准输入提供恢复凭据。仅在成功后执行 systemctl --user start perch-fleet，再核对新任期、主机与任务。"}
            p{"保持旧中心隔离，在旧机停止服务后运行 perch-panel --fleet-follow，使用其本地恢复凭据降级，再恢复连接。没有旧机凭据时保持隔离，通过全新身份重新接入。不要在网页中输入恢复凭据。"}
        }
    })
}
