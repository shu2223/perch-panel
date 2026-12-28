//! Short traffic summaries. Add byte deltas once per sample, independently of the page refresh rate.
use std::{collections::VecDeque, time::Duration};

#[derive(Clone, Debug, Default)]
pub struct Interface {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
    pub rx_total: u64,
    pub tx_total: u64,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Count {
    pub rx: u64,
    pub tx: u64,
    pub elapsed: Duration,
}

impl Count {
    fn add(&mut self, other: Count) {
        self.rx = self.rx.saturating_add(other.rx);
        self.tx = self.tx.saturating_add(other.tx);
        self.elapsed = self.elapsed.saturating_add(other.elapsed);
    }
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Traffic {
    minutes: VecDeque<(u64, Count)>,
    last: Option<u64>,
}

impl Traffic {
    pub(super) fn valid(&self) -> bool {
        self.minutes.len() <= 7 * 1440
            && self.last.is_none_or(|v| v <= 253_402_300_799)
            && self
                .minutes
                .iter()
                .zip(self.minutes.iter().skip(1))
                .all(|(prev, next)| prev.0 < next.0)
            && self.minutes.iter().all(|(minute, count)| {
                self.last.is_some_and(|last| *minute <= last / 60)
                    && !count.elapsed.is_zero()
                    && count.elapsed <= Duration::from_secs(120)
            })
    }

    pub(super) fn record(&mut self, now: u64, count: Count) -> [Count; 3] {
        if self.last.is_some_and(|t| t > now) {
            self.minutes.clear();
        }
        self.last = Some(now);
        let minute = now / 60;
        let today = minute / 1440 * 1440;
        let week = today.saturating_sub(6 * 1440);
        while self.minutes.front().is_some_and(|(t, _)| *t < week) {
            self.minutes.pop_front();
        }
        if !count.elapsed.is_zero() && count.elapsed <= Duration::from_secs(60) {
            match self.minutes.back_mut() {
                Some((t, value)) if *t == minute => value.add(count),
                _ => self.minutes.push_back((minute, count)),
            }
        }
        let mut totals = [Count::default(); 3];
        for &(t, value) in &self.minutes {
            if t >= minute.saturating_sub(59) {
                totals[0].add(value);
            }
            if t >= today {
                totals[1].add(value);
            }
            totals[2].add(value);
        }
        totals
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_sample_deltas_roll_over_by_utc_minute_and_day() {
        let mut traffic = Traffic::default();
        let start = 10 * 86400;
        let c = Count {
            rx: 13,
            tx: 1,
            elapsed: Duration::from_secs(3),
        };
        traffic.record(start - 3, c);
        let totals = traffic.record(start, c);
        assert_eq!(totals[0].rx, 26);
        assert_eq!(totals[1].rx, 13);
        assert_eq!(totals[2].elapsed.as_secs(), 6);
        assert_eq!(traffic.record(start + 59 * 60, c)[0].rx, 26);
        assert_eq!(traffic.record(start + 60 * 60, c)[0].tx, 2);
        assert_eq!(traffic.record(start + 6 * 86400, c)[2].rx, 4 * 13);
        assert_eq!(traffic.record(start + 7 * 86400, c)[2].tx, 2);
        assert_eq!(traffic.record(start, c), [c; 3]);
        assert_eq!(
            traffic.record(
                start + 67,
                Count {
                    elapsed: Duration::from_secs(67),
                    ..c
                }
            ),
            [c; 3]
        );
    }
}
