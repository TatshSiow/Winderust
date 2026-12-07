pub(crate) mod action_log_values;
pub(crate) mod adaptive_presets;
pub(crate) mod adaptive_processor_power_presets;
mod advanced_power_plan_tuning;
pub(crate) mod advanced_priority_values;
pub(crate) mod appearance_values;
pub(crate) mod cpu_limiter_status;
pub(crate) mod cpu_placement_presets;
pub(crate) mod dashboard_status;
pub(crate) mod dashboard_values;
pub(crate) mod efficiency_mode;
pub(crate) mod feature_status;
pub(crate) mod navigation;
pub(crate) mod power_plan_tuning_editor;
pub(crate) mod priority_control;
pub(crate) mod process_list_values;
pub(crate) mod process_rules;
pub mod settings;
pub(crate) mod timer_resolution_values;
pub(crate) mod win32_priority_separation;

pub(crate) use advanced_power_plan_tuning::{
    AdvancedPowerPlanTuningApplyError, AdvancedPowerPlanTuningError, AdvancedPowerPlanTuningService,
};
pub(crate) use settings::SettingsEditor;
#[cfg(feature = "iced-ui")]
pub(crate) use win32_priority_separation::Win32PrioritySeparationSnapshot;
pub(crate) use win32_priority_separation::{
    Win32PrioritySeparationError, Win32PrioritySeparationService,
};
