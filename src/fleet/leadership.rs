//! Voluntary transfer is a durable give-up followed by promotion. An
//! interrupted give-up can be re-sent, but cannot silently undo itself.
use super::*;
use subtle::ConstantTimeEq;

pub(super) fn arm() -> Result<()> {
    let mut db = Store::open()?;
    ensure!(
        db.level == Level::Full && db.state.endpoint().is_some(),
        "请在本机配置完全管理和候选地址"
    );
    let key = random();
    db.change(|s| {
        s.recovery_hash = Some(digest(&key));
        Ok(())
    })?;
    println!("{key}");
    Ok(())
}
pub(super) fn recover(follow: bool) -> Result<()> {
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().take(256).read_to_string(&mut input)?;
    let mut db = Store::open()?;
    let expected = db
        .state
        .recovery_hash
        .as_ref()
        .context("未在本地启用备用")?;
    ensure!(
        bool::from(expected.as_bytes().ct_eq(digest(input.trim()).as_bytes())),
        "恢复凭据错误"
    );
    if follow {
        ensure!(db.state.primary(), "仅限隔离后的原管理中心");
        db.change(|s| {
            let target = s.standby().context("缺少已同步的备用中心")?;
            s.epoch += 1;
            s.leader = target;
            s.permits.clear();
            s.directory = Directory::default();
            s.fallback = None;
            Ok(())
        })?;
    } else {
        ensure!(db.level == Level::Full, "本机未授权");
        preflight(&db.state)?;
        promote(&mut db)?;
    }
    db.audit(json!({"stage":if follow{"follow"}else{"emergency"},"epoch":db.state.epoch}))?;
    Ok(())
}
pub(super) fn preflight(s: &State) -> Result<()> {
    ensure!(
        s.recovery_hash.is_some() && s.endpoint().is_some(),
        "未配置独立恢复身份或地址"
    );
    let _test =
        std::net::TcpListener::bind(env::var("PERCH_FLEET_BIND")?).context("接入端口不可用")?;
    Ok(())
}
pub(super) fn promote(db: &mut Store) -> Result<()> {
    ensure!(db.level == Level::Full, "本地授权不足");
    db.change(|s| {
        let endpoint = s.endpoint().context("未配置地址")?;
        ensure!(
            s.transfer.is_none()
                && !s.primary()
                && s.recovery_hash.is_some()
                && s.standby().as_ref() == Some(&endpoint)
                && s.fallback.as_ref() == Some(&endpoint),
            "当前主机不是已同步的备用中心"
        );
        s.leader = endpoint;
        s.epoch += 1;
        s.directory.standby = None;
        s.fallback = None;
        s.permits.clear();
        Ok(())
    })?;
    db.online.clear();
    db.slots.clear();
    Ok(())
}
pub(super) fn standby(db: &mut Store, id: Option<String>) -> Result<()> {
    ensure!(db.state.primary(), "管理权已转移");
    if let Some(i) = id.as_ref() {
        ensure!(i != &db.state.id && db.active(i), "请选择在线 Agent");
        let live = &db.online[i];
        let m = &db.state.directory.members[i];
        ensure!(
            m.level.min(live.level) == Level::Full
                && m.endpoint.is_some()
                && live.info["armed"] == true,
            "目标需要本机完全授权、候选地址及独立恢复凭据"
        );
    }
    if db.state.directory.standby != id {
        ensure!(db.state.retiring.is_none(), "等待原备用确认已退出");
        let old = db.state.directory.standby.clone();
        if let Some(old_id) = &old {
            ensure!(
                db.active(old_id),
                "原备用失联，先恢复连接并确认退出，再切换备用"
            );
        }
        ensure!(
            id.is_none() || old.is_none(),
            "请先取消原备用并确认退出，再指定新备用"
        );
        db.change(|s| {
            s.retiring = old;
            s.directory.standby = id;
            Ok(())
        })?;
    }
    Ok(())
}
pub(super) fn follows(db: &Store, id: &str) -> bool {
    db.state.directory.standby.as_ref().is_some_and(|i| {
        db.online
            .get(id)
            .is_some_and(|l| l.info["following"].as_str() == Some(i))
    })
}
pub(super) fn ready(db: &Store, id: &str) -> bool {
    db.state.directory.standby.as_deref() == Some(id)
        && db.active(id)
        && follows(db, id)
        && db.online.get(id).is_some_and(|l| {
            l.revision == db.state.directory.revision
                && l.info["armed"] == true
                && l.level == Level::Full
                && l.info["caught_up"] == true
        })
}
pub(super) async fn migrate(shared: &Shared, id: String) -> Result<Value> {
    {
        let mut db = shared.lock().unwrap();
        db.slots.retain(|_, v| !v.tx.is_closed());
        ensure!(db.slots.is_empty(), "请等待在途请求结束");
        standby(&mut db, Some(id.clone()))?;
    }
    for _ in 0..120 {
        {
            let mut db = shared.lock().unwrap();
            let s = &db.state;
            ensure!(
                s.primary() && s.directory.standby.as_ref() == Some(&id),
                "移交目标已改变"
            );
            ensure!(
                s.directory.members.iter().all(|(key, m)| key == &s.id
                    || (!m.pending && db.active(key) && db.online[key].info["busy"] == false)),
                "请先处理待审核、忙碌或离线主机，尚未交权"
            );
            if db.slots.is_empty()
                && ready(&db, &id)
                && s.directory
                    .members
                    .keys()
                    .all(|i| i == &s.id || follows(&db, i))
            {
                let epoch = s.epoch + 1;
                db.audit(json!({"stage":"transfer","to":id,"epoch":epoch}))?;
                db.change(|s| {
                    s.transfer = Some(id.clone());
                    s.permits.clear();
                    Ok(())
                })?;
                return Ok(json!({"stage":"relinquished","leader":id,"epoch":epoch}));
            }
        }
        sleep(Duration::from_millis(250)).await;
    }
    bail!("尚未交权，等待所有主机确认新地址及同步完成后再试")
}
