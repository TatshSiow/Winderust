//! Bulk trim observations and outcomes. An unavailable readback does not imply zero reduction.
use crate::process_values::ProcessCpuSample;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SavedExclusionMatch {
    Matched,
    Unmatched,
    Unrepresentable,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MemoryTrimProcessSample {
    pub(crate) working_set_bytes: u64,
    pub(crate) cpu: Option<ProcessCpuSample>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemoryTrimSnapshot {
    pub enabled: bool,
    pub scanned_processes: usize,
    pub candidate_processes: usize,
    pub(crate) has_deferred_candidates: bool,
    pub trimmed_processes: usize,
    pub(crate) readback: Option<MemoryTrimReadback>,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub memory_load_percent: Option<u8>,
    pub auto_excluded_processes: Vec<String>,
    pub status: MemoryTrimStatus,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct MemoryTrimReadback {
    pub(crate) processes: usize,
    pub(crate) reduction_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MemoryTrimStatus {
    AutomationDisabled,
    #[default]
    Disabled,
    ForegroundUnknown,
    VisibleWindowsUnknown,
    WaitingForMemoryLoad {
        threshold_percent: u8,
    },
    Active,
    ManualCompleted,
    Error(String),
}
