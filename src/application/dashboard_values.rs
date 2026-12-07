use crate::backend::dashboard_metrics::MemoryUsageSnapshot;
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
    let used_parts = memory_capacity_parts(used);
    let total_parts = memory_capacity_parts(total);
    if used_parts.unit == total_parts.unit && total_parts.unit != "B" {
        format!(
            "{} / {} {}",
            format_capacity_number(used_parts.value),
            format_capacity_number(total_parts.value),
            total_parts.unit
        )
    } else {
        format!(
            "{} / {}",
            format_memory_capacity(used),
            format_memory_capacity(total)
        )
    }
}

pub(crate) fn memory_available_value_label(snapshot: MemoryUsageSnapshot) -> String {
    match (snapshot.total_physical_bytes, snapshot.used_physical_bytes) {
        (Some(total), Some(used)) => format_memory_capacity(total.saturating_sub(used)),
        _ => t!("dashboard.collecting").to_string(),
    }
}

pub(crate) fn io_rate_label(bytes_per_second: Option<f64>) -> String {
    bytes_per_second
        .map(format_bytes_per_second)
        .unwrap_or_else(|| t!("dashboard.collecting").to_string())
}

pub(crate) fn format_memory_capacity(bytes: u64) -> String {
    let capacity = memory_capacity_parts(bytes);
    if capacity.unit == "B" {
        format!("{} B", bytes)
    } else {
        format!(
            "{} {}",
            format_capacity_number(capacity.value),
            capacity.unit
        )
    }
}

fn format_capacity_number(value: f64) -> String {
    format!("{value:.1}")
}

pub(crate) fn memory_capacity_parts(bytes: u64) -> MemoryCapacityParts {
    const KB: f64 = 1_000.0;
    const MB: f64 = KB * 1_000.0;
    const GB: f64 = MB * 1_000.0;
    const TB: f64 = GB * 1_000.0;

    let bytes = bytes as f64;
    if bytes >= TB {
        MemoryCapacityParts {
            value: bytes / TB,
            unit: "TB",
        }
    } else if bytes >= GB {
        MemoryCapacityParts {
            value: bytes / GB,
            unit: "GB",
        }
    } else if bytes >= MB {
        MemoryCapacityParts {
            value: bytes / MB,
            unit: "MB",
        }
    } else if bytes >= KB {
        MemoryCapacityParts {
            value: bytes / KB,
            unit: "KB",
        }
    } else {
        MemoryCapacityParts {
            value: bytes,
            unit: "B",
        }
    }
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
pub(crate) struct MemoryCapacityParts {
    pub(crate) value: f64,
    pub(crate) unit: &'static str,
}
