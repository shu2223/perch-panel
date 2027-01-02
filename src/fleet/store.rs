use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::PathBuf};
use tokio::sync::oneshot;

pub(super) fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
pub(super) fn random() -> String {
    crate::auth::random_key()
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub id: String,
    pub address: String,
    pub cert: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Invitation {
    pub leader: Endpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_port: Option<u16>,
    pub epoch: u64,
    pub code: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Permit {
    pub name: String,
    pub level: Level,
    pub until: u64,
    #[serde(default)]
    pub installation: Option<String>,
    #[serde(default)]
    pub claimed: bool,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Member {
    pub name: String,
    pub level: Level,
    pub pending: bool,
    #[serde(default)]
    pub installation: Option<String>,
    pub group: String,
    pub tags: Vec<String>,
    pub endpoint: Option<Endpoint>,
}
impl Member {
    pub fn new(name: String, level: Level, pending: bool) -> Self {
        Self {
            name,
            level,
            pending,
            installation: None,
            group: String::new(),
            tags: vec![],
            endpoint: None,
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub(super) struct Directory {
    pub members: BTreeMap<String, Member>,
    pub standby: Option<String>,
    pub revision: u64,
    #[serde(default)]
    pub receipts: Vec<Value>,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct State {
    pub id: String,
    pub secret: String,
    pub cert: String,
    pub tls_key: String,
    pub leader: Endpoint,
    // The loopback route belongs to this node, never to the replicated leader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_port: Option<u16>,
    pub epoch: u64,
    pub pairing: Option<String>,
    pub permits: BTreeMap<String, Permit>,
    pub directory: Directory,
    pub fallback: Option<Endpoint>,
    pub recovery_hash: Option<String>,
    #[serde(default)]
    pub transfer: Option<String>,
    #[serde(default)]
    pub retiring: Option<String>,
}
impl State {
    pub fn primary(&self) -> bool {
        self.leader.id == self.id && self.transfer.is_none()
    }
    pub fn key(&self) -> Result<Ed25519KeyPair> {
        Ed25519KeyPair::from_pkcs8(&B64.decode(&self.secret)?)
            .map_err(|_| anyhow::anyhow!("节点密钥不可用"))
    }
    pub fn endpoint(&self) -> Option<Endpoint> {
        let address = env::var("PERCH_FLEET_ADDR").ok()?;
        let auth = address.parse::<axum::http::uri::Authority>().ok()?;
        if auth.host().is_empty()
            || auth.port_u16().unwrap_or(0) == 0
            || address.contains('@')
            || env::var("PERCH_FLEET_BIND").is_err()
        {
            return None;
        }
        Some(Endpoint {
            id: self.id.clone(),
            address,
            cert: self.cert.clone(),
        })
    }
    pub fn standby(&self) -> Option<Endpoint> {
        self.directory
            .members
            .get(self.directory.standby.as_ref()?)?
            .endpoint
            .clone()
    }
}
pub(super) struct Live {
    pub last: Instant,
    pub level: Level,
    pub info: Value,
    pub session: String,
    pub revision: u64,
}
pub(super) struct RequestSlot {
    pub task: Job,
    pub tx: oneshot::Sender<Value>,
    pub sent: bool,
}
pub(super) struct Store {
    pub history: history::History,
    pub db: Connection,
    pub state: State,
    // SSH work is local to this process. Never put credentials or stderr in the database.
    pub installs: HashMap<String, (Instant, Option<String>)>,
    pub online: HashMap<String, Live>,
    // Verified former hosts only. Never use these observations for authorization.
    pub unauthorized: BTreeMap<String, Instant>,
    pub slots: HashMap<String, RequestSlot>,
    pub level: Level,
    pub _lock: fs::File,
}
fn db() -> Result<(fs::File, Connection)> {
    let root = PathBuf::from(env::var_os("PERCH_FLEET_DIR").context("请指定 PERCH_FLEET_DIR")?);
    ensure!(root.is_absolute(), "需要绝对路径");
    let meta = fs::symlink_metadata(&root)?;
    ensure!(meta.is_dir(), "请创建独立目录");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.mode() & 0o077 == 0, "状态目录须为 0700");
        #[cfg(target_os = "linux")]
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw(),
            "目录须属于运行用户"
        );
    }
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("instance.lock"))?;
    lock.try_lock().context("实例正在运行，请勿重复启动")?;
    let db = Connection::open(root.join("fleet.sqlite"))?;
    db.execute_batch(
        "PRAGMA secure_delete=ON;PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS local(id INTEGER PRIMARY KEY CHECK(id=1),doc TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS runs(id TEXT PRIMARY KEY,ts INTEGER,result INTEGER);
        CREATE TABLE IF NOT EXISTS audit(seq INTEGER PRIMARY KEY,ts INTEGER,entry TEXT);",
    )?;
    Ok((lock, db))
}
pub(super) fn level() -> Result<Level> {
    Ok(serde_json::from_value(Value::String(
        env::var("PERCH_FLEET_LEVEL").unwrap_or_else(|_| "read".into()),
    ))?)
}
impl Store {
    pub fn open() -> Result<Self> {
        let (lock, db) = db()?;
        let raw: String = db
            .query_row("SELECT doc FROM local WHERE id=1", [], |r| r.get(0))
            .context("请先初始化或配对")?;
        let state: State = serde_json::from_str(&raw)?;
        ensure!(
            state.id == B64.encode(state.key()?.public_key().as_ref()),
            "节点身份不匹配"
        );
        let history = history::History::open(std::path::Path::new(
            &env::var_os("PERCH_FLEET_DIR").unwrap(),
        ))?;
        Ok(Self {
            history,
            db,
            state,
            installs: Default::default(),
            online: Default::default(),
            unauthorized: Default::default(),
            slots: Default::default(),
            level: level()?,
            _lock: lock,
        })
    }
    pub fn change<T>(&mut self, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        self.change_logged(None, f)
    }
    pub fn change_logged<T>(
        &mut self,
        event: Option<Value>,
        f: impl FnOnce(&mut State) -> Result<T>,
    ) -> Result<T> {
        let mut next = self.state.clone();
        let result = f(&mut next)?;
        if next.primary() {
            next.directory.revision += 1;
        }
        let tx = self.db.transaction()?;
        let updated = tx.execute(
            "UPDATE local SET doc=? WHERE id=1",
            [serde_json::to_string(&next)?],
        )?;
        ensure!(updated == 1, "未找到本机状态，变更未保存");
        if let Some(mut event) = event {
            event["revision"] = json!(next.directory.revision);
            event["epoch"] = json!(next.epoch);
            Self::write_audit(&tx, event)?;
        }
        tx.commit()?;
        self.state = next;
        Ok(result)
    }
    pub fn active(&self, id: &str) -> bool {
        self.online
            .get(id)
            .is_some_and(|s| !s.info.is_null() && s.last.elapsed() < Duration::from_secs(8))
            && self
                .state
                .directory
                .members
                .get(id)
                .is_some_and(|m| !m.pending)
    }
    pub fn audit(&self, event: Value) -> Result<()> {
        Self::write_audit(&self.db, event)
    }
    fn write_audit(db: &Connection, event: Value) -> Result<()> {
        db.execute(
            "INSERT INTO audit(ts,entry) VALUES(?,?)",
            params![now() as i64, event.to_string()],
        )?;
        db.execute(
            "DELETE FROM audit WHERE seq<=(SELECT max(seq)-10000 FROM audit)",
            [],
        )?;
        Ok(())
    }
}
pub(super) fn command(arg: &str) -> Result<()> {
    let mut input = String::new();
    if arg != "--fleet-init" {
        std::io::stdin().take(16384).read_to_string(&mut input)?;
    }
    if arg == "--fleet-repair" {
        let ticket: Invitation = serde_json::from_str(input.trim()).context("邀请格式无效")?;
        ensure!(
            ticket.code.len() == 64 && ticket.code.bytes().all(|b| b.is_ascii_hexdigit()),
            "配对码无效"
        );
        let mut db = Store::open()?;
        let s = &db.state;
        ensure!(
            s.leader.id != s.id
                && s.transfer.is_none()
                && s.directory.members.is_empty()
                && s.fallback.as_ref().is_none_or(|ep| ep.id != s.id),
            "仅支持普通 Agent，中心或备用机请先核对移交状态"
        );
        ensure!(
            s.leader == ticket.leader && s.epoch == ticket.epoch,
            "中心身份、地址或任期不一致，请核对原中心"
        );
        db.change_logged(Some(json!({"stage":"repair","id":s.id})), |s| {
            s.tunnel_port = None;
            s.pairing = Some(ticket.code);
            Ok(())
        })?;
        println!("{}", db.state.id);
        return Ok(());
    }
    let (lock, db) = db()?;
    let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("无法生成节点身份"))?;
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["perch.internal".to_owned()])?;
    let mut state = State {
        id: String::new(),
        secret: B64.encode(key.as_ref()),
        cert: B64.encode(cert.der()),
        tls_key: B64.encode(signing_key.serialize_der()),
        leader: Endpoint {
            id: String::new(),
            address: String::new(),
            cert: String::new(),
        },
        epoch: 1,
        tunnel_port: None,
        pairing: None,
        permits: BTreeMap::new(),
        directory: Directory::default(),
        fallback: None,
        recovery_hash: None,
        retiring: None,
        transfer: None,
    };
    state.id = B64.encode(state.key()?.public_key().as_ref());
    if arg == "--fleet-init" {
        state.leader = state
            .endpoint()
            .context("需要有效的 PERCH_FLEET_ADDR 和 PERCH_FLEET_BIND")?;
        let mut me = Member::new(
            sysinfo::System::host_name().unwrap_or_else(|_| state.leader.address.clone()),
            level()?,
            false,
        );
        me.endpoint = Some(state.leader.clone());
        state.directory.members.insert(state.id.clone(), me);
    } else if arg == "--fleet-join" {
        let ticket: Invitation = serde_json::from_str(input.trim())?;
        ensure!(ticket.code.len() == 64, "配对码无效");
        ensure!(ticket.tunnel_port.is_none_or(|p| p >= 1024), "隧道端口无效");
        state.tunnel_port = ticket.tunnel_port;
        state.leader = ticket.leader;
        state.epoch = ticket.epoch;
        state.pairing = Some(ticket.code);
    } else {
        bail!("未知命令")
    }
    db.execute(
        "INSERT INTO local(id,doc) VALUES(1,?)",
        [serde_json::to_string(&state)?],
    )
    .context("请勿覆盖已有身份")?;
    drop(lock);
    println!("{}", state.id);
    Ok(())
}
