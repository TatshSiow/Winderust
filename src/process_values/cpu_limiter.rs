//! Reported limiter state carries no authority to change a process.
use crate::config::PowerSourceProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuLimiterActivation {
    Job(u8),
    AncestorJob(u8),
    ThreadFallback(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CpuLimiterAffinityStatus {
    Qualifying,
    CoolingDown,
    Shadowed,
    Unavailable,
    Active(usize),
    RestorationPending,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuLimiterSnapshot {
    pub(crate) source: Option<PowerSourceProfile>,
    pub enabled: bool,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub(crate) release_pending: bool,
    pub scanned_processes: usize,
    pub limited_processes: usize,
    pub tracked_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub(crate) active_limits: Vec<(String, CpuLimiterActivation)>,
    pub(crate) active_affinity: Vec<(String, CpuLimiterAffinityStatus)>,
    pub(crate) restore_pending_apps: Vec<String>,
    pub failed_apps: Vec<String>,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}
