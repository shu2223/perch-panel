//! Only panel-created templates are eligible for replacement or volume reattachment.
use super::*;
use crate::model::Installation;

const CHANGED: &str = "容器、模板或数据卷已改变，请重新核对当前配置。";
const NO_VERSION: &str = "找不到可回退的上一个容器。请检查保留的版本是否已移除。";
const RETAINED: &str = "已保留数据卷与现场容器。请先检查 Docker 状态和日志。";

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/docker/c/{id}/app/{op}", get(confirm_app).post(execute))
        .route("/docker/c/{id}/remove", get(confirm_removal).post(remove))
        .route(
            "/docker/volumes/{name}/restore",
            get(restore_form).post(restore),
        )
}
pub(super) fn reserved(s: &Service) -> bool {
    s.installed.as_ref().is_some_and(|i| s.name != i.original)
}
fn slot(id: &str) -> String {
    format!("perch-prev-{}", id.chars().take(16).collect::<String>())
}
fn from_installation(info: &Installation, panel: u16) -> Option<Plan> {
    let template = APPS.iter().find(|t| t.image == info.image)?;
    if template.path.is_some() != info.volume.is_some() {
        return None;
    }
    let config = Config {
        cpu: info.limits.cpu,
        memory: info.limits.memory,
        name: info.original.clone(),
        port: info.port,
        confirm: None,
    };
    let mut plan = template.plan(&config, panel).ok()?;
    if plan.name != info.original {
        return None;
    }
    plan.volume = info.volume.clone();
    Some(plan)
}
pub(super) fn managed(s: &Service, panel: u16) -> Option<Plan> {
    if s.project.is_some() || s.id.len() != 64 || !s.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let info = s.installed.as_ref()?;
    let plan = from_installation(info, panel)?;
    if s.volume_names != plan.volume.iter().cloned().collect::<Vec<_>>() {
        return None;
    }
    if s.state == "running"
        && s.ports != [format!("127.0.0.1:{} → {}/tcp", plan.port, plan.internal)]
    {
        return None;
    }
    Some(plan)
}
fn eligible(s: &Service) -> bool {
    // Keep P3.1 identity destruction behind the node-specific confirmation and fleet grant.
    s.name != crate::vpn::NAME
        && s.project.is_none()
        && matches!(s.state.as_str(), "created" | "exited")
}
fn reusable(snap: &Snapshot, name: &str, panel: u16) -> Option<Plan> {
    let data = snap.saved.iter().find(|v| v.name == name)?;
    let plan = from_installation(&data.app, panel)?;
    if plan.volume.as_deref() != Some(name)
        || snap
            .services
            .iter()
            .any(|s| s.volume_names.iter().any(|n| n == name))
    {
        return None;
    }
    Some(plan)
}
pub(super) fn volume_link(snap: &Snapshot, name: &str, panel: u16) -> Markup {
    html! {
        @if reusable(snap,name,panel).is_some(){
            a.control href=(format!("/docker/volumes/{}/restore",crate::ops::encode(name))){"用此卷重装"}
        }@else if let Some(s)=snap.services.iter().find(|s|s.volume_names.iter().any(|v|v==name)){
            a.more.volume-ref href=(service_url(s)){(&s.name)(icon("right"))}
        }
    }
}
pub(super) fn controls(s: &Service, panel: u16) -> Markup {
    let url = service_url(s);
    html! {
        @if let Some(plan)=managed(s,panel){
            @if reserved(s){
                p.muted{"为 "(plan.name)" 保留的容器。可在当前应用内回退。移除后无法再切换到这个版本。"}
            }@else{
                p.muted{"由 Perch 部署 · "(plan.image)" · 本机端口 "(plan.port)}
            }
        }
        div.buttons.os-actions{
            @if s.name==crate::vpn::NAME {
                a.control href=(crate::vpn::PATH){"管理 P3.1 节点"}
            }
            @if managed(s,panel).is_some()&&s.state=="running"&&!reserved(s){
                a.control href=(format!("{url}/app/check")){"检查访问"}
                a.control href=(format!("{url}/resources")){"调整资源"}
                a.control href=(format!("{url}/app/update")){"更新应用"}
                @if s.installed.as_ref().is_some_and(|i|i.previous.is_some()){
                    a.control href=(format!("{url}/app/rollback")){"回退版本"}
                }
            }
            @if !reserved(s) && managed(s,panel).is_some_and(|plan|plan.volume.is_some()){
                a.control href=(format!("{url}/backup")){"备份数据卷"}
            }
            @if eligible(s){
                a.control.stop href=(format!("{url}/remove")){"移除容器"}
            }
        }
    }
}
async fn restore_form(State(app): State<App>, Path(name): Path<String>) -> Response {
    let snap = match app.snapshot().await {
        Ok(s) => s,
        Err(msg) => return error(&app, &msg),
    };
    let Some(plan) = reusable(&snap, &name, app.port) else {
        return error(&app, CHANGED);
    };
    render(
        &app,
        "用原卷重装",
        html! {
            section.panel.narrow{
                h1{"用原卷重装 "(&plan.name)}
                dl{(pair("应用镜像",plan.image))(pair("原数据卷",&name))(pair("挂载位置",plan.data_path.unwrap_or_default()))(limits::summary(plan.limits))}
                p.warn{"重装会拉取当前模板镜像。新版本可能迁移原数据，操作前请先独立备份。"}
                form.stack method="post"{
                    label{"本机端口" input type="number" name="port" min="1024" max="65535" value=(plan.port) required;}
                    div.buttons{a.control href="/docker?tab=volumes"{"取消"}button.primary name="confirm" value="yes"{"已备份，确认重装"}}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Restore {
    port: u16,
    confirm: String,
}
async fn restore(
    State(app): State<App>,
    Path(name): Path<String>,
    Form(form): Form<Restore>,
) -> Response {
    if form.confirm != "yes" || form.port < 1024 || form.port == app.port {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let snap = match app.snapshot().await {
        Ok(s) => s,
        Err(msg) => return error(&app, &msg),
    };
    let Some(mut plan) = reusable(&snap, &name, app.port) else {
        return error(&app, CHANGED);
    };
    plan.port = form.port;
    if let Err(msg) = limits::capacity(&app, plan.limits) {
        return error(&app, msg);
    }
    submit(&app, plan)
}
async fn confirm_removal(State(app): State<App>, Path(id): Path<String>) -> Response {
    let s = match app.find(&id).await {
        Ok(s) if eligible(&s) => s,
        _ => return error(&app, "只允许移除已经停止且不属于 Compose 的容器。"),
    };
    render(
        &app,
        "移除容器",
        html! {
            section.panel.narrow{
                h1{"移除 "(&s.name)"？"}
                p.warn{"将永久删除此容器的可写层和日志。挂载的数据卷和镜像会保留。"}
                @if reserved(&s){p{"移除此版本后将无法再回退到它。"}}
                dl{(pair("镜像",&s.image))(pair("保留挂载",lines(&s.mounts)))}
                form.stack method="post"{
                    label{"输入完整容器名确认" input required name="name" autocomplete="off";}
                    div.buttons{a.control href=(service_url(&s)){"取消"}button.control.stop name="confirm" value="yes"{"确认移除并保留卷"}}
                }
            }
        },
    )
}
#[derive(Deserialize)]
struct Removal {
    name: String,
    confirm: String,
}
async fn remove(
    State(app): State<App>,
    Path(id): Path<String>,
    Form(form): Form<Removal>,
) -> Response {
    if form.confirm != "yes" || form.name.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(_guard) = app.node.writes.try_lock() else {
        return error(&app, "另一项容器操作正在执行，请稍后重试。");
    };
    let s = match app.find(&id).await {
        Ok(s) if s.name == form.name && eligible(&s) => s,
        _ => return error(&app, "容器名不匹配，或当前状态不允许移除。"),
    };
    let removed = if let Some(sim) = &app.node.simulation {
        sim.lock().unwrap().remove(&id)
    } else {
        match Engine::connect().await {
            Ok(e) => e.remove_stopped(&id).await,
            Err(msg) => Err(msg),
        }
    };
    app.node.ops.record(
        format!("Docker · 移除并保留卷 · {}", s.name),
        removed.is_ok(),
    );
    match removed {
        Ok(()) => Redirect::to(if s.volume_names.is_empty() {
            "/docker"
        } else {
            "/docker?tab=volumes"
        })
        .into_response(),
        Err(msg) => error(&app, &msg),
    }
}
fn previous<'a>(
    snap: &'a Snapshot,
    current: &Service,
    plan: &Plan,
    panel: u16,
) -> Option<&'a Service> {
    let id = current.installed.as_ref()?.previous.as_ref()?;
    let old = snap
        .services
        .iter()
        .find(|s| &s.id == id && s.name == slot(id) && s.state == "exited")?;
    let prev = managed(old, panel)?;
    (prev.image == plan.image
        && prev.name == plan.name
        && plan.port == prev.port
        && plan.volume == prev.volume)
        .then_some(old)
}
fn label(op: &str) -> Option<&'static str> {
    match op {
        "update" => Some("更新应用"),
        "rollback" => Some("回退版本"),
        _ => None,
    }
}
async fn confirm_app(State(app): State<App>, Path((id, op)): Path<(String, String)>) -> Response {
    let s = &match app.find(&id).await {
        Ok(s) if s.state == "running" && !reserved(&s) => s,
        Ok(_) => return error(&app, CHANGED),
        Err(msg) => return error(&app, &msg),
    };
    let Some(plan) = managed(s, app.port) else {
        return error(&app, CHANGED);
    };
    if op == "check" {
        let code = if app.demo() {
            Some(200)
        } else {
            crate::ops::http_status(plan.port).await
        };
        return render(
            &app,
            "检查访问",
            html! {
                section.panel.narrow{
                    h1{(&s.name)" · 检查访问"}
                    @if let Some(n)=code{p.status.caution[!(200..400).contains(&n)]{i{}"HTTP "(n)}}@else{p.warn{"未收到有效 HTTP 响应。"}}
                    p.muted{"仅检查本机 127.0.0.1:"(plan.port)" 的根路径，不跟随重定向。公网访问和首次配置需另行确认。"}
                    div.buttons{a.control href=(service_url(s)){"返回容器"}a.control href=(format!("{}?tab=logs",service_url(s))){"运行日志"}}
                }
            },
        );
    }
    let Some(title) = label(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut snap = Snapshot::default();
    if op == "rollback"
        && let Some(old) = s.installed.as_ref().and_then(|i| i.previous.as_deref())
    {
        match app.find(old).await {
            Ok(row) => snap.services.push(row),
            Err(msg) => return error(&app, &msg),
        }
    }
    let backup = previous(&snap, s, &plan, app.port);
    if op == "rollback" && backup.is_none() {
        return error(&app, NO_VERSION);
    }
    render(
        &app,
        title,
        html! {
            section.panel.narrow{
                h1{(title)" · "(&s.name)}
                dl{
                    (pair("模板镜像",plan.image))
                    (pair("当前镜像 ID",&s.image_id))
                    @if op=="rollback" && let Some(old)=backup{(pair("恢复镜像 ID",&old.image_id))}
                    (pair("本机端口",plan.port))
                    @if op=="rollback" && let Some(old)=backup.and_then(|s|s.installed.as_ref()){
                        (limits::changes(plan.limits,old.limits))
                    }@else{(limits::summary(plan.limits))}
                    @if let Some(v)=&plan.volume{(pair("继续使用的数据卷",v))}
                }
                p.muted{
                    @if op=="update"{"先拉取模板对应的镜像。镜像无变化时不重启。重建仅使用模板设置和原数据卷，不复制容器内的临时修改。"}
                    @else{"恢复上一次保留的容器。当前容器将保留为已停止的版本。"}
                }
                p.warn{"切换会中断服务，本机 HTTP 检查失败时会尝试恢复原容器。切换容器不会回滚卷内数据，请先备份并核对数据格式兼容性。"}
                form.stack method="post"{
                    input type="hidden" name="name" value=(&s.name);
                    @if op=="update"{
                        label.tick{input type="checkbox" name="rebuild" value="yes";"镜像相同也按模板重建"}
                    }
                    label.tick{input type="checkbox" name="ack" value="yes" required;"已核对数据备份与切换风险"}
                    div.buttons{a.control href=(service_url(s)){"取消"}button.primary name="confirm" value="yes"{"确认"(title)}}
                }
            }
        },
    )
}

#[derive(Deserialize)]
struct Choice {
    confirm: String,
    ack: String,
    name: String,
    rebuild: Option<String>,
}

async fn execute(
    State(app): State<App>,
    Path((id, op)): Path<(String, String)>,
    Form(choice): Form<Choice>,
) -> Response {
    let Some(title) = label(&op) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if choice.confirm != "yes" || choice.ack != "yes" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let s = match app.find(&id).await {
        Ok(s) if s.name == choice.name && s.state == "running" && !reserved(&s) => s,
        _ => return error(&app, CHANGED),
    };
    let Some(plan) = managed(&s, app.port) else {
        return error(&app, CHANGED);
    };
    let worker = app.clone();
    jobs::start(&app, title, s.name.clone(), move |job| async move {
        job.attach(&id);
        let action = if op == "rollback" {
            Switch::Rollback
        } else {
            Switch::Update {
                rebuild: choice.rebuild.as_deref() == Some("yes"),
            }
        };
        switch(&worker, &job, &s, &plan, action).await
    })
}
fn check_source(snap: &Snapshot, source: &Service, plan: &Plan, panel: u16) -> Result<(), String> {
    let current = snap
        .services
        .iter()
        .find(|s| s.id == source.id)
        .ok_or(CHANGED)?;
    if current.state != "running"
        || current.name != plan.name
        || current.image_id != source.image_id
        || current.installed != source.installed
        || managed(current, panel).is_none()
    {
        return Err(CHANGED.into());
    }
    if let Some(volume) = &plan.volume {
        let shared = snap
            .services
            .iter()
            .filter(|s| s.id != source.id && s.volume_names.contains(volume));
        if !snap
            .saved
            .iter()
            .any(|v| v.name == *volume && v.app.image == plan.image && v.app.original == plan.name)
            || shared.into_iter().any(|s| !reserved(s) || !eligible(s))
        {
            return Err("数据卷不符合模板或正在被其他容器使用，已取消切换。".into());
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Switch {
    Update { rebuild: bool },
    Rollback,
    Resize(ResourceLimits),
}

pub(super) async fn switch(
    app: &App,
    job: &Job,
    source: &Service,
    plan: &Plan,
    action: Switch,
) -> Result<String, String> {
    let resize = if let Switch::Resize(limits) = action {
        if limits == plan.limits || !crate::engine::valid_image_id(&source.image_id) {
            return Err(CHANGED.into());
        }
        limits::capacity(app, limits)?;
        job.step("调整资源，沿用当前镜像，不拉取新版本");
        Some(limits)
    } else {
        None
    };
    let back = action == Switch::Rollback;
    job.step("检查模板、端口与挂载");
    if let Some(sim) = &app.node.simulation {
        let mut sim = sim.lock().unwrap();
        let snap = sim.snapshot();
        check_source(&snap, source, plan, app.port)?;
        let next = if back {
            Some(
                previous(&snap, source, plan, app.port)
                    .ok_or(NO_VERSION)?
                    .id
                    .clone(),
            )
        } else {
            None
        };
        let id = sim.replace(&source.id, &slot(&source.id), next, resize)?;
        job.attach(&id);
        return Ok("模拟切换已完成，原容器已保留，本机 HTTP 200。".into());
    }
    let engine = Engine::connect().await?;
    engine
        .verify_instance(&source.id, plan, Some(&source.image_id))
        .await?;
    engine.verify_limits(&source.id, plan).await?;
    let digest = match action {
        Switch::Rollback => None,
        Switch::Resize(_) => Some(source.image_id.clone()),
        Switch::Update { .. } => {
            engine.pull(plan, job).await?;
            Some(engine.digest(plan).await?)
        }
    };
    let _guard = app.node.writes.lock().await;
    let prior = if back {
        source
            .installed
            .as_ref()
            .and_then(|i| i.previous.as_deref())
    } else {
        None
    };
    let snap = engine.replacement_snapshot(&source.id, prior, plan).await?;
    check_source(&snap, source, plan, app.port)?;
    if matches!(action, Switch::Update { rebuild: false })
        && digest.as_ref() == Some(&source.image_id)
    {
        job.step("本地镜像与运行版本一致");
        return Ok("镜像没有变化。原容器继续运行，未执行重建。".into());
    }
    let mut target = plan.clone();
    let (candidate, staging, image) = if back {
        let prev = previous(&snap, source, plan, app.port).ok_or(NO_VERSION)?;
        job.step("核对保留的上一个版本");
        target = managed(prev, app.port).ok_or(NO_VERSION)?;
        (prev.id.clone(), prev.name.clone(), prev.image_id.clone())
    } else {
        if let Some(limits) = resize {
            target.limits = limits;
        }
        let image = digest.ok_or(CHANGED)?;
        job.step("创建待切换容器，原应用继续运行");
        let tmp = format!("perch-stage-{:016x}", rand::random::<u64>());
        let id = engine
            .create(&target, &tmp, Some(&source.id), Some(&image))
            .await?;
        (id, tmp, image)
    };
    let refreshed = engine
        .replacement_snapshot(&source.id, Some(&candidate), plan)
        .await?;
    check_source(&refreshed, source, plan, app.port)?;
    if !refreshed
        .services
        .iter()
        .any(|s| s.id == candidate && s.name == staging && s.image_id == image && eligible(s))
    {
        return Err(CHANGED.into());
    }
    engine
        .verify_instance(&candidate, &target, Some(&image))
        .await?;
    engine.verify_limits(&candidate, &target).await?;
    engine.verify_limits(&source.id, plan).await?;
    job.step("停止原容器并保留版本");
    let swap = async {
        engine.act(&source.id, Action::Stop).await?;
        engine.rename(&source.id, &slot(&source.id)).await?;
        engine.rename(&candidate, &source.name).await?;
        job.attach(&candidate);
        job.step("启动目标版本");
        engine.act(&candidate, Action::Start).await?;
        job.step("复查本机 HTTP 入口");
        engine.verify_limits(&candidate, &target).await?;
        ready(&engine, &candidate, &target)
            .await
            .ok_or_else(|| "目标版本的访问检查未通过。".to_owned())
    }
    .await;
    match swap {
        Ok(code) => Ok(format!(
            "切换完成，本机 HTTP {code}。原容器已停止并保留，挂载数据未回滚。"
        )),
        Err(cause) => {
            job.step("尝试恢复切换前的容器");
            match restore_original(&engine, source, &candidate, &staging, plan).await {
                Ok(code) => {
                    job.attach(&source.id);
                    Err(format!(
                        "{cause} 已恢复原容器，本机 HTTP {code}。数据卷未回滚，请检查应用数据。"
                    ))
                }
                Err(_) => Err(format!("{cause} 未能确认原容器已恢复。{RETAINED}")),
            }
        }
    }
}
async fn restore_original(
    engine: &Engine,
    source: &Service,
    candidate: &str,
    staging: &str,
    plan: &Plan,
) -> Result<u16, String> {
    let services = engine.by_ids(&source.id, Some(candidate)).await?;
    let old = services.iter().find(|s| s.id == source.id).ok_or(CHANGED)?;
    let next = services.iter().find(|s| s.id == candidate).ok_or(CHANGED)?;
    if old.name != source.name && old.name != slot(&source.id) {
        return Err(CHANGED.into());
    }
    if next.name != staging && next.name != source.name {
        return Err(CHANGED.into());
    }
    if matches!(next.state.as_str(), "running" | "restarting") {
        engine.act(candidate, Action::Stop).await?
    } else if !eligible(next) {
        return Err(CHANGED.into());
    }
    if next.name == source.name {
        engine.rename(candidate, staging).await?
    }
    if old.name != source.name {
        engine.rename(&source.id, &source.name).await?
    }
    if old.state != "running" {
        engine.act(&source.id, Action::Start).await?
    }
    ready(engine, &source.id, plan)
        .await
        .ok_or_else(|| CHANGED.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_volume_users_including_stopped_ones_block_replacement() {
        let mut demo = crate::demo::Demo::default();
        let config = Config {
            name: "reader".into(),
            port: 8321,
            ..Default::default()
        };
        let template = APPS.iter().find(|a| a.slug == "freshrss").unwrap();
        let original = demo.deploy(&template.plan(&config, 8787).unwrap()).unwrap();
        let mut snap = demo.snapshot();
        let source = snap
            .services
            .iter()
            .find(|s| s.id == original)
            .unwrap()
            .clone();
        let plan = managed(&source, 8787).unwrap();
        assert!(check_source(&snap, &source, &plan, 8787).is_ok());
        let mut extra = Service {
            id: "a".repeat(64),
            name: "external".into(),
            state: "exited".into(),
            volume_names: source.volume_names.clone(),
            ..Default::default()
        };
        snap.services.push(extra.clone());
        assert!(check_source(&snap, &source, &plan, 8787).is_err());
        extra.state = "running".into();
        *snap.services.last_mut().unwrap() = extra;
        assert!(check_source(&snap, &source, &plan, 8787).is_err());
        snap.services.pop();
        snap.services
            .iter_mut()
            .find(|s| s.id == original)
            .unwrap()
            .image_id = "changed".into();
        assert!(check_source(&snap, &source, &plan, 8787).is_err());
    }
}
