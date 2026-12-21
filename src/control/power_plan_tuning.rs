//! Persistent plan edits stay separate from the temporary power-plan owner.

use crate::power::{
    powercfg::{
        apply_processor_power_values_staged, read_plan_personality, read_processor_power_values,
        validate_tuning_plan,
    },
    tuning::{
        AdvancedPowerPlanTuningError, AdvancedPowerPlanTuningStore, ProcessorPowerApplyError,
    },
    AdvancedPowerPlanTuningReadback, AdvancedPowerPlanTuningSourceValues, PowerPlanPersonality,
};

pub(crate) struct WindowsAdvancedPowerPlanTuningStore;

impl AdvancedPowerPlanTuningStore for WindowsAdvancedPowerPlanTuningStore {
    fn read_values(
        &self,
        guid: &str,
    ) -> Result<AdvancedPowerPlanTuningReadback, AdvancedPowerPlanTuningError> {
        read_processor_power_values(guid).map_err(AdvancedPowerPlanTuningError::ReadValues)
    }

    fn read_personality(
        &self,
        guid: &str,
    ) -> Result<PowerPlanPersonality, AdvancedPowerPlanTuningError> {
        read_plan_personality(guid).map_err(AdvancedPowerPlanTuningError::ReadPersonality)
    }

    fn apply_values(
        &self,
        guid: &str,
        previous: AdvancedPowerPlanTuningSourceValues,
        values: AdvancedPowerPlanTuningSourceValues,
    ) -> Result<(), ProcessorPowerApplyError> {
        validate_tuning_plan(guid)?;
        apply_processor_power_values_staged(guid, values, Some(previous))
    }
}
