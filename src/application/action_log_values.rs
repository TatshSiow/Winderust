use std::{borrow::Cow, num::NonZeroU32};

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
        if let Some(pid) = entry.process_id {
            if let Some(group) = groups
                .iter_mut()
                .rev()
                .take_while(|group| group.first.batch_id == entry.batch_id)
                .find(|group| {
                    let first = group.first;
                    first.process_id.is_some()
                        && entry.feature == first.feature
                        && entry.result == first.result
                        && entry.reason == first.reason
                        && !group.iter().any(|old| old.process_id == Some(pid))
                })
            {
                group.rest.push(entry);
                continue;
            }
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
        ActionLogResult::SkippedInfo | ActionLogResult::Skipped => "action_log.skipped",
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
        ActionLogResult::SkippedInfo | ActionLogResult::Skipped => "Skipped",
        ActionLogResult::Failed => "Failed",
    }
}

pub(crate) fn action_log_filtered_entries<'a>(
    entries: &'a [ActionLogEntry],
    level_filter: &'a [ActionLogLevel],
    feature_filter: &'a [ActionLogFeature],
    search: &str,
) -> impl Iterator<Item = &'a ActionLogEntry> {
    let all_levels = level_filter == ActionLogLevel::ALL;
    let all_features = feature_filter == FEATURES;
    let search = search.trim().to_lowercase();
    let pid = search.parse::<NonZeroU32>().ok().map(NonZeroU32::get);
    let mut name = String::new();
    entries.iter().rev().filter(move |entry| {
        if (!all_levels && !level_filter.contains(&entry.result.level()))
            || (!all_features && !feature_filter.contains(&entry.feature))
        {
            return false;
        }
        if search.is_empty() || pid.is_some_and(|pid| entry.process_id == Some(pid)) {
            return true;
        }
        if !entry.process_name.is_ascii() {
            return entry.process_name.to_lowercase().contains(&search);
        }
        name.clone_from(&entry.process_name);
        name.make_ascii_lowercase();
        name.contains(&search)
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
        ActionLogResult::SkippedInfo | ActionLogResult::Skipped => "Skip",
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
        t!("common.none")
    } else {
        Cow::Borrowed(entry.process_name.as_str())
    };
    match entry.process_id {
        Some(process_id) => format!("{name} ({process_id})"),
        None => name.into_owned(),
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

    use crate::runtime::automation::{gpu_restriction_entries, gpu_skip_entries};

    #[test]
    fn gpu_skip_csv_preserves_instance_and_windows_cause_without_exporting_a_path() {
        let csv = action_log_entries_to_csv(&gpu_skip_entries());
        assert!(!csv.contains("private"));
        let records = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(records.len(), 2);
        for record in &records {
            assert_eq!(record.len(), 9);
            assert_eq!(&record[3], "42");
            assert_eq!(&record[4], "編輯,工具.exe");
            assert_eq!(&record[5], "WARN");
            assert_eq!(&record[7], "Skipped");
            assert!(record[8].contains("GPU priority query returned NTSTATUS 0xC000000D."));
        }
        assert!(records[0][8].contains("1970-01-01T00:00:00.0000001Z"));
        assert!(records[1][8].contains("1970-01-01T00:00:00.0000002Z"));
    }

    #[test]
    fn confirmed_restriction_is_informational_and_never_masks_a_warning() {
        let entries = gpu_restriction_entries();
        assert_eq!(entries.len(), 2);
        let warning = &entries[0];
        assert_eq!(warning.result, ActionLogResult::Skipped);
        assert_eq!(warning.result.level(), ActionLogLevel::Warning);
        assert_eq!(warning.process_id, Some(44));
        let info = &entries[1];
        assert_eq!(info.result, ActionLogResult::SkippedInfo);
        assert_eq!(info.result.level(), ActionLogLevel::Information);
        assert!(info
            .reason
            .contains("2 processes with restricted Windows graphics calls"));
        assert!(info.reason.contains("worker.exe (PID 42,"));
        assert!(info.reason.contains("worker.exe (PID 43,"));
        assert!(!info.reason.contains("PID 44,"));
        let csv = action_log_entries_to_csv(&entries);
        assert!(csv.contains(",INFO,Skip,Skipped,"));
        assert!(csv.contains(",WARN,Skip,Skipped,"));
        assert!(!csv.contains("private"));
    }

    #[test]
    fn informational_skips_filter_and_export_at_info_level() {
        use crate::action_log::ActionLog;

        let mut log = ActionLog::new(4);
        log.begin_batch();
        for (pid, result) in [
            (1, ActionLogResult::SkippedInfo),
            (2, ActionLogResult::Skipped),
            (3, ActionLogResult::SkippedInfo),
        ] {
            log.record(
                ActionLogFeature::GpuPriority,
                Some(pid),
                "app.exe",
                result,
                "GPU priority unavailable.",
            );
        }
        let entries = log.entries();
        let results = |levels: &[ActionLogLevel]| {
            action_log_filtered_entries(&entries, levels, &FEATURES, "")
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>()
        };
        assert_eq!(results(&[ActionLogLevel::Information]), [3, 1]);
        assert_eq!(results(&[ActionLogLevel::Warning]), [2]);

        let groups = group_entries(entries.iter().rev());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[0].first.result, ActionLogResult::SkippedInfo);
        assert_eq!(groups[1].first.result, ActionLogResult::Skipped);

        let csv = action_log_entries_to_csv(&entries);
        let records: Vec<_> = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(records.len(), 3);
        for (record, level) in records.iter().zip(["INFO", "WARN", "INFO"]) {
            assert_eq!(
                [&record[5], &record[6], &record[7]],
                [level, "Skip", "Skipped"]
            );
        }
    }

    #[test]
    fn log_filters_preserve_group_order_and_separate_missing_or_repeated_pids() {
        let entries = [None, Some(9), Some(7), None, Some(7), Some(8)]
            .into_iter()
            .enumerate()
            .map(|(index, process_id)| ActionLogEntry {
                sequence: index as u64,
                batch_id: 1,
                timestamp_epoch_ms: 0,
                feature: FEATURES[0],
                process_id,
                process_name: "Éditeur.exe".into(),
                result: ActionLogResult::Applied,
                reason: "applied".into(),
            })
            .collect::<Vec<_>>();
        let visible = |levels: &[ActionLogLevel], features: &[ActionLogFeature], search: &str| {
            group_entries(action_log_filtered_entries(
                &entries, levels, features, search,
            ))
            .iter()
            .map(|group| group.iter().map(|entry| entry.sequence).collect::<Vec<_>>())
            .collect::<Vec<_>>()
        };
        let all = ActionLogLevel::ALL;
        assert_eq!(
            visible(&all, &FEATURES, ""),
            [vec![5, 4], vec![3], vec![2, 1], vec![0]]
        );
        assert_eq!(
            visible(&all, &FEATURES, " éDi "),
            visible(&all, &FEATURES, "")
        );
        assert_eq!(visible(&all, &FEATURES, "7"), [vec![4], vec![2]]);
        let mut missing = FEATURES;
        missing[0] = FEATURES[1];
        assert!(visible(&all, &missing, "").is_empty());
        assert!(visible(&[ActionLogLevel::Error; 3], &FEATURES, "").is_empty());
        assert_eq!(action_log_process_label(&entries[1]), "Éditeur.exe (9)");
    }

    #[test]
    fn log_search_matches_pid_or_name_without_carrying_over_previous_text() {
        let names = [(7, "b"), (6, "x"), (5, "Éditeur"), (4, "TEST-App7.exe")];
        let entries = names.map(|(pid, name)| ActionLogEntry {
            sequence: u64::from(pid),
            batch_id: 1,
            timestamp_epoch_ms: 0,
            feature: FEATURES[0],
            process_id: Some(pid),
            process_name: name.into(),
            result: ActionLogResult::Applied,
            reason: String::new(),
        });
        let matches = |query| {
            action_log_filtered_entries(&entries, &ActionLogLevel::ALL, &FEATURES, query)
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>()
        };
        assert_eq!(matches(" 7 "), [4, 7]);
        assert_eq!(matches("aPP"), [4]);
        assert_eq!(matches("éDi"), [5]);
    }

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
