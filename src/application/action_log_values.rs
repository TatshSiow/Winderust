use std::num::NonZeroU32;

use jiff::{Timestamp, ZonedDateTime};
use rust_i18n::t;

use super::navigation::Page;
use crate::action_log::{ActionLogEntry, ActionLogFeature, ActionLogLevel, ActionLogResult};
use crate::config::ActionLogMode;
use crate::platform::windows::local_clock::LocalZone;

pub(crate) struct ActionLogGroup<'a> {
    pub(crate) first: &'a ActionLogEntry,
    rest: Vec<&'a ActionLogEntry>,
}

impl<'a> ActionLogGroup<'a> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &'a ActionLogEntry> + '_ {
        std::iter::once(self.first).chain(self.rest.iter().copied())
    }

    pub(crate) fn len(&self) -> usize {
        1 + self.rest.len()
    }
}

// Group matching actions throughout each automation pass, newest groups first.
pub(crate) fn group_entries<'a>(
    entries: impl IntoIterator<Item = &'a ActionLogEntry>,
) -> Vec<ActionLogGroup<'a>> {
    let mut groups: Vec<ActionLogGroup<'_>> = Vec::new();
    for entry in entries {
        if let Some(group) = groups
            .iter_mut()
            .rev()
            .take_while(|group| group.first.batch_id == entry.batch_id)
            .find(|group| {
                let first = group.first;
                entry.process_id.is_some()
                    && first.process_id.is_some()
                    && entry.feature == first.feature
                    && entry.result == first.result
                    && entry.reason == first.reason
                    && !group.iter().any(|old| old.process_id == entry.process_id)
            })
        {
            group.rest.push(entry);
            continue;
        }
        groups.push(ActionLogGroup {
            first: entry,
            rest: Vec::new(),
        });
    }
    groups
}

pub(crate) fn action_log_feature_label(feature: ActionLogFeature) -> String {
    let page = match feature {
        ActionLogFeature::InstanceBalancing => Page::InstanceBalancing,
        ActionLogFeature::AppSuspension => Page::AppSuspension,
        ActionLogFeature::SleepPrevention => Page::SleepPrevention,
        ActionLogFeature::KeepRunning => Page::KeepRunning,
        ActionLogFeature::InstanceLimits => Page::InstanceLimits,
        ActionLogFeature::CpuSetsSoft => Page::CpuSetsSoft,
        ActionLogFeature::ProcessorAffinityHard => Page::ProcessorAffinityHard,
        ActionLogFeature::EfficiencyMode => Page::EfficiencyMode,
        ActionLogFeature::CpuLimiter => Page::CpuLimiter,
        ActionLogFeature::ByFocus => Page::ByFocus,
        ActionLogFeature::ByRunningApp => Page::ByRunningApp,
        ActionLogFeature::ByCpuLoad => Page::ByCpuLoad,
        ActionLogFeature::ByActivity => Page::ByActivity,
        ActionLogFeature::ByTime => Page::ByTime,
        ActionLogFeature::AdaptiveEngine => Page::AdaptiveEngine,
        ActionLogFeature::ProcessPriority => Page::ProcessPriority,
        ActionLogFeature::ThreadPriority => Page::ThreadPriority,
        ActionLogFeature::DynamicPriorityBoost => Page::DynamicPriorityBoost,
        ActionLogFeature::IoPriority => Page::IoPriority,
        ActionLogFeature::GpuPriority => Page::GpuPriority,
        ActionLogFeature::MemoryPriority => Page::MemoryPriority,
        ActionLogFeature::MemoryTrim => Page::MemoryTrim,
        ActionLogFeature::ResourceThresholds => Page::ResourceThresholds,
        ActionLogFeature::TimerResolution => Page::TimerResolution,
    };
    page.label()
}

pub(crate) fn action_log_result_label(result: ActionLogResult) -> String {
    t!(match result {
        ActionLogResult::Applied => "action_log.applied",
        ActionLogResult::Restored => "action_log.restored",
        ActionLogResult::Skipped => "action_log.skipped",
        ActionLogResult::Failed => "action_log.failed",
    })
    .to_string()
}

pub(crate) fn action_log_level_label(level: ActionLogLevel) -> String {
    t!(match level {
        ActionLogLevel::Information => "action_log.information",
        ActionLogLevel::Warning => "action_log.warning",
        ActionLogLevel::Error => "action_log.error",
    })
    .to_string()
}

fn action_log_result_text(result: ActionLogResult) -> &'static str {
    match result {
        ActionLogResult::Applied => "Applied",
        ActionLogResult::Restored => "Restored",
        ActionLogResult::Skipped => "Skipped",
        ActionLogResult::Failed => "Failed",
    }
}

pub(crate) fn action_log_filtered_entries<'a>(
    entries: &'a [ActionLogEntry],
    level_filter: &'a [ActionLogLevel],
    feature_filter: &'a [ActionLogFeature],
    search: &str,
) -> impl Iterator<Item = &'a ActionLogEntry> {
    let search = search.trim().to_lowercase();
    let pid = search.parse::<NonZeroU32>().ok().map(NonZeroU32::get);
    entries.iter().rev().filter(move |entry| {
        level_filter.contains(&entry.result.level())
            && feature_filter.contains(&entry.feature)
            && (search.is_empty()
                || pid.is_some_and(|pid| entry.process_id == Some(pid))
                || entry.process_name.to_lowercase().contains(search.as_str()))
    })
}

