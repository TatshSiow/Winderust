//! Dashboard and per-process I/O rates. Each sampler owns its own baselines.
use std::{collections::BTreeMap, time::Instant};

use crate::metric_values::{
    ChargingStatus, IoUsageSnapshot, MemoryUsageSnapshot, NetworkUsageSnapshot, SystemCommit,
    MAX_SAMPLE_GAP,
};

pub(crate) fn charging_status(plugged_in: Option<bool>, charging: bool) -> ChargingStatus {
    match (plugged_in, charging) {
        (Some(false), _) => ChargingStatus::OnBattery,
        (_, true) => ChargingStatus::Charging,
        (Some(true), false) => ChargingStatus::PluggedIn,
        (None, false) => ChargingStatus::Unavailable,
    }
}

pub(crate) fn memory_usage_from_pages(
    page_size: usize,
    (total, available): (usize, usize),
    (committed, limit): (usize, usize),
) -> MemoryUsageSnapshot {
    if page_size == 0 {
        return MemoryUsageSnapshot::default();
    }
    let bytes = |pages: usize| (pages as u64).checked_mul(page_size as u64);
    let physical = bytes(total)
        .filter(|&total| total != 0)
        .zip(bytes(available))
        .and_then(|(total, available)| total.checked_sub(available).map(|used| (used, total)));
    let system_commit = bytes(committed)
        .zip(bytes(limit).filter(|&limit| limit != 0))
        .map(|(committed_bytes, limit_bytes)| SystemCommit {
            committed_bytes,
            limit_bytes,
        });

    MemoryUsageSnapshot {
        percent: physical.map(|(used, total)| (used as f64 * 100.0 / total as f64).floor() as f32),
        used_physical_bytes: physical.map(|(used, _)| used),
        total_physical_bytes: physical.map(|(_, total)| total),
        system_commit,
    }
}

pub(crate) fn io_usage_from_rates(read: Option<f64>, write: Option<f64>) -> IoUsageSnapshot {
    IoUsageSnapshot {
        read_bytes_per_second: read,
        write_bytes_per_second: write,
        bytes_per_second: read.zip(write).map(|(read, write)| read + write),
    }
}

#[derive(Debug, Default)]
pub(crate) struct DashboardHistory {
    last_sample: Option<Instant>,
    previous_network: Option<NetworkCounterSample>,
}

#[derive(Debug)]
pub(crate) struct NetworkCounterSample {
    pub(crate) interfaces: BTreeMap<u64, (u64, u64)>,
    pub(crate) sampled_at: Instant,
}

impl DashboardHistory {
    /// The caller must also re-prime its native counters after a gap.
    #[must_use]
    pub(crate) fn resumed_after_gap(&mut self, now: Instant) -> bool {
        let expired = self
            .last_sample
            .replace(now)
            .is_some_and(|previous| now.duration_since(previous) > MAX_SAMPLE_GAP);
        if expired {
            self.previous_network = None;
        }
        expired
    }

    pub(crate) fn network(
        &mut self,
        current: Option<NetworkCounterSample>,
    ) -> NetworkUsageSnapshot {
        let previous = std::mem::replace(&mut self.previous_network, current);
        let (Some(previous), Some(current)) = (previous, self.previous_network.as_ref()) else {
            return NetworkUsageSnapshot::default();
        };
        let elapsed = current
            .sampled_at
            .duration_since(previous.sampled_at)
            .as_secs_f64();
        let mut totals = CounterDeltas::default();
        for (identity, &counters) in &current.interfaces {
            if let Some(&old) = previous.interfaces.get(identity) {
                totals.add(old, counters);
            }
        }
        let Some((download, upload)) = totals.rates(elapsed) else {
            return NetworkUsageSnapshot::default();
        };
        NetworkUsageSnapshot {
            bytes_per_second: Some(download + upload),
            download_bytes_per_second: Some(download),
            upload_bytes_per_second: Some(upload),
        }
    }
}

/// Kept with the provider's PID entry, even while its handle is released.
#[derive(Default)]
pub(crate) struct ProcessIoBaseline {
    creation_time: u64,
    previous: Option<(u64, u64)>,
}

impl ProcessIoBaseline {
    pub(crate) fn set_generation(&mut self, creation_time: u64) {
        if self.creation_time != creation_time {
            self.previous = None;
            self.creation_time = creation_time;
        }
    }

