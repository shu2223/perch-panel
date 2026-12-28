//! Offline volume copies for known templates. A restore never targets an existing container.
mod bundle;
mod transfer;
mod views;
use super::*;
use crate::{
    engine::{LocalImage, Platform},
    files::volume::{self, Blob},
};
use axum::http::header;
use bundle::{Manifest, Tree};

const STALE: &str =
    "请检查应用是否仍处于停止状态、原数据卷是否匹配，以及是否有其他容器在使用此卷。";
const FAILED: &str = "归档处理未完成，请核对备份和存储空间。";
const MISMATCH: &str = "本地模板镜像与备份版本不同，已取消恢复。请先准备相同版本的镜像。";
const CHANGED: &str = "备份记录已有变化，请重新打开卷备份页面。";
const WRONG_PLATFORM: &str =
    "来源与目标镜像平台不一致。请在相同平台的主机上恢复，镜像 ID 相同也可能包含多个平台。";
const UNCONFIRMED: &str = "旧版副本未记录来源平台。请预览恢复，独立核对来源与目标平台后再确认。";
impl Manifest {
    fn check_target(&self, image: &LocalImage) -> Result<(), &'static str> {
        if image.id != self.image_id {
            return Err(MISMATCH);
        }
        if self.platform.is_some_and(|p| p != image.platform) {
            return Err(WRONG_PLATFORM);
        }
        if !image.platform.native() {
            return Err("目标镜像与本机平台不匹配，请使用对应架构的镜像。");
        }
        Ok(())
    }
}

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/docker/c/{id}/backup", get(preview).post(backup))
        .route("/docker/backups", get(index))
        .merge(transfer::routes())
        .route("/docker/backups/{file}/download", get(download))
        .route(
            "/docker/backups/{file}/restore",
            axum::routing::post(restore),
        )
        .route("/docker/backups/{file}/delete", axum::routing::post(delete))
}
fn template(kind: &str) -> Option<&'static Template> {
    let slug = match kind {
        "fresh" => "freshrss",
        "kuma" => "uptime-kuma",
        _ => return None,
    };
    APPS.iter().find(|t| t.slug == slug)
}
fn kind(plan: &Plan) -> Result<&'static str, &'static str> {
    match plan.data_path {
        Some("/var/www/FreshRSS/data") => Ok("fresh"),
        Some("/app/data") => Ok("kuma"),
        _ => Err(STALE),
    }
}
fn url(file: &str, op: &str) -> String {
    format!("/docker/backups/{}/{op}", crate::ops::encode(file))
}
fn failure(app: &App, msg: &str) -> Response {
    let mut r = render(
        app,
        "卷备份",
        html! {section.panel.narrow{
            h1{"操作未完成"}p.warn{(msg)}a.control href="/docker/backups"{(icon("back"))"返回卷备份"}
        }},
    );
    *r.status_mut() = StatusCode::BAD_REQUEST;
    r
}

