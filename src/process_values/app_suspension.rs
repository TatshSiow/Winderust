//! Status for App Suspension. Display evidence never authorizes a freeze or thaw.
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppSuspensionSnapshot {
    pub enabled: bool,
    pub unsupported: bool,
    pub grace_apps: usize,
    pub suspended_processes: usize,
    /// PID and creation time, ordered by PID.
    pub suspended_process_instances: Vec<(u32, u64)>,
    pub temporary_thawed_processes: usize,
    pub background_grace_apps: Vec<String>,
    pub suspended_apps: Vec<String>,
    pub temporary_thawed_apps: Vec<String>,
    pub network_wake_apps: Vec<String>,
    pub audio_wake_apps: Vec<String>,
    pub(crate) wake_detection_unavailable_apps: Vec<String>,
    pub running_apps: Vec<String>,
    pub(crate) observed_rule_paths: Option<Arc<[String]>>,
    pub status_unknown: bool,
    pub skipped_processes: usize,
    pub failed_actions: usize,
    pub auto_excluded_processes: Vec<String>,
    pub status: AppSuspensionStatus,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppSuspensionStatus {
    AutomationDisabled,
    #[default]
    Disabled,
    NoRulesConfigured,
    Unsupported,
    ForegroundUnknown,
    VisibleWindowsUnknown,
    SessionUnknown,
    Active,
    Error(String),
}
