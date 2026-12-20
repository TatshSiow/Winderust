//! Shared process values and typed errors. A row alone never authorizes a process operation.
use crate::config::{executable_path_key, normalize_path_slashes, ProcessPrioritySetting};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

pub(crate) mod app_suspension;
pub(crate) mod cpu_limiter;
pub(crate) mod instance_limits;
pub(crate) mod sleep_prevention;
pub(crate) mod win32_priority_separation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdaptiveRestraintState {
    Verified,
    PlacementVerified,
    RestorationPending,
    ConfirmationPending,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GpuMemorySample {
    pub(crate) dedicated_bytes: Option<u64>,
    pub(crate) shared_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessCandidateInstance {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessCandidateInfo {
    pub name: String,
    pub image_path: PathBuf,
    pub has_control_access: bool,
    pub has_suspendable_instance: bool,
    /// A Process Guard exception verified by its live or installed executable path.
    pub guard_override: bool,
    /// Verified live instances. Installed-only candidates can have none.
    pub running: Vec<ProcessCandidateInstance>,
}

/// Group displayed paths without canonicalizing them or asserting executable identity.
pub(crate) fn executable_grouping_key(path: &Path) -> Cow<'_, OsStr> {
    match path.to_str().map(normalize_path_slashes) {
        Some(Cow::Owned(path)) => Cow::Owned(path.into()),
        _ => Cow::Borrowed(path.as_os_str()),
    }
}

/// Identity evidence for a requested action. Control revalidates it before mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessActionTarget {
    pub id: u32,
    pub name: String,
    pub executable_path: PathBuf,
    pub creation_time: u64,
    pub(crate) session_id: Option<u32>,
    pub(crate) is_service_account: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResourceThresholdsSnapshot {
    pub observation_known: bool,
    pub monitored_processes: usize,
    pub alerting_processes: usize,
    pub skipped_processes: usize,
    pub last_error: Option<String>,
}

/// A comparison key for one process generation. It grants no permission to act.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProcessTargetKey {
    pub(crate) id: u32,
    pub(crate) creation_time: u64,
    pub(crate) executable_path: ProcessPathKey,
}

impl ProcessTargetKey {
    pub(crate) fn new(id: u32, creation_time: u64, executable_path: &Path) -> Self {
        Self {
            id,
            creation_time,
            executable_path: ProcessPathKey::new(executable_path),
        }
    }
}

/// Ledger lookups normalize separators and fold ASCII case without accessing Windows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProcessPathKey(String);

impl ProcessPathKey {
    pub(crate) fn new(path: &Path) -> Self {
        let mut key = executable_path_key(path);
        key.make_ascii_lowercase();
        Self(key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ProcessControlError {
    #[error("{0}")]
    AccessDenied(String),
    #[error("Process exited.")]
    ProcessExited,
    /// A live target could not be verified. This says nothing about its capabilities.
    #[error("{0}")]
    IdentityUnavailable(String),
    #[error("{0}")]
    Unavailable(String),
    /// A journal failure must never count against the target application's rules.
    #[error("{0}")]
    Recovery(String),
    #[error("{0}")]
    Failed(String),
}

impl ProcessControlError {
    /// Unverified identity and a failed journal are not failures of the target.
    pub(crate) fn is_target_failure(&self) -> bool {
        !matches!(self, Self::IdentityUnavailable(_) | Self::Recovery(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SuspensionError {
    #[error("Access denied.")]
    AccessDenied,
    #[error("Process exited.")]
    ProcessExited,
    #[error("Operation not supported for this process.")]
    NotSupported,
    #[error("Windows Job Object freeze is unsupported.")]
    Unsupported,
    #[error("{0}")]
    RetryPending(String),
    #[error("{0}")]
    Recovery(String),
    #[error("{0}")]
    IdentityUnavailable(String),
    #[error("{0}")]
    Failed(String),
}

impl SuspensionError {
    pub(crate) fn should_report(&self) -> bool {
        !matches!(self, Self::RetryPending(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub id: u32,
    pub creation_time: Option<u64>,
    pub parent_id: Option<u32>,
    pub session_id: Option<u32>,
    pub user_name: Option<Arc<str>>,
    pub is_service_account: Option<bool>,
    pub is_critical: Option<bool>,
    pub can_set_information: bool,
    pub name: String,
    pub image_path: Option<PathBuf>,
}

impl ProcessInfo {
    pub(crate) fn is_interactive_non_service(&self, service_ids: &BTreeSet<u32>) -> bool {
        self.session_id.is_some_and(|id| id != 0)
            && self.is_service_account == Some(false)
            && !service_ids.contains(&self.id)
    }

    pub(crate) fn from_entry(id: u32, parent_id: u32, name: String) -> Self {
        Self {
            id,
            creation_time: None,
            parent_id: (parent_id != 0).then_some(parent_id),
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name,
            image_path: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessResourceSample {
    pub cpu: ProcessCpuSample,
    pub creation_time: u64,
    pub working_set_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub efficiency_mode: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundProcess {
    pub id: u32,
    pub name: String,
    pub executable_path: PathBuf,
    pub(crate) is_critical: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCpuSample {
    pub cpu_time_100ns: u64,
    pub sampled_at: Instant,
}

pub fn same_process_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DynamicPriorityBoostState {
    Enabled,
    Disabled,
}

impl DynamicPriorityBoostState {
    pub(crate) fn from_disabled(disabled: bool) -> Self {
        if disabled {
            Self::Disabled
        } else {
            Self::Enabled
        }
    }

    pub(crate) fn disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GpuPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityClassValue {
    Idle,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
    Realtime,
}

impl PriorityClassValue {
    pub(crate) const fn from_setting(setting: ProcessPrioritySetting) -> Option<Self> {
        match setting {
            ProcessPrioritySetting::Idle => Some(Self::Idle),
            ProcessPrioritySetting::BelowNormal => Some(Self::BelowNormal),
            ProcessPrioritySetting::Normal => Some(Self::Normal),
            ProcessPrioritySetting::AboveNormal => Some(Self::AboveNormal),
            ProcessPrioritySetting::High => Some(Self::High),
            ProcessPrioritySetting::Realtime => Some(Self::Realtime),
            ProcessPrioritySetting::Default => None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn setting(self) -> ProcessPrioritySetting {
        match self {
            Self::Idle => ProcessPrioritySetting::Idle,
            Self::BelowNormal => ProcessPrioritySetting::BelowNormal,
            Self::Normal => ProcessPrioritySetting::Normal,
            Self::AboveNormal => ProcessPrioritySetting::AboveNormal,
            Self::High => ProcessPrioritySetting::High,
            Self::Realtime => ProcessPrioritySetting::Realtime,
        }
    }

    pub(crate) const fn rank(self) -> i32 {
        match self {
            Self::Idle => 0,
            Self::BelowNormal => 1,
            Self::Normal => 2,
            Self::AboveNormal => 3,
            Self::High => 4,
            Self::Realtime => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityClassPreservation {
    Exact,
    OnlyNormal,
    LowerKnownClass,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ThreadPriorityApplyOutcome {
    pub(crate) applied_threads: usize,
    pub(crate) unchanged_threads: usize,
    pub(crate) preserved_threads: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_keys_fold_only_ascii_and_keep_the_process_generation() {
        let key = |created, path: &str| ProcessTargetKey::new(42, created, Path::new(path));
        let original = key(7, "  C:/組件/ÉdIt.EXE  ");
        assert_eq!(original, key(7, r"c:\組件\Édit.exe"));
        assert_ne!(original, key(7, r"c:\組件\édit.exe"));
        assert_ne!(original, key(8, r"c:\組件\Édit.exe"));
    }
}
