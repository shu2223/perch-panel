//! Session handles and client hints are separate from the session credential.
//! Only coarse browser/platform families are recorded. Never rely on a forwarded IP.
use super::*;
use crate::{host::unix_seconds, panel::records::Record};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const CHALLENGE: Duration = Duration::from_secs(300);
pub(super) const CHANGED: &str = "会话或密钥状态已变化，请刷新后重新核对。";
pub(super) const INCORRECT: &str = "当前登录凭据不正确。";
pub(super) const THROTTLED: &str = "尝试过于频繁，请在一分钟后重试。";
pub(super) const EXPIRED: &str = "新密钥已过期或已取消。请重新验证当前密钥。";
pub(super) const NOT_SAVED: &str = "输入的新密钥与本次生成的内容不符。原密钥仍然有效。";
pub(super) const WAIT: &str = "面板正在处理登录验证或凭据变更，请稍后再试。";
type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
enum Browser {
    Edge,
    Firefox,
    Chrome,
    Safari,
    Other,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
enum Platform {
    Windows,
    Mac,
    Android,
    Ios,
    Linux,
    Other,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Client {
    browser: Browser,
    platform: Platform,
}
impl Client {
    pub(super) fn from_agent(ua: &str) -> Self {
        let browser = if ua.contains("Edg/") || ua.contains("EdgA/") || ua.contains("EdgiOS/") {
            Browser::Edge
        } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
            Browser::Firefox
        } else if ua.contains("Chrome/") || ua.contains("CriOS/") {
            Browser::Chrome
        } else if ua.contains("Safari/") {
            Browser::Safari
        } else {
            Browser::Other
        };
        let platform = if ua.contains("Android") {
            Platform::Android
        } else if ua.contains("iPhone") || ua.contains("iPad") {
            Platform::Ios
        } else if ua.contains("Windows") {
            Platform::Windows
        } else if ua.contains("Macintosh") {
            Platform::Mac
        } else if ua.contains("Linux") {
            Platform::Linux
        } else {
            Platform::Other
        };
        Self { browser, platform }
    }
    pub(super) fn title(self) -> String {
        let a = match self.browser {
            Browser::Edge => "Edge",
            Browser::Firefox => "Firefox",
            Browser::Chrome => "Chrome",
            Browser::Safari => "Safari",
            Browser::Other => "其他客户端",
        };
        let b = match self.platform {
            Platform::Windows => "Windows",
            Platform::Mac => "macOS",
            Platform::Ios => "iOS",
            Platform::Android => "Android",
            Platform::Linux => "Linux",
            Platform::Other => "系统未知",
        };
        format!("{a} · {b}")
    }
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(super) enum Action {
    SignIn,
    Rejected,
    SignOut,
    Revoke,
    Expired,
    Evicted,
    KeyCheckFailed,
    KeyChanged,
    KeyFailed,
    AccountChanged,
}
impl Action {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::SignIn => "登录成功",
            Self::Rejected => "登录失败",
            Self::SignOut => "退出登录",
            Self::Revoke => "管理员撤销会话",
            Self::Expired => "会话到期",
            Self::Evicted => "会话达到上限，最早登录已退出",
            Self::KeyCheckFailed => "更换前验证失败",
            Self::KeyChanged => "访问密钥已更换，全部会话已退出",
            Self::AccountChanged => "管理员账号已更新，全部会话已退出",
            Self::KeyFailed => "登录文件更新失败",
        }
    }
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    pub time: u64,
    pub client: Client,
    pub action: Action,
}
pub(super) struct Session {
    secret: String,
    pub tag: String,
    pub client: Client,
    pub created: u64,
    pub last: u64,
    pub started: Instant,
    pending: Option<([u8; 32], Instant)>,
}
pub(super) struct Access {
    pub sessions: VecDeque<Session>,
    pub events: VecDeque<Event>,
    pub generation: u64,
    attempts: VecDeque<Instant>,
    pub(super) key: [u8; 32],
    pub(super) account: Option<account::Account>,
    pub(super) rotating: bool,
    revision: u64,
}
pub(crate) fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}
impl Access {
    pub(super) fn new(token: &str) -> Self {
        Self {
            key: digest(token),
            account: None,
            sessions: VecDeque::new(),
            events: VecDeque::new(),
            generation: rand::random(),
            revision: 0,
            attempts: VecDeque::new(),
            rotating: false,
        }
    }
    pub(super) fn record(&mut self, client: Client, action: Action) {
        self.events.truncate(49);
        self.events.push_front(Event {
            time: unix_seconds(),
            client,
            action,
        });
        self.revision = self.revision.wrapping_add(1);
    }
    fn remove(&mut self, index: usize, action: Action) {
        if let Some(session) = self.sessions.remove(index) {
            self.generation = self.generation.wrapping_add(1);
            self.record(session.client, action);
        }
    }
    fn prune(&mut self) {
        while self
            .sessions
            .front()
            .is_some_and(|s| s.started.elapsed() >= TTL)
        {
            self.remove(0, Action::Expired);
        }
    }
    pub(super) fn lookup(&mut self, secret: &str) -> Option<usize> {
        self.prune();
        if self.rotating {
            return None;
        }
        let index = self
            .sessions
            .iter()
            .position(|s| s.secret.as_bytes().ct_eq(secret.as_bytes()).into())?;
        self.sessions[index].last = unix_seconds();
        Some(index)
    }
    fn issue(&mut self, client: Client, secret: String) {
        self.prune();
        while self.sessions.len() >= 8 {
            self.remove(0, Action::Evicted);
        }
        let time = unix_seconds();
        self.sessions.push_back(Session {
            secret,
            tag: format!("{:032x}", rand::random::<u128>()),
            client,
            created: time,
            last: time,
            started: Instant::now(),
            pending: None,
        });
        self.generation = self.generation.wrapping_add(1);
        self.record(client, Action::SignIn);
    }
    pub(super) fn available(&mut self) -> Checked<()> {
        if self.rotating {
            return Err(WAIT);
        }
        self.attempts
            .retain(|t| t.elapsed() < Duration::from_secs(60));
        if self.attempts.len() >= 8 {
            return Err(THROTTLED);
        }
        Ok(())
    }
    pub(super) fn checked(
        &mut self,
        valid: bool,
        client: Client,
        on_failure: Action,
    ) -> Checked<()> {
        self.available()?;
        if !valid {
            self.attempts.push_back(Instant::now());
            self.record(client, on_failure);
            return Err(INCORRECT);
        }
        self.attempts.clear();
        Ok(())
    }
    fn verify(&mut self, token: &str, client: Client, on_failure: Action) -> Checked<()> {
        self.checked(
            self.account.is_none() && bool::from(self.key.ct_eq(&digest(token.trim()))),
            client,
            on_failure,
        )
    }
    pub(super) fn sign_in(
        &mut self,
        token: &str,
        client: Client,
        prior: Option<&str>,
    ) -> Checked<String> {
        self.verify(token, client, Action::Rejected)?;
        Ok(self.login_session(client, prior))
    }
    pub(super) fn login_session(&mut self, client: Client, prior: Option<&str>) -> String {
        if let Some(old) = prior
            && let Some(i) = self.lookup(old)
        {
            self.remove(i, Action::SignOut);
        }
        let secret = random_key();
        self.issue(client, secret.clone());
        secret
    }
    pub(super) fn sign_out(&mut self, secret: &str) {
        if let Some(i) = self.lookup(secret) {
            self.remove(i, Action::SignOut);
        }
    }
    pub(super) fn demo(&mut self) {
        if self.sessions.is_empty() {
            self.issue(Client::from_agent("Windows Edg/120"), "demo".into());
            self.issue(Client::from_agent("iPhone Safari/16"), "preview-2".into());
            self.issue(Client::from_agent("Linux Firefox/119"), "preview-3".into());
        }
    }
    pub(super) fn revoke(
        &mut self,
        secret: &str,
        tag: &str,
        generation: u64,
        confirmed: bool,
    ) -> Checked<Vec<(Client, String)>> {
        let current = self.lookup(secret).ok_or(CHANGED)?;
        if generation != self.generation {
            return Err(CHANGED);
        }
        let mut selected = Vec::new();
        let mut clients = Vec::new();
        for (i, s) in self.sessions.iter().enumerate() {
            if i != current && (tag == "others" || s.tag == tag) {
                selected.push(i);
                clients.push((s.client, s.tag[..8].to_owned()));
            }
        }
        if selected.is_empty() {
            return Err(CHANGED);
        }
        if confirmed {
            for i in selected.into_iter().rev() {
                self.remove(i, Action::Revoke);
            }
        }
        Ok(clients)
    }
    pub(super) fn prepare(&mut self, secret: &str, current: &str) -> Checked<String> {
        let i = self.lookup(secret).ok_or(CHANGED)?;
        self.verify(current, self.sessions[i].client, Action::KeyCheckFailed)?;
        let new = random_key();
        self.sessions[i].pending = Some((digest(&new), Instant::now()));
        Ok(new)
    }
    pub(super) fn cancel(&mut self, secret: &str) {
        if let Some(i) = self.lookup(secret) {
            self.sessions[i].pending = None;
        }
    }
    pub(super) fn begin(&mut self, secret: &str, retyped: &str) -> Checked<([u8; 32], Client)> {
        let i = self.lookup(secret).ok_or(CHANGED)?;
        let (pending, created) = self.sessions[i].pending.ok_or(EXPIRED)?;
        if created.elapsed() >= CHALLENGE {
            self.sessions[i].pending = None;
            return Err(EXPIRED);
        }
        if !bool::from(pending.ct_eq(&digest(retyped))) {
            return Err(NOT_SAVED);
        }
        self.rotating = true;
        self.sessions[i].pending = None;
        Ok((self.key, self.sessions[i].client))
    }
    pub(super) fn finish(&mut self, client: Client, replacement: Option<&str>) {
        self.rotating = false;
        if let Some(key) = replacement {
            self.key = digest(key);
            self.sessions.clear();
            self.attempts.clear();
            self.generation = self.generation.wrapping_add(1);
            self.record(client, Action::KeyChanged);
        } else {
            self.record(client, Action::KeyFailed);
        }
    }
}
impl Gate {
    pub(crate) fn load_events(&self, record: &Record) {
        if let Some(events) = record.load(|items: &VecDeque<Event>, _| {
            items.len() <= 50
                && items
                    .iter()
                    .all(|e| e.time > 0 && e.time <= 253_402_300_799)
        }) {
            self.access.lock().unwrap().events = events;
        }
    }
    pub(super) async fn flush(&self, record: &Record) {
        if !record.enabled() {
            return;
        }
        let mut prior = self.saved.lock().await;
        let (revision, events) = {
            let access = self.access.lock().unwrap();
            if access.revision == *prior {
                return;
            }
            (access.revision, access.events.clone())
        };
        let record = record.clone();
        if tokio::task::spawn_blocking(move || record.persist(&events))
            .await
            .is_ok()
        {
            *prior = revision;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn client() -> Client {
        Client::from_agent("Windows Edg/125 Chrome/124 Safari/123")
    }
    #[test]
    fn login_metadata_is_limited_and_credential_free() {
        let a = Client::from_agent("Mozilla iPhone OS 18 Mac OS Chrome/12 EdgiOS/1 Safari/2");
        let b = Client::from_agent("Android Linux Chrome/11 Safari/2");
        assert_eq!(client().title(), "Edge · Windows");
        assert_eq!(a.title(), "Edge · iOS");
        assert_eq!(b.title(), "Chrome · Android");
        let mut access = Access::new("old-private-key");
        let c = Client::from_agent("sensitive/2 <test> Linux");
        for _ in 0..55 {
            access.sign_in("old-private-key", c, None).unwrap();
        }
        let s = access.sessions.back().unwrap();
        let events = serde_json::to_string(&access.events).unwrap();
        assert!(!events.contains("sensitive") && !events.contains("old-private-key"));
        assert!(!events.contains(&s.secret) && !events.contains(&s.tag));
        assert_eq!(access.sessions.len(), 8);
        assert_eq!(access.events.len(), 50);
    }
    #[test]
    fn sessions_expire_and_replace_browsers_and_reject_self_revocation() {
        let mut a = Access::new("old");
        let old = a.sign_in("old", client(), None).unwrap();
        let new = a.sign_in("old", client(), Some(&old)).unwrap();
        assert!(a.lookup(&old).is_none());
        let id = a.sessions[0].tag.clone();
        assert!(a.lookup(&id).is_none());
        assert_eq!(a.revoke(&new, &id, a.generation, true), Err(CHANGED));
        for _ in 0..8 {
            a.sign_in("old", client(), None).unwrap();
        }
        assert!(a.lookup(&new).is_none());
        assert_eq!(a.events[1].action, Action::Evicted);
        let first = a.sessions[0].secret.clone();
        a.sessions[0].started -= TTL;
        assert!(a.lookup(&first).is_none());
        assert_eq!(a.sessions.len(), 7);
        assert_eq!(a.events[0].action, Action::Expired);
    }
    #[test]
    fn key_verification_attempts_are_limited_across_routes() {
        let mut a = Access::new("old");
        let secret = a.sign_in("old", client(), None).unwrap();
        for _ in 0..4 {
            assert_eq!(a.prepare(&secret, "wrong"), Err(INCORRECT));
            assert_eq!(a.sign_in("bad", client(), None), Err(INCORRECT));
        }
        assert_eq!(a.prepare(&secret, "old"), Err(THROTTLED));
        assert_eq!(a.sign_in("old", client(), None), Err(THROTTLED));
        for t in &mut a.attempts {
            *t -= Duration::from_secs(61);
        }
        assert!(a.prepare(&secret, "old").is_ok());
    }
    #[test]
    fn key_change_is_session_bound_expiring_cancellable_and_atomic() {
        let mut a = Access::new("old");
        let secret = a.sign_in("old", client(), None).unwrap();
        let other = a.sign_in("old", client(), None).unwrap();
        assert_eq!(a.prepare(&secret, "incorrect"), Err(INCORRECT));
        let new = a.prepare(&secret, "old").unwrap();
        assert_eq!(a.begin(&other, &new), Err(EXPIRED));
        assert_eq!(a.begin(&secret, &"b".repeat(64)), Err(NOT_SAVED));
        a.cancel(&secret);
        assert_eq!(a.begin(&secret, &new), Err(EXPIRED));
        let new = a.prepare(&secret, "old").unwrap();
        a.sessions[0].pending.as_mut().unwrap().1 -= CHALLENGE;
        assert_eq!(a.begin(&secret, &new), Err(EXPIRED));
        let new = a.prepare(&secret, "old").unwrap();
        let (hash, c) = a.begin(&secret, &new).unwrap();
        assert_eq!(hash, digest("old"));
        assert!(a.lookup(&secret).is_none());
        assert_eq!(a.sign_in("old", c, None), Err(WAIT));
        a.finish(c, None);
        assert!(a.lookup(&secret).is_some() && a.lookup(&other).is_some());
        assert_eq!(a.begin(&secret, &new), Err(EXPIRED));
        let new = a.prepare(&secret, "old").unwrap();
        a.begin(&secret, &new).unwrap();
        a.finish(c, Some(&new));
        assert!(a.sessions.is_empty());
        assert_eq!(a.events[0].action, Action::KeyChanged);
        assert_eq!(a.sign_in("old", c, None), Err(INCORRECT));
        assert!(a.sign_in(&new, c, None).is_ok());
        assert!(!serde_json::to_string(&a.events).unwrap().contains(&new));
    }
}