fn source<'a>(
    snapshot: &'a Snapshot,
    id: &str,
    panel: u16,
    created: bool,
) -> Result<(&'a Service, Plan), &'static str> {
    let service = snapshot.services.iter().find(|s| s.id == id).ok_or(STALE)?;
    let plan = lifecycle::managed(service, panel).ok_or(STALE)?;
    let volume = plan.volume.as_ref().ok_or(STALE)?;
    if service.name != plan.name
        || service.state != if created { "created" } else { "exited" }
        || !snapshot
            .saved
            .iter()
            .any(|s| s.name == *volume && s.app.image == plan.image && s.app.original == plan.name)
        || snapshot.services.iter().any(|other| {
            other.id != id
                && other.volume_names.contains(volume)
                && (created || !matches!(other.state.as_str(), "created" | "exited"))
        })
    {
        return Err(STALE);
    }
    Ok((service, plan))
}
async fn index(State(app): State<App>) -> Response {
    let views = views::list(&app, volume::list(&app).await);
    render(&app, "应用卷备份", views)
}
async fn preview(State(app): State<App>, Path(id): Path<String>) -> Response {
    let snap = match app.snapshot().await {
        Ok(d) => d,
        Err(msg) => return error(&app, &msg),
    };
    let Some(s) = snap.services.iter().find(|s| s.id == id) else {
        return failure(&app, STALE);
    };
    if s.state == "running" {
        return render(&app, "备份数据卷", views::stop(s));
    }
    let Ok((s, plan)) = source(&snap, &id, app.port, false) else {
        return failure(&app, STALE);
    };
    match volume::list(&app).await {
        Ok(rows) if rows.len() < 16 => render(&app, "备份数据卷", views::preview(s, &plan)),
        Ok(_) => failure(&app, "卷备份库已满，请先清理旧副本。"),
        Err(msg) => failure(&app, msg),
    }
}
#[derive(Deserialize)]
struct Backup {
    volume: String,
    confirm: String,
}
async fn backup(
    State(app): State<App>,
    Path(id): Path<String>,
    Form(data): Form<Backup>,
) -> Response {
    let snap = match app.snapshot().await {
        Ok(d) => d,
        Err(msg) => return error(&app, &msg),
    };
    let Ok((s, plan)) = source(&snap, &id, app.port, false) else {
        return failure(&app, STALE);
    };
    if data.confirm != "yes" || plan.volume.as_ref() != Some(&data.volume) {
        return failure(&app, STALE);
    }
    let worker = app.clone();
    jobs::start(&app, "备份卷", s.name.clone(), move |job| async move {
        run_backup(worker, id, plan, &job).await
    })
}
async fn run_backup(app: App, id: String, plan: Plan, job: &Job) -> Result<String, String> {
    let _guard = app.node.writes.lock().await;
    job.attach(&id);
    job.step("核对原应用、停止状态和卷引用");
    let snap = app.snapshot().await?;
    let (s, verified) = source(&snap, &id, app.port, false)?;
    if verified.volume != plan.volume || verified.image != plan.image || verified.name != plan.name
    {
        return Err(STALE.into());
    }
    let kind = kind(&plan)?;
    let (raw, platform) = if app.demo() {
        (Tree::example()?, Platform::Amd64)
    } else {
        let engine = Engine::connect().await?;
        engine.verify_template(&id, &plan).await?;
        let platform = engine.container_platform(&id, &s.image_id).await?;
        job.step("从停止的容器读取已核对的数据卷");
        let data = engine
            .read_volume(&id, plan.data_path.ok_or(STALE)?)
            .await?;
        let snap = engine.snapshot().await?;
        let (after, checked) = source(&snap, &id, app.port, false)?;
        if checked.volume != plan.volume || after.image_id != s.image_id {
            return Err(STALE.into());
        }
        (data, platform)
    };
    let manifest = Manifest {
        version: 2,
        name: s.name.clone(),
        kind: kind.into(),
        image_id: s.image_id.clone(),
        platform: Some(platform),
    };
    job.step("检查每个归档条目并生成独立副本");
    let (payload, count) = tokio::task::spawn_blocking(move || {
        let tree = Tree::from_docker(&raw)?;
        let data = tree.encode(Some(&manifest))?;
        Ok::<_, &'static str>((data, tree.count()))
    })
    .await
    .map_err(|_| FAILED)??;
    job.step("保存到私有备份库并回读 SHA-256");
    let record = volume::save(&app, kind, plan.name, payload).await?;
    Ok(format!(
        "已备份 {count} 项，共 {}。原应用仍处于停止状态，需要继续使用时请手动启动。",
        crate::ui::size(record.bytes)
    ))
}
async fn download(State(app): State<App>, Path(file): Path<String>) -> Response {
    let record = match volume::load(&app, file).await {
        Ok(r) => r,
        Err(msg) => return failure(&app, msg),
    };
    let name = format!("attachment; filename=\"{}\"", record.name);
    match volume::read(&app, record).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, name.as_str()),
            ],
            bytes,
        )
            .into_response(),
        Err(msg) => failure(&app, msg),
    }
}

