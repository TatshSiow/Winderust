use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::config::ActionLogMode;

pub const DEFAULT_ACTION_LOG_CAPACITY: usize = 512;
const SKIPPED_ENTRY_DEDUPLICATION_WINDOW: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionLogEntry {
    pub sequence: u64,
    pub batch_id: u64,
    pub timestamp_epoch_ms: u128,
    pub feature: ActionLogFeature,
    pub process_id: Option<u32>,
    pub process_name: String,
    pub result: ActionLogResult,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActionLogFeature {
    AppSuspension,
    CpuSetsSoft,
    InstanceBalancing,
    ProcessorAffinityHard,
    EfficiencyMode,
    CpuLimiter,
    ByFocus,
    ByRunningApp,
    ByCpuLoad,
    ByActivity,
    ByTime,
    AdaptiveEngine,
    ProcessPriority,
    ThreadPriority,
    DynamicPriorityBoost,
    IoPriority,
    GpuPriority,
    MemoryPriority,
    MemoryTrim,
    ResourceThresholds,
    TimerResolution,
    SleepPrevention,
    KeepRunning,
    InstanceLimits,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionLogFeatureSummary {
    pub successful_actions: usize,
    pub failed_actions: usize,
    pub last_success: Option<ActionLogEntry>,
    pub last_failed: Option<ActionLogEntry>,
}

pub type ActionLogSummaries = BTreeMap<ActionLogFeature, ActionLogFeatureSummary>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionLogResult {
    Applied,
    Restored,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionLogLevel {
    Information,
    Warning,
    Error,
}

impl ActionLogLevel {
    pub const ALL: [Self; 3] = [Self::Information, Self::Warning, Self::Error];

    pub fn name(self) -> &'static str {
        match self {
            Self::Information => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
        }
    }
}

impl ActionLogResult {
    pub fn level(self) -> ActionLogLevel {
        match self {
            Self::Applied | Self::Restored => ActionLogLevel::Information,
            Self::Skipped => ActionLogLevel::Warning,
            Self::Failed => ActionLogLevel::Error,
        }
    }
}

pub struct ActionLog {
    entries: VecDeque<(Instant, ActionLogEntry)>,
    entries_snapshot: Option<Arc<[ActionLogEntry]>>,
    next_sequence: u64,
    batch_id: Option<u64>,
    revision: u64,
    capacity: usize,
    mode: ActionLogMode,
    summaries: ActionLogSummaries,
}

impl ActionLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            entries_snapshot: None,
            next_sequence: 1,
            batch_id: None,
            revision: 0,
            capacity: capacity.max(1),
            mode: ActionLogMode::Full,
            summaries: BTreeMap::new(),
        }
    }

    pub fn set_mode(&mut self, mode: ActionLogMode) {
        self.mode = mode;
    }

    pub fn begin_batch(&mut self) {
        self.batch_id = Some(self.next_sequence);
    }

    pub fn record(
        &mut self,
        feature: ActionLogFeature,
        process_id: Option<u32>,
        process_name: impl Into<String>,
        result: ActionLogResult,
        reason: impl Into<String>,
    ) {
        let should_record = self.mode.should_record(result);
        if result == ActionLogResult::Skipped && !should_record {
            return;
        }
        let process_name = process_name.into();
        let reason = reason.into();
        let now = Instant::now();
        if result == ActionLogResult::Skipped {
            let cutoff = now.checked_sub(SKIPPED_ENTRY_DEDUPLICATION_WINDOW);
            if self
                .entries
                .iter()
                .rev()
                .take_while(|(recorded_at, _)| cutoff.is_none_or(|cutoff| *recorded_at > cutoff))
                .any(|(_, entry)| {
                    entry.feature == feature
                        && entry.process_id == process_id
                        && entry.process_name == process_name
                        && entry.result == result
                        && entry.reason == reason
                })
            {
                return;
            }
        }

        let entry = ActionLogEntry {
            sequence: self.next_sequence,
            batch_id: self.batch_id.unwrap_or(self.next_sequence),
            timestamp_epoch_ms: timestamp_epoch_ms(),
            feature,
            process_id,
            process_name,
            result,
            reason,
        };
        self.next_sequence = self.next_sequence.saturating_add(1);
        match result {
            ActionLogResult::Applied | ActionLogResult::Restored => {
                let summary = self.summaries.entry(feature).or_default();
                summary.successful_actions = summary.successful_actions.saturating_add(1);
                summary.last_success = Some(entry.clone());
            }
            ActionLogResult::Failed => {
                let summary = self.summaries.entry(feature).or_default();
                summary.failed_actions = summary.failed_actions.saturating_add(1);
                summary.last_failed = Some(entry.clone());
            }
            ActionLogResult::Skipped => {}
        }
        if should_record {
            if self.entries.len() == self.capacity {
                self.entries.pop_front();
            }
            self.entries.push_back((now, entry));
            self.entries_snapshot = None;
        }
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub fn entries(&self) -> Vec<ActionLogEntry> {
        self.entries
            .iter()
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    pub(crate) fn entries_snapshot(&mut self) -> Arc<[ActionLogEntry]> {
        if let Some(entries) = &self.entries_snapshot {
            return Arc::clone(entries);
        }
        let entries = self
            .entries
            .iter()
            .map(|(_, entry)| entry.clone())
            .collect::<Arc<[_]>>();
        self.entries_snapshot = Some(Arc::clone(&entries));
        entries
    }

    pub fn summaries(&self) -> ActionLogSummaries {
        self.summaries.clone()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn clear(&mut self) {
        self.entries = VecDeque::new();
        self.entries_snapshot = None;
        self.summaries.clear();
        self.revision = self.revision.wrapping_add(1);
    }
}

impl ActionLogMode {
    fn should_record(self, result: ActionLogResult) -> bool {
        match self {
            Self::Full => true,
            Self::Warning => matches!(
                result.level(),
                ActionLogLevel::Warning | ActionLogLevel::Error
            ),
            Self::Error => result.level() == ActionLogLevel::Error,
            Self::Off => false,
        }
    }
}

impl Default for ActionLog {
    fn default() -> Self {
        Self::new(DEFAULT_ACTION_LOG_CAPACITY)
    }
}

fn timestamp_epoch_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_levels_preserve_capture_thresholds() {
        for (result, level, recorded) in [
            (
                ActionLogResult::Applied,
                ActionLogLevel::Information,
                [true, false, false, false],
            ),
            (
                ActionLogResult::Restored,
                ActionLogLevel::Information,
                [true, false, false, false],
            ),
            (
                ActionLogResult::Skipped,
                ActionLogLevel::Warning,
                [true, true, false, false],
            ),
            (
                ActionLogResult::Failed,
                ActionLogLevel::Error,
                [true, true, true, false],
            ),
        ] {
            assert_eq!(result.level(), level);
            for (mode, expected) in ActionLogMode::ALL.into_iter().zip(recorded) {
                assert_eq!(mode.should_record(result), expected, "{mode:?} {result:?}");
            }
        }
    }

    #[test]
    fn filtered_skips_do_not_convert_payloads_or_change_log_state() {
        struct Payload<'a>(&'a std::cell::Cell<usize>);
        impl From<Payload<'_>> for String {
            fn from(payload: Payload<'_>) -> Self {
                payload.0.set(payload.0.get() + 1);
                "payload".to_owned()
            }
        }

        for mode in ActionLogMode::ALL {
            let conversions = std::cell::Cell::new(0);
            let mut log = ActionLog::new(1);
            log.set_mode(mode);
            log.record(
                ActionLogFeature::ProcessPriority,
                Some(1),
                Payload(&conversions),
                ActionLogResult::Skipped,
                Payload(&conversions),
            );
            let visible = matches!(mode, ActionLogMode::Full | ActionLogMode::Warning);
            assert_eq!(conversions.get(), if visible { 2 } else { 0 }, "{mode:?}");
            assert_eq!(log.entries().len(), usize::from(visible));
            assert_eq!(log.revision(), u64::from(visible));
            assert!(log.summaries().is_empty());
        }
    }

    #[test]
    fn action_log_keeps_bounded_history() {
        let mut log = ActionLog::new(2);

        log.record(
            ActionLogFeature::CpuLimiter,
            Some(1),
            "a.exe",
            ActionLogResult::Applied,
            "first",
        );
        log.record(
            ActionLogFeature::CpuLimiter,
            Some(2),
            "b.exe",
            ActionLogResult::Applied,
            "second",
        );
        log.record(
            ActionLogFeature::CpuLimiter,
            Some(3),
            "c.exe",
            ActionLogResult::Applied,
            "third",
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].sequence, 2);
        assert_eq!(entries[1].sequence, 3);
        assert_eq!(entries[1].process_name, "c.exe");
    }

    #[test]
    fn action_log_clear_removes_entries_without_resetting_sequence() {
        let mut log = ActionLog::default();
        assert_eq!(log.entries.capacity(), 0);
        log.record(
            ActionLogFeature::CpuLimiter,
            Some(1),
            "a.exe",
            ActionLogResult::Applied,
            "first",
        );
        let captured = log.entries_snapshot();
        assert!(log.entries.capacity() < DEFAULT_ACTION_LOG_CAPACITY);
        log.clear();
        assert_eq!(log.entries.capacity(), 0);
        assert!(log.entries_snapshot().is_empty());
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].reason, "first");
        log.record(
            ActionLogFeature::CpuLimiter,
            Some(2),
            "b.exe",
            ActionLogResult::Applied,
            "second",
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sequence, 2);
    }

    #[test]
    fn action_log_mode_filters_records() {
        let mut log = ActionLog::new(8);
        log.set_mode(ActionLogMode::Warning);
        log.record(
            ActionLogFeature::EfficiencyMode,
            Some(1),
            "app.exe",
            ActionLogResult::Applied,
            "applied",
        );
        log.record(
            ActionLogFeature::EfficiencyMode,
            Some(1),
            "app.exe",
            ActionLogResult::Skipped,
            "skipped",
        );
        log.record(
            ActionLogFeature::EfficiencyMode,
            Some(1),
            "app.exe",
            ActionLogResult::Failed,
            "failed",
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].result, ActionLogResult::Skipped);
        assert_eq!(entries[1].result, ActionLogResult::Failed);

        let mut error_log = ActionLog::new(8);
        error_log.set_mode(ActionLogMode::Error);
        error_log.record(
            ActionLogFeature::EfficiencyMode,
            Some(1),
            "app.exe",
            ActionLogResult::Skipped,
            "skipped",
        );
        error_log.record(
            ActionLogFeature::EfficiencyMode,
            Some(1),
            "app.exe",
            ActionLogResult::Failed,
            "failed",
        );

        assert_eq!(error_log.entries().len(), 1);
        assert_eq!(error_log.entries()[0].result, ActionLogResult::Failed);

        let captured = log.entries_snapshot();
        log.set_mode(ActionLogMode::Off);
        log.record(
            ActionLogFeature::EfficiencyMode,
            Some(2),
            "other.exe",
            ActionLogResult::Restored,
            "restored",
        );

        assert!(Arc::ptr_eq(&captured, &log.entries_snapshot()));
        assert_eq!(log.entries().len(), 2);
        assert_eq!(
            log.summaries()[&ActionLogFeature::EfficiencyMode].successful_actions,
            2
        );
    }

    #[test]
    fn summaries_are_not_limited_by_history_capacity_or_visibility_mode() {
        let mut log = ActionLog::new(1);
        log.set_mode(ActionLogMode::Off);
        log.record(
            ActionLogFeature::ByFocus,
            None,
            "",
            ActionLogResult::Applied,
            "first",
        );
        log.record(
            ActionLogFeature::ByFocus,
            None,
            "",
            ActionLogResult::Failed,
            "second",
        );

        assert!(log.entries().is_empty());
        assert_eq!(log.entries.capacity(), 0);
        let summary = &log.summaries()[&ActionLogFeature::ByFocus];
        assert_eq!(summary.successful_actions, 1);
        assert_eq!(summary.failed_actions, 1);
        assert_eq!(summary.last_success.as_ref().unwrap().reason, "first");
        assert_eq!(summary.last_failed.as_ref().unwrap().reason, "second");

        log.clear();
        assert!(log.summaries().is_empty());
    }

    #[test]
    fn action_log_coalesces_repeated_skipped_entries() {
        let mut log = ActionLog::new(8);

        for _ in 0..3 {
            log.record(
                ActionLogFeature::ProcessPriority,
                Some(42),
                "service.exe",
                ActionLogResult::Skipped,
                "Access denied.",
            );
        }
        log.record(
            ActionLogFeature::ProcessPriority,
            Some(42),
            "service.exe",
            ActionLogResult::Skipped,
            "Stopped retrying.",
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].reason, "Access denied.");
        assert_eq!(entries[1].reason, "Stopped retrying.");
    }

    #[test]
    fn action_log_records_a_skip_again_after_its_deduplication_window() {
        let mut log = ActionLog::new(8);
        let record_skip = |log: &mut ActionLog| {
            log.record(
                ActionLogFeature::ProcessPriority,
                Some(42),
                "service.exe",
                ActionLogResult::Skipped,
                "Access denied.",
            );
        };
        record_skip(&mut log);
        log.entries[0].0 -= SKIPPED_ENTRY_DEDUPLICATION_WINDOW;
        record_skip(&mut log);
        record_skip(&mut log);

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].sequence, entries[0].sequence + 1);
    }
}
