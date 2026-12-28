//! Opt-in transfer of original Perch application archives. The import handler
//! only touches the private vault. It never creates a container or reads Docker.
use super::*;
use crate::ui::{date, size};
use axum::extract::{DefaultBodyLimit, Multipart};
use std::time::Duration;

const ROUTE: &str = "/docker/backups/import";
const INVALID: &str = "请提供原始 TAR、原面板的完整 SHA-256，并确认副本来源。";
const OFF: &str = "管理员尚未允许导入卷备份。";
const LARGE: &str = "请求格式有误或文件超过 32 MiB 上限。";

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            ROUTE,
            get(form)
                .post(import)
                .layer(DefaultBodyLimit::max(volume::MAX + 16 * 1024)),
        )
        .route(
            "/docker/backups/{file}/inspect",
            axum::routing::post(inspect),
        )
}

fn disabled(app: &App) -> Response {
    let mut response = failure(app, OFF);
    *response.status_mut() = StatusCode::FORBIDDEN;
    response
}

async fn form(State(app): State<App>) -> Response {
    if !volume::accepts_import(&app) {
        return disabled(&app);
    }
    match volume::list(&app).await {
        Ok(rows) if rows.len() < 16 => {}
        Ok(_) => return failure(&app, "应用卷备份已满，请先下载保留的副本再清理。"),
        Err(msg) => return failure(&app, msg),
    }
    render(
        &app,
        "导入卷备份",
        html! {
            section.panel.narrow.volume-transfer{
                h1{"导入卷备份"}
                p{"在原面板的「应用卷备份」中展开一份副本，复制完整 SHA-256，再选择「校验并下载」。请保留原文件名。"}
                p.muted{"仅支持 Perch 导出的 FreshRSS 和 Uptime Kuma 原始 TAR。每份最多 32 MiB、2048 项。导入不启动应用，不拉取镜像。"}
                p.warn{"只使用本人保管的可信副本。校验值不能证明来源。恢复并启动后，应用将使用副本中的账号与配置。"}
                form.stack method="post" action=(ROUTE) enctype="multipart/form-data"{
                    label{"原面板的 SHA-256"
                        input type="text" name="checksum" required autocomplete="off" spellcheck="false" minlength="64" maxlength="64" pattern="[0-9a-fA-F]{64}" placeholder="粘贴 64 位校验值";
                    }
                    label{"原始 TAR" input type="file" name="file" accept=".tar,application/x-tar" required;}
                    label.tick{input type="checkbox" name="trusted" value="yes" required; "我已核对原面板和备份来源。"}
                    div.buttons{
                        a.control href="/docker/backups"{"取消"}
                        button.primary{"校验并导入"}
                    }
                }
            }
        },
    )
}

struct Upload {
    name: String,
    digest: String,
    data: Vec<u8>,
}
// Reject oversized form fields while streaming instead of buffering a second archive.
async fn small(
    mut field: axum::extract::multipart::Field<'_>,
    limit: usize,
) -> Result<String, &'static str> {
    let mut data = Vec::with_capacity(limit);
    while let Some(chunk) = field.chunk().await.map_err(|_| LARGE)? {
        if data.len() + chunk.len() > limit {
            return Err(INVALID);
        }
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).map_err(|_| INVALID)
}

