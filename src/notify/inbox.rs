//! A retry belongs to the exact administrator-configured destination. No message
//! text or URL can be supplied by restoring an inbox.
use super::rules::Settings;
use super::*;
use crate::panel::records::Records;
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inbox {
    destination: Option<[u8; 32]>,
    active: [bool; 4],
    last_test: Option<u64>,
    events: VecDeque<Event>,
}
fn fingerprint(channel: &Channel) -> Option<[u8; 32]> {
    match channel {
        Channel::Webhook(url) => Some(Sha256::digest(url.as_bytes()).into()),
        _ => None,
    }
}
impl Inbox {
    fn capture(data: &StateData, channel: &Channel) -> Self {
        Self {
            destination: fingerprint(channel),
            active: std::array::from_fn(|i| data.watches[i].active),
            last_test: data.last_test,
            events: data
                .events
                .iter()
                .filter(|e| !matches!(e.message, Message::Certificate(_) | Message::Endpoint(..)))
                .copied()
                .collect(),
        }
    }
    fn valid(&self, saved: u64) -> bool {
        self.events_valid(saved)
            && self
                .events
                .iter()
                .all(|e| !matches!(e.message, Message::Certificate(_) | Message::Endpoint(..)))
    }
    fn events_valid(&self, _saved: u64) -> bool {
        let mut ids = std::collections::HashSet::new();
        self.events.len() <= 100
            && self.events.iter().all(|e| {
                ids.insert(e.id)
                    && e.time > 0
                    && e.time <= 253_402_300_799
                    && e.retry <= 253_402_300_799
                    && match e.status {
                        Status::Pending => e.tries < 3 && self.destination.is_some(),
                        Status::Failed => e.tries == 3,
                        Status::Sent => (1..=3).contains(&e.tries),
                        Status::Local => e.tries == 0,
                        Status::Suspended => e.tries < 3,
                        Status::Demo => false,
                    }
            })
    }
    fn restore(mut self, channel: &Channel, now: u64) -> StateData {
        let different = self.destination != fingerprint(channel);
        let mut changed = different;
        for event in &mut self.events {
            if event.status != Status::Pending {
                continue;
            }
            if different || event.time > now || now.saturating_sub(event.time) > 86400 {
                event.status = Status::Suspended;
                changed = true;
            } else {
                event.retry = event.retry.min(now.saturating_add(45));
            }
        }
        StateData {
            http: Default::default(),
            last_delivery: None,
            cert_enabled: false,
            cert_warning: false,
            cert_revision: rand::random(),
            limits: Default::default(),
            settings_revision: rand::random(),
            revision: u64::from(changed),
            watches: self.active.map(|active| Watch {
                active: active && !different,
                count: 0,
            }),
            last_test: self.last_test.filter(|&t| t <= now),
            events: self.events,
        }
    }
}
// Older panels reject new message kinds. Keep certificate events and
// their opt-in in a separate file; reuse the destination/retry checks.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CertificateLog {
    enabled: bool,
    warning: bool,
    messages: Inbox,
}
impl CertificateLog {
    fn capture(data: &StateData, channel: &Channel) -> Self {
        Self {
            enabled: data.cert_enabled,
            warning: data.cert_warning,
            messages: Inbox {
                destination: fingerprint(channel),
                active: [false; 4],
                last_test: None,
                events: data
                    .events
                    .iter()
                    .filter(|e| matches!(e.message, Message::Certificate(_)))
                    .copied()
                    .collect(),
            },
        }
    }
    fn valid(&self, saved: u64) -> bool {
        (self.enabled || !self.warning)
            && self.messages.active == [false; 4]
            && self.messages.last_test.is_none()
            && self.messages.events_valid(saved)
            && self.messages.events.iter().all(|e| {
                matches!(e.message, Message::Certificate(_))
                    && (self.enabled || e.status != Status::Pending)
            })
    }
    fn apply(self, data: &mut StateData, channel: &Channel, now: u64) {
        data.cert_enabled = self.enabled;
        data.cert_warning = self.warning && self.messages.destination == fingerprint(channel);
        merge(data, self.messages.restore(channel, now));
    }
}
fn merge(data: &mut StateData, extra: StateData) {
    data.revision = data.revision.wrapping_add(extra.revision);
    for e in extra.events {
        if !data.events.iter().any(|current| current.id == e.id) {
            data.events.push_back(e);
        }
    }
    data.events
        .make_contiguous()
        .sort_by_key(|e| std::cmp::Reverse(e.time));
    data.events.truncate(100);
}

