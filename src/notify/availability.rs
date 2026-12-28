//! State for explicitly selected loopback HTTP targets. Only an opaque binding
//! and the alert state survive a restart. A stale result never wins a later edit.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

pub(crate) type Target = [u8; 32];
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Observation {
    pub active: bool,
    pub changed: bool,
    pub code: Option<u16>,
    pub at: u64,
    last: Option<Instant>,
    generation: u64,
}
impl Observation {
    fn new(active: bool) -> Self {
        Self {
            active,
            generation: rand::random(),
            ..Default::default()
        }
    }
    fn observe(&mut self, code: Option<u16>, at: u64) -> Option<bool> {
        let was_recent = self.at > 0 && at >= self.at && at - self.at <= 90;
        let alert = !code.is_some_and(|v| (200..400).contains(&v));
        self.at = at;
        self.last = Some(Instant::now());
        self.code = code;
        if alert == self.active {
            self.changed = false;
            return None;
        }
        if !self.changed || !was_recent {
            self.changed = true;
            return None;
        }
        self.active = alert;
        self.changed = false;
        Some(alert)
    }
    pub(crate) fn stale(&self, now: u64) -> bool {
        self.at > 0 && (self.at > now || now - self.at > 90)
    }
}

pub(crate) struct Monitors {
    pub(super) watches: BTreeMap<Target, Observation>,
    revision: u64,
}
impl Default for Monitors {
    fn default() -> Self {
        Self {
            watches: BTreeMap::new(),
            revision: rand::random(),
        }
    }
}
impl Monitors {
    pub(super) fn restored(watches: impl Iterator<Item = (Target, bool)>) -> Self {
        Self {
            watches: watches
                .map(|(id, active)| (id, Observation::new(active)))
                .collect(),
            ..Default::default()
        }
    }
}

impl Notices {
    pub(crate) fn monitoring(&self) -> (u64, BTreeMap<Target, Observation>) {
        let data = self.data.lock().unwrap();
        (data.http.revision, data.http.watches.clone())
    }
    pub(crate) fn http_issue(&self) -> bool {
        self.data
            .lock()
            .unwrap()
            .http
            .watches
            .values()
            .any(|s| s.active)
    }
    pub(crate) fn retain_targets(&self, allowed: &BTreeSet<Target>) {
        let mut data = self.data.lock().unwrap();
        let before = data.http.watches.len();
        data.http.watches.retain(|id, _| allowed.contains(id));
        if before != data.http.watches.len() {
            for e in &mut data.events {
                if let Message::Endpoint(id, _) = e.message
                    && !allowed.contains(&id)
                    && e.status == Status::Pending
                {
                    e.status = Status::Suspended;
                }
            }
            data.http.revision = data.http.revision.wrapping_add(1);
            data.revision = data.revision.wrapping_add(1);
            self.wake.notify_one();
        }
    }
    pub(crate) fn set_target(&self, revision: u64, id: Target, enable: bool) -> bool {
        let mut data = self.data.lock().unwrap();
        if revision != data.http.revision || data.http.watches.contains_key(&id) == enable {
            return false;
        }
        if enable {
            if data.http.watches.len() >= 32 {
                return false;
            }
            data.http.watches.insert(id, Observation::new(false));
        } else {
            data.http.watches.remove(&id);
            for e in &mut data.events {
                if matches!(e.message,Message::Endpoint(key,_) if key==id)
                    && e.status == Status::Pending
                {
                    e.status = Status::Suspended;
                }
            }
        }
        data.http.revision = data.http.revision.wrapping_add(1);
        data.revision = data.revision.wrapping_add(1);
        self.wake.notify_one();
        self.check_http.notify_one();
        true
    }
    pub(crate) fn due(&self, interval: Duration) -> Vec<(Target, u64)> {
        self.data
            .lock()
            .unwrap()
            .http
            .watches
            .iter()
            .filter(|(_, s)| s.last.is_none_or(|t| t.elapsed() >= interval))
            .map(|(id, watch)| (*id, watch.generation))
            .collect()
    }
    pub(crate) fn current(&self, id: Target, generation: u64) -> bool {
        self.data
            .lock()
            .unwrap()
            .http
            .watches
            .get(&id)
            .is_some_and(|e| e.generation == generation)
    }
    pub(crate) fn observed(&self, id: Target, generation: u64, code: Option<u16>, now: u64) {
        let mut data = self.data.lock().unwrap();
        if let Some(watch) = data.http.watches.get_mut(&id)
            && watch.generation == generation
            && let Some(alert) = watch.observe(code, now)
        {
            self.emit(&mut data, Message::Endpoint(id, alert));
        }
    }
    pub(crate) async fn wait_for_monitor(&self, interval: Duration) {
        let delay = self
            .data
            .lock()
            .unwrap()
            .http
            .watches
            .values()
            .map(|s| {
                s.last.map_or(Duration::ZERO, |last| {
                    interval.saturating_sub(last.elapsed())
                })
            })
            .min();
        if let Some(d) = delay {
            let _ = tokio::time::timeout(d, self.check_http.notified()).await;
        } else {
            self.check_http.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuous_failures_and_recovery_require_two_current_observations() {
        let mut item = Observation::new(false);
        assert_eq!(item.observe(None, 1), None);
        assert_eq!(item.observe(Some(302), 31), None);
        assert_eq!(item.observe(Some(404), 61), None);
        assert_eq!(item.observe(Some(503), 200), None);
        assert_eq!(item.observe(None, 230), Some(true));
        assert!(item.active);
        assert_eq!(item.observe(Some(500), 260), None);
        assert_eq!(item.observe(Some(200), 290), None);
        assert_eq!(item.observe(None, 320), None);
        assert_eq!(item.observe(Some(204), 350), None);
        assert_eq!(item.observe(Some(301), 380), Some(false));
        assert!(!item.active && !item.changed && item.stale(471));
    }
    #[test]
    fn a_removed_readded_or_revoked_binding_cannot_receive_a_stale_result() {
        let n = Notices::new(true);
        let id = [2; 32];
        let (rev, _) = n.monitoring();
        assert!(n.set_target(rev, id, true));
        assert!(!n.set_target(rev, id, false));
        let generation = n.due(Duration::ZERO)[0].1;
        assert!(n.set_target(n.monitoring().0, id, false));
        assert!(n.set_target(n.monitoring().0, id, true));
        n.observed(id, generation, None, 180);
        assert_eq!(n.monitoring().1[&id].at, 0);
        let fresh = n.due(Duration::ZERO)[0].1;
        n.observed(id, fresh, None, 210);
        n.observed(id, fresh, None, 240);
        n.observed(id, fresh, None, 270);
        assert!(n.http_issue());
        assert_eq!(n.data.lock().unwrap().events.len(), 1);
        n.retain_targets(&BTreeSet::new());
        assert!(n.monitoring().1.is_empty() && !n.http_issue());
    }
}