async fn receive(mut payload: Multipart) -> Result<Upload, &'static str> {
    let mut checksum = None;
    let mut file = None;
    let mut trusted = false;
    while let Some(mut field) = payload.next_field().await.map_err(|_| LARGE)? {
        match field.name() {
            Some("checksum") if checksum.is_none() && field.file_name().is_none() => {
                let value = small(field, 64).await?;
                if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(INVALID);
                }
                checksum = Some(value);
            }
            Some("trusted") if !trusted && field.file_name().is_none() => {
                if small(field, 3).await? != "yes" {
                    return Err(INVALID);
                }
                trusted = true;
            }
            Some("file") if file.is_none() => {
                let name = field
                    .file_name()
                    .filter(|n| Blob::parse(n).is_some())
                    .ok_or("文件名不符合卷备份格式，请使用原始下载文件名。")?
                    .to_owned();
                let mut bytes = Vec::new();
                while let Some(part) = field.chunk().await.map_err(|_| LARGE)? {
                    if bytes.len() + part.len() > volume::MAX {
                        return Err(LARGE);
                    }
                    bytes.extend_from_slice(&part);
                }
                file = Some((name, bytes));
            }
            _ => return Err(INVALID),
        }
    }
    let (Some((name, data)), Some(digest), true) = (file, checksum, trusted) else {
        return Err(INVALID);
    };
    Ok(Upload { name, data, digest })
}
async fn import(State(app): State<App>, input: Multipart) -> Response {
    if !volume::accepts_import(&app) {
        return disabled(&app);
    }
    let permit = match volume::transfer(&app) {
        Ok(p) => p,
        Err(msg) => return failure(&app, msg),
    };
    let upload = match tokio::time::timeout(Duration::from_secs(180), receive(input)).await {
        Ok(Ok(input)) => input,
        Ok(Err(msg)) => return failure(&app, msg),
        Err(_) => return failure(&app, "上传超时，请检查网络后重试。"),
    };
    let result = volume::import(
        &app,
        permit,
        upload.name,
        upload.digest,
        upload.data,
        |blob, bytes| verified(blob, bytes).map(|_| ()),
    )
    .await;
    let record = match result {
        Err(msg) => return failure(&app, msg),
        Ok(r) => r,
    };
    render(
        &app,
        "已导入卷备份",
        html! {
            section.panel.narrow.volume-transfer{
                h1{"已导入卷备份"}
                p{"已核对原始归档并回读备份库。未创建容器或数据卷。"}
                dl{
                    (pair("来源应用",&record.app))
                    (pair("原备份时间",date(record.epoch)))
                    (pair("副本大小",size(record.bytes)))
                }
                p.muted{"SHA-256 " code{(&record.hash)}}
                form.buttons method="post" action=(url(&record.name,"inspect")){
                    input type="hidden" name="stamp" value=(&record.stamp);
                    a.control href="/docker/backups"{"返回卷备份"}
                    button.primary{"检查恢复条件"}
                }
            }
        },
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    stamp: String,
}
async fn inspect(
    State(app): State<App>,
    Path(file): Path<String>,
    Form(form): Form<Inspect>,
) -> Response {
    let record = match volume::load(&app, file).await {
        Ok(r) if r.stamp == form.stamp => r,
        _ => return failure(&app, CHANGED),
    };
    match assess(&app, &record).await {
        Ok(check) => check.report(&app),
        Err(msg) => failure(&app, msg),
    }
}

fn verified(record: &Blob, bytes: &[u8]) -> Result<(Manifest, usize), &'static str> {
    let (meta, count) = bundle::verified_copy(bytes, &record.kind, &record.app)?;
    if meta.version != record.version {
        return Err(CHANGED);
    }
    Ok((meta, count))
}

pub(super) struct Assessment {
    template: &'static Template,
    pub meta: Manifest,
    pub count: usize,
    pub local: Option<LocalImage>,
}

pub(super) async fn assess(app: &App, record: &Blob) -> Result<Assessment, &'static str> {
    let permit = volume::transfer(app)?;
    let template = template(&record.kind).ok_or(CHANGED)?;
    let record = record.clone();
    let bytes = volume::read(app, record.clone()).await?;
    let (meta, count) = tokio::task::spawn_blocking(move || {
        let _hold = permit;
        verified(&record, &bytes)
    })
    .await
    .map_err(|_| FAILED)??;
    let local = if app.demo() {
        None
    } else {
        match Engine::connect().await {
            Ok(engine) => engine.local_image(template.image).await.ok(),
            Err(_) => None,
        }
    };
    Ok(Assessment {
        template,
        meta,
        count,
        local,
    })
}

