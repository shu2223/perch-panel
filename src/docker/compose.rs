//! Manage containers created by Compose. Never execute a user supplied YAML file.
mod preview;
use super::*;
use std::collections::BTreeMap;

const STALE: &str = "项目成员或状态发生变化。请返回项目页重新核对。";
const UNSUPPORTED: &str =
    "项目缺少服务标签、存在依赖循环或包含不支持的容器状态。仍可逐个查看容器。";
const PARTIAL: &str = "部分操作未能确认，其他容器可能已经改变状态。请打开项目列表核对。";

pub(super) fn routes() -> Router<App> {
    Router::new()
        .merge(preview::routes())
        .route("/docker/compose/{name}", get(project))
        .route(
            "/docker/compose/{name}/{op}",
            get(confirm_group).post(submit_group),
        )
}
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn groups(data: &Snapshot) -> BTreeMap<&str, Vec<&Service>> {
    let mut all: BTreeMap<&str, Vec<&Service>> = BTreeMap::new();
    for s in &data.services {
        if let Some(name) = s.project.as_deref().filter(|s| valid(s)) {
            all.entry(name).or_default().push(s)
        }
    }
    all
}
pub(super) fn index(data: &Snapshot) -> Markup {
    let all = groups(data);
    html! {
        @if all.is_empty(){p.muted{"还没有检测到 Compose 项目。"}}
        @for (name,items) in all{
            a.item href=(format!("/docker/compose/{name}")){
                div.emblem{(icon("box"))}
                div.appname{b{(name)}small{(items.iter().filter(|s|s.state=="running").count())" / "(items.len())" 个容器运行中"}}
                (icon("right"))
            }
        }
    }
}
pub(super) fn count(data: &Snapshot) -> usize {
    groups(data).len()
}

