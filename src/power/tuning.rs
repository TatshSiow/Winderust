//! Persistent processor setting contract shared by review and Windows enforcement.

use super::{
    AdvancedPowerPlanTuningReadback, AdvancedPowerPlanTuningSourceValues, PowerPlanPersonality,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AdvancedPowerPlanTuningError {
    #[error("Failed to read processor power values: {0}")]
    ReadValues(String),
    #[error("Failed to read power plan personality: {0}")]
    ReadPersonality(String),
    #[error("Power plan values changed after review.")]
    ValuesChanged,
    #[error("A requested processor power setting is unavailable.")]
    SettingUnavailable,
}

pub(crate) trait AdvancedPowerPlanTuningStore: Send + Sync {
    fn read_values(
        &self,
        guid: &str,
    ) -> Result<AdvancedPowerPlanTuningReadback, AdvancedPowerPlanTuningError>;
    fn read_personality(
        &self,
        guid: &str,
    ) -> Result<PowerPlanPersonality, AdvancedPowerPlanTuningError>;
    fn apply_values(
        &self,
        guid: &str,
        previous: AdvancedPowerPlanTuningSourceValues,
        values: AdvancedPowerPlanTuningSourceValues,
    ) -> Result<(), ProcessorPowerApplyError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessorPowerApplyStage {
    ValidatePlan,
    AcCoreParkingMinimum,
    BatteryCoreParkingMinimum,
    AcPerformanceMinimum,
    BatteryPerformanceMinimum,
    AcPerformanceMaximum,
    BatteryPerformanceMaximum,
    AcEnergyPerformancePreference,
    BatteryEnergyPerformancePreference,
    AcBoostPolicy,
    BatteryBoostPolicy,
    AcBoostMode,
    BatteryBoostMode,
    AcSchedulingPolicy,
    BatterySchedulingPolicy,
    AcShortSchedulingPolicy,
    BatteryShortSchedulingPolicy,
    QueryActivePlan,
    ReactivatePlan,
}

impl std::fmt::Display for ProcessorPowerApplyStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ValidatePlan => "validate plan",
            Self::AcCoreParkingMinimum => "write A/C core parking minimum",
            Self::BatteryCoreParkingMinimum => "write battery core parking minimum",
            Self::AcPerformanceMinimum => "write A/C processor minimum",
            Self::BatteryPerformanceMinimum => "write battery processor minimum",
            Self::AcPerformanceMaximum => "write A/C processor maximum",
            Self::BatteryPerformanceMaximum => "write battery processor maximum",
            Self::AcEnergyPerformancePreference => "write A/C energy performance preference",
            Self::BatteryEnergyPerformancePreference => {
                "write battery energy performance preference"
            }
            Self::AcBoostPolicy => "write A/C boost policy",
            Self::BatteryBoostPolicy => "write battery boost policy",
            Self::AcBoostMode => "write A/C boost mode",
            Self::BatteryBoostMode => "write battery boost mode",
            Self::AcSchedulingPolicy => "write A/C long-running thread scheduling policy",
            Self::BatterySchedulingPolicy => "write battery long-running thread scheduling policy",
            Self::AcShortSchedulingPolicy => "write A/C short-running thread scheduling policy",
            Self::BatteryShortSchedulingPolicy => {
                "write battery short-running thread scheduling policy"
            }
            Self::QueryActivePlan => "query the active plan",
            Self::ReactivatePlan => "refresh the active plan",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProcessorPowerApplyError {
    PlanUnavailable,
    Stage {
        stage: ProcessorPowerApplyStage,
        detail: String,
    },
}

impl ProcessorPowerApplyError {
    pub(crate) fn at(stage: ProcessorPowerApplyStage, detail: String) -> Self {
        Self::Stage { stage, detail }
    }

    pub(crate) fn stage(&self) -> ProcessorPowerApplyStage {
        match self {
            Self::PlanUnavailable => ProcessorPowerApplyStage::ValidatePlan,
            Self::Stage { stage, .. } => *stage,
        }
    }
}

impl std::fmt::Display for ProcessorPowerApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlanUnavailable => formatter.write_str(
                "Failed to validate plan: The selected plan is unavailable for persistent tuning.",
            ),
            Self::Stage { stage, detail } => write!(formatter, "Failed to {stage}: {detail}"),
        }
    }
}

impl std::error::Error for ProcessorPowerApplyError {}
