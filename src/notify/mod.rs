//! Notification inbox with bounded, ordered retries. No URLs, filenames or host secrets in events.
mod availability;
pub(crate) use availability::{Observation, Target};
mod delivery;
mod inbox;
mod rules;
pub(crate) use rules::Limits;
mod views;
use crate::{
    App,
    host::{Host, unix_seconds},
};
use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use delivery::Channel;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Mutex, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
enum Status {
    Local,
    Pending,
    Sent,
    Failed,
    Suspended,
    Demo,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
enum Message {
    Service(bool),
    Cpu(bool),
    Memory(bool),
    Disk(bool),
    Backup(bool),
    Certificate(bool),
    Endpoint(Target, bool),
    Test,
}
impl Message {
    fn details(self) -> (&'static str, &'static str, &'static str) {
        let state = |active| if active { "alert" } else { "recovered" };
        match self {
            Self::Service(v) => (
                "service",
                state(v),
                if v {
                    "检测到系统服务失败"
                } else {
                    "未再检测到失败的系统服务"
                },
            ),
            Self::Cpu(v) => (
                "cpu",
                state(v),
                if v {
                    "CPU 使用率持续达到告警值"
                } else {
                    "CPU 使用率已降至恢复值以内"
                },
            ),
            Self::Memory(v) => (
                "memory",
                state(v),
                if v {
                    "内存使用率持续达到告警值"
                } else {
                    "内存使用率已降至恢复值以内"
                },
            ),
            Self::Disk(v) => (
                "disk",
                state(v),
                if v {
                    "系统盘使用率持续达到告警值"
                } else {
                    "系统盘使用率已降至恢复值以内"
                },
            ),
            Self::Endpoint(_, v) => (
                "endpoint",
                state(v),
                if v {
                    "服务入口连续两次响应异常，请打开服务检查。"
                } else {
                    "此前异常的服务入口已连续两次响应正常。"
                },
            ),
            Self::Certificate(v) => (
                "certificate",
                state(v),
                if v {
                    "网站证书临近到期或连续两次未能核实，请打开证书检查"
                } else {
                    "已启用的网站证书均已通过检查，暂未发现临近到期的证书"
                },
            ),
            Self::Backup(true) => ("backup", "success", "定时备份完成，已核对副本"),
            Self::Backup(false) => ("backup", "error", "定时备份未完成，请检查来源和备份库"),
            Self::Test => ("test", "test", "Perch 测试通知"),
        }
    }
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: u64,
    time: u64,
    message: Message,
    #[serde(skip)]
    threshold: Option<u8>,
    status: Status,
    tries: u8,
    retry: u64,
}
impl Event {
    fn description(self) -> (&'static str, &'static str, String) {
        let (category, kind, text) = self.message.details();
        let resource = match category {
            "cpu" => Some("CPU"),
            "memory" => Some("内存"),
            "disk" => Some("系统盘"),
            _ => None,
        };
        let description = match (resource, self.threshold) {
            (Some(label), Some(n)) if kind == "alert" => format!("{label}使用率持续达到 {n}%"),
            (Some(label), Some(n)) => format!("{label}使用率已降至 {n}% 以内"),
            _ => text.to_owned(),
        };
        (category, kind, description)
    }
    fn payload(self) -> String {
        let (category, kind, text) = self.description();
        serde_json::json!({"source":"Perch","event":category,"state":kind,"timestamp":self.time,"text":text}).to_string()
    }
}
#[derive(Default)]
struct Watch {
    active: bool,
    count: u8,
}
impl Watch {
    fn change(&mut self, value: Option<f32>, samples: u8, limit: u8) -> Option<bool> {
        let Some(value) = value.filter(|v| v.is_finite()) else {
            self.count = 0;
            return None;
        };
        let new = if self.active {
            value > f32::from(limit.saturating_sub(5))
        } else {
            value >= f32::from(limit)
        };
        if self.active == new {
            self.count = 0;
            return None;
        }
        self.count += 1;
        if self.count < samples {
            return None;
        }
        self.active = new;
        self.count = 0;
        Some(new)
    }
}
#[derive(Default)]
struct StateData {
    http: availability::Monitors,
    // Only successful or definitively failed requests to this process's current channel.
    last_delivery: Option<(u64, bool)>,
    cert_enabled: bool,
    cert_warning: bool,
    cert_revision: u64,
    limits: Limits,
    settings_revision: u64,
    revision: u64,
    events: VecDeque<Event>,
    watches: [Watch; 4],
    last_test: Option<u64>,
}
pub struct Notices {
    channel: Channel,
    data: Mutex<StateData>,
    wake: tokio::sync::Notify,
    check_http: tokio::sync::Notify,
    saved: tokio::sync::Mutex<u64>,
}
impl Notices {
    pub fn new(demo: bool) -> Self {
        Self {
            channel: Channel::new(demo),
            data: Mutex::new(StateData {
                settings_revision: rand::random(),
                cert_revision: rand::random(),
                ..Default::default()
            }),
            wake: Default::default(),
            check_http: Default::default(),
            saved: Default::default(),
        }
    }
    fn emit(&self, data: &mut StateData, message: Message) {
        let time = unix_seconds();
        let status = match self.channel {
            Channel::Local | Channel::Invalid => Status::Local,
            Channel::Demo => Status::Demo,
            Channel::Webhook(_) => Status::Pending,
        };
        if data.events.len() >= 100 {
            data.events.pop_back();
        }
        data.events.push_front(Event {
            threshold: data.limits.threshold(message),
            id: rand::random(),
            time,
            message,
            status,
            tries: 0,
            retry: time,
        });
        data.revision = data.revision.wrapping_add(1);
        self.wake.notify_one();
    }
    pub fn backup(&self, ok: bool) {
        self.emit(&mut self.data.lock().unwrap(), Message::Backup(ok));
    }
    pub(crate) fn certificate_settings(&self) -> (bool, u64) {
        let state = self.data.lock().unwrap();
        (state.cert_enabled, state.cert_revision)
    }
    pub(crate) fn set_certificates(&self, revision: u64, enabled: bool) -> bool {
        let mut state = self.data.lock().unwrap();
        if state.cert_revision != revision || state.cert_enabled == enabled {
            return false;
        }
        state.cert_enabled = enabled;
        state.cert_warning = false;
        state.cert_revision = state.cert_revision.wrapping_add(1);
        state.revision = state.revision.wrapping_add(1);
        if !enabled {
            for e in &mut state.events {
                if matches!(e.message, Message::Certificate(_)) && e.status == Status::Pending {
                    e.status = Status::Suspended;
                }
            }
        }
        self.wake.notify_one();
        true
    }
    pub(crate) fn certificate_result(&self, revision: u64, warning: Option<bool>) {
        let mut state = self.data.lock().unwrap();
        if !state.cert_enabled || state.cert_revision != revision {
            return;
        }
        let next = warning.unwrap_or_default();
        if state.cert_warning != next {
            state.cert_warning = next;
            if warning.is_some() {
                self.emit(&mut state, Message::Certificate(next));
            } else {
                // Removing the last enabled site is not a recovery event.
                state.revision = state.revision.wrapping_add(1);
                self.wake.notify_one();
            }
        }
    }
    fn missing_sample(&self) {
        for watch in &mut self.data.lock().unwrap().watches {
            watch.count = 0;
        }
    }
    fn sample(&self, h: &Host, service: Option<bool>) {
        let ratio = |n: u64, d: u64| (d > 0).then(|| n as f32 * 100. / d as f32);
        let mut data = self.data.lock().unwrap();
        let limits = data.limits;
        for (idx, (message, value, samples, limit)) in [
            (
                Message::Service as fn(bool) -> Message,
                service.map(|b| if b { 100. } else { 0. }),
                1,
                90,
            ),
            (Message::Cpu, h.ready.then_some(h.cpu), 3, limits.cpu),
            (
                Message::Memory,
                ratio(h.mem_used, h.mem_total),
                3,
                limits.memory,
            ),
            (
                Message::Disk,
                ratio(h.disk_used, h.disk_total),
                3,
                limits.disk,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(raised) = data.watches[idx].change(value, samples, limit) {
                self.emit(&mut data, message(raised));
            }
        }
    }
    fn pending(&self, now: u64) -> Option<Event> {
        self.data
            .lock()
            .unwrap()
            .events
            .iter()
            .rev()
            .find(|e| e.status == Status::Pending)
            .filter(|e| e.retry <= now)
            .copied()
    }
    fn delivered(&self, id: u64, ok: bool, now: u64) {
        let mut data = self.data.lock().unwrap();
        if let Some(e) = data
            .events
            .iter_mut()
            .find(|e| e.id == id && e.status == Status::Pending)
        {
            e.tries += 1;
            e.status = if ok {
                Status::Sent
            } else if e.tries >= 3 {
                Status::Failed
            } else {
                e.retry = now.saturating_add(if e.tries == 1 { 15 } else { 45 });
                Status::Pending
            };
            if e.status != Status::Pending {
                data.last_delivery = Some((now, ok));
            }
            data.revision = data.revision.wrapping_add(1);
        }
    }
}

pub fn start(app: &App) {
    let node = app.node.clone();
    tokio::spawn(async move {
        let mut previous = std::collections::BTreeMap::new();
        loop {
            {
                let host = node.reading.read().unwrap();
                if host.sampled.elapsed() <= Duration::from_secs(15) {
                    let alerts = node.ops.alerts();
                    let visible = alerts.as_ref().map(|a| !a.is_empty());
                    if let Some(now) = alerts {
                        if now
                            .iter()
                            .any(|(name, stamp)| previous.get(name) != Some(stamp))
                        {
                            node.notices.data.lock().unwrap().watches[0] = Watch::default();
                        }
                        previous = now;
                    }
                    if visible == Some(false) && node.ops.notification_status() == Some(true) {
                        // Silently re-arm on acknowledgement, without a false recovery message.
                        node.notices.data.lock().unwrap().watches[0] = Watch::default();
                        node.notices.sample(&host.host, None);
                    } else {
                        node.notices.sample(&host.host, visible);
                    }
                } else {
                    node.notices.missing_sample();
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    if !matches!(app.node.notices.channel, Channel::Webhook(_))
        && !app.node.records.notices.enabled()
        && !app.node.records.rules.enabled()
        && !app.node.records.certificates.enabled()
        && !app.node.records.http.enabled()
    {
        return;
    }
    let node = app.node.clone();
    tokio::spawn(async move {
        let notices = &node.notices;
        loop {
            notices.flush(&node.records).await;
            if let Some(event) = notices.pending(unix_seconds())
                && let Some(_guard) = node.control.activity()
            {
                notices.flush(&node.records).await;
                if notices
                    .pending(unix_seconds())
                    .is_none_or(|pending| pending.id != event.id)
                {
                    continue;
                }
                let ok = notices.channel.send(event.payload(), event.id).await;
                notices.delivered(event.id, ok, unix_seconds());
            } else {
                let _ = tokio::time::timeout(Duration::from_secs(3), notices.wake.notified()).await;
            }
        }
    });
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/notifications", get(index).post(test))
        .route("/notifications/rules", axum::routing::post(rules::change))
}
async fn index(State(app): State<App>) -> Response {
    views::index(&app, None)
}
async fn test(State(app): State<App>) -> Response {
    let notices = &app.node.notices;
    if matches!(notices.channel, Channel::Invalid | Channel::Local) {
        return (StatusCode::FORBIDDEN, "未启用通知渠道。").into_response();
    }
    let now = unix_seconds();
    let mut data = notices.data.lock().unwrap();
    if data
        .last_test
        .is_some_and(|when| now.saturating_sub(when) < 60)
    {
        drop(data);
        let mut res = views::index(&app, Some("一分钟内只能发送一次测试。"));
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return res;
    }
    data.last_test = Some(now);
    notices.emit(&mut data, Message::Test);
    app.node.ops.record("通知 · 创建测试消息".into(), true);
    Redirect::to("/notifications").into_response()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Local,
    Invalid,
    Simulated,
    Webhook {
        pending: usize,
        last: Option<(u64, bool)>,
    },
}
impl Notices {
    pub(crate) fn delivery(&self) -> Delivery {
        match self.channel {
            Channel::Local => Delivery::Local,
            Channel::Invalid => Delivery::Invalid,
            Channel::Demo => Delivery::Simulated,
            Channel::Webhook(_) => {
                let data = self.data.lock().unwrap();
                Delivery::Webhook {
                    last: data.last_delivery,
                    pending: data
                        .events
                        .iter()
                        .filter(|e| e.status == Status::Pending)
                        .count(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspection_never_assumes_that_an_installed_channel_has_received_a_message() {
        let mut n = Notices::new(true);
        n.channel = Channel::Webhook("https://example.invalid/secret".into());
        let now = unix_seconds();
        assert_eq!(
            n.delivery(),
            Delivery::Webhook {
                pending: 0,
                last: None
            }
        );
        n.backup(false);
        let id = n.pending(now + 1).unwrap().id;
        n.delivered(id, false, now + 2);
        assert_eq!(
            n.delivery(),
            Delivery::Webhook {
                pending: 1,
                last: None
            }
        );
        n.delivered(id, false, now + 17);
        n.delivered(id, false, now + 62);
        assert_eq!(
            n.delivery(),
            Delivery::Webhook {
                pending: 0,
                last: Some((now + 62, false))
            }
        );
        n.backup(true);
        let id = n.pending(now + 63).unwrap().id;
        n.delivered(id, true, now + 64);
        assert_eq!(
            n.delivery(),
            Delivery::Webhook {
                pending: 0,
                last: Some((now + 64, true))
            }
        );
    }

    #[test]
    fn missing_samples_do_not_generate_a_recovery_and_duplicate_alerts_are_suppressed() {
        let n = Notices::new(true);
        let mut h = Host {
            cpu: 92.,
            ready: true,
            ..Default::default()
        };
        for _ in 0..5 {
            n.sample(&h, Some(true))
        }
        assert_eq!(n.data.lock().unwrap().events.len(), 2);
        h.cpu = 87.;
        n.sample(&h, None);
        assert_eq!(n.data.lock().unwrap().events.len(), 2);
        h.cpu = 85.;
        for _ in 0..5 {
            n.sample(&h, Some(false))
        }
        let log = n.data.lock().unwrap();
        assert_eq!(log.events.len(), 4);
        assert_eq!(log.events[0].message.details().1, "recovered");
        assert!(!log.events[0].payload().contains("http"));
    }
    #[test]
    fn a_paused_sampler_resets_only_the_partial_count() {
        let n = Notices::new(true);
        let mut host = Host {
            cpu: 96.,
            ready: true,
            ..Default::default()
        };
        n.sample(&host, None);
        n.sample(&host, None);
        n.missing_sample();
        n.sample(&host, None);
        assert!(n.data.lock().unwrap().events.is_empty());
        n.sample(&host, None);
        n.sample(&host, None);
        host.cpu = 10.;
        n.sample(&host, None);
        n.missing_sample();
        n.sample(&host, None);
        n.sample(&host, None);
        assert_eq!(n.data.lock().unwrap().events.len(), 1);
        n.sample(&host, None);
        assert_eq!(n.data.lock().unwrap().events.len(), 2);
    }
    #[test]
    fn ordered_retries_stop_at_three_attempts() {
        let mut n = Notices::new(true);
        n.channel = Channel::Webhook("https://invalid.example".into());
        n.backup(false);
        n.backup(true);
        let now = unix_seconds();
        let id = n.pending(now).unwrap().id;
        n.delivered(id, false, now);
        assert!(n.pending(now + 14).is_none());
        assert_eq!(n.pending(now + 15).unwrap().id, id);
        n.delivered(id, false, now + 15);
        assert!(n.pending(now + 59).is_none());
        n.delivered(id, false, now + 60);
        assert_eq!(n.data.lock().unwrap().events[1].status, Status::Failed);
        assert_eq!(n.pending(now + 60).unwrap().message.details().1, "success");
    }
}