pub(crate) const FEATURES: [ActionLogFeature; 24] = [
    ActionLogFeature::AppSuspension,
    ActionLogFeature::SleepPrevention,
    ActionLogFeature::KeepRunning,
    ActionLogFeature::InstanceLimits,
    ActionLogFeature::CpuSetsSoft,
    ActionLogFeature::InstanceBalancing,
    ActionLogFeature::ProcessorAffinityHard,
    ActionLogFeature::EfficiencyMode,
    ActionLogFeature::CpuLimiter,
    ActionLogFeature::ByFocus,
    ActionLogFeature::ByRunningApp,
    ActionLogFeature::ByCpuLoad,
    ActionLogFeature::ByActivity,
    ActionLogFeature::ByTime,
    ActionLogFeature::AdaptiveEngine,
    ActionLogFeature::ProcessPriority,
    ActionLogFeature::ThreadPriority,
    ActionLogFeature::DynamicPriorityBoost,
    ActionLogFeature::IoPriority,
    ActionLogFeature::GpuPriority,
    ActionLogFeature::MemoryPriority,
    ActionLogFeature::MemoryTrim,
    ActionLogFeature::ResourceThresholds,
    ActionLogFeature::TimerResolution,
];

fn action_log_action_label(result: ActionLogResult) -> &'static str {
    match result {
        ActionLogResult::Applied => "Apply",
        ActionLogResult::Restored => "Restore",
        ActionLogResult::Skipped => "Skip",
        ActionLogResult::Failed => "Fail",
    }
}

pub(crate) fn action_log_entries_to_csv(entries: &[ActionLogEntry]) -> String {
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(Vec::with_capacity(entries.len() * 128));
    csv.write_record([
        "sequence",
        "timestamp",
        "feature",
        "process_id",
        "process_name",
        "level",
        "action",
        "result",
        "reason",
    ])
    .expect("writing CSV to memory cannot fail");
    let zone = LocalZone::current().ok();
    for entry in entries {
        let sequence = entry.sequence.to_string();
        let timestamp = action_log_export_time_label(entry.timestamp_epoch_ms, zone.as_ref());
        let process_id = entry
            .process_id
            .map(|id| id.to_string())
            .unwrap_or_default();

        let feature = action_log_feature_label(entry.feature);
        csv.write_record([
            sequence.as_str(),
            timestamp.as_str(),
            feature.as_str(),
            process_id.as_str(),
            entry.process_name.as_str(),
            entry.result.level().name(),
            action_log_action_label(entry.result),
            action_log_result_text(entry.result),
            entry.reason.as_str(),
        ])
        .expect("writing CSV to memory cannot fail");
    }
    String::from_utf8(
        csv.into_inner()
            .expect("flushing CSV memory buffer cannot fail"),
    )
    .expect("CSV fields are valid UTF-8")
}

fn action_log_export_time_label(timestamp_epoch_ms: u128, zone: Option<&LocalZone>) -> String {
    action_log_local_time(timestamp_epoch_ms, zone)
        .map(|time| time.strftime("%Y-%m-%d %H:%M:%S%.3f %:z").to_string())
        .unwrap_or_else(|| timestamp_epoch_ms.to_string())
}

fn action_log_local_time(
    timestamp_epoch_ms: u128,
    zone: Option<&LocalZone>,
) -> Option<ZonedDateTime> {
    let instant = Timestamp::from_millisecond(i64::try_from(timestamp_epoch_ms).ok()?).ok()?;
    zone?.at(instant).ok()
}

pub(crate) fn action_log_process_label(entry: &ActionLogEntry) -> String {
    let name = if entry.process_name.trim().is_empty() {
        t!("common.none").to_string()
    } else {
        entry.process_name.clone()
    };
    match entry.process_id {
        Some(process_id) => format!("{name} ({})", process_id),
        None => name,
    }
}

pub(crate) fn action_log_time_label(timestamp_epoch_ms: u128) -> String {
    let zone = LocalZone::current().ok();
    action_log_local_time(timestamp_epoch_ms, zone.as_ref())
        .map(|time| time.strftime("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".to_owned())
}

pub(crate) fn log_label(v: ActionLogMode) -> String {
    match v {
        ActionLogMode::Full => t!("settings.action_log_mode_full"),
        ActionLogMode::Warning => t!("settings.action_log_mode_warning"),
        ActionLogMode::Error => t!("settings.action_log_mode_error"),
        ActionLogMode::Off => t!("settings.action_log_mode_off"),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::local_clock::test_zone;

    #[test]
    fn action_log_csv_time_retains_milliseconds_offset_and_epoch_fallback() {
        let zone = test_zone("Nepal Standard Time");
        let epoch_ms = 1_767_225_600_010;
        assert_eq!(
            action_log_export_time_label(epoch_ms, Some(&zone)),
            "2026-01-01 05:45:00.010 +05:45"
        );
        assert_eq!(
            action_log_export_time_label(epoch_ms, None),
            epoch_ms.to_string()
        );
        assert_eq!(
            action_log_export_time_label(u128::MAX, Some(&zone)),
            u128::MAX.to_string()
        );
    }
}
