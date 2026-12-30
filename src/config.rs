mod adaptive_engine_exclusion;
pub use adaptive_engine_exclusion::AdaptiveEngineExclusionRule;
mod adaptive_game;
pub use adaptive_game::AdaptiveGameProfile;
mod keyboard_shortcuts;
pub use keyboard_shortcuts::{KeyboardShortcut, SearchShortcut, ShowWinderustShortcut};
pub(crate) use keyboard_shortcuts::{
    ShortcutAction, ShortcutAssignmentError, SystemWideShortcut, SystemWideShortcutKey,
    WorkspaceShortcut,
};
mod rule_time;
pub use rule_time::RuleTime;
mod revision;
pub(crate) use revision::SettingsRevision;
pub(crate) mod executable_identity;
#[cfg(test)]
pub(crate) use executable_identity::TestIdentity;
pub(crate) use executable_identity::{
    builtin_process_name, executable_path_key, is_builtin_process_excluded,
    is_process_guard_override_path, normalize_path_slashes, ExecutableIdentity,
    BUILT_IN_PROCESS_EXCLUSIONS,
};
pub(crate) mod executable_validation;
pub(crate) use executable_validation::ExecutableValidation;
mod executable_selector;
pub(crate) use executable_selector::{
    executable_pattern_character, is_valid_executable_name, UnresolvedRule,
};
pub use executable_selector::{ExecutableNamePattern, ExecutableSelector};
mod resource_thresholds;
mod settings;
pub(crate) use resource_thresholds::RESOURCE_THRESHOLDS_DURATION_RANGE;
pub use resource_thresholds::{
    ResourceThresholdsAction, ResourceThresholdsMemoryUnit, ResourceThresholdsMetric,
    ResourceThresholdsResource, ResourceThresholdsResponse, ResourceThresholdsRule,
    ResourceThresholdsSelector, ResourceThresholdsSettings,
};
mod keep_running;
pub use keep_running::{KeepRunningRule, KeepRunningSettings};
mod instance_limits;
pub use instance_limits::{InstanceLimitsRule, InstanceLimitsSettings};
mod instance_balancing;
pub use instance_balancing::{InstanceBalancingRule, InstanceBalancingSettings};
mod process_list;
pub use process_list::{ProcessListColumn, ProcessListSettings, ProcessListStatus};
mod process_priority_at_launch;
pub use process_priority_at_launch::{
    ProcessPriorityAtLaunchRule, ProcessPriorityAtLaunchSettings,
};
pub(crate) mod startup;
pub mod storage;

pub use settings::AppSuspensionWindowPolicy;
pub(crate) use settings::{
    normalize_execution_failure_suppression_threshold, PriorityOverride,
    DEFAULT_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD, MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
    MIN_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
};
pub use settings::{
    AccentColorSource, AccentSettings, ActionLogMode, AdaptiveEnginePreset,
    AdaptiveEngineProcessSettings, AdaptiveEngineSettings, AdaptivePressureSource,
    AdaptiveProcessorPowerPreset, AdaptiveRestraintIoPriority, AdaptiveRestraintPriority,
    AdvancedPowerPlanTuningPreset, AnimationMode, AppLanguage, AppSuspensionRule,
    AppSuspensionSettings, AppThemeMode, BackgroundProcessorSelection, ByCpuLoadRule,
    ByCpuLoadSettings, ByCpuLoadStability, ByFocusRule, ByFocusSettings, ByRunningAppRule,
    ByRunningAppSettings, ByTimeRule, ByTimeSettings, CpuAllocationMethod, CpuAllocationPreset,
    CpuAllocationRule, CpuAllocationSettings, CpuLimiterAffinityLimit, CpuLimiterRule,
    CpuLimiterSettings, CpuLoadPercent, CpuUsageComparison, DynamicPriorityBoostSettings,
    EfficiencyModeRule, EfficiencyModeSettings, GeneralSettings, GpuPrioritySettings,
    InputDetectionSettings, IoPrioritySettings, MemoryPrioritySettings, MemoryTrimSettings,
    NetworkThresholdUnit, PowerPlanSettings, PowerSourceProfile, PriorityChildProtectionSettings,
    ProcessDynamicPriorityBoostSetting, ProcessExclusionRule, ProcessGpuPriority,
    ProcessGpuPrioritySetting, ProcessGuardSettings, ProcessIoPriority, ProcessIoPrioritySetting,
    ProcessMemoryPriority, ProcessMemoryPrioritySetting, ProcessPrioritySetting,
    ProcessPrioritySettings, ProcessRuleMode, ProcessThreadPrioritySetting, Settings,
    SleepPreventionRule, SleepPreventionSettings, ThreadPrioritySettings, TimerResolutionRule,
    TimerResolutionSettings, UpdateChannel, WeekdaySetting,
    ADAPTIVE_ENGINE_PROCESS_REACTION_INTERVAL_MAX_MS,
    ADAPTIVE_ENGINE_PROCESS_REACTION_INTERVAL_MIN_MS, ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS,
    ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS, ADAPTIVE_RESTRAINT_MAX_TIME_MS,
    ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS, ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS, CHECK_INTERVAL_MAX_MS,
    CHECK_INTERVAL_MIN_MS,
};
