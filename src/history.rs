//! The collector is independent of every page request. No daemon is needed for host charts.
use crate::{
    container_history::{Collector, Counts, Entry, ListIssue, Sample},
    model::Service,
};
use std::{
    collections::VecDeque,
    sync::{Arc, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const KEEP: usize = 241;
pub const STEP: u64 = 15;
#[derive(Default)]
pub struct History {
    pub samples: VecDeque<Sample>,
    pub error: Option<ListIssue>,
}

impl History {
    pub fn latest(&self, now: u64) -> Option<&Sample> {
        self.samples
            .back()
            .filter(|s| self.error.is_none() && now.abs_diff(s.epoch) <= 45)
    }
    fn record(&mut self, result: Result<Sample, ListIssue>) {
        let epoch = result.as_ref().map_or_else(|_| now(), |s| s.epoch);
        if self.samples.back().is_some_and(|s| s.epoch > epoch) {
            self.samples.clear();
        }
        while self
            .samples
            .front()
            .is_some_and(|s| epoch.saturating_sub(s.epoch) > 3600)
        {
            self.samples.pop_front();
        }
        match result {
            Err(reason) => self.error = Some(reason),
            Ok(s) => {
                self.error = None;
                if self.samples.len() >= KEEP {
                    self.samples.pop_front();
                }
                self.samples.push_back(s)
            }
        }
    }
    pub fn start() -> Arc<RwLock<Self>> {
        let history = Arc::new(RwLock::new(Self::default()));
        let shared = history.clone();
        tokio::spawn(async move {
            let mut collector = Collector::new();
            loop {
                let started = tokio::time::Instant::now();
                let result = collector.sample().await;
                let period = if result.is_ok() { STEP } else { 30 };
                shared.write().unwrap().record(result);
                tokio::time::sleep_until(started + Duration::from_secs(period)).await;
            }
        });
        history
    }
    pub fn preview(services: &[Service]) -> Self {
        let mut history = Self::default();
        let now = now();
        for i in (0..KEEP as u64).rev() {
            history.record(Ok(simulated(services, now.saturating_sub(i * STEP))));
        }
        history
    }
    pub fn update_preview(&mut self, services: &[Service]) {
        let epoch = now();
        let last = self
            .samples
            .back()
            .map_or(epoch.saturating_sub(STEP), |s| s.epoch);
        let count = ((epoch.saturating_sub(last)) / STEP).min(KEEP as u64);
        if count == 0
            && let Some(sample) = self.samples.back_mut()
        {
            // Reflect demo actions immediately without moving the sampling clock.
            *sample = simulated(services, sample.epoch);
        }
        for i in (0..count).rev() {
            self.record(Ok(simulated(services, epoch - i * STEP)));
        }
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// Only used with --demo. Correlated bursts show how several services share a host.
fn simulated(services: &[Service], epoch: u64) -> Sample {
    let t = (epoch / STEP) as f64;
    let mut entries = Vec::new();
    for s in services.iter().filter(|s| s.state == "running").take(12) {
        let hash = s
            .name
            .bytes()
            .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b.into()));
        let k = hash as f64;
        let noise = |n: f64| ((t * 13.123 + k * n).sin() * 43758.545).fract().abs();
        let wave =
            |duration: f64, offset: f64| ((t / duration + offset).sin() * 0.5 + 0.5).powi(24);
        let peak = wave(14.1, 1.2) + 0.6 * wave(8.8, 3.4);
        let scale = 0.4 + (hash % 36) as f64 / 32.;
        let cpu = scale
            * (1.8
                + noise(1.27) * 1.1
                + 0.4 * (0.06 * t + k).sin()
                + 4.8 * peak
                + 3.5 * wave(4.3, k));
        let memory = scale * (152. + 3. * (t / 19. + k).sin() + 2. * noise(0.1) + 14. * peak);
        let bytes = scale * (0.1 + 0.6 * noise(2.0).powi(5) + 0.4 * wave(3.1, k) + 0.65 * peak);
        entries.push(Entry {
            issue: None,
            id: s.id.clone(),
            name: s.name.clone(),
            cpu: Some(cpu),
            memory: Some((memory * 1048576.) as u64),
            network: Some((bytes * 1048576.) as u64),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let mut counts = Counts::default();
    for s in services {
        counts.observe(&s.id, &s.name, &s.state, &s.status);
    }
    Sample {
        epoch,
        entries,
        counts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn demo_excludes_stopped_services_and_bounds_the_history() {
        let snapshot = crate::demo::Demo::default().snapshot();
        let mut data = History::preview(&snapshot.services);
        assert_eq!(data.samples.len(), KEEP);
        let last = data.samples.back().unwrap();
        assert!(!last.entries.is_empty());
        assert!(!last.entries.iter().any(|c| c.name == "redis-cache"));
        data.record(Err(ListIssue::Unavailable));
        assert!(data.error.is_some());
        data.record(Ok(Sample {
            epoch: now(),
            ..Default::default()
        }));
        assert!(data.samples.len() <= KEEP);
        assert!(data.error.is_none());
    }
}