#[derive(Deserialize)]
struct Delete {
    stamp: String,
    verify: Option<String>,
    confirm: Option<String>,
}
async fn delete(
    State(app): State<App>,
    Path(file): Path<String>,
    Form(data): Form<Delete>,
) -> Response {
    let r = match volume::load(&app, file).await {
        Ok(r) if r.stamp == data.stamp => r,
        _ => return failure(&app, CHANGED),
    };
    if data.confirm.as_deref() != Some("yes") {
        return render(&app, "清理卷备份", views::delete(&r));
    }
    if data.verify.as_deref() != Some(&r.hash[..8]) {
        return failure(&app, "校验码不匹配，未清理副本。");
    }
    let out = volume::remove(&app, r).await;
    app.node
        .ops
        .record("Docker · 清理卷备份".into(), out.is_ok());
    match out {
        Ok(()) => Redirect::to("/docker/backups").into_response(),
        Err(msg) => failure(&app, msg),
    }
}
#[derive(Deserialize)]
struct Target {
    #[serde(default)]
    cpu: u16,
    #[serde(default)]
    memory: u16,
    stamp: String,
    name: String,
    port: u16,
    legacy: Option<String>,
    confirm: Option<String>,
}
async fn restore(
    State(app): State<App>,
    Path(file): Path<String>,
    Form(data): Form<Target>,
) -> Response {
    let r = match volume::load(&app, file).await {
        Ok(r) if r.stamp == data.stamp => r,
        _ => return failure(&app, CHANGED),
    };
    let Some(t) = template(&r.kind) else {
        return failure(&app, CHANGED);
    };
    let plan = match t.plan(
        &Config {
            name: data.name,
            port: data.port,
            cpu: data.cpu,
            memory: data.memory,
            confirm: None,
        },
        app.port,
    ) {
        Ok(plan) if plan.name != r.app => plan,
        Ok(_) => return failure(&app, "请使用不同于原应用的新名称。"),
        Err(msg) => return failure(&app, &msg),
    };
    if data.confirm.as_deref() == Some("yes")
        && r.version == 1
        && data.legacy.as_deref() != Some("checked")
    {
        return failure(&app, UNCONFIRMED);
    }
    // Check before showing a confirmation. The actual job rechecks the
    // archive and the image ID independently, even for a direct POST.
    let preview = if data.confirm.as_deref() != Some("yes") {
        match transfer::assess(&app, &r).await {
            Ok(check) if check.ready(&app) => Some(check),
            Ok(check) => return check.report(&app),
            Err(msg) => return failure(&app, msg),
        }
    } else {
        None
    };
    let snap = match app.snapshot().await {
        Ok(s) => s,
        Err(msg) => return error(&app, &msg),
    };
    if let Err(msg) = limits::capacity(&app, plan.limits) {
        return failure(&app, msg);
    }
    if let Err(msg) = validate_install(&snap, &plan, app.demo()) {
        return failure(&app, &msg);
    }
    if let Some(check) = preview {
        return render(&app, "预览恢复", views::restore(&r, &plan, &check));
    }
    let worker = app.clone();
    jobs::start(&app, "恢复卷", plan.name.clone(), move |job| async move {
        run_restore(worker, r, plan, &job).await
    })
}