// Maintain the original inbox contract on rollback. This separate record contains
// fingerprints of operator-assigned loopback bindings, never raw names or ports.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointLog {
    selected: Vec<(Target, bool)>,
    messages: Inbox,
}
impl EndpointLog {
    fn capture(data: &StateData, channel: &Channel) -> Self {
        Self {
            selected: data
                .http
                .watches
                .iter()
                .map(|(k, s)| (*k, s.active))
                .collect(),
            messages: Inbox {
                destination: fingerprint(channel),
                active: [false; 4],
                last_test: None,
                events: data
                    .events
                    .iter()
                    .filter(|e| matches!(e.message, Message::Endpoint(..)))
                    .copied()
                    .collect(),
            },
        }
    }
    fn valid(&self, saved: u64) -> bool {
        let mut unique = std::collections::HashSet::new();
        self.selected.len()<=32 && self.selected.iter().all(|(id,_)|unique.insert(*id))
            && self.messages.active==[false;4] && self.messages.last_test.is_none()
            && self.messages.events_valid(saved) && self.messages.events.iter().all(|e|{
                matches!(e.message,Message::Endpoint(id,_) if e.status!=Status::Pending || unique.contains(&id))
            })
    }
    fn apply(self, data: &mut StateData, channel: &Channel, now: u64) {
        let same = self.messages.destination == fingerprint(channel);
        data.http = availability::Monitors::restored(
            self.selected
                .into_iter()
                .map(|(id, active)| (id, active && same)),
        );
        merge(data, self.messages.restore(channel, now));
    }
}
impl Notices {
    pub(crate) fn resume(demo: bool, records: &Records) -> Self {
        let mut n = Self::new(demo);
        if let Some(saved) = records.notices.load(Inbox::valid) {
            n.data = Mutex::new(saved.restore(&n.channel, unix_seconds()));
        }
        if let Some(log) = records.certificates.load(CertificateLog::valid) {
            log.apply(n.data.get_mut().unwrap(), &n.channel, unix_seconds());
        }
        if let Some(log) = records.http.load(EndpointLog::valid) {
            log.apply(n.data.get_mut().unwrap(), &n.channel, unix_seconds());
        }
        if let Some(settings) = records.rules.load(Settings::valid) {
            settings.apply(n.data.get_mut().unwrap());
        }
        n
    }
    pub(crate) async fn flush(&self, records: &Records) {
        if !records.notices.enabled()
            && !records.rules.enabled()
            && !records.certificates.enabled()
            && !records.http.enabled()
        {
            return;
        }
        let mut saved = self.saved.lock().await;
        let (revision, inbox, settings, certs, http) = {
            let data = self.data.lock().unwrap();
            if data.revision == *saved {
                return;
            }
            (
                data.revision,
                Inbox::capture(&data, &self.channel),
                Settings::capture(&data),
                CertificateLog::capture(&data, &self.channel),
                EndpointLog::capture(&data, &self.channel),
            )
        };
        let record = records.notices.clone();
        let rules = records.rules.clone();
        let alerts = records.certificates.clone();
        let probes = records.http.clone();
        if tokio::task::spawn_blocking(move || {
            if certs.enabled
                || !certs.messages.events.is_empty()
                || matches!(alerts.status(), crate::panel::records::Status::Saved(_))
            {
                alerts.persist(&certs);
            }
            if !http.selected.is_empty()
                || !http.messages.events.is_empty()
                || matches!(probes.status(), crate::panel::records::Status::Saved(_))
            {
                probes.persist(&http);
            }
            rules.persist(&settings);
            record.persist(&inbox);
        })
        .await
        .is_ok()
        {
            *saved = revision;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn capture() -> (Inbox, Channel) {
        let mut notices = Notices::new(true);
        notices.channel = Channel::Webhook("https://example.invalid/private-destination".into());
        notices.backup(false);
        let id = notices.pending(unix_seconds()).unwrap().id;
        notices.delivered(id, false, unix_seconds());
        let stored = Inbox::capture(&notices.data.lock().unwrap(), &notices.channel);
        (stored, notices.channel)
    }
    #[test]
    fn certificates_are_separate_and_disabling_cancels_queued_deliveries() {
        let mut n = Notices::new(true);
        n.channel = Channel::Webhook("https://example.invalid/private-endpoint".into());
        let (enabled, first) = n.certificate_settings();
        assert!(!enabled);
        assert!(n.set_certificates(first, true));
        assert!(!n.set_certificates(first, false));
        let (_, rev) = n.certificate_settings();
        n.certificate_result(first, Some(true));
        assert!(n.pending(unix_seconds()).is_none());
        n.certificate_result(rev, Some(true));
        n.certificate_result(rev, Some(true));
        let msg = n.pending(unix_seconds()).unwrap();
        assert_eq!(msg.description().0, "certificate");
        assert!(!msg.payload().contains("private-endpoint"));
        n.backup(true);
        let (base, certs) = {
            let data = n.data.lock().unwrap();
            (
                Inbox::capture(&data, &n.channel),
                CertificateLog::capture(&data, &n.channel),
            )
        };
        assert!(certs.valid(0) && base.valid(0));
        assert_eq!(base.events.len(), 1);
        assert_eq!(certs.messages.events.len(), 1);
        assert!(
            !serde_json::to_string(&base)
                .unwrap()
                .contains("Certificate")
        );
        let raw = serde_json::to_string(&certs).unwrap();
        assert!(!raw.contains("private-endpoint"));
        let mut state = base.restore(&n.channel, unix_seconds());
        certs.apply(&mut state, &n.channel, unix_seconds());
        assert_eq!(state.events.len(), 2);
        assert!(state.cert_enabled && state.cert_warning);
        let previous: CertificateLog = serde_json::from_str(&raw).unwrap();
        let mut different = StateData::default();
        previous.apply(&mut different, &Channel::Local, unix_seconds());
        assert!(!different.cert_warning);
        assert_eq!(different.events[0].status, Status::Suspended);
        assert!(n.set_certificates(rev, false));
        n.delivered(msg.id, false, unix_seconds());
        let data = n.data.lock().unwrap();
        assert_eq!(data.events[1].status, Status::Suspended);
        assert!(CertificateLog::capture(&data, &n.channel).valid(0));
    }
    #[test]
    fn monitored_services_resume_only_for_the_same_channel_and_binding() {
        let mut n = Notices::new(true);
        n.channel = Channel::Webhook("https://example.invalid/restricted".into());
        let id = [43; 32];
        let now = unix_seconds();
        assert!(n.set_target(n.monitoring().0, id, true));
        let gen_id = n.due(Duration::ZERO)[0].1;
        n.observed(id, gen_id, None, now - 31);
        n.observed(id, gen_id, Some(500), now);
        let (archive, base) = {
            let state = n.data.lock().unwrap();
            (
                EndpointLog::capture(&state, &n.channel),
                Inbox::capture(&state, &n.channel),
            )
        };
        assert!(archive.valid(now) && base.valid(now) && base.events.is_empty());
        assert_eq!(archive.messages.events.len(), 1);
        let e = archive.messages.events[0];
        let payload: serde_json::Value = serde_json::from_str(&e.payload()).unwrap();
        assert!(
            !payload["text"].as_str().unwrap().contains("500")
                && !e.payload().contains("restricted")
        );
        let bytes = serde_json::to_vec(&archive).unwrap();
        let read = || serde_json::from_slice::<EndpointLog>(&bytes).unwrap();
        let mut state = StateData::default();
        archive.apply(&mut state, &n.channel, now);
        assert!(state.http.watches[&id].active);
        assert_eq!(state.events[0].status, Status::Pending);
        let mut other = StateData::default();
        read().apply(&mut other, &Channel::Local, now);
        assert!(!other.http.watches[&id].active);
        assert_eq!(other.events[0].status, Status::Suspended);
        let mut invalid = read();
        invalid.selected.push((id, false));
        assert!(!invalid.valid(now));
        n.retain_targets(&Default::default());
        let state = n.data.lock().unwrap();
        assert_eq!(state.events[0].status, Status::Suspended);
        assert!(EndpointLog::capture(&state, &n.channel).valid(now));
    }
    #[test]
    fn retries_resume_only_on_the_original_channel_and_keep_their_id() {
        let (inbox, channel) = capture();
        let msg = inbox.events[0].payload();
        let raw = serde_json::to_string(&inbox).unwrap();
        assert!(!raw.contains("example.invalid") && !raw.contains("private-destination"));
        let reloaded: Inbox = serde_json::from_str(&raw).unwrap();
        assert!(reloaded.valid(unix_seconds()));
        let data = reloaded.restore(&channel, unix_seconds());
        let e = data.events[0];
        assert_eq!(e.id, inbox.events[0].id);
        assert_eq!(e.tries, 1);
        assert_eq!(e.status, Status::Pending);
        assert_eq!(msg, e.payload());
        let new = Channel::Webhook("https://example.invalid/different".into());
        let canceled = inbox.restore(&new, unix_seconds());
        assert_eq!(canceled.events[0].status, Status::Suspended);
    }
    #[test]
    fn stale_or_duplicated_notices_are_not_redelivered() {
        let (mut inbox, channel) = capture();
        inbox.events.push_back(inbox.events[0]);
        assert!(!inbox.valid(unix_seconds()));
        inbox.events.pop_back();
        let now = inbox.events[0].time;
        assert_eq!(
            inbox.restore(&channel, now + 86401).events[0].status,
            Status::Suspended
        );
    }
}
