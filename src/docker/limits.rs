//! Optional limits for template launches. A zero selection leaves Docker's
//! corresponding field unset. No live cgroup settings are modified by this form.
use super::*;
use crate::ui::size;

fn cpu_label(value: u16) -> String {
    if value == 0 {
        return "不设上限".into();
    }
    format!("{} 核", f32::from(value) / 100.)
}
fn memory_label(value: u16) -> String {
    if value == 0 {
        return "不设上限".into();
    }
    format!("{value} MiB")
}

pub(super) fn summary(limits: ResourceLimits) -> Markup {
    html! {
        (pair("CPU 上限",cpu_label(limits.cpu)))
        (pair("内存上限",memory_label(limits.memory)))
    }
}

pub(super) fn capacity(app: &App, limits: ResourceLimits) -> Result<(), &'static str> {
    let sample = app.node.reading.read().unwrap();
    if sample.host.cores > 0 && usize::from(limits.cpu) > sample.host.cores.saturating_mul(100) {
        return Err("CPU 上限超过本机核数，请选择较低的值。");
    }
    Ok(())
}

pub(super) fn choices(limits: &ResourceLimits, app: &App) -> Markup {
    let (cores, ram) = {
        let sample = app.node.reading.read().unwrap();
        (sample.host.cores, sample.host.mem_total)
    };
    html! {
        div.deployment-limits{
            label{"CPU 上限" select name="cpu" {
                @for &n in ResourceLimits::CPU {
                    @if cores==0 || usize::from(n)<=cores.saturating_mul(100) || n==limits.cpu {
                        option value=(n) selected[n==limits.cpu] {(cpu_label(n))}
                    }
                }
            }}
            label{"内存上限" select name="memory"{
                @for &n in ResourceLimits::MEMORY {
                    option value=(n) selected[n==limits.memory] {(memory_label(n))}
                }
            }}
            p.muted{
                @if cores>0 && ram>0 {"主机共 "(cores)" 核、"(size(ram))" 内存。"}
                "上限不会预留资源。内存设置过低可能导致应用退出。交换空间沿用 Docker 设置。"
            }
        }
    }
}
pub(super) fn hidden(limits: ResourceLimits) -> Markup {
    html! {
        input type="hidden" name="cpu" value=(limits.cpu);
        input type="hidden" name="memory" value=(limits.memory);
    }
}

pub(super) async fn details(app: &App, s: &Service) -> Markup {
    let Some(plan) = lifecycle::managed(s, app.port) else {
        return html! {};
    };
    let state = if app.demo() {
        "演示设置"
    } else {
        let checked = async {
            Engine::connect()
                .await?
                .limits_match(&s.id, plan.limits)
                .await
        }
        .await;
        match checked {
            Ok(true) => "与 Docker 配置一致",
            Ok(false) => "与 Docker 配置不同，更新前请核对",
            Err(_) => "暂时无法核对 Docker 配置",
        }
    };
    html! {
        (pair("模板资源设置",state))
        (summary(plan.limits))
    }
}

pub(super) fn routes() -> Router<App> {
    Router::new().route("/docker/c/{id}/resources", get(edit).post(change))
}

fn transition(old: String, new: String) -> String {
    if old == new {
        format!("{old}（不变）")
    } else {
        format!("{old} → {new}")
    }
}

pub(super) fn changes(current: ResourceLimits, next: ResourceLimits) -> Markup {
    html! {
        (pair("CPU 上限",transition(cpu_label(current.cpu),cpu_label(next.cpu))))
        (pair("内存上限",transition(memory_label(current.memory),memory_label(next.memory))))
    }
}

fn adjustable(s: &Service, port: u16) -> Option<Plan> {
    if lifecycle::reserved(s) || s.state != "running" || !crate::engine::valid_image_id(&s.image_id)
    {
        return None;
    }
    lifecycle::managed(s, port)
}

fn conflict(app: &App, msg: &str) -> Response {
    let mut r = error(app, msg);
    *r.status_mut() = StatusCode::CONFLICT;
    r
}