impl Assessment {
    pub(super) fn ready(&self, app: &App) -> bool {
        app.demo()
            || self
                .local
                .as_ref()
                .is_some_and(|img| self.meta.check_target(img).is_ok())
    }
    pub(super) fn report(&self, app: &App) -> Response {
        render(
            app,
            "恢复条件",
            html! {
                section.panel.narrow.volume-transfer{
                    h1{"恢复条件"}
                    dl{
                        (pair("模板",self.template.title))
                        (pair("来源应用",&self.meta.name))
                        (pair("文件与目录",format!("{} 项",self.count)))
                        (pair("目标镜像",self.template.image))
                        (pair("来源平台",self.meta.platform.map_or("旧版未记录",Platform::name)))
                        @if let Some(img)=&self.local{(pair("目标平台",img.platform.name()))}
                    }
                    p{"备份镜像 ID" br; code{(&self.meta.image_id)}}
                    @if let Some(img)=&self.local {p{"本机镜像 ID" br; code{(&img.id)}}}
                    @if self.meta.platform.is_none(){p.warn{(UNCONFIRMED)}}
                    @if app.demo() {
                        p.muted{"演示仅模拟镜像检查和恢复。"}
                    }@else if self.ready(app){
                        p.hint{"已核对归档与本机镜像 ID。请返回卷备份，选择未使用的新名称和端口，预览后再恢复。"}
                    }@else if let Some(img)=&self.local{
                        @if img.id!=self.meta.image_id{
                            p.warn{"镜像 ID 不一致。请先由管理员准备相同版本的模板镜像。"}
                        }@else if let Err(msg)=self.meta.check_target(img){
                            p.warn{(msg)}
                        }
                    }@else{
                        p.warn{"未能读取本机模板镜像。请先核对 Docker 连接、权限及本地镜像。"}
                    }
                    p.muted{"本次未创建新卷或启动应用。启动前请核对架构和外部数据库，避免重复执行原实例的定时任务。"}
                    a.control href="/docker/backups"{(icon("back"))"返回卷备份"}
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(version: u8, platform: Option<Platform>) -> Manifest {
        Manifest {
            version,
            platform,
            kind: "fresh".into(),
            name: "reader".into(),
            image_id: format!("sha256:{}", "a".repeat(64)),
        }
    }
    #[test]
    fn shared_index_does_not_imply_compatible_platform() {
        let meta = fixture(2, Some(Platform::Amd64));
        let local = LocalImage {
            id: meta.image_id.clone(),
            platform: Platform::Arm64,
        };
        assert_eq!(meta.check_target(&local), Err(WRONG_PLATFORM));
        let meta = fixture(2, Some(Platform::Arm64));
        assert_eq!(meta.check_target(&local).is_ok(), Platform::Arm64.native());
        assert_eq!(
            meta.check_target(&LocalImage {
                id: format!("sha256:{}", "b".repeat(64)),
                platform: Platform::Arm64
            }),
            Err(MISMATCH)
        );
    }
    #[test]
    fn old_and_new_archives_are_distinct_and_cannot_be_mislabeled() {
        let tree = Tree::from_docker(&Tree::example().unwrap()).unwrap();
        let meta = fixture(1, None);
        let raw = tree.encode(Some(&meta)).unwrap();
        let digest = "e".repeat(64);
        let old = Blob::parse(&format!("pv1-100-fresh-{digest}-reader.tar")).unwrap();
        let new = Blob::parse(&format!("pv2-100-fresh-{digest}-reader.tar")).unwrap();
        assert_eq!(verified(&old, &raw).unwrap(), (meta, 2));
        assert!(verified(&new, &raw).is_err());
        let meta = fixture(2, Some(Platform::Amd64));
        let current = tree.encode(Some(&meta)).unwrap();
        assert_eq!(verified(&new, &current).unwrap(), (meta, 2));
        assert!(verified(&old, &current).is_err());
        for unsupported in [
            fixture(2, None),
            fixture(1, Some(Platform::Amd64)),
            fixture(3, None),
        ] {
            assert!(tree.encode(Some(&unsupported)).is_err());
        }
    }
}
