use super::*;
use ring::signature::{ED25519, UnparsedPublicKey};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    },
};
const MAX: usize = 32 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(12);
async fn write<T: Serialize>(stream: &mut (impl AsyncWriteExt + Unpin), value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX, "消息超过限制");
    timeout(WAIT, async {
        stream.write_u32(bytes.len() as u32).await?;
        stream.write_all(&bytes).await?;
        stream.flush().await
    })
    .await??;
    Ok(())
}
async fn read<T: serde::de::DeserializeOwned>(
    stream: &mut (impl AsyncReadExt + Unpin),
    max: usize,
) -> Result<T> {
    let len = timeout(WAIT, stream.read_u32()).await?? as usize;
    ensure!(len <= max, "消息超过限制");
    let mut bytes = vec![0; len];
    timeout(WAIT, stream.read_exact(&mut bytes)).await??;
    Ok(serde_json::from_slice(&bytes)?)
}
#[derive(Serialize, Deserialize)]
struct Hello {
    id: String,
    proof: String,
    code: Option<String>,
    endpoint: Option<Endpoint>,
    level: Level,
    epoch: u64,
}
#[derive(Serialize, Deserialize)]
struct Poll {
    samples: Vec<history::Sample>,
    cursor: i64,
    revision: u64,
    info: Value,
    receipt: Option<(String, Value)>,
}
#[derive(Serialize, Deserialize)]
struct Answer {
    activate: bool,
    ack: i64,
    mirror: Vec<history::Sample>,
    epoch: u64,
    active: bool,
    level: Level,
    job: Option<Job>,
    fallback: Option<Endpoint>,
    replica: Option<Directory>,
}
pub(super) async fn listen(shared: Shared, listener: TcpListener) -> Result<()> {
    let tls = {
        let db = shared.lock().unwrap();
        let key = PrivatePkcs8KeyDer::from(B64.decode(&db.state.tls_key)?);
        let cert = CertificateDer::from(B64.decode(&db.state.cert)?);
        TlsAcceptor::from(Arc::new(
            ServerConfig::builder_with_provider(provider())
                .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
                .with_no_client_auth()
                .with_single_cert(vec![cert], key.into())?,
        ))
    };
    let limit = Arc::new(tokio::sync::Semaphore::new(256));
    loop {
        let (socket, _) = listener.accept().await?;
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let shared = shared.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = server(socket, tls, shared).await;
        });
    }
}
fn enroll(db: &mut Store, h: &Hello) -> Result<()> {
    ensure!(
        (db.state.primary() || db.state.transfer.as_ref() == Some(&h.id))
            && h.epoch <= db.state.epoch,
        "无效任期"
    );
    let addr = h
        .endpoint
        .clone()
        .filter(|ep| ep.id == h.id && ep.address.len() < 256 && ep.cert.len() < 4096);
    if let Some(m) = db.state.directory.members.get(&h.id) {
        ensure!(m.endpoint == addr, "候选地址变化需重新配对");
        return Ok(());
    }
    ensure!(db.state.transfer.is_none(), "移交中");
    let Some(code) = h.code.as_deref() else {
        // The TLS channel proof has been checked. Suppress repeated retries and
        // avoid persisting arbitrary new identities sent to the public listener.
        let recent = Duration::from_secs(300);
        if let Some(last) = db
            .unauthorized
            .get_mut(&h.id)
            .filter(|last| last.elapsed() < recent)
        {
            *last = Instant::now();
        } else if db.state.primary() && db.history.latest(&h.id)?.is_some() {
            db.unauthorized.retain(|_, last| last.elapsed() < recent);
            if db.unauthorized.len() < 128 {
                db.audit(json!({"stage":"missing_member","id":h.id,"revision":db.state.directory.revision,"epoch":db.state.epoch,"source":"agent"}))?;
                db.unauthorized.insert(h.id.clone(), Instant::now());
            }
        }
        bail!("未配对");
    };
    let code = digest(code);
    let permit = db.state.permits.get(&code).context("凭据已失效")?;
    let event = json!({"stage":"enroll","id":h.id,"source":"agent","name":permit.name,
        "level":permit.level,"pending":permit.installation.is_none()});
    db.change_logged(Some(event), |s| {
        let ticket = s
            .permits
            .remove(&code)
            .filter(|t| t.until >= now())
            .context("凭据已失效")?;
        if ticket.installation.is_some() {
            ensure!(
                ticket.claimed
                    && h.endpoint.is_none()
                    && h.level == ticket.level
                    && h.epoch == s.epoch,
                "安装授权不匹配"
            );
        }
        let mut node = Member::new(ticket.name, ticket.level, ticket.installation.is_none());
        node.installation = ticket.installation;
        node.endpoint = addr;
        s.directory.members.insert(h.id.clone(), node);
        Ok(())
    })
}
// Exchange a single-use installer credential for a different, short-lived join
// credential. Neither the command nor its digest can sign in as an Agent.
fn bootstrap(shared: &Shared, code: &str, native: bool) -> Result<Value> {
    let mut db = shared.lock().unwrap();
    ensure!(db.state.primary() && code.len() == 64, "安装授权无效");
    let key = digest(code);
    ensure!(
        db.state
            .permits
            .get(&key)
            .is_some_and(|p| p.installation.is_some() && !p.claimed && p.until >= now()),
        "安装授权失效"
    );
    db.change(|s| {
        let mut permit = s.permits.remove(&key).context("安装已取消")?;
        permit.claimed = true;
        let level = permit.level;
        let code = random();
        s.permits.insert(digest(&code), permit);
        Ok(
            json!({"ticket":Invitation{leader:s.leader.clone(), tunnel_port:None, epoch:s.epoch, code},
            "native":native,"level":level,"version":env!("CARGO_PKG_VERSION"),
            "installer":include_str!("../../deploy/enroll-install.py"),
            "helper":include_str!("../../deploy/agent-access.py"),
            "reader":include_str!("../../deploy/docker-read.py")}),
        )
    })
}
async fn server(socket: TcpStream, tls: TlsAcceptor, shared: Shared) -> Result<()> {
    socket.set_nodelay(true)?;
    let mut stream = timeout(WAIT, tls.accept(socket)).await??;
    let challenge = format!("perch/v1/{}", random());
    write(&mut stream, &challenge).await?;
    let first: Value = read(&mut stream, 16384).await?;
    if let Some(code) = first["bootstrap"].as_str() {
        let native = cfg!(target_os = "linux") && first["arch"] == std::env::consts::ARCH;
        let mut manifest = bootstrap(&shared, code, native)?;
        let mut binary = None;
        if !native && cfg!(target_os = "linux") {
            let arch = first["arch"].as_str().unwrap_or_default().to_owned();
            if let Some(file) =
                tokio::task::spawn_blocking(move || update::enrollment_binary(&arch)).await??
            {
                binary = Some(tokio::fs::File::from_std(file));
                manifest["native"] = json!(true);
            }
        }
        write(&mut stream, &manifest).await?;
        if native || binary.is_some() {
            timeout(Duration::from_secs(180), async {
                let mut exe = match binary {
                    Some(file) => file,
                    None => tokio::fs::File::open("/proc/self/exe").await?,
                };
                stream.write_u64(exe.metadata().await?.len()).await?;
                tokio::io::copy(&mut exe, &mut stream).await?;
                stream.flush().await
            })
            .await??;
        }
        return Ok(());
    }
    let h: Hello = serde_json::from_value(first)?;
    let channel = stream.get_ref().1.export_keying_material(
        [0u8; 32],
        b"EXPORTER-perch-v1",
        Some(challenge.as_bytes()),
    )?;
    let key = B64.decode(&h.id)?;
    ensure!(B64.encode(&key) == h.id, "无效身份");
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&channel, &B64.decode(&h.proof)?)
        .map_err(|_| anyhow::anyhow!("身份验证失败"))?;
    let session = random();
    {
        let mut db = shared.lock().unwrap();
        enroll(&mut db, &h)?;
        db.unauthorized.remove(&h.id);
        // A reconnect never inherits the previous session's unsent operation.
        db.slots.remove(&h.id);
        db.online.insert(
            h.id.clone(),
            Live {
                last: Instant::now(),
                level: h.level,
                session: session.clone(),
                info: Value::Null,
                revision: 0,
            },
        );
    }
    let result = async {
        loop {
            let poll: Poll = read(&mut stream, MAX).await?;
            let response = {
                let mut db = shared.lock().unwrap();
                ensure!(
                    (db.state.primary() || db.state.transfer.as_ref() == Some(&h.id))
                        && db.online.get(&h.id).is_some_and(|l| l.session == session),
                    "连接已替代"
                );
                exchange(&mut db, &h, poll)?
            };
            write(&mut stream, &response).await?;
            if let Some(job) = response.job
                && job.call.path == update::UPDATE
            {
                timeout(Duration::from_secs(150), update::send(&mut stream, &job)).await??;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let mut db = shared.lock().unwrap();
    if db.online.get(&h.id).is_some_and(|l| l.session == session) {
        db.online.remove(&h.id);
        db.slots.remove(&h.id);
    }
    result
}
fn exchange(db: &mut Store, h: &Hello, poll: Poll) -> Result<Answer> {
    if db.state.retiring.as_ref() == Some(&h.id)
        && poll.info["following"].is_null()
        && poll.revision == 0
    {
        db.change(|s| {
            s.retiring = None;
            Ok(())
        })?;
    }
    let member = db.state.directory.members.get(&h.id).context("已撤销")?;
    let active = !member.pending;
    let level = member.level.min(h.level);
    let live = db.online.get_mut(&h.id).unwrap();
    live.last = Instant::now();
    ensure!(
        poll.info.is_object() && poll.info.to_string().len() <= 8192,
        "无效主机状态"
    );
    live.info = poll.info;
    live.revision = poll.revision;
    if let Some((id, reply)) = poll.receipt
        && db
            .slots
            .get(&h.id)
            .is_some_and(|s| s.sent && s.task.id == id)
        && let Some(slot) = db.slots.remove(&h.id)
    {
        let _ = slot.tx.send(reply);
    }
    if db.slots.get(&h.id).is_some_and(|s| s.tx.is_closed()) {
        db.slots.remove(&h.id);
    }
    let mut job = None;
    if active
        && db.state.transfer.is_none()
        && let Some(slot) = db.slots.get_mut(&h.id)
        && !slot.sent
        && !slot.tx.is_closed()
        && slot.task.expires > now()
    {
        slot.sent = true;
        job = Some(slot.task.clone());
    }
    let dir = &db.state.directory;
    let standby = active
        && dir.standby.as_ref() == Some(&h.id)
        && level == Level::Full
        && live.info["armed"] == true;
    if dir.standby.as_ref() == Some(&h.id) && !standby {
        live.revision = 0;
    }
    let mut ack = 0;
    if active {
        ensure!(poll.samples.iter().all(|r| r.id == h.id), "样本归属错误");
        db.history.save(&poll.samples, false, None)?;
        ack = poll.samples.last().map_or(0, |r| r.seq);
    }
    let mirror = if standby {
        db.history.page(None, poll.cursor, false)?
    } else {
        vec![]
    };
    live.info["caught_up"] = json!(mirror.is_empty());
    Ok(Answer {
        activate: db.state.transfer.as_ref() == Some(&h.id),
        ack,
        mirror,
        epoch: db.state.epoch,
        active,
        level,
        job,
        fallback: if active && (dir.standby.as_ref() != Some(&h.id) || standby) {
            db.state.standby()
        } else {
            None
        },
        replica: (standby && poll.revision != dir.revision).then(|| dir.clone()),
    })
}
pub(super) fn agent_status(app: &App) -> Value {
    let history = app.node.history.read().unwrap();
    let docker = if let Some(sample) = history.latest(now()) {
        format!(
            "已读取 {} 个容器，{} 个运行中。已采样 {} 个，其中 {} 个缺少统计。",
            sample.counts.total,
            sample.counts.running,
            sample.entries.len(),
            sample
                .entries
                .iter()
                .filter(|entry| entry.issue.is_some())
                .count()
        )
    } else if let Some(issue) = history.error {
        format!("容器数量未知。{}", issue.message())
    } else {
        "等待 Docker 采样，容器数量未知。".to_string()
    };
    #[cfg(target_os = "linux")]
    let uid = Some(rustix::process::geteuid().as_raw());
    #[cfg(not(target_os = "linux"))]
    let uid: Option<u32> = None;
    json!({"uid":uid,"docker":docker,"sampled":history.error.is_some() || !history.samples.is_empty(),
           "host_ready":app.node.reading.read().unwrap().host.ready,
           "managed":env::var_os("PERCH_AGENT_SYSTEM").is_some()})
}

pub(super) fn info(app: &App) -> Value {
    let view = app.node.reading.read().unwrap();
    let h = &view.host;
    json!({"failed_services":app.node.ops.failed_status(),"hostname":h.hostname,"arch":h.arch,"os":h.os,"version":env!("CARGO_PKG_VERSION"),
 "timestamp":view.epoch,"ready":h.ready,"cpu":h.cpu,"mem_used":h.mem_used,"mem_total":h.mem_total,
 "disk_used":h.disk_used,"disk_total":h.disk_total,"rx":h.rx,"tx":h.tx,"uptime":h.uptime})
}
async fn connect(shared: &Shared, app: &App, ep: &Endpoint) -> Result<()> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(B64.decode(&ep.cert)?))?;
    let tls = TlsConnector::from(Arc::new(
        ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ));
    let address = {
        let db = shared.lock().unwrap();
        db.state
            .tunnel_port
            .filter(|_| &db.state.leader == ep)
            .map(|port| format!("127.0.0.1:{port}"))
            .unwrap_or_else(|| ep.address.clone())
    };
    let socket = timeout(Duration::from_secs(4), TcpStream::connect(address)).await??;
    socket.set_nodelay(true)?;
    let mut stream = timeout(WAIT, tls.connect("perch.internal".try_into()?, socket)).await??;
    let challenge: String = read(&mut stream, 128).await?;
    ensure!(
        challenge.starts_with("perch/v1/") && challenge.len() == 73,
        "版本不匹配"
    );
    let channel = stream.get_ref().1.export_keying_material(
        [0u8; 32],
        b"EXPORTER-perch-v1",
        Some(challenge.as_bytes()),
    )?;
    let hello = {
        let db = shared.lock().unwrap();
        let s = &db.state;
        Hello {
            id: s.id.clone(),
            proof: B64.encode(s.key()?.sign(&channel)),
            code: if ep == &s.leader {
                s.pairing.clone()
            } else {
                None
            },
            endpoint: s.endpoint(),
            level: db.level,
            epoch: s.epoch,
        }
    };
    write(&mut stream, &hello).await?;
    let mut receipt = None;
    let mut restarting = false;
    let mut running: Option<tokio::task::JoinHandle<(String, Value)>> = None;
    loop {
        if running.as_ref().is_some_and(|task| task.is_finished()) {
            receipt = Some(running.take().unwrap().await?);
        }
        let (revision, samples, cursor) = {
            let db = shared.lock().unwrap();
            (
                db.state.directory.revision,
                db.history.page(None, 0, true)?,
                db.history.cursor(&ep.id)?,
            )
        };
        let mut data = info(app);
        data["agent"] = agent_status(app);
        data["agent"]["local"] = json!(shared.lock().unwrap().level);
        data["busy"] = json!(running.is_some() || app.node.jobs.busy());
        data["update"] = update::status();
        data["platform"] = update::platform().into();
        data["storage"] = shared.lock().unwrap().history.stats()?;
        {
            let db = shared.lock().unwrap();
            data["following"] = json!(db.state.fallback.as_ref().map(|e| &e.id));
            data["armed"] = json!(
                db.level == Level::Full
                    && leadership::preflight(&db.state).is_ok()
                    && std::net::TcpListener::bind(("127.0.0.1", app.port)).is_ok()
            );
        }
        write(
            &mut stream,
            &Poll {
                samples,
                cursor,
                revision,
                info: data,
                receipt: receipt.take(),
            },
        )
        .await?;
        let a: Answer = read(&mut stream, MAX).await?;
        let level = {
            let mut db = shared.lock().unwrap();
            let s = &db.state;
            ensure!(
                !s.primary() && (a.epoch > s.epoch || (a.epoch == s.epoch && s.leader == *ep)),
                "旧中心任期失效"
            );
            if a.replica.is_some() || !a.mirror.is_empty() {
                ensure!(
                    db.level == Level::Full
                        && a.level == Level::Full
                        && s.recovery_hash.is_some()
                        && a.fallback.as_ref().is_some_and(|ep| ep.id == s.id),
                    "备用机授权不足"
                );
            }
            db.history.ack(a.ack)?;
            db.history.save(&a.mirror, false, Some(&ep.id))?;
            if a.activate {
                ensure!(
                    s.leader == *ep && s.epoch == a.epoch && a.active && a.level == Level::Full,
                    "无效移交"
                );
                leadership::preflight(s)?;
                leadership::promote(&mut db)?;
                return Ok(());
            }
            if s.pairing.is_some()
                || s.fallback != a.fallback
                || a.replica.is_some()
                || s.epoch != a.epoch
            {
                db.change(|s| {
                    if s.leader != *ep {
                        s.tunnel_port = None;
                    }
                    s.leader = ep.clone();
                    s.epoch = a.epoch;
                    s.transfer = None;
                    s.pairing = None;
                    s.fallback = a.fallback;
                    if let Some(dir) = a.replica {
                        s.directory = dir
                    } else if s.fallback.as_ref().is_none_or(|e| e.id != s.id) {
                        s.directory = Directory::default()
                    }
                    Ok(())
                })?;
            }
            db.level.min(a.level)
        };
        if restarting {
            std::process::exit(42)
        }
        if a.active {
            if env::var_os("PERCH_AGENT_SYSTEM").is_some() {
                super::LAST_ACTIVE.store(now(), std::sync::atomic::Ordering::Relaxed);
            }
            update::healthy()?
        }
        if a.active
            && let Some(job) = a.job
        {
            ensure!(running.is_none(), "有未结束的操作");
            if job.call.path == update::UPDATE {
                let _exclusive = app
                    .node
                    .control
                    .changes
                    .try_write()
                    .context("存在活动任务")?;
                ensure!(!app.node.jobs.busy(), "存在部署任务");
                timeout(
                    Duration::from_secs(150),
                    update::receive(&mut stream, shared, &job, level),
                )
                .await??;
                receipt = Some((job.id, json!({"status":202,"stage":"staged"})));
                app.node
                    .control
                    .restarting
                    .store(true, std::sync::atomic::Ordering::Release);
                restarting = true;
                continue;
            }
            let shared = shared.clone();
            let app = app.clone();
            running = Some(tokio::spawn(async move {
                let result = super::perform(&shared, &app, level, &job).await;
                (job.id, result)
            }));
        } else {
            sleep(Duration::from_millis(1200)).await;
        }
    }
}
pub(super) async fn run(shared: Shared, app: App) -> Result<()> {
    loop {
        let dest = {
            let db = shared.lock().unwrap();
            let s = &db.state;
            if s.primary() {
                vec![]
            } else if s.transfer.is_some() {
                s.standby().into_iter().collect()
            } else {
                [Some(s.leader.clone()), s.fallback.clone()]
                    .into_iter()
                    .flatten()
                    .filter(|e| e.id != s.id)
                    .collect()
            }
        };
        for ep in dest {
            if connect(&shared, &app, &ep).await.is_err()
                && shared.lock().unwrap().state.pairing.is_some()
            {
                eprintln!("配对尚未完成，请检查中心地址、连接、一次性邀请和中心身份");
            }
            if update::needs_restart() {
                std::process::exit(42)
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

// Match the ring provider already shipped with the panel and its TLS clients.
#[allow(deprecated)]
fn provider() -> Arc<tokio_rustls::rustls::crypto::CryptoProvider> {
    Arc::new(tokio_rustls::rustls::crypto::ring::default_provider())
}
