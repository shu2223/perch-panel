//! One local writer for feed refresh, scheduled work and interactive updates.
//! Each Agent must report a new authenticated session, committed serial and
//! actual running version before the next host can receive a package.
use super::*;
use std::fs::File;
use update::feed::{self, Catalog, VERSION, number};

pub(super) fn lock() -> Result<File> {
    let f = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(update::root()?.join("rollout.lock"))?;
    f.try_lock().context("已有检查或更新在进行，请稍后刷新")?;
    Ok(f)
}
pub(super) fn eligible(n: &Value, cat: &Catalog) -> Result<String> {
    let local = n["center"] == true;
    let data = &n["info"];
    ensure!(n["online"] == true, "离线 · 不补执行");
    let v = data["version"].as_str().context("等待版本信息")?;
    ensure!(number(v)? != number(&cat.version)?, "已是最新版本");
    ensure!(number(v)? < number(&cat.version)?, "高于稳定版");
    let p = if local {
        ensure!(update::status()["trial"] == 0, "未启用监督进程或正在切换");
        update::platform()
    } else {
        ensure!(n["level"] == "full", "需完全管理权限");
        ensure!(data["busy"] == false, "任务进行中");
        ensure!(data["update"]["trial"] == 0, "未启用更新监督或正在试运行");
        ensure!(
            data["update"]["publisher"] == digest(&B64.encode(feed::key()?)),
            "需迁移 Agent 或核对发布公钥"
        );
        data["platform"].as_str().context("未知平台")?.to_owned()
    };
    ensure!(cat.releases.contains_key(&p), "无匹配平台安装包");
    Ok(p)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Plan {
    pub ids: Vec<String>,
    pub center: bool,
    pub epoch: u64,
    pub leader: String,
    pub hour: u64,
}
pub(super) fn schedule() -> Result<Option<Plan>> {
    Ok(feed::get("schedule")?
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::from_str(&s))
        .transpose()?)
}
impl Plan {
    pub fn validate(&self, db: &Store) -> Result<()> {
        let s = &db.state;
        ensure!(
            s.primary() && s.epoch == self.epoch && self.leader == s.id && s.retiring.is_none(),
            "中心已变化或正在交接，请刷新"
        );
        ensure!(
            self.hour < 24 && !self.ids.is_empty() && self.ids.len() <= 128,
            "请选择 1–128 台服务器和有效时间"
        );
        for (i, id) in self.ids.iter().enumerate() {
            ensure!(
                !self.ids[..i].contains(id)
                    && s.directory.members.get(id).is_some_and(|m| !m.pending)
                    && (id == &s.id) == self.center
                    && (!self.center || self.ids.len() == 1),
                "请单独选择管理中心，核对主机和权限"
            );
        }
        Ok(())
    }
}
async fn list(f: &Fleet, app: &App, plan: &Plan) -> Result<Value> {
    plan.validate(&f.0.lock().unwrap())?;
    api::process(app, &f.0, api::Op::List).await
}
fn node<'a>(data: &'a Value, id: &str) -> Result<&'a Value> {
    data["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
        .context("目标已移除")
}
pub(super) async fn preflight(f: &Fleet, app: &App, plan: &Plan, cat: &Catalog) -> Result<()> {
    let data = list(f, app, plan).await?;
    for id in &plan.ids {
        eligible(node(&data, id)?, cat)?;
    }
    Ok(())
}

