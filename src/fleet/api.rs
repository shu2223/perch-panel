use super::*;
use axum::{
    Json,
    extract::{Extension, State as WebState},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};

pub(crate) fn api_routes(f: Fleet) -> Router<App> {
    Router::new()
        .route(
            "/api/fleet",
            post(handle).layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .merge(super::web::routes())
        .layer(Extension(f))
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Op {
    Standby {
        id: Option<String>,
        #[serde(default)]
        expected: Option<String>,
    },
    Migrate {
        id: String,
        confirm: bool,
    },
    List,
    Invite {
        name: String,
        level: Level,
    },
    Approve {
        id: String,
    },
    Revoke {
        id: String,
        name: String,
        pending: bool,
        confirm: bool,
    },
    Label {
        ids: Vec<String>,
        group: String,
        tags: Vec<String>,
    },
    Policy {
        id: String,
        level: Level,
    },
    Update {
        ids: Vec<String>,
        confirm: bool,
        #[serde(default)]
        stop_on_error: bool,
    },
    Receipts,
    Batch {
        ids: Vec<String>,
        call: Option<Call>,
        #[serde(default)]
        calls: BTreeMap<String, Call>,
        #[serde(default)]
        confirm: bool,
        #[serde(default)]
        stop_on_error: bool,
    },
    Storage,
    Retention {
        days: i64,
        mib: i64,
    },
    History {
        id: String,
        #[serde(default)]
        after: i64,
    },
    Audit,
}
pub(super) async fn handle(
    WebState(app): WebState<App>,
    Extension(f): Extension<Fleet>,
    Json(op): Json<Op>,
) -> Response {
    submit(app, f, op, "api").await
}
pub(super) async fn submit(
    app: App,
    Fleet(shared, barrier): Fleet,
    op: Op,
    source: &'static str,
) -> Response {
    let _exclusive = if matches!(op, Op::Migrate { .. }) {
        let Ok(hold) = barrier.try_acquire_many(super::PARALLEL - 1) else {
            return (StatusCode::CONFLICT, "仍有请求，请稍后再迁移").into_response();
        };
        if app.node.jobs.busy() {
            return (StatusCode::CONFLICT, "部署任务进行中").into_response();
        }
        Some(hold)
    } else {
        None
    };
    match process_from(&app, &shared, op, source).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        )
            .into_response(),
    }
}
pub(super) fn valid(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}
fn targets(s: &State, ids: &[String]) -> Result<()> {
    ensure!(!ids.is_empty() && ids.len() <= 128, "请选择 1–128 台主机");
    for (i, id) in ids.iter().enumerate() {
        ensure!(
            !ids[..i].contains(id) && s.directory.members.get(id).is_some_and(|m| !m.pending),
            "目标重复或未授权"
        )
    }
    Ok(())
}
pub(super) async fn process(app: &App, shared: &Shared, op: Op) -> Result<Value> {
    process_from(app, shared, op, "internal").await
}
async fn process_from(app: &App, shared: &Shared, op: Op, source: &'static str) -> Result<Value> {
    if crate::access::root() && std::env::var_os("PERCH_CENTER_SYSTEM").is_some() {
        ensure!(
            !matches!(op, Op::Migrate { .. }),
            "请先将本机降为标准权限，再移交管理中心"
        );
    }
    if app.node.ops.access.read_only() {
        ensure!(
            matches!(
                op,
                Op::List
                    | Op::Receipts
                    | Op::Storage
                    | Op::History { .. }
                    | Op::Audit
                    | Op::Batch { .. }
            ),
            "管理中心处于只读模式"
        );
    }
    if let Op::Migrate { id, confirm } = op {
        ensure!(confirm, "请确认管理权交接");
        return leadership::migrate(shared, id).await;
    }
    if let Op::Update {
        ids,
        confirm,
        stop_on_error,
    }
    | Op::Batch {
        ids,
        confirm,
        stop_on_error,
        ..
    } = &op
    {
        let (confirm, stop_on_error) = (*confirm, *stop_on_error);
        let calls = if let Op::Batch { call, calls, .. } = &op {
            ensure!(
                (call.is_some() && calls.is_empty())
                    || (call.is_none()
                        && calls.len() == ids.len()
                        && ids.iter().all(|i| calls.contains_key(i))),
                "请提供通用请求或为每个目标分别提供请求"
            );
            ensure!(
                call.iter()
                    .chain(calls.values())
                    .all(|c| c.path != update::UPDATE && (!c.writing() || confirm)),
                "写请求需要核对目标。更新必须走专用接口"
            );
            Some((call, calls))
        } else {
            ensure!(confirm, "请确认更新");
            None
        };
        {
            let db = shared.lock().unwrap();
            ensure!(
                db.state.primary() && db.state.transfer.is_none(),
                "非活动中心"
            );
            targets(&db.state, ids)?;
        }
        let _update_lock = if calls.is_none() {
            Some(rollout::lock()?)
        } else {
            None
        };
        let stop_on_error = stop_on_error || calls.is_none();
        let batch = random();
        let mut outcomes = vec![];
        let mut failed = false;
        let mut remaining = 32 * 1024 * 1024usize;
        for id in ids {
            let call = calls.and_then(|(common, map)| common.as_ref().or_else(|| map.get(id)));
            let mut result = if failed && stop_on_error {
                json!({"skipped":true})
            } else {
                match dispatch(app, shared, id, &batch, call.cloned()).await {
                    Ok(v) => v,
                    Err(e) => json!({"error":e.to_string()}),
                }
            };
            let status = result["status"].as_u64().unwrap_or(0);
            let stage = if result["unknown"] == true {
                "unknown"
            } else if result["skipped"] == true {
                "skipped"
            } else if result.get("error").is_some() || status >= 400 {
                "rejected"
            } else if result["verified"] == true {
                "connected"
            } else if status == 202 {
                "staged"
            } else if result["location"]
                .as_str()
                .is_some_and(|l| l.starts_with("/docker/jobs/"))
            {
                "submitted"
            } else if call.is_some_and(Call::writing) && status == 200 {
                "review"
            } else {
                "response"
            };
            failed |= matches!(stage, "unknown" | "rejected" | "review");
            let mut db = shared.lock().unwrap();
            let location = result["location"]
                .as_str()
                .filter(|l| l.starts_with("/docker/jobs/") && l.len() < 128);
            let receipt = json!({"batch":batch,"target":id,"stage":stage,"ts":now(),"status":status,"location":location,"job":result["job"]});
            db.change(|s| {
                let rs = &mut s.directory.receipts;
                rs.insert(0, receipt);
                rs.truncate(512);
                Ok(())
            })?;
            if let Some(size) = result["body64"].as_str().map(str::len) {
                if size > remaining {
                    result["body64"] = Value::Null;
                    result["truncated"] = json!(true);
                } else {
                    remaining -= size;
                }
            }
            result["stage"] = json!(stage);
            outcomes.push(json!({"id":id,"result":result}));
        }
        return Ok(json!({"batch":batch,"outcomes":outcomes}));
    }
    let mut db = shared.lock().unwrap();
    ensure!(db.state.primary(), "管理权已移交");
    let s = &db.state;
    match op {
        Op::Migrate { .. } => unreachable!(),
        Op::Standby { id, expected } => {
            if let Some(previous) = expected {
                ensure!(
                    db.state.directory.standby.as_ref() == Some(&previous),
                    "备用机已变更，请刷新核对"
                );
            }
            leadership::standby(&mut db, id)?;
            Ok(json!({"ok":true}))
        }
        Op::List => {
            let mut nodes = vec![];
            for (id, m) in &s.directory.members {
                let local = id == &s.id;
                let live = db.online.get(id);
                let info = if local {
                    wire::info(app)
                } else if let Some(l) = live {
                    l.info.clone()
                } else {
                    db.history.latest(id)?.unwrap_or(Value::Null)
                };
                let level = if local {
                    Some(db.level.min(m.level))
                } else {
                    live.map(|l| m.level.min(l.level))
                };
                nodes.push(json!({"id":id,"name":m.name,"group":m.group,"tags":m.tags,"level":level,"policy":m.level,
        "tunnel":m.installation.as_deref().is_some_and(tunnel::exists), "online":local||db.active(id),"pending":m.pending,"center":local,"info":info,"candidate":m.endpoint.is_some() && info["armed"]==true && level==Some(Level::Full),"synchronized":leadership::ready(&db,id),"following":leadership::follows(&db,id)}));
            }
            let unauthorized: Vec<_> = db
                .unauthorized
                .iter()
                .filter(|(id, last)| {
                    last.elapsed() < Duration::from_secs(300)
                        && !s.directory.members.contains_key(*id)
                })
                .map(|(id, _)| id)
                .collect();
            Ok(
                json!({"leader":s.id,"epoch":s.epoch,"standby":s.directory.standby,"retiring":s.retiring,"nodes":nodes,"unauthorized":unauthorized}),
            )
        }
        Op::Receipts => Ok(json!(s.directory.receipts)),
        Op::Storage => db.history.stats(),
        Op::Retention { days, mib } => {
            db.history.set(days, mib)?;
            db.history.stats()
        }
        Op::History { id, after } => {
            ensure!(s.directory.members.contains_key(&id), "未知主机");
            Ok(json!({"samples":db.history.page(Some(&id),after,false)?}))
        }
        Op::Audit => {
            let mut stmt = db
                .db
                .prepare("SELECT ts,entry FROM audit ORDER BY seq DESC LIMIT 200")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let mut events = vec![];
            for row in rows {
                let (t, r) = row?;
                events.push(json!({"ts":t,"entry":serde_json::from_str::<Value>(&r)?}))
            }
            Ok(json!(events))
        }
        Op::Update { .. } | Op::Batch { .. } => unreachable!(),
        other => {
            ensure!(s.transfer.is_none(), "正在移交");
            let event = match &other {
                Op::Invite { name, level } => {
                    Some(json!({"stage":"invite","name":name,"level":level,"source":source}))
                }
                Op::Revoke {
                    id,
                    name,
                    pending,
                    confirm,
                } => {
                    let m = s.directory.members.get(id).context("主机不存在")?;
                    ensure!(
                        *confirm && m.name == *name && m.pending == *pending,
                        "确认信息与当前主机不符，请刷新并核对名称和接入状态"
                    );
                    Some(
                        json!({"stage":if *pending {"reject"} else {"revoke"},"id":id,"name":m.name,"level":m.level,"source":source}),
                    )
                }
                Op::Approve { id } | Op::Policy { id, .. } => {
                    let m = s.directory.members.get(id).context("主机不存在")?;
                    let (stage, level) = if let Op::Policy { level, .. } = &other {
                        ("policy", *level)
                    } else {
                        ("approve", m.level)
                    };
                    Some(
                        json!({"stage":stage,"id":id,"name":m.name,"previous_level":m.level,"level":level,"source":source}),
                    )
                }
                _ => None,
            };
            db.change_logged(event, |s| {
                let dir = &mut s.directory;
                match other {
                    Op::Invite { name, level } => {
                        ensure!(valid(&name), "主机名为空或过长");
                        let code = random();
                        s.permits.retain(|_, p| p.until >= now());
                        ensure!(s.permits.len() < 64, "未使用的邀请过多");
                        s.permits.insert(
                            digest(&code),
                            Permit {
                                name,
                                level,
                                until: now() + 600,
                                installation: None,
                                claimed: false,
                            },
                        );
                        return Ok(serde_json::to_value(Invitation {
                            tunnel_port: None,
                            leader: s.leader.clone(),
                            epoch: s.epoch,
                            code,
                        })?);
                    }
                    Op::Approve { id } => {
                        dir.members
                            .get_mut(&id)
                            .filter(|m| m.pending)
                            .context("请核对待配对设备公钥")?
                            .pending = false;
                    }
                    Op::Revoke { id, .. } => {
                        ensure!(
                            id != s.id
                                && dir.standby.as_ref() != Some(&id)
                                && s.retiring.as_ref() != Some(&id),
                            "不能删除当前中心或备用"
                        );
                        dir.members.remove(&id).context("主机不存在")?;
                    }
                    Op::Label { ids, group, tags } => {
                        targets(s, &ids)?;
                        ensure!(
                            (group.is_empty() || valid(&group))
                                && tags.len() <= 32
                                && tags.iter().all(|t| valid(t)),
                            "分组或标签无效"
                        );
                        for id in ids {
                            let m = s.directory.members.get_mut(&id).unwrap();
                            m.group = group.clone();
                            m.tags = tags.clone();
                        }
                    }
                    Op::Policy { id, level } => {
                        ensure!(
                            id != s.id
                                && dir.standby.as_ref() != Some(&id)
                                && s.retiring.as_ref() != Some(&id),
                            "中心和备用权限须在本地维护"
                        );
                        dir.members.get_mut(&id).context("主机不存在")?.level = level;
                    }
                    _ => unreachable!(),
                }
                Ok(json!({"ok":true}))
            })
        }
    }
}
pub(super) async fn dispatch(
    app: &App,
    shared: &Shared,
    id: &str,
    batch: &str,
    call: Option<Call>,
) -> Result<Value> {
    let (job, rx, local_level, legacy) = {
        let mut db = shared.lock().unwrap();
        let s = &db.state;
        ensure!(s.primary() && s.transfer.is_none(), "非活动中心");
        let local = id == s.id;
        let local_level = if app.node.ops.access.read_only() {
            Level::Read
        } else {
            db.level.min(s.directory.members[&s.id].level)
        };
        let legacy = (!local && call.is_none())
            .then(|| db.online.get(id).map(|l| l.session.clone()))
            .flatten();
        let call = if local {
            call.context("请单独维护管理中心")?
        } else {
            ensure!(db.active(id), "主机离线，未排队");
            let level = s.directory.members[id].level.min(db.online[id].level);
            match call {
                Some(c) if c.path == update::UPDATE => {
                    let info = &db.online[id].info;
                    ensure!(
                        level == Level::Full
                            && info["busy"] == false
                            && info["update"]["trial"] == 0,
                        "授权或主机状态已变化"
                    );
                    c
                }
                Some(c) => {
                    c.authorize(level)?;
                    c
                }
                None => {
                    ensure!(level == Level::Full, "升级需要完全管理权限");
                    let info = &db.online[id].info;
                    ensure!(info["busy"] == false, "目标仍有任务，暂缓更新");
                    ensure!(info["update"].is_object(), "远端未启用更新监督");
                    update::package(info["platform"].as_str().context("请等待主机报告版本")?)?
                }
            }
        };
        let job = Job {
            id: random(),
            target: id.to_string(),
            epoch: s.epoch,
            expires: now() + 10,
            call,
        };
        db.audit(json!({"batch":batch,"id":id,"job":job.id,"path":job.call.path.split('?').next(),"stage":"requested"}))?;
        let rx = if local {
            None
        } else {
            db.slots.retain(|_, v| !v.tx.is_closed());
            ensure!(!db.slots.contains_key(id), "该主机正忙");
            let (tx, rx) = tokio::sync::oneshot::channel();
            db.slots.insert(
                id.into(),
                RequestSlot {
                    task: job.clone(),
                    tx,
                    sent: false,
                },
            );
            Some(rx)
        };
        (job, rx, local_level, legacy)
    };
    let mut result = if let Some(rx) = rx {
        match timeout(
            Duration::from_secs(if job.call.path == update::UPDATE {
                180
            } else {
                32
            }),
            rx,
        )
        .await
        {
            Ok(Ok(v)) => v,
            _ => json!({"error":"连接中断或超时，结果未知，请先核对目标状态","unknown":true}),
        }
    } else {
        perform(shared, app, local_level, &job).await
    };
    ensure!(result.is_object(), "主机回执无效");
    if let Some(session) = legacy
        && result["status"] == 202
    {
        let doc: Value = serde_json::from_str(job.call.form.as_deref().context("清单缺失")?)?;
        let serial = doc["serial"].as_i64().context("无版本序号")?;
        match rollout::wait_for_agent(shared, id, &session, serial, doc["version"].as_str()).await {
            Ok(()) => result["verified"] = json!(true),
            Err(e) => result["error"] = json!(e.to_string()),
        }
    }
    result["job"] = json!(job.id);
    let db = shared.lock().unwrap();
    db.audit(json!({"batch":batch,"id":id,"job":job.id,"status":result["status"],"error":result["error"],"stage":"response"}))?;
    Ok(result)
}
