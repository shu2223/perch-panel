use super::*;
use rollout::Plan;
use update::feed::{self, VERSION};

const PATH: &str = "/fleet/updates";

fn supervisor(status: &Value, version: &str, online: bool) -> Html {
    html! {
        @if !online {small{"离线 · 监督程序版本待核实"}}
        @else if status.is_null() {small{"未启用更新监督"}}
        @else if let Some(v) = status["supervisor"].as_str() {
            @if status["compatibility"] == true {
                small.warn{"兼容启动 · 内层监督程序 "(v)" · 旧入口仍在运行，尚未完成迁移。请核对服务归属和安装目录权限。"}
            } @else if v == version {
                small{"监督程序 "(v)" · 版本一致"}
            } @else {
                small.warn{"监督程序 "(v)" · 版本不一致，请复查服务和更新记录"}
            }
        } @else {small{"旧版未报告监督程序版本，更新后复查"}}
    }
}

pub(crate) fn notice(nodes: &[&Value]) -> Html {
    let catalog = feed::cached().ok();
    let count = nodes
        .iter()
        .filter(|n| {
            n["center"] != true
                && n["online"] == true
                && catalog.as_ref().is_some_and(|c| {
                    n["info"]["version"]
                        .as_str()
                        .and_then(|v| feed::number(v).ok())
                        .is_some_and(|v| Some(v) < feed::number(&c.version).ok())
                })
        })
        .count();
    let newer = catalog.filter(|c| feed::number(&c.version).ok() > feed::number(VERSION).ok());
    html! {a.item href=(PATH){b{"更新中心"}span{
        @if let Some(c)=newer{"发现稳定版 "(c.version)" · 查看更新"}@else if count>0{(count)" 台在线 Agent 版本较旧 →"}@else{"管理中心与 Agent →"}
    }}}
}
fn identity(data: &Value) -> Html {
    html! {
        input type="hidden" name="leader" value=(text(data,"leader"));
        input type="hidden" name="epoch" value=(data["epoch"].as_u64().unwrap());
    }
}
fn hours() -> Html {
    html! {label{"每日时间（UTC）" select name="hour"{
        @for hour in 0..24{option value=(hour){(format!("{hour:02}:00"))}}
    }}}
}
fn render(data: &Value) -> Result<Html> {
    let nodes = rows(&data["nodes"]);
    let center = nodes
        .iter()
        .find(|n| n["center"] == true)
        .context("找不到管理中心")?;
    let agents = nodes
        .iter()
        .filter(|n| n["pending"] != true && n["center"] != true)
        .collect::<Vec<_>>();
    let cat = feed::cached();
    let auto = feed::get("auto")?.as_deref() != Some("off");
    let busy = rollout::lock().is_err();
    let status = update::status();
    let schedule = rollout::schedule()?;
    let history = feed::events()?;
    let enabled = agents
        .iter()
        .filter(|n| cat.as_ref().is_ok_and(|c| rollout::eligible(n, c).is_ok()))
        .collect::<Vec<_>>();
    Ok(html! {
        div.updates{
            div.row.title{h1{"更新中心"}a.control href=(PATH){(ui::icon("refresh"))"刷新状态"}}
            @if busy || status["trial"].as_i64().is_some_and(|t|t!=0){meta http-equiv="refresh" content="5";p.warn{"正在检查或更新，5 秒后刷新。中心重启时连接会中断，请稍后重新登录核对版本。"}}
            @if status["result"]=="rolled_back"{div.warn{"上次切换未通过检查，已恢复原程序。请检查服务日志和备份后再试。"}}
            @if status["trial"].as_i64().is_some_and(|v|v!=0){div.warn{"试运行中，请等待启动检查结果。"}}
            div.row{
                h2{"稳定版"}
                form method="post"{input type="hidden" name="op" value="check";button.control disabled[busy]{"检查更新"}}
            }
            p.muted{(if env::var_os("PERCH_FLEET_RELEASES").is_some(){"本地签名目录"}else{"官方 GitHub Releases"})
             " · 上次检查 " @if feed::checked()>0{(ui::date(feed::checked()))}@else{"尚未检查"}}
            @match &cat{
                Ok(c)=>{
                    div.row{b{"最新版本 "(c.version)}span.online{"签名已验证"}}
                    p.release-notes{(c.notes)}
                    details{summary{"平台、大小与 SHA-256"}
                        @for (key,r) in &c.releases{p{(key)" · "(r.bytes)" 字节"}code{(&r.sha256)}}
                    }
                }
                Err(e)=>{p.warn{(e.to_string())}}
            }
            h2{"管理中心"}
            div.row{b{(text(center,"name"))" · "(VERSION)}span{(update::platform())}}
            (supervisor(&status, VERSION, true))
            p{"手动和定时安装会在所选主机上同步切换监督程序与主程序。首次迁移可能额外重启一次服务。"}
            p.warn{"重启会暂时中断所有主机的管理入口，之后需重新登录。保留 SSH 或服务商救援入口。自动备份管理配置和身份，启动失败尝试恢复原程序。不会还原业务数据。"}
            @if let Ok(c)=&cat{
                @match rollout::eligible(center,c){
                    Ok(_)=>{form.stack method="post"{
                        (identity(data))
                        input type="hidden" name="ids" value=(text(center,"id"));
                        input type="hidden" name="stamp" value=(&c.stamp);
                        (confirm("已核对更新说明、备份和备用入口，允许重启管理中心"))
                        div.buttons{button.primary name="op" value="center" disabled[busy]{"更新至 "(c.version)}}
                    }}
                    Err(e)=>{p{(e.to_string())}}
                }
            }
            @if let Some(previous)=update::previous(){
                details{summary{"回退管理中心程序"}
                    form.stack method="post"{
                        (identity(data))
                        input type="hidden" name="ids" value=(text(center,"id"));
                        input type="hidden" name="previous" value=(previous);
                        p{"目标为 "(if previous==0{"初始安装版".into()}else{format!("上一版 · 序号 {previous}")})"。监督程序和主程序一起回退，定时更新会关闭。旧版可能不显示监督程序版本。"}
                        (confirm("已核对旧版兼容当前数据，允许管理中断"))
                        button.control name="op" value="rollback" disabled[busy]{"回退并重启"}
                    }
                }
            }
            h2{"受管 Agent · "(agents.len())}
            @if agents.is_empty(){p.muted{"尚未接入其他主机。"}}
            @else{
                p{"每批选择 1–128 台。每台重启后核对重连和运行版本，失败或超时即暂停。离线主机不会在上线后自动补执行。"}
                form.stack method="post"{
                    (identity(data))
                    @if let Ok(c)=&cat{input type="hidden" name="stamp" value=(&c.stamp);}
                    @for &n in &agents{
                        @let state=match &cat{Ok(c)=>rollout::eligible(n,c).map(|_|"可更新".to_owned()).unwrap_or_else(|e|e.to_string()),Err(_)=>if n["online"]==true{"等待检查".into()}else{"离线".into()}};
                        label.update-host{
                            input type="checkbox" name="ids" value=(text(n,"id")) disabled[state!="可更新" || busy];
                            span{b{(text(n,"name"))}small{(text(&n["info"],"platform"))" · "(grant(n))" · "(text(n,"id").chars().take(10).collect::<String>())}
                                (supervisor(&n["info"]["update"],text(&n["info"],"version"),n["online"]==true))}
                            span{(text(&n["info"],"version"))}span{(state)}
                        }
                    }
                    @if !enabled.is_empty(){
                        (confirm("已核对目标、备份与维护窗口，允许所选 Agent 逐台重启"))
                        div.buttons{button.primary name="op" value="agents" disabled[busy]{"更新所选"}}
                    }
                }
                @if !enabled.is_empty() && enabled.len()<=128{
                    form.stack method="post"{
                        (identity(data))
                        @if let Ok(c)=&cat{input type="hidden" name="stamp" value=(&c.stamp);}
                        @for n in &enabled{input type="hidden" name="ids" value=(text(n,"id"));}
                        (confirm("允许全部标为「可更新」的 Agent 逐台重启，已核对备份"))
                        div.buttons{button.control name="op" value="agents" disabled[busy]{"更新全部可用 Agent · "(enabled.len())}}
                    }
                }
            }
            h2{"更新策略"}
            form method="post"{
                div.row{span{(if auto{"每 6 小时自动检查，仅提醒"}else{"仅手动检查"})}
                button.control name="op" value=(if auto{"off"}else{"on"}) disabled[busy]{(if auto{"关闭自动检查"}else{"开启自动检查"})}}
            }
            @if let Some(s)=schedule{
                p{"每日 "(format!("{:02}:00 UTC",s.hour))" · "
                  @for id in &s.ids{(nodes.iter().find(|n|n["id"]==*id).map_or("已移除",|n|text(n,"name")))" "}
                  @if data["epoch"]!=s.epoch{" · 任期已变，计划已失效"}}
                form method="post"{button.control name="op" value="cancel" disabled[busy]{"关闭定时安装"}}
            }@else{p.muted{"定时安装已关闭"}}
            details{summary{"设置定时自动安装"}
                p.warn{"每天指定的 UTC 小时内检查并安装最新稳定版，即使常规检查已关闭。只能保留一个计划，保存会替换原计划。中心和 Agent 须分开安排。失败会暂停批次。"}
                @for local in [true,false]{
                    @if local || !agents.is_empty(){
                        form.stack method="post"{
                            (identity(data))
                            @if local{input type="hidden" name="ids" value=(text(center,"id"));b{"管理中心"}}
                            @else{
                                @for &n in &agents{label.tick{input type="checkbox" name="ids" value=(text(n,"id")) disabled[n["online"]!=true||n["level"]!="full"];"Agent · "(text(n,"name"))}}
                            }
                            (hours()) (confirm("允许定时自动下载、安装和重启，已核对权限与恢复条件"))
                            div.buttons{button.control name="op" value=(if local{"schedule-center"}else{"schedule-agents"}) disabled[busy]{"保存计划"}}
                        }
                    }
                }
            }
            h2{"更新历史"}
            @if history.is_empty(){p.muted{"暂无更新记录。"}}
            @for (t,msg) in history{div.update-event{small{(ui::date(t))}span{(msg)}}}
            p.muted{"显示最近 30 条。中断后请复查目标版本、服务和连接状态。排查可使用 journalctl --user -u perch-fleet -n 60。"}
        }
    })
}
pub(super) async fn show(WebState(app): WebState<App>, Extension(f): Extension<Fleet>) -> Response {
    process(&app, &f.0, Op::List)
        .await
        .and_then(|data| render(&data))
        .map(|body| page(5, body))
        .unwrap_or_else(error)
}
pub(super) async fn submit(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    axum::Form(input): axum::Form<Vec<(String, String)>>,
) -> Response {
    match apply(app, f, input).await {
        Ok(()) => Redirect::to(PATH).into_response(),
        Err(e) => {
            let mut res = page(
                5,
                html! {h1{"更新中心"}div.warn{(e.to_string())}a.control href=(PATH){"复查状态"}},
            );
            *res.status_mut() = StatusCode::BAD_REQUEST;
            res
        }
    }
}
async fn apply(app: App, f: Fleet, input: Vec<(String, String)>) -> Result<()> {
    let guard = rollout::lock()?;
    let field = |key: &str| {
        input
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    };
    let op = field("op");
    match op {
        "check" => {
            feed::check().await?;
            return Ok(());
        }
        "on" | "off" => return feed::put("auto", op),
        "cancel" => return feed::put("schedule", ""),
        _ => ensure!(field("confirm") == "yes", "请确认操作影响"),
    }
    let plan = Plan {
        ids: input
            .iter()
            .filter(|(k, _)| k == "ids")
            .map(|(_, v)| v.clone())
            .collect(),
        center: matches!(op, "center" | "schedule-center" | "rollback"),
        epoch: field("epoch").parse().context("请刷新中心任期")?,
        leader: field("leader").to_owned(),
        hour: if op.starts_with("schedule-") {
            field("hour").parse()?
        } else {
            0
        },
    };
    plan.validate(&f.0.lock().unwrap())?;
    ensure!(
        update::status()["trial"].as_i64().is_none_or(|v| v == 0),
        "试运行未完成"
    );
    match op {
        "schedule-agents" | "schedule-center" => {
            feed::key()?;
            let data = process(&app, &f.0, Op::List).await?;
            for id in &plan.ids {
                let n = rows(&data["nodes"])
                    .iter()
                    .find(|n| n["id"] == *id)
                    .context("目标已变化")?;
                ensure!(
                    if plan.center {
                        update::status()["trial"] == 0
                    } else {
                        n["online"] == true
                            && n["level"] == "full"
                            && n["info"]["update"]["publisher"] == digest(&B64.encode(feed::key()?))
                    },
                    "请核对在线状态、更新监督、发布公钥和完全管理权限"
                );
            }
            feed::put("schedule", &serde_json::to_string(&plan)?)?;
            feed::record("已启用定时安装")?;
        }
        "rollback" => {
            let n = field("previous").parse()?;
            ensure!(update::previous() == Some(n), "目标已改变");
            feed::record("已请求回退管理中心程序")?;
            rollout::start(f, app, plan, None, guard, Some(n), false);
        }
        "agents" | "center" => {
            let cat = feed::cached()?;
            ensure!(field("stamp") == cat.stamp, "版本或清单已变化，请刷新核对");
            rollout::preflight(&f, &app, &plan, &cat).await?;
            feed::record(&format!(
                "已确认更新 {} 台 · 目标 {}",
                plan.ids.len(),
                cat.version
            ))?;
            rollout::start(f, app, plan, Some(cat), guard, None, false);
        }
        _ => bail!("未知操作"),
    }
    Ok(())
}