async fn remote(
    f: &Fleet,
    app: &App,
    id: &str,
    batch: &str,
    r: &update::Release,
    v: &str,
) -> Result<()> {
    let session =
        f.0.lock()
            .unwrap()
            .online
            .get(id)
            .context("目标已断开")?
            .session
            .clone();
    let reply = api::dispatch(app, &f.0, id, batch, Some(r.stable_call(v)?)).await?;
    ensure!(
        reply["status"] == 202,
        "未收到暂存确认，请核对任务记录及实际版本"
    );
    feed::record("已暂存 · 等待 Agent 重连并核对版本")?;
    wait_for_agent(&f.0, id, &session, r.serial, Some(v)).await
}
pub(super) async fn wait_for_agent(
    shared: &Shared,
    id: &str,
    session: &str,
    serial: i64,
    version: Option<&str>,
) -> Result<()> {
    for _ in 0..90 {
        sleep(Duration::from_secs(1)).await;
        let db = shared.lock().unwrap();
        if db.active(id)
            && let Some(live) = db.online.get(id)
            && live.session != session
        {
            let info = &live.info;
            let status = &info["update"];
            ensure!(
                status["result"] != "rolled_back",
                "试启动失败，已重连原程序。请核对目标机服务日志、监督程序迁移权限和安装目录"
            );
            if status["trial"] == 0 && status["result"] == "connected" {
                ensure!(
                    status["current"] == serial && version.is_none_or(|v| info["version"] == v),
                    "运行版本不匹配"
                );
                if serial >= update::supervisor::PAIRED_SINCE && version.is_some() {
                    ensure!(
                        status["compatibility"] != true
                            || !info["platform"]
                                .as_str()
                                .is_some_and(|v| v.starts_with("linux-")),
                        "仍在使用旧启动入口，请核对监督程序迁移权限，已暂停批次"
                    );
                    ensure!(
                        status["supervisor"].is_string() && status["supervisor"] == info["version"],
                        "监督程序版本未确认，已暂停批次"
                    );
                }
                return Ok(());
            }
        }
    }
    bail!("等待重连超时，结果未知，请核对此机后重试")
}
enum Switch {
    Install(update::Release, String, std::path::PathBuf),
    Revert(i64),
}
async fn switch(f: &Fleet, app: &App, plan: &Plan, action: Switch) -> Result<()> {
    let _all = timeout(Duration::from_secs(5), f.1.acquire_many(PARALLEL))
        .await
        .context("仍有活动请求")??;
    let _idle = app
        .node
        .control
        .changes
        .try_write()
        .context("仍有写入或后台任务")?;
    ensure!(!app.node.ops.access.read_only(), "管理中心处于只读模式");
    {
        let db = f.0.lock().unwrap();
        plan.validate(&db)?;
        ensure!(
            !app.node.jobs.busy() && db.slots.values().all(|v| v.tx.is_closed()),
            "请等待正在执行的任务结束"
        );
    }
    ensure!(update::status()["trial"] == 0, "需要空闲的更新监督进程");
    tokio::task::spawn_blocking(move || match action {
        Switch::Install(r, v, path) => update::stage_center(&r, &v, &path),
        Switch::Revert(n) => update::rollback(n),
    })
    .await??;
    std::process::exit(42)
}
async fn run(f: &Fleet, app: &App, plan: &Plan, cat: &Catalog, scheduled: bool) -> Result<()> {
    let batch = random();
    let _permit = if plan.center {
        None
    } else {
        Some(f.1.try_acquire()?)
    };
    for id in &plan.ids {
        let data = list(f, app, plan).await?;
        let n = node(&data, id)?;
        let name = n["name"].as_str().unwrap_or("管理中心");
        if scheduled && n["online"] == true && n["info"]["version"] == cat.version {
            continue;
        }
        feed::record(&format!(
            "{name} · 准备更新至 {} · {}",
            cat.version,
            &batch[..8]
        ))?;
        let p = eligible(n, cat)?;
        let release = &cat.releases[&p];
        let path = feed::download(release.clone(), cat.version.clone()).await?;
        ensure!(!app.node.ops.access.read_only(), "管理中心处于只读模式");
        let fresh = list(f, app, plan).await?;
        ensure!(eligible(node(&fresh, id)?, cat)? == p, "目标平台已变化");
        if plan.center {
            return switch(
                f,
                app,
                plan,
                Switch::Install(release.clone(), cat.version.clone(), path),
            )
            .await;
        }
        remote(f, app, id, &batch, release, &cat.version).await?;
        feed::record(&format!("{name} · 已重连并验证 {}", cat.version))?;
    }
    feed::record("批次完成 · 全部目标已核对")
}
pub(super) fn start(
    f: Fleet,
    app: App,
    plan: Plan,
    cat: Option<Catalog>,
    guard: File,
    revert: Option<i64>,
    scheduled: bool,
) {
    tokio::spawn(async move {
        let _guard = guard;
        sleep(Duration::from_millis(350)).await;
        let result = if let Some(n) = revert {
            switch(&f, &app, &plan, Switch::Revert(n)).await
        } else {
            run(&f, &app, &plan, &cat.unwrap(), scheduled).await
        };
        if let Err(e) = result {
            let _ = feed::record(&format!("更新暂停 · {e} · 后续主机未执行，请复查后重试"));
            let _ = feed::pause();
        }
    });
}
async fn tick(f: &Fleet, app: &App, epoch: u64) -> Result<()> {
    let Ok(guard) = lock() else { return Ok(()) };
    if update::status()["trial"].as_i64().is_some_and(|t| t != 0) {
        return Ok(());
    }
    let t = now();
    let plan = schedule()?;
    let due = plan.as_ref().is_some_and(|p| {
        p.epoch == epoch
            && p.hour == t / 3600 % 24
            && feed::get("day").ok().flatten() != Some((t / 86400).to_string())
    });
    if due
        || (feed::get("auto")?.as_deref() != Some("off")
            && t.saturating_sub(feed::checked()) >= 21600)
    {
        if due {
            feed::put("day", &(t / 86400).to_string())?;
        }
        let result = feed::check().await.and_then(|cat| {
            if let Some(p) = plan.as_ref().filter(|_| due) {
                p.validate(&f.0.lock().unwrap())?;
            }
            Ok(cat)
        });
        if let Err(e) = &result
            && due
        {
            feed::pause()?;
            feed::record(&format!("定时安装检查失败 · {e}"))?;
        }
        let cat = result?;
        if let Some(plan) = plan.filter(|_| due) {
            if plan.center && number(VERSION)? >= number(&cat.version)? {
                return Ok(());
            }
            start(f.clone(), app.clone(), plan, Some(cat), guard, None, true);
        }
    }
    Ok(())
}
pub(super) async fn scheduler(f: Fleet, app: App, epoch: u64) {
    sleep(Duration::from_secs(8)).await;
    loop {
        if !app.node.ops.access.read_only()
            && feed::key().is_ok()
            && let Err(e) = tick(&f, &app, epoch).await
        {
            eprintln!("检查更新：{e}");
        }
        sleep(Duration::from_secs(60)).await;
    }
}
