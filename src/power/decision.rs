//! Power Plan Control decisions, rule previews, published status and command errors.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByRunningAppPreviewMatch {
    Match,
    SameNameDifferentPath,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct ByRunningAppPreviewRow {
    pub(crate) pid: u32,
    pub(crate) path: Option<PathBuf>,
    pub(crate) kind: ByRunningAppPreviewMatch,
}

#[derive(Debug)]
pub(crate) struct ByRunningAppPreview {
    pub(crate) rules: Vec<Vec<ByRunningAppPreviewRow>>,
    pub(crate) winner: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionState {
    Disabled,
    PausedWhilePluggedIn,
    WaitingForObservation,
    ByFocus,
    ByRunningApp,
    ByTime,
    ByCpuLoad,
    ByActivityIdle,
    ByActivityActive,
    NoPowerPlanSelected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByCpuLoadMatch {
    Condition,
    MinimumHold,
    ReleaseThreshold,
    Else,
}

/// What missing input means for a temporary plan still owned after readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationHold {
    None,
    AnyOwner,
    /// Only a previous By Focus owner without evidence that the PID changed.
    FocusUnlessChanged,
}

#[derive(Debug, Clone)]
pub struct DecisionOutcome {
    pub rule_index: Option<usize>,
    pub power_plan_guid: Option<String>,
    pub state: DecisionState,
    pub reason: String,
    pub focus_process_id: Option<u32>,
    pub observation_hold: ObservationHold,
    pub restore_previous_plan: bool,
    pub switch_failure_limit: u8,
    pub cpu_load_match: Option<ByCpuLoadMatch>,
    pub competing_modes: Vec<QualifiedPowerPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedPowerPlan {
    pub state: DecisionState,
    pub rule_index: Option<usize>,
    pub target_guid: String,
    pub cpu_load_match: Option<ByCpuLoadMatch>,
}

impl DecisionOutcome {
    pub(crate) fn without_power_plan(state: DecisionState, reason: impl Into<String>) -> Self {
        Self {
            rule_index: None,
            power_plan_guid: None,
            state,
            reason: reason.into(),
            focus_process_id: None,
            observation_hold: ObservationHold::None,
            restore_previous_plan: false,
            switch_failure_limit: crate::config::DEFAULT_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
            cpu_load_match: None,
            competing_modes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerPlanOwner {
    OrdinaryAutomation,
    AdaptiveProcessorPower,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ManualPowerPlanError {
    #[error("The active power plan is managed by Adaptive Processor Power.")]
    ManagedByAdaptive,
    #[error("The managed Adaptive plan cannot be selected manually.")]
    ManagedTarget,
    #[error("Windows verified the selected power plan, but recovery is unconfirmed: {0}")]
    ActiveRecoveryPending(String),
    #[error("{0}")]
    SwitchFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AdaptiveProcessorPowerError {
    #[error("{0}")]
    Operation(String),
    #[error("Adaptive plan cleanup failed: {0}")]
    CleanupRetry(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PowerPlanStatus {
    pub(crate) active_plan_read_error: Option<String>,
    pub(crate) adaptive_processor_power_error: Option<AdaptiveProcessorPowerError>,
    pub(crate) adaptive_processor_power_waiting_for_source: bool,
    pub(crate) apply_failed: bool,
    pub(crate) restoring_previous: bool,
    pub(crate) rule_index: Option<usize>,
    pub(crate) owner: Option<PowerPlanOwner>,
    pub(crate) current_guid: Option<String>,
    pub(crate) target_guid: Option<String>,
    pub(crate) decision_state: Option<DecisionState>,
    pub(crate) reason: Option<String>,
    pub(crate) cpu_load_match: Option<ByCpuLoadMatch>,
    pub(crate) competing_modes: Vec<QualifiedPowerPlan>,
}