async fn run_restore(app: App, r: Blob, plan: Plan, job: &Job) -> Result<String, String> {
    job.step("核对 SHA-256 和数据卷内的全部路径");
    let bytes = volume::read(&app, r.clone()).await?;
    let (tree, manifest) = tokio::task::spawn_blocking(move || Tree::from_copy(&bytes))
        .await
        .map_err(|_| FAILED)??;
    if r.version != manifest.version
        || r.app != manifest.name
        || r.kind != manifest.kind
        || kind(&plan)? != r.kind
    {
        return Err(CHANGED.into());
    }
    let guard = app.node.writes.lock().await;
    validate_install(&app.snapshot().await?, &plan, app.demo())?;
    if let Some(demo) = &app.node.simulation {
        let id = demo.lock().unwrap().deploy(&plan)?;
        job.attach(&id);
        return Ok("演示恢复完成，已模拟创建独立容器和新卷。".into());
    }
    job.step("核对本地模板镜像版本，创建独立容器和空卷");
    let engine = Engine::connect().await?;
    let local = engine.local_image(plan.image).await.map_err(|_| {
        format!(
            "未能读取本地模板镜像 {}，请检查 Docker 和本地镜像。未创建容器或卷。",
            plan.image
        )
    })?;
    manifest.check_target(&local)?;
    let id = engine.empty_container(&plan, &manifest.image_id).await?;
    job.attach(&id);
    let snapshot = engine.snapshot().await?;
    let (new, checked) = source(&snapshot, &id, app.port, true)?;
    if new.image_id != manifest.image_id
        || checked.name != plan.name
        || checked.image != plan.image
        || checked.port != plan.port
        || checked.limits != plan.limits
    {
        return Err(CHANGED.into());
    }
    if engine.container_platform(&id, &manifest.image_id).await? != local.platform {
        return Err(
            "新容器实际镜像平台与预检结果不同，未写入数据或启动应用。请核对新建的容器和空卷。"
                .into(),
        );
    }
    engine.verify_template(&id, &checked).await?;
    engine.verify_limits(&id, &plan).await?;
    let path = plan.data_path.ok_or(STALE)?;
    let empty = engine.read_volume(&id, path).await?;
    if Tree::from_docker(&empty)?.count() != 1 {
        return Err("目标数据卷非空，已取消写入。".into());
    }
    job.step("将经过检查的普通文件和目录写入新卷");
    let (data, tree) =
        tokio::task::spawn_blocking(move || tree.encode(None).map(|data| (data, tree)))
            .await
            .map_err(|_| FAILED)??;
    engine.write_new_volume(&id, path, data).await?;
    job.step("逐项回读核对内容、用户、组和权限");
    let after = engine.read_volume(&id, path).await?;
    let count = tree.count();
    tokio::task::spawn_blocking(move || tree.compare(&Tree::from_docker(&after)?))
        .await
        .map_err(|_| FAILED)??;
    let current = engine.snapshot().await?;
    let (_, again) = source(&current, &id, app.port, true)?;
    if again.volume != checked.volume {
        return Err(CHANGED.into());
    }
    job.step("核对通过，启动新容器");
    engine.act(&id, Action::Start).await?;
    drop(guard);
    job.step("复查新应用的本机 HTTP 响应");
    let Some(code) = ready(&engine, &id, &plan).await else {
        return Err("数据已核对，应用尚未确认就绪，请检查新容器的日志。原卷未修改。".into());
    };
    Ok(format!(
        "已核对 {count} 项，独立应用在本机返回 HTTP {code}。请登录新实例检查业务数据，原卷未修改。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_running_user_of_a_volume_blocks_a_copy() {
        let mut demo = crate::demo::Demo::default();
        let plan = template("fresh")
            .unwrap()
            .plan(
                &Config {
                    name: "alpha".into(),
                    port: 8001,
                    ..Default::default()
                },
                8787,
            )
            .unwrap();
        let id = demo.deploy(&plan).unwrap();
        demo.act(&id, Action::Stop).unwrap();
        let mut snap = demo.snapshot();
        let (old, _) = source(&snap, &id, 8787, false).unwrap();
        let mut other = old.clone();
        other.id = "1".repeat(64);
        other.state = "running".into();
        snap.services.push(other);
        assert!(source(&snap, &id, 8787, false).is_err());
        snap.services.last_mut().unwrap().state = "exited".into();
        assert!(source(&snap, &id, 8787, false).is_ok());
        snap.saved.clear();
        assert!(source(&snap, &id, 8787, false).is_err());
    }
}
