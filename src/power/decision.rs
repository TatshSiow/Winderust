//! Ordinary Power Plan Control values shared by Policy, Control and presentation.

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
