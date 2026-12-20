use crate::{
    backend::{
        dashboard_metrics::{read_system_network_counters, sample_memory_usage, DiskUsageMonitor},
        power_source,
    },
    cpu::CpuUsageMonitor,
    metric_values::{Sample, SampleTimestamp},
    platform::windows::local_clock::local_time,
    runtime::observations::dashboard_samples::{charging_status, DashboardHistory},
};
use jiff::Timestamp;
use std::time::{Instant, SystemTime};
#[derive(Default)]
pub(crate) struct DashboardMetrics {
    cpu: CpuUsageMonitor,
    disk: DiskUsageMonitor,
    history: DashboardHistory,
}

impl DashboardMetrics {
    pub(crate) fn sample(&mut self) -> Sample {
        let now = Instant::now();
        if self.history.resumed_after_gap(now) {
            self.cpu = CpuUsageMonitor::default();
            self.disk = DiskUsageMonitor::default();
        }
        Sample {
            captured_at: Some(SampleTimestamp {
                instant: now,
                wall: SystemTime::now(),
            }),
            charging_status: {
                let status = power_source::read();
                charging_status(status.plugged_in, status.charging)
            },
            cpu: self.cpu.sample(),
            memory: sample_memory_usage(),
            io: self.disk.sample(),
            network: self.history.network(read_system_network_counters()),
        }
    }
}

pub(crate) fn sample_time(sample: &Sample) -> String {
    sample
        .captured_at
        .and_then(|at| Timestamp::try_from(at.wall).ok())
        .and_then(|instant| local_time(instant).ok())
        .map_or_else(
            || t!("common.unavailable").into_owned(),
            |local| local.strftime("%H:%M:%S").to_string(),
        )
}

use crate::memory_units::{capacity_label, capacity_parts};
use crate::metric_values::MemoryUsageSnapshot;
use rust_i18n::t;

pub(crate) fn metric_value_parts(label: &str) -> (&str, &str) {
    if let Some(number) = label.strip_suffix('%') {
        (number, "%")
    } else {
        label
            .rsplit_once(' ')
            .filter(|(_, unit)| unit.ends_with("/s"))
            .unwrap_or((label, ""))
    }
}

pub(crate) fn usage_percentage_label(percent: Option<f32>) -> String {
    percent
        .map(|percent| format!("{percent:.1}%"))
        .unwrap_or_else(|| t!("dashboard.collecting").to_string())
}

pub(crate) fn cpu_frequency_label(frequency_mhz: Option<u32>) -> String {
    frequency_mhz
        .map(|frequency_mhz| {
            if frequency_mhz >= 1_000 {
                format!("{:.2} GHz", frequency_mhz as f64 / 1_000.0)
            } else {
                format!("{frequency_mhz} MHz")
            }
        })
        .unwrap_or_else(|| t!("dashboard.collecting").to_string())
}

pub(crate) fn memory_usage_value_label(snapshot: MemoryUsageSnapshot) -> String {
    snapshot
        .used_physical_bytes
        .zip(snapshot.total_physical_bytes)
        .map_or_else(
            || t!("dashboard.collecting").into_owned(),
            |(used, total)| memory_range_label(used, total),
        )
}

pub(crate) fn memory_range_label(used: u64, total: u64) -> String {
    let (used_value, used_unit) = capacity_parts(used);
    let (total_value, total_unit) = capacity_parts(total);
    if used_unit == total_unit && total_unit != "B" {
        format!("{used_value:.1} / {total_value:.1} {total_unit}")
    } else {
        format!("{} / {}", capacity_label(used), capacity_label(total))
    }
}

pub(crate) fn memory_available_value_label(snapshot: MemoryUsageSnapshot) -> String {
    match (snapshot.total_physical_bytes, snapshot.used_physical_bytes) {
        (Some(total), Some(used)) => capacity_label(total.saturating_sub(used)),
        _ => t!("dashboard.collecting").to_string(),
    }
}

pub(crate) fn io_rate_label(bytes_per_second: Option<f64>) -> String {
    bytes_per_second
        .map(format_bytes_per_second)
        .unwrap_or_else(|| t!("dashboard.collecting").to_string())
}

pub(crate) fn format_bytes_per_second(bytes_per_second: f64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = KB * 1_000.0;
    const GB: f64 = MB * 1_000.0;
    const TB: f64 = GB * 1_000.0;

    if bytes_per_second >= TB {
        format!("{:.1} TB/s", bytes_per_second / TB)
    } else if bytes_per_second >= GB {
        format!("{:.1} GB/s", bytes_per_second / GB)
    } else if bytes_per_second >= MB {
        format!("{:.1} MB/s", bytes_per_second / MB)
    } else if bytes_per_second >= KB {
        format!("{:.1} KB/s", bytes_per_second / KB)
    } else if bytes_per_second > 0.0 && bytes_per_second < 0.1 {
        "<0.1 B/s".into()
    } else if bytes_per_second > 0.0 && bytes_per_second < 1.0 {
        format!("{bytes_per_second:.1} B/s")
    } else {
        format!("{bytes_per_second:.0} B/s")
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_labels_use_binary_capacity_and_io_rates_use_decimal() {
        const TOTAL_RAM: u64 = 16_797_003_776;
        let memory = MemoryUsageSnapshot {
            used_physical_bytes: Some(10 * (1 << 30)),
            total_physical_bytes: Some(TOTAL_RAM),
            ..MemoryUsageSnapshot::default()
        };
        assert_eq!(capacity_label(TOTAL_RAM), "15.6 GiB");
        assert_eq!(memory_usage_value_label(memory), "10.0 / 15.6 GiB");
        assert_eq!(memory_available_value_label(memory), "5.6 GiB");
        assert_eq!(
            memory_range_label(512 * (1 << 20), TOTAL_RAM),
            "512.0 MiB / 15.6 GiB"
        );
        assert_eq!(io_rate_label(Some(1_000_000.0)), "1.0 MB/s");
    }
}