const STALE: &str = "未找到当前运行的模板应用，或应用配置已经变化。请返回 Docker 重新核对。";
async fn current(app: &App, id: &str) -> Result<(Service, Plan), String> {
    let s = app.find(id).await?;
    let plan = adjustable(&s, app.port).ok_or(STALE)?;
    if !app.demo() {
        Engine::connect().await?.verify_limits(&s.id, &plan).await?;
    }
    Ok((s, plan))
}

fn identity(s: &Service) -> Markup {
    html! {
        input type="hidden" name="name" value=(&s.name);
        input type="hidden" name="image" value=(&s.image_id);
    }
}

fn form(app: &App, s: &Service, plan: &Plan, hint: &str) -> Response {
    render(
        app,
        "调整资源",
        html! {
            section.panel.narrow{
                h1{"调整资源 · "(&s.name)}
                @if !hint.is_empty(){p.warn{(hint)}}
                dl{
                    (pair("模板镜像",plan.image))
                    (pair("当前 CPU 上限",cpu_label(plan.limits.cpu)))
                    (pair("当前内存上限",memory_label(plan.limits.memory)))
                }
                p.muted{"按原镜像和端口重建，切换时会短暂中断服务。预览不会更改容器。"}
                form.stack method="post"{
                    (identity(s))
                    (choices(&plan.limits,app))
                    div.buttons{a.control href=(service_url(s)){"取消"}button.primary name="confirm" value="preview"{"预览调整"}}
                }
            }
        },
    )
}

async fn edit(State(app): State<App>, Path(id): Path<String>) -> Response {
    match current(&app, &id).await {
        Ok((s, plan)) => form(&app, &s, &plan, ""),
        Err(msg) => conflict(&app, &msg),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Adjustment {
    name: String,
    image: String,
    cpu: u16,
    memory: u16,
    confirm: String,
    ack: Option<String>,
}

async fn change(
    State(app): State<App>,
    Path(id): Path<String>,
    Form(f): Form<Adjustment>,
) -> Response {
    let Some(target) = ResourceLimits::checked(f.cpu, f.memory) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !matches!(
        (f.confirm.as_str(), f.ack.as_deref()),
        ("preview", None) | ("yes", Some("yes"))
    ) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (s, plan) = match current(&app, &id).await {
        Ok(row) if row.0.name == f.name && row.0.image_id == f.image => row,
        Ok(_) => return conflict(&app, STALE),
        Err(msg) => return conflict(&app, &msg),
    };
    if let Err(msg) = capacity(&app, target) {
        return form(&app, &s, &plan, msg);
    }
    if target == plan.limits {
        return form(&app, &s, &plan, "上限没有变化，原应用继续运行。");
    }
    if f.confirm == "preview" {
        return render(
            &app,
            "预览调整",
            html! {
                section.panel.narrow{
                    h1{"预览调整 · "(&s.name)}
                    dl{
                        (changes(plan.limits,target))
                        (pair("沿用镜像 ID",&s.image_id))
                        (pair("本机端口",plan.port))
                        @if let Some(v)=&plan.volume{(pair("继续使用的数据卷",v))}
                    }
                    p.muted{"只用本机当前镜像，不拉取更新。应用切换后会检查资源上限和本机 HTTP 响应。检查失败会尝试恢复原容器。"}
                    p.warn{"重建会中断服务。容器可写层内的修改不会复制，请先备份。原容器会保留，可回退版本。回退不会恢复卷内数据。"}
                    form.stack method="post"{
                        (identity(&s))(hidden(target))
                        label.tick{input type="checkbox" name="ack" value="yes" required;"已核对备份和中断风险"}
                        div.buttons{
                            a.control href=(format!("{}/resources",service_url(&s))){"返回设置"}
                            button.primary name="confirm" value="yes"{"确认调整资源"}
                        }
                    }
                }
            },
        );
    }
    let worker = app.clone();
    jobs::start(&app, "调整资源", s.name.clone(), move |job| async move {
        job.attach(&id);
        lifecycle::switch(&worker, &job, &s, &plan, lifecycle::Switch::Resize(target)).await
    })
}