    #[cfg(test)]
    pub(crate) fn creation_time(&self) -> u64 {
        self.creation_time
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct IoHistory {
    sampled_at: Option<Instant>,
}

impl IoHistory {
    pub(crate) fn finish(
        &mut self,
        current: Option<Instant>,
        totals: CounterDeltas,
    ) -> IoUsageSnapshot {
        let previous = std::mem::replace(&mut self.sampled_at, current);
        let Some((previous, current)) = previous.zip(current) else {
            return IoUsageSnapshot::default();
        };
        let Some((read, write)) = totals.rates(current.duration_since(previous).as_secs_f64())
        else {
            return IoUsageSnapshot::default();
        };
        io_usage_from_rates(Some(read), Some(write))
    }
}

#[derive(Default)]
pub(crate) struct CounterDeltas(Option<(u64, u64)>);

impl CounterDeltas {
    pub(crate) fn record_process(
        &mut self,
        baseline: &mut ProcessIoBaseline,
        counters: (u64, u64),
    ) {
        if let Some(previous) = baseline.previous.replace(counters) {
            self.add(previous, counters);
        }
    }

    fn add(&mut self, old: (u64, u64), new: (u64, u64)) {
        let (Some(first), Some(second)) = (new.0.checked_sub(old.0), new.1.checked_sub(old.1))
        else {
            return;
        };
        let (total_first, total_second) = self.0.get_or_insert((0, 0));
        *total_first = total_first.saturating_add(first);
        *total_second = total_second.saturating_add(second);
    }

    fn rates(self, elapsed: f64) -> Option<(f64, f64)> {
        if elapsed <= 0.0 {
            return None;
        }
        self.0
            .map(|(first, second)| (first as f64 / elapsed, second as f64 / elapsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric_values::Sample;
    use std::time::Duration;

    #[test]
    fn charging_status_prioritizes_known_battery_power() {
        use ChargingStatus::*;

        assert_eq!(Sample::default().charging_status, Collecting);
        for (plugged_in, charging, expected) in [
            (Some(false), false, OnBattery),
            (Some(false), true, OnBattery),
            (Some(true), false, PluggedIn),
            (Some(true), true, Charging),
            (None, false, Unavailable),
            (None, true, Charging),
        ] {
            assert_eq!(charging_status(plugged_in, charging), expected);
        }
    }

    #[test]
    fn dashboard_resets_rates_only_after_the_allowed_gap() {
        let mut history = DashboardHistory::default();
        let start = Instant::now();
        let sample = |time, bytes| {
            Some(NetworkCounterSample {
                interfaces: BTreeMap::from([(1, (bytes, bytes))]),
                sampled_at: time,
            })
        };
        assert!(!history.resumed_after_gap(start));
        assert_eq!(
            history.network(sample(start, 0)),
            NetworkUsageSnapshot::default()
        );
        let next = start + MAX_SAMPLE_GAP;
        assert!(!history.resumed_after_gap(next));
        assert_eq!(
            history.network(sample(next, 150)).bytes_per_second,
            Some(200.0)
        );
        let resumed = next + MAX_SAMPLE_GAP + Duration::from_nanos(1);
        assert!(history.resumed_after_gap(resumed));
        assert_eq!(
            history.network(sample(resumed, 300)),
            NetworkUsageSnapshot::default()
        );
        let next = resumed + Duration::from_secs(1);
        assert!(!history.resumed_after_gap(next));
        assert_eq!(
            history.network(sample(next, 310)).bytes_per_second,
            Some(20.0)
        );
    }

    #[test]
    fn disk_rates_preserve_a_single_valid_counter() {
        for (read, write) in [(Some(5.0), None), (None, Some(4.0))] {
            let rates = io_usage_from_rates(read, write);
            assert_eq!(rates.bytes_per_second, None);
            assert_eq!(rates.read_bytes_per_second, read);
            assert_eq!(rates.write_bytes_per_second, write);
        }
    }

    #[test]
    fn network_rates_ignore_adapter_churn_and_reset_baselines() {
        let now = Instant::now();
        let sample = |seconds, interfaces: &[(u64, (u64, u64))]| {
            Some(NetworkCounterSample {
                interfaces: interfaces.iter().copied().collect(),
                sampled_at: now + std::time::Duration::from_secs(seconds),
            })
        };
        let mut monitor = DashboardHistory::default();
        assert_eq!(
            monitor.network(sample(0, &[(1, (100, 200))])),
            NetworkUsageSnapshot::default()
        );
        // Adapter 2 brings historical bytes; only adapter 1 has a comparable baseline.
        let rates = monitor.network(sample(2, &[(1, (300, 600)), (2, (90000, 90000))]));
        assert_eq!(rates.download_bytes_per_second, Some(100.0));
        assert_eq!(rates.upload_bytes_per_second, Some(200.0));
        // Its disappearance cannot erase adapter 1's traffic over a different interval.
        assert_eq!(
            monitor
                .network(sample(5, &[(1, (600, 1200))]))
                .bytes_per_second,
            Some(300.0)
        );
        assert_eq!(
            monitor
                .network(sample(6, &[(1, (700, 1400)), (2, (95000, 95000))]))
                .bytes_per_second,
            Some(300.0)
        );
        // Resetting either counter invalidates only that adapter's interval.
        assert_eq!(
            monitor
                .network(sample(7, &[(1, (800, 1600)), (2, (1, 96000))]))
                .bytes_per_second,
            Some(300.0)
        );
        assert_eq!(
            monitor
                .network(sample(8, &[(1, (900, 1800)), (2, (101, 96200))]))
                .bytes_per_second,
            Some(600.0)
        );
        assert_eq!(
            monitor.network(sample(9, &[])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor.network(sample(10, &[(1, (5000, 5000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(monitor.network(None), NetworkUsageSnapshot::default());
        assert_eq!(
            monitor.network(sample(12, &[(1, (6000, 6000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor.network(sample(12, &[(1, (6000, 6000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor
                .network(sample(13, &[(1, (6000, 6000))]))
                .bytes_per_second,
            Some(0.0)
        );
    }
}
