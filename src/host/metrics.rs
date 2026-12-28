//! The sampler owns the minute counters and series. Ask it for one consistent
//! snapshot, then compress and sync off the sampling and HTTP threads.
use super::{HISTORY, Monitor, Point, traffic::Traffic, unix_seconds};
use crate::panel::records::Record;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::sync::{Mutex, oneshot};

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Series {
    points: VecDeque<Point>,
    traffic: Traffic,
    memory: u64,
    disk: u64,
}
impl Series {
    fn valid(&self, _saved: u64) -> bool {
        let percent = |x: f32| x.is_finite() && (0.0..=100.001).contains(&x);
        self.points.len() <= HISTORY
            && self
                .points
                .iter()
                .zip(self.points.iter().skip(1))
                .all(|(p, q)| p.epoch < q.epoch)
            && self.points.iter().all(|p| {
                p.epoch > 0
                    && p.epoch <= 253_402_300_799
                    && percent(p.cpu)
                    && percent(p.memory)
                    && percent(p.disk)
                    && p.load
                        .is_none_or(|v| v.iter().all(|x| x.is_finite() && *x >= 0. && *x <= 1e9))
            })
            && self.traffic.valid()
    }
    fn trim(&mut self, now: u64) {
        if self.points.back().is_some_and(|p| p.epoch > now) {
            self.points.clear();
        }
        self.points.retain(|p| now.saturating_sub(p.epoch) < 3600);
    }
}
impl Monitor {
    pub(crate) fn resume(record: &Record) -> Self {
        let mut monitor = Self::new();
        if let Some(mut series) = record.load(Series::valid) {
            series.trim(unix_seconds());
            monitor.traffic = series.traffic;
            monitor.history = series.points;
            monitor.restored = Some((series.memory, series.disk));
        }
        monitor
    }
    pub(crate) fn series(&self) -> Series {
        Series {
            points: self.history.clone(),
            traffic: self.traffic.clone(),
            memory: self.host.mem_total,
            disk: self.host.disk_total,
        }
    }
    pub(super) fn check_capacity(&mut self) {
        if let Some((ram, disk)) = self.restored.take() {
            // A resized disk or RAM upgrade changes the denominator of percentages.
            if ram != self.host.mem_total || disk != self.host.disk_total {
                for p in &mut self.history {
                    if ram != self.host.mem_total {
                        p.ram_available = false;
                    }
                    if disk != self.host.disk_total {
                        p.disk_available = false;
                    }
                }
            }
            for p in &mut self.history {
                p.previous = true;
            }
        }
    }
}
type Request = oneshot::Sender<Series>;
#[derive(Default, Clone)]
pub(crate) struct Recorder {
    channel: Option<mpsc::Sender<Request>>,
    record: Record,
    serial: Arc<Mutex<()>>,
}
impl Recorder {
    pub(crate) fn start(record: Record) -> (Self, mpsc::Receiver<Request>) {
        let (tx, rx) = mpsc::channel();
        let recorder = Self {
            channel: Some(tx),
            record,
            serial: Default::default(),
        };
        if recorder.record.enabled() {
            let worker = recorder.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(15)).await;
                while worker.flush().await {
                    tokio::time::sleep(Duration::from_secs(120)).await;
                }
            });
        }
        (recorder, rx)
    }
    pub(crate) async fn flush(&self) -> bool {
        let _writing = self.serial.lock().await;
        let Some(channel) = &self.channel else {
            return false;
        };
        if !self.record.enabled() {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        if channel.send(tx).is_err() {
            return false;
        }
        let Ok(data) = rx.await else {
            return false;
        };
        let record = self.record.clone();
        tokio::task::spawn_blocking(move || {
            record.persist(&data);
            record.enabled()
        })
        .await
        .unwrap_or(false)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unordered_malformed_and_future_samples_and_trim_after_downtime() {
        let point = |epoch| Point {
            epoch,
            cpu: 64.,
            ..Default::default()
        };
        let mut s = Series::default();
        s.points.extend([point(1), point(2), point(3)]);
        assert!(s.valid(4));
        s.trim(3602);
        assert_eq!(s.points.len(), 1);
        s.points.push_back(point(3));
        assert!(!s.valid(4));
        s.points.back_mut().unwrap().epoch = 7;
        s.points.back_mut().unwrap().cpu = 101.;
        assert!(!s.valid(7));
        s.trim(5);
        assert!(s.points.is_empty());
    }
}
