use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::config::ActionLogMode;

pub const DEFAULT_ACTION_LOG_CAPACITY: usize = 512;
pub(crate) const MUTATION_RECOVERY_BLOCKED: &str = "Recovery is blocked for this session. Any outstanding intent remains pending for helper recovery.";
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

impl ActionLogEntry {
    fn is_mutation_recovery_blocked(&self) -> bool {
        if self.result != ActionLogResult::Failed {
            return false;
        }
        self.reason == MUTATION_RECOVERY_BLOCKED
            || self
                .reason
                .strip_suffix(MUTATION_RECOVERY_BLOCKED)
                .and_then(|prefix| prefix.strip_prefix("Thread "))
                .and_then(|prefix| prefix.strip_suffix(": "))
                .is_some_and(|thread_id| {
                    thread_id.len() <= 10
                        && !thread_id.starts_with('+')
                        && thread_id.parse::<u32>().is_ok()
                })
    }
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
    SkippedInfo,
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
            Self::Applied | Self::Restored | Self::SkippedInfo => ActionLogLevel::Information,
            Self::Skipped => ActionLogLevel::Warning,
            Self::Failed => ActionLogLevel::Error,
        }
    }

    fn is_skipped(self) -> bool {
        matches!(self, Self::SkippedInfo | Self::Skipped)
    }
}

pub struct ActionLog {
    entries: VecDeque<(Instant, ActionLogEntry)>,
    entries_snapshot: Option<Arc<[ActionLogEntry]>>,
    retained_recovery_blocks: BTreeSet<ActionLogFeature>,
    next_sequence: u64,
    batch_id: Option<u64>,
    revision: u64,
    capacity: usize,
    mode: ActionLogMode,
    skip_capture_generation: u64,
    info_skip_capture_generation: u64,
    summaries: ActionLogSummaries,
}

impl ActionLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            entries_snapshot: None,
            retained_recovery_blocks: BTreeSet::new(),
            next_sequence: 1,
            batch_id: None,
            revision: 0,
            capacity: capacity.max(1),
            mode: ActionLogMode::Full,
            skip_capture_generation: 0,
            info_skip_capture_generation: 0,
            summaries: BTreeMap::new(),
        }
    }

    pub fn set_mode(&mut self, mode: ActionLogMode) {
        if self.mode.should_record(ActionLogResult::Skipped)
            && !mode.should_record(ActionLogResult::Skipped)
        {
            self.skip_capture_generation = self.skip_capture_generation.wrapping_add(1);
        }
        if self.mode.should_record(ActionLogResult::SkippedInfo)
            && !mode.should_record(ActionLogResult::SkippedInfo)
        {
            self.info_skip_capture_generation = self.info_skip_capture_generation.wrapping_add(1);
        }
        self.mode = mode;
    }

    /// Delayed warnings may only be emitted within the same uninterrupted
    /// capture period, even if no feature scan ran while recording was off.
    pub(crate) fn skip_capture_generation(&self) -> Option<u64> {
        self.mode
            .should_record(ActionLogResult::Skipped)
            .then_some(self.skip_capture_generation)
    }

    /// Delayed informational skips remain valid only across uninterrupted capture.
    pub(crate) fn info_skip_capture_generation(&self) -> Option<u64> {
        self.mode
            .should_record(ActionLogResult::SkippedInfo)
            .then_some(self.info_skip_capture_generation)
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
        let is_skipped = result.is_skipped();
        if is_skipped && !should_record {
            return;
        }
        let process_name = process_name.into();
        let reason = reason.into();
        let now = Instant::now();
        if is_skipped {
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
            timestamp_epoch_ms: Self::timestamp_epoch_ms(),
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
            ActionLogResult::SkippedInfo | ActionLogResult::Skipped => {}
        }
        if should_record {
            self.retain_entry(now, entry);
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn timestamp_epoch_ms() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or_default()
    }

    fn retain_entry(&mut self, now: Instant, entry: ActionLogEntry) {
        // The retained row represents a session-wide block. Summaries count each attempt.
        if entry.is_mutation_recovery_blocked()
            && !self.retained_recovery_blocks.insert(entry.feature)
        {
            return;
        }
        if self.entries.len() == self.capacity {
            let evicted = self.entries.pop_front();
            if let Some((_, evicted)) =
                evicted.filter(|(_, entry)| entry.is_mutation_recovery_blocked())
            {
                self.retained_recovery_blocks.remove(&evicted.feature);
            }
        }
        self.entries.push_back((now, entry));
        self.entries_snapshot = None;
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
        self.skip_capture_generation = self.skip_capture_generation.wrapping_add(1);
        self.info_skip_capture_generation = self.info_skip_capture_generation.wrapping_add(1);
        self.entries = VecDeque::new();
        self.entries_snapshot = None;
        self.retained_recovery_blocks.clear();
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

#[cfg(test)]
impl ActionLog {
    pub(crate) fn entries(&self) -> Vec<ActionLogEntry> {
        self.entries
            .iter()
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    pub(crate) fn allocated_entry_capacity(&self) -> usize {
        self.entries.capacity()
    }

    pub(crate) fn elapse_skip_window(&mut self) {
        for (recorded_at, _) in &mut self.entries {
            *recorded_at -= SKIPPED_ENTRY_DEDUPLICATION_WINDOW;
        }
    }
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
                ActionLogResult::SkippedInfo,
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
}