fn members(snap: &Snapshot, name: &str) -> Result<Vec<Service>, String> {
    let mut items = groups(snap)
        .remove(name)
        .ok_or("未找到这个 Compose 项目。")?
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}
fn stamp(items: &[Service]) -> String {
    items
        .iter()
        .map(|s| format!("{}/{}", s.id, s.state))
        .collect::<Vec<_>>()
        .join(",")
}
fn order(items: &[Service], action: Action) -> Result<Vec<&Service>, String> {
    if items.len() > 32 {
        return Err("单次批量操作最多支持 32 个容器。".into());
    }
    if items.iter().any(|s| {
        s.compose_service.as_deref().is_none_or(str::is_empty)
            || s.one_off
            || !matches!(s.state.as_str(), "running" | "exited" | "created")
            || s.id.len() != 64
            || !s.id.bytes().all(|c| c.is_ascii_hexdigit())
    }) {
        return Err(UNSUPPORTED.into());
    }
    let mut ordered = Vec::new();
    let mut pending: Vec<_> = items.iter().collect();
    while !pending.is_empty() {
        let i = pending
            .iter()
            .position(|s| {
                !pending.iter().any(|other| {
                    other
                        .compose_service
                        .as_ref()
                        .is_some_and(|n| s.depends_on.contains(n))
                })
            })
            .ok_or(UNSUPPORTED)?;
        ordered.push(pending.remove(i));
    }
    if action == Action::Stop {
        ordered.reverse()
    }
    ordered.retain(|s| (s.state == "running") == (action == Action::Stop));
    Ok(ordered)
}
// Read only this project on navigation. Compare uses a separate fresh global
// snapshot so unrelated containers sharing the same volumes are still visible.
async fn read_project(app: &App, name: &str) -> Result<Vec<Service>, String> {
    if !valid(name) {
        return Err("项目名称无效。".into());
    }
    let data = if app.demo() {
        app.snapshot().await?
    } else {
        Engine::connect().await?.compose_project(name).await?
    };
    members(&data, name)
}
async fn project(State(app): State<App>, Path(name): Path<String>) -> Response {
    let items = match read_project(&app, &name).await {
        Ok(items) => items,
        Err(msg) => return error(&app, &msg),
    };
    render(
        &app,
        "Compose 项目",
        html! {
            (start_link())
            div.row.title{h1{(&name)}a.control href="/docker?tab=compose"{(icon("list"))"全部项目"}}
            section.panel.os-panel{
                div.row.os-head{
                    h2{"Compose 项目"}
                    div.buttons{
                        a.control href=(format!("/docker/compose/{name}/compare")){(icon("list"))"核对配置"}
                        @for (op,action,label) in [("start",Action::Start,"启动项目"),("stop",Action::Stop,"停止项目")]{
                            @if order(&items,action).is_ok_and(|list|!list.is_empty()){
                                a.control href=(format!("/docker/compose/{name}/{op}")){(label)}
                            }
                        }
                    }
                }
                p.muted{"根据本机 Docker 标签分组。只操作已有容器，不改动 Compose 文件、镜像、网络或数据卷。"}
                @if let Err(msg)=order(&items,Action::Start){p.warn{(msg)}}
                @for s in &items{
                    a.item href=(service_url(s)){
                        div.appname{
                            b{(&s.name)}
                            small{(s.compose_service.as_deref().unwrap_or("未标记服务"))" · "(&s.image)
                                @if !s.depends_on.is_empty(){" · 依赖 "(s.depends_on.join("、"))}
                            }
                        }
                        (badge(s))(icon("right"))
                    }
                }
            }
        },
    )
}
fn operation(op: &str) -> Option<(Action, &'static str)> {
    match op {
        "start" => Some((Action::Start, "启动项目")),
        "stop" => Some((Action::Stop, "停止项目")),
        _ => None,
    }
}
async fn confirm_group(
    State(app): State<App>,
    Path((name, op)): Path<(String, String)>,
) -> Response {
    let Some((action, label)) = operation(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let items = match app.snapshot().await.and_then(|s| members(&s, &name)) {
        Ok(items) => items,
        Err(msg) => return error(&app, &msg),
    };
    let list = match order(&items, action) {
        Ok(items) if !items.is_empty() => items,
        Ok(_) => return error(&app, "当前无需操作。"),
        Err(msg) => return error(&app, &msg),
    };
    render(
        &app,
        label,
        html! {
            section.panel.narrow{
                h1{(label)" "(&name)"？"}
                p.muted{"按已有依赖标签排序。只检查容器状态，不等待依赖应用就绪。中途失败将停止后续操作。"}
                @if action==Action::Stop{p.warn{"停止项目会中断这些服务。请先确认没有未保存的工作。"}}
                ol{@for s in &list{li.appname{(&s.name)}}}
                form.buttons method="post"{
                    input type="hidden" name="stamp" value=(stamp(&items));
                    a.control href=(format!("/docker/compose/{name}")){"取消"}
                    button.primary name="confirm" value="yes"{"确认"(label)}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Batch {
    confirm: String,
    stamp: String,
}
async fn submit_group(
    State(app): State<App>,
    Path((name, op)): Path<(String, String)>,
    Form(form): Form<Batch>,
) -> Response {
    let Some((action, label)) = operation(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if form.confirm != "yes" || !valid(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let worker = app.clone();
    jobs::start(&app, label, name.clone(), move |job| async move {
        job.project(&name);
        let _guard = worker.node.writes.lock().await;
        let items = members(&worker.snapshot().await?, &name)?;
        if stamp(&items) != form.stamp {
            return Err(STALE.into());
        }
        let selected = order(&items, action)?;
        if selected.is_empty() {
            return Err(STALE.into());
        }
        job.step("已核对项目成员与依赖顺序");
        let engine = if worker.demo() {
            None
        } else {
            Some(Engine::connect().await?)
        };
        for s in &selected {
            job.attach(&s.id);
            if let Some(sim) = &worker.node.simulation {
                sim.lock().unwrap().act(&s.id, action)?;
            } else if let Some(engine) = &engine {
                engine
                    .act(&s.id, action)
                    .await
                    .map_err(|e| format!("{} 操作未确认。{e} {PARTIAL}", s.name))?;
            }
            let op = if action == Action::Start {
                "启动"
            } else {
                "停止"
            };
            job.step(format!("已{op} {}", s.name));
        }
        let after = members(&worker.snapshot().await?, &name)?;
        if selected.iter().any(|s| {
            !after.iter().any(|a| {
                s.id == a.id
                    && a.state
                        == if action == Action::Start {
                            "running"
                        } else {
                            "exited"
                        }
            })
        }) {
            return Err(PARTIAL.into());
        }
        Ok(format!(
            "已核对 {} 个容器的状态。请在 Compose 项目中继续检查服务。",
            selected.len()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn group_uses_dependency_order_and_reverses_shutdown() {
        let mut items = members(&crate::demo::Demo::default().snapshot(), "blog").unwrap();
        items.reverse();
        let stop = order(&items, Action::Stop).unwrap();
        assert_eq!(stop[0].name, "blog-web-1");
        let before = stamp(&items);
        for i in &mut items {
            i.state = "exited".into()
        }
        assert_ne!(before, stamp(&items));
        assert_eq!(order(&items, Action::Start).unwrap()[0].name, "blog-db-1");
        items
            .iter_mut()
            .find(|s| s.name == "blog-db-1")
            .unwrap()
            .depends_on
            .push("web".into());
        assert!(order(&items, Action::Start).is_err());
        assert!(!valid("../project"));
    }
}
