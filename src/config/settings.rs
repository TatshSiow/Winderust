use jiff::civil::Weekday;
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::executable_selector::ExecutableSelectorFields;
use super::{AdaptiveEngineExclusionRule, ExecutableSelector, RuleTime};

use crate::cpu_topology::CpuSelection;
use crate::power::plan::{
    AdaptivePowerBoostValues, AdvancedPowerPlanTuningValues, ProcessorBoostMode,
    ProcessorPowerValues,
};
use crate::rules::{
    normalize_execution_failure_suppression_threshold,
    DEFAULT_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
};

mod adaptive_processor_power;
mod restraint_time_seconds;
mod validation;

pub use adaptive_processor_power::AdaptiveProcessorPowerPreset;

pub const CHECK_INTERVAL_MIN_MS: u64 = 250;
pub const CHECK_INTERVAL_MAX_MS: u64 = 60 * 1000;
pub const ADAPTIVE_ENGINE_PROCESS_REACTION_INTERVAL_MIN_MS: u64 = 250;
pub const ADAPTIVE_ENGINE_PROCESS_REACTION_INTERVAL_MAX_MS: u64 = 5_000;
pub const ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS: u64 = 250;
pub const ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS: u64 = 60_000;
pub const ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS: u64 = 1;
pub const ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS: u64 = 3_600;
pub const ADAPTIVE_RESTRAINT_MAX_TIME_MS: u64 = 3_600_000;
pub const ADAPTIVE_AFFINITY_REMOVAL_MAX: u8 = 63;
pub(crate) const DEFAULT_ADAPTIVE_RESTRAINT_IDLE_TIMEOUT_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub general: GeneralSettings,
    #[serde(
        default,
        skip_serializing_if = "super::ProcessListSettings::is_default"
    )]
    pub process_list: super::ProcessListSettings,
    #[serde(default)]
    pub advanced: AdvancedSettings,
    pub adaptive_engine: AdaptiveEngineSettings,
    pub adaptive_engine_presets: Vec<AdaptiveEnginePreset>,
    #[serde(default)]
    pub adaptive_processor_power_presets: Vec<AdaptiveProcessorPowerPreset>,
    pub by_activity: ByActivitySettings,
    pub by_focus: ByFocusSettings,
    pub by_time: ByTimeSettings,
    #[serde(default)]
    pub by_cpu_load: ByCpuLoadSettings,
    #[serde(default)]
    pub efficiency_mode: EfficiencyModeSettings,
    #[serde(default)]
    pub app_suspension: AppSuspensionSettings,
    #[serde(default)]
    pub cpu_sets_soft: CpuAllocationSettings,
    #[serde(default)]
    pub processor_affinity_hard: CpuAllocationSettings,
    #[serde(default)]
    pub instance_balancing: super::InstanceBalancingSettings,
    #[serde(default)]
    pub cpu_allocation_presets: Vec<CpuAllocationPreset>,
    #[serde(default)]
    pub advanced_power_plan_tuning_presets: Vec<AdvancedPowerPlanTuningPreset>,
    #[serde(default)]
    pub cpu_limiter: CpuLimiterSettings,
    #[serde(default)]
    pub by_running_app: ByRunningAppSettings,
    pub adaptive_engine_process: AdaptiveEngineProcessSettings,
    #[serde(default)]
    pub process_priority: ProcessPrioritySettings,
    #[serde(
        default,
        skip_serializing_if = "super::ProcessPriorityAtLaunchSettings::is_empty"
    )]
    pub process_priority_at_launch: super::ProcessPriorityAtLaunchSettings,
    #[serde(default)]
    pub thread_priority: ThreadPrioritySettings,
    #[serde(default)]
    pub dynamic_priority_boost: DynamicPriorityBoostSettings,
    #[serde(default)]
    pub io_priority: IoPrioritySettings,
    #[serde(default)]
    pub gpu_priority: GpuPrioritySettings,
    #[serde(default)]
    pub memory_priority: MemoryPrioritySettings,
    #[serde(default)]
    pub memory_trim: MemoryTrimSettings,
    // Use the established settings table for existing Resource Thresholds rules.
    #[serde(default, rename = "watchdog")]
    pub resource_thresholds: super::ResourceThresholdsSettings,
    #[serde(default)]
    pub keep_running: super::KeepRunningSettings,
    #[serde(default)]
    pub instance_limits: super::InstanceLimitsSettings,
    #[serde(default)]
    pub timer_resolution: TimerResolutionSettings,
    #[serde(default)]
    pub sleep_prevention: SleepPreventionSettings,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_battery_profile"
    )]
    pub on_battery: Option<Box<Settings>>,
}

const NESTED_BATTERY_PROFILE_ERROR: &str =
    "On Battery settings cannot contain another on_battery profile.";

fn deserialize_battery_profile<'de, D>(deserializer: D) -> Result<Option<Box<Settings>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let battery = Option::<Box<Settings>>::deserialize(deserializer)?;
    if battery
        .as_deref()
        .is_some_and(|profile| profile.on_battery.is_some())
    {
        return Err(serde::de::Error::custom(NESTED_BATTERY_PROFILE_ERROR));
    }
    Ok(battery)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PowerSourceProfile {
    #[default]
    PluggedIn,
    OnBattery,
}

impl Settings {
    pub fn battery_profile(&self) -> &Self {
        self.on_battery.as_deref().unwrap_or(self)
    }

    pub fn battery_profile_mut(&mut self) -> &mut Self {
        if self.on_battery.is_none() {
            let mut profile = self.clone();
            profile.on_battery = None;
            self.on_battery = Some(Box::new(profile));
        }
        self.on_battery
            .get_or_insert_with(|| Box::new(Self::default()))
            .as_mut()
    }

    pub fn sync_shared_settings_to_battery(&mut self) {
        let Some(battery) = self.on_battery.as_deref_mut() else {
            return;
        };
        battery.general = self.general.clone();
        battery.advanced = self.advanced.clone();
        battery.process_list = super::ProcessListSettings::default();
        battery.process_priority_at_launch = super::ProcessPriorityAtLaunchSettings::default();
        battery.resource_thresholds = self.resource_thresholds.clone();
        battery.keep_running = self.keep_running.clone();
        battery.instance_limits = self.instance_limits.clone();
        battery.app_suspension = self.app_suspension.clone();
        battery.memory_trim = self.memory_trim.clone();
        battery.sleep_prevention = self.sleep_prevention.clone();
        battery.instance_balancing = self.instance_balancing.clone();
        battery.adaptive_engine_presets = self.adaptive_engine_presets.clone();
        battery.adaptive_processor_power_presets = self.adaptive_processor_power_presets.clone();
        battery.cpu_allocation_presets = self.cpu_allocation_presets.clone();
        battery.advanced_power_plan_tuning_presets =
            self.advanced_power_plan_tuning_presets.clone();
        battery.on_battery = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorityChildProtectionSettings {
    #[serde(default = "default_true")]
    pub focused_app_children: bool,
    #[serde(default = "default_true")]
    pub visible_window_app_children: bool,
}

impl PriorityChildProtectionSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for PriorityChildProtectionSettings {
    fn default() -> Self {
        Self {
            focused_app_children: true,
            visible_window_app_children: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedSettings {
    #[serde(default)]
    pub action_log_mode: ActionLogMode,
    #[serde(default = "default_execution_failure_suppression_threshold")]
    pub execution_failure_suppression_threshold: u8,
    #[serde(default)]
    pub expose_all_priority_values: bool,
    #[serde(default)]
    pub show_advanced_controls: bool,
    #[serde(default)]
    pub process_guard: ProcessGuardSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessGuardSettings {
    disabled_executables: std::collections::BTreeSet<String>,
}

impl ProcessGuardSettings {
    pub(crate) fn allows_listed_path(&self, path: &std::path::Path) -> bool {
        crate::foreground::is_process_guard_override_path(path)
            && path.to_str().is_some_and(|path| !self.is_enabled(path))
    }

    pub(crate) fn changed_for_selector(
        &self,
        previous: &Self,
        selector: &crate::config::ExecutableSelector,
    ) -> bool {
        self.disabled_executables
            .symmetric_difference(&previous.disabled_executables)
            .any(|name| selector.basename_may_match(name))
    }

    pub(crate) fn excludes(&self, process: &str) -> bool {
        crate::foreground::builtin_process_name(process)
            .is_some_and(|name| !self.disabled_executables.contains(name))
    }

    pub(crate) fn is_enabled(&self, process: &str) -> bool {
        crate::foreground::builtin_process_name(process)
            .is_none_or(|name| !self.disabled_executables.contains(name))
    }

    pub(crate) fn set_enabled(&mut self, process: &str, enabled: bool) {
        let Some(name) = crate::foreground::builtin_process_name(process) else {
            return;
        };
        if enabled {
            self.disabled_executables.remove(name);
        } else {
            self.disabled_executables.insert(name.to_owned());
        }
    }
}

impl AdvancedSettings {
    pub fn execution_failure_suppression_threshold(&self) -> u8 {
        normalize_execution_failure_suppression_threshold(
            self.execution_failure_suppression_threshold,
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionLogMode {
    Off,
    Error,
    Warning,
    #[default]
    Full,
}

impl ActionLogMode {
    pub const ALL: [Self; 4] = [Self::Full, Self::Warning, Self::Error, Self::Off];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub enabled: bool,
    pub startup_with_windows: bool,
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default)]
    pub hide_to_tray: bool,
    #[serde(default = "default_true")]
    pub allow_cross_session_process_control: bool,
    #[serde(default = "default_true")]
    pub windows_notifications: bool,
    #[serde(default = "default_true")]
    pub keep_running_notifications: bool,
    #[serde(default = "default_true")]
    pub check_for_updates: bool,
    #[serde(default)]
    pub update_channel: UpdateChannel,
    #[serde(default)]
    pub theme_mode: AppThemeMode,
    #[serde(default)]
    pub accent: AccentSettings,
    #[serde(default)]
    pub language: AppLanguage,
    // Keep the portable TOML key so a saved opt-out survives the move to the workspace row.
    #[serde(
        default = "default_true",
        rename = "show_enabled_feature_counts_in_sidebar"
    )]
    pub show_enabled_feature_counts: bool,
    #[serde(default = "default_true")]
    pub show_feature_status_on_cards: bool,
    #[serde(default)]
    pub animation_mode: AnimationMode,
    #[serde(default)]
    pub pause_power_plan_switching_while_plugged_in: bool,
    #[serde(default)]
    pub restore_previous_power_plan: bool,
    #[serde(default, rename = "search_hotkeys")]
    pub search_shortcut: super::SearchShortcut,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_winderust_shortcut: Option<super::ShowWinderustShortcut>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) feature_shortcuts:
        std::collections::BTreeMap<super::ShortcutAction, super::KeyboardShortcut>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) workspace_shortcuts:
        std::collections::BTreeMap<super::WorkspaceShortcut, super::KeyboardShortcut>,
    pub check_interval_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    #[default]
    PreRelease,
}

impl UpdateChannel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::PreRelease];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppThemeMode {
    #[default]
    System,
    Light,
    Dark,
    Amoled,
}

impl AppThemeMode {
    pub const ALL: [Self; 4] = [Self::System, Self::Light, Self::Dark, Self::Amoled];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationMode {
    On,
    Off,
    #[default]
    System,
}
impl AnimationMode {
    pub const ALL: [Self; 3] = [Self::On, Self::Off, Self::System];
    pub fn enabled(self, system: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::System => system,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccentSettings {
    #[serde(default)]
    pub source: AccentColorSource,
    #[serde(default = "default_custom_accent_color")]
    pub custom_color: u32,
    #[serde(default = "default_true")]
    pub adjust_for_contrast: bool,
    #[serde(default, deserialize_with = "deserialize_custom_colors")]
    pub custom_colors: Vec<u32>,
}

fn deserialize_custom_colors<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<u32>, D::Error> {
    let mut colors = Vec::<u32>::deserialize(deserializer)?;
    let mut seen = std::collections::HashSet::new();
    colors.retain(|color| seen.insert(*color));
    Ok(colors)
}

impl Default for AccentSettings {
    fn default() -> Self {
        Self {
            source: AccentColorSource::Windows,
            custom_color: default_custom_accent_color(),
            adjust_for_contrast: true,
            custom_colors: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColorSource {
    #[default]
    Windows,
    Custom,
}

fn default_custom_accent_color() -> u32 {
    0x4cc2ff
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppLanguage {
    #[default]
    English,
    ZhTw,
}

impl AppLanguage {
    pub const ALL: [Self; 2] = [Self::English, Self::ZhTw];

    pub const fn locale(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::ZhTw => "zh-TW",
        }
    }

    pub const fn native_label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::ZhTw => "繁體中文（台灣）",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPlanSettings {
    pub power_save_guid: Option<String>,
    pub performance_guid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByActivitySettings {
    pub enabled: bool,
    pub idle_timeout_seconds: u64,
    pub switch_to_performance_on_resume: bool,
    #[serde(default)]
    pub input_detection: InputDetectionSettings,
    #[serde(default)]
    pub power_plans: PowerPlanSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDetectionSettings {
    #[serde(default = "default_true")]
    pub keyboard: bool,
    #[serde(default = "default_true")]
    pub mouse: bool,
    #[serde(default = "default_true")]
    pub controller: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByFocusSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<ByFocusRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByFocusRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
}

impl ByFocusRule {
    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid.as_deref().filter(|_| {
            self.enabled
                && match &self.selector {
                    ExecutableSelector::ExactPath { executable_path } => {
                        Path::new(executable_path.trim()).is_absolute()
                    }
                    ExecutableSelector::ExactName { executable_name } => {
                        !executable_name.is_empty()
                    }
                    ExecutableSelector::NamePattern { .. } => true,
                }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByTimeSettings {
    pub enabled: bool,
    pub rules: Vec<ByTimeRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByTimeRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    pub days: Vec<WeekdaySetting>,
    pub start_time: RuleTime,
    pub end_time: RuleTime,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
}

impl ByTimeRule {
    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid
            .as_deref()
            .filter(|_| self.enabled && !self.days.is_empty() && self.start_time != self.end_time)
    }
}

impl Default for ByTimeRule {
    fn default() -> Self {
        Self {
            enabled: false,
            name: String::new(),
            days: Vec::new(),
            start_time: const { RuleTime::from_hm(22, 0).unwrap() },
            end_time: const { RuleTime::from_hm(8, 0).unwrap() },
            power_plan_guid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByCpuLoadSettings {
    pub enabled: bool,
    pub rules: Vec<ByCpuLoadRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EfficiencyModeSettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default)]
    pub foreground_efficiency_mode: bool,
    #[serde(default)]
    pub visible_window_efficiency_mode: bool,
    #[serde(default = "default_true")]
    pub background_efficiency_mode: bool,
    #[serde(default)]
    pub custom_rules: Vec<EfficiencyModeRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdaptiveEngineSettings {
    pub enabled: bool,
    #[serde(default)]
    pub adaptive_processor_power_enabled: bool,
    pub base_processor_policy: ProcessorPowerValues,
    #[serde(default)]
    pub restraint_core_parking_min: u8,
    #[serde(default)]
    pub restraint_core_parking_min_class1: u8,
    pub background_pressure_profile: AdaptivePowerBoostValues,
    pub focus_and_launch_profile: AdaptivePowerBoostValues,
    // Previously saved tuning included this switch. Only the independent opt-in has an effect.
    #[serde(
        default,
        rename = "processor_power_policy_enabled",
        skip_serializing,
        deserialize_with = "read_retired_processor_power_switch"
    )]
    _retired_processor_power_switch: (),
}

fn read_retired_processor_power_switch<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<(), D::Error> {
    bool::deserialize(deserializer).map(drop)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdaptiveEnginePreset {
    pub name: String,
    pub adaptive_engine_process: AdaptiveEngineProcessSettings,
}

impl Default for AdaptiveEngineSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            adaptive_processor_power_enabled: false,
            base_processor_policy: default_adaptive_engine_base_processor_policy(),
            restraint_core_parking_min: 0,
            restraint_core_parking_min_class1: 0,
            background_pressure_profile: default_adaptive_background_pressure_profile(),
            focus_and_launch_profile: default_adaptive_focus_and_launch_profile(),
            _retired_processor_power_switch: (),
        }
    }
}

fn default_adaptive_engine_base_processor_policy() -> ProcessorPowerValues {
    ProcessorPowerValues {
        core_parking_min: 0,
        performance_min: 5,
        performance_max: 45,
        boost_policy: 0,
        boost_mode: ProcessorBoostMode::Disabled,
    }
    .normalized()
}

const fn default_adaptive_background_pressure_profile() -> AdaptivePowerBoostValues {
    AdaptivePowerBoostValues::BACKGROUND_PRESSURE
}

const fn default_adaptive_focus_and_launch_profile() -> AdaptivePowerBoostValues {
    AdaptivePowerBoostValues::FOCUS_AND_LAUNCH
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EfficiencyModeRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default = "default_disabled_process_rule_mode")]
    pub focus_efficiency_mode: ProcessRuleMode,
    #[serde(default = "default_disabled_process_rule_mode")]
    pub visible_window_efficiency_mode: ProcessRuleMode,
    #[serde(default = "default_disabled_process_rule_mode")]
    pub background_efficiency_mode: ProcessRuleMode,
}

impl EfficiencyModeRule {
    pub fn efficiency_mode_for(
        &self,
        focus: bool,
        visible_window: bool,
        default_enabled: bool,
    ) -> bool {
        if focus {
            self.focus_efficiency_mode
        } else if visible_window {
            self.visible_window_efficiency_mode
        } else {
            self.background_efficiency_mode
        }
        .resolve(default_enabled)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessRuleMode {
    #[default]
    Default,
    Enabled,
    Disabled,
}

impl ProcessRuleMode {
    pub const ALL: [Self; 3] = [Self::Default, Self::Enabled, Self::Disabled];

    pub const fn resolve(self, default_enabled: bool) -> bool {
        match self {
            Self::Default => default_enabled,
            Self::Enabled => true,
            Self::Disabled => false,
        }
    }
}

fn default_disabled_process_rule_mode() -> ProcessRuleMode {
    ProcessRuleMode::Disabled
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuAllocationMethod {
    #[default]
    CpuSetsSoft,
    ProcessorAffinityHard,
    ReduceAffinity,
}

impl CpuAllocationMethod {
    pub const ALL: [Self; 3] = [
        Self::CpuSetsSoft,
        Self::ProcessorAffinityHard,
        Self::ReduceAffinity,
    ];

    pub const fn uses_processor_selection(self) -> bool {
        !matches!(self, Self::ReduceAffinity)
    }

    pub const fn is_hard_affinity(self) -> bool {
        matches!(self, Self::ProcessorAffinityHard | Self::ReduceAffinity)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundProcessorSelection {
    #[default]
    LeastUsed,
    LeastUsedPerformanceCores,
    LeastUsedEfficiencyCores,
    PerformanceCores,
    EfficiencyCores,
    AllCoresNoSmt,
    PerformanceCoresNoSmt,
    Custom,
}

impl BackgroundProcessorSelection {
    pub fn uses_percentage(self) -> bool {
        matches!(
            self,
            Self::LeastUsed | Self::LeastUsedPerformanceCores | Self::LeastUsedEfficiencyCores
        )
    }

    pub const ALL: [Self; 8] = [
        Self::LeastUsed,
        Self::LeastUsedPerformanceCores,
        Self::LeastUsedEfficiencyCores,
        Self::PerformanceCores,
        Self::EfficiencyCores,
        Self::AllCoresNoSmt,
        Self::PerformanceCoresNoSmt,
        Self::Custom,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionSettings {
    pub enabled: bool,
    pub background_delay_seconds: u64,
    #[serde(default)]
    pub suspend_visible_window_apps: bool,
    #[serde(default = "default_true")]
    pub suspend_background_apps: bool,
    #[serde(default)]
    pub temporary_thaw_enabled: bool,
    #[serde(default = "default_temporary_thaw_interval_seconds")]
    pub temporary_thaw_interval_seconds: u64,
    #[serde(default = "default_temporary_thaw_duration_seconds")]
    pub temporary_thaw_duration_seconds: u64,
    #[serde(default)]
    pub network_wake_enabled: bool,
    #[serde(default = "default_network_wake_duration_seconds")]
    pub network_wake_duration_seconds: u64,
    #[serde(default)]
    pub audio_wake_enabled: bool,
    #[serde(default = "default_audio_wake_duration_seconds")]
    pub audio_wake_duration_seconds: u64,
    #[serde(default)]
    pub suspendable_apps: Vec<AppSuspensionRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionWindowPolicy {
    pub suspend_visible_window_apps: bool,
    pub suspend_background_apps: bool,
}

impl Default for AppSuspensionWindowPolicy {
    fn default() -> Self {
        Self {
            suspend_visible_window_apps: false,
            suspend_background_apps: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuAllocationSettings {
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<CpuAllocationRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuAllocationPreset {
    pub name: String,
    pub selection: CpuSelection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedPowerPlanTuningPreset {
    pub name: String,
    pub values: AdvancedPowerPlanTuningValues,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessExclusionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_foreground_priority: Option<ProcessPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_visible_window_priority: Option<ProcessPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_background_priority: Option<ProcessPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_foreground_priority: Option<ProcessThreadPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_visible_window_priority: Option<ProcessThreadPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_background_priority: Option<ProcessThreadPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_priority_boost_foreground: Option<ProcessDynamicPriorityBoostSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_priority_boost_visible_window: Option<ProcessDynamicPriorityBoostSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_priority_boost_background: Option<ProcessDynamicPriorityBoostSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_foreground_priority: Option<ProcessIoPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_visible_window_priority: Option<ProcessIoPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_background_priority: Option<ProcessIoPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_foreground_priority: Option<ProcessGpuPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_visible_window_priority: Option<ProcessGpuPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_background_priority: Option<ProcessGpuPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_foreground_priority: Option<ProcessMemoryPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_visible_window_priority: Option<ProcessMemoryPrioritySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_background_priority: Option<ProcessMemoryPrioritySetting>,
}

impl Default for ProcessExclusionRule {
    fn default() -> Self {
        Self {
            enabled: true,
            selector: String::new().into(),
            process_foreground_priority: None,
            process_visible_window_priority: None,
            process_background_priority: None,
            thread_foreground_priority: None,
            thread_visible_window_priority: None,
            thread_background_priority: None,
            dynamic_priority_boost_foreground: None,
            dynamic_priority_boost_visible_window: None,
            dynamic_priority_boost_background: None,
            io_foreground_priority: None,
            io_visible_window_priority: None,
            io_background_priority: None,
            gpu_foreground_priority: None,
            gpu_visible_window_priority: None,
            gpu_background_priority: None,
            memory_foreground_priority: None,
            memory_visible_window_priority: None,
            memory_background_priority: None,
        }
    }
}

impl ProcessExclusionRule {
    pub fn process_priority_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessPrioritySetting {
        tier_override(
            self.process_foreground_priority,
            self.process_visible_window_priority,
            self.process_background_priority,
            foreground,
            visible_window,
        )
    }

    pub fn set_process_priority_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        priority: ProcessPrioritySetting,
    ) {
        set_tier_override(
            &mut self.process_foreground_priority,
            &mut self.process_visible_window_priority,
            &mut self.process_background_priority,
            foreground,
            visible_window,
            priority,
        );
    }

    pub fn thread_priority_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessThreadPrioritySetting {
        tier_override(
            self.thread_foreground_priority,
            self.thread_visible_window_priority,
            self.thread_background_priority,
            foreground,
            visible_window,
        )
    }

    pub fn set_thread_priority_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        priority: ProcessThreadPrioritySetting,
    ) {
        set_tier_override(
            &mut self.thread_foreground_priority,
            &mut self.thread_visible_window_priority,
            &mut self.thread_background_priority,
            foreground,
            visible_window,
            priority,
        );
    }

    pub fn dynamic_priority_boost_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessDynamicPriorityBoostSetting {
        tier_override(
            self.dynamic_priority_boost_foreground,
            self.dynamic_priority_boost_visible_window,
            self.dynamic_priority_boost_background,
            foreground,
            visible_window,
        )
    }

    pub fn set_dynamic_priority_boost_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        boost: ProcessDynamicPriorityBoostSetting,
    ) {
        set_tier_override(
            &mut self.dynamic_priority_boost_foreground,
            &mut self.dynamic_priority_boost_visible_window,
            &mut self.dynamic_priority_boost_background,
            foreground,
            visible_window,
            boost,
        );
    }

    pub fn io_priority_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessIoPrioritySetting {
        tier_override(
            self.io_foreground_priority,
            self.io_visible_window_priority,
            self.io_background_priority,
            foreground,
            visible_window,
        )
    }

    pub fn set_io_priority_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        priority: ProcessIoPrioritySetting,
    ) {
        set_tier_override(
            &mut self.io_foreground_priority,
            &mut self.io_visible_window_priority,
            &mut self.io_background_priority,
            foreground,
            visible_window,
            priority,
        );
    }

    pub fn gpu_priority_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessGpuPrioritySetting {
        tier_override(
            self.gpu_foreground_priority,
            self.gpu_visible_window_priority,
            self.gpu_background_priority,
            foreground,
            visible_window,
        )
    }

    pub fn set_gpu_priority_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        priority: ProcessGpuPrioritySetting,
    ) {
        set_tier_override(
            &mut self.gpu_foreground_priority,
            &mut self.gpu_visible_window_priority,
            &mut self.gpu_background_priority,
            foreground,
            visible_window,
            priority,
        );
    }

    pub fn memory_priority_override(
        &self,
        foreground: bool,
        visible_window: bool,
    ) -> ProcessMemoryPrioritySetting {
        tier_override(
            self.memory_foreground_priority,
            self.memory_visible_window_priority,
            self.memory_background_priority,
            foreground,
            visible_window,
        )
    }

    pub fn set_memory_priority_override(
        &mut self,
        foreground: bool,
        visible_window: bool,
        priority: ProcessMemoryPrioritySetting,
    ) {
        set_tier_override(
            &mut self.memory_foreground_priority,
            &mut self.memory_visible_window_priority,
            &mut self.memory_background_priority,
            foreground,
            visible_window,
            priority,
        );
    }
}

fn tier_override<T: Copy + Default>(
    foreground_value: Option<T>,
    visible_window_value: Option<T>,
    background_value: Option<T>,
    foreground: bool,
    visible_window: bool,
) -> T {
    if foreground {
        foreground_value
    } else if visible_window {
        visible_window_value.or(background_value)
    } else {
        background_value
    }
    .unwrap_or_default()
}

fn set_tier_override<T: Copy + Default + PartialEq>(
    foreground_target: &mut Option<T>,
    visible_window_target: &mut Option<T>,
    background_target: &mut Option<T>,
    foreground: bool,
    visible_window: bool,
    value: T,
) {
    if visible_window && !foreground {
        *visible_window_target = Some(value);
    } else {
        set_optional_default(
            if foreground {
                foreground_target
            } else {
                background_target
            },
            value,
        );
    }
}

fn set_optional_default<T>(target: &mut Option<T>, value: T)
where
    T: Default + PartialEq,
{
    *target = (value != T::default()).then_some(value);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CpuAllocationRuleFields")]
pub struct CpuAllocationRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    pub focus_selection: CpuSelection,
    pub visible_window_selection: CpuSelection,
    pub background_selection: CpuSelection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CpuAllocationRuleFields {
    #[serde(default = "default_true")]
    enabled: bool,
    executable_path: Option<String>,
    executable_name: Option<String>,
    executable_name_pattern: Option<super::ExecutableNamePattern>,
    focus_selection: CpuSelection,
    visible_window_selection: CpuSelection,
    background_selection: CpuSelection,
}

impl TryFrom<CpuAllocationRuleFields> for CpuAllocationRule {
    type Error = &'static str;

    fn try_from(fields: CpuAllocationRuleFields) -> Result<Self, Self::Error> {
        let selector = ExecutableSelector::try_from(ExecutableSelectorFields {
            executable_path: fields.executable_path,
            executable_name: fields.executable_name,
            executable_name_pattern: fields.executable_name_pattern,
        })?;
        Ok(Self {
            enabled: fields.enabled,
            selector,
            focus_selection: fields.focus_selection,
            visible_window_selection: fields.visible_window_selection,
            background_selection: fields.background_selection,
        })
    }
}

impl CpuAllocationRule {
    pub fn has_cpu_selection(&self) -> bool {
        !self.focus_selection.is_empty()
            || !self.visible_window_selection.is_empty()
            || !self.background_selection.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuLimiterSettings {
    pub enabled: bool,
    #[serde(default = "default_cpu_limiter_focus_allowed_cpu_time_percent")]
    pub focus_allowed_cpu_time_percent: u8,
    #[serde(default = "default_cpu_limiter_allowed_cpu_time_percent")]
    pub visible_window_allowed_cpu_time_percent: u8,
    #[serde(default = "default_cpu_limiter_allowed_cpu_time_percent")]
    pub background_allowed_cpu_time_percent: u8,
    #[serde(default)]
    pub rules: Vec<CpuLimiterRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuLimiterRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default)]
    pub focus_mode: ProcessRuleMode,
    #[serde(default)]
    pub visible_window_mode: ProcessRuleMode,
    #[serde(default)]
    pub background_mode: ProcessRuleMode,
    #[serde(default = "default_cpu_limiter_allowed_cpu_time_percent")]
    pub focus_allowed_cpu_time_percent: u8,
    #[serde(default = "default_cpu_limiter_allowed_cpu_time_percent")]
    pub visible_window_allowed_cpu_time_percent: u8,
    #[serde(default = "default_cpu_limiter_allowed_cpu_time_percent")]
    pub background_allowed_cpu_time_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_limit: Option<CpuLimiterAffinityLimit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuLimiterAffinityLimit {
    pub trigger_percent: u8,
    pub sustain_seconds: u64,
    pub selection: CpuSelection,
}

impl Default for CpuLimiterAffinityLimit {
    fn default() -> Self {
        Self {
            trigger_percent: 25,
            sustain_seconds: 5,
            selection: CpuSelection::default(),
        }
    }
}

impl CpuLimiterAffinityLimit {
    pub(crate) const TRIGGER_RANGE: std::ops::RangeInclusive<u8> = 1..=100;
    pub(crate) const SUSTAIN_RANGE: std::ops::RangeInclusive<u64> = 1..=600;

    pub(crate) fn is_valid(&self) -> bool {
        Self::TRIGGER_RANGE.contains(&self.trigger_percent)
            && Self::SUSTAIN_RANGE.contains(&self.sustain_seconds)
            && !self.selection.is_empty()
            && self.selection.processors().iter().all(|id| id.group == 0)
    }
}

impl CpuLimiterRule {
    pub fn has_valid_allowed_cpu_time(&self) -> bool {
        [
            self.focus_allowed_cpu_time_percent,
            self.visible_window_allowed_cpu_time_percent,
            self.background_allowed_cpu_time_percent,
        ]
        .into_iter()
        .all(|value| (1..=100).contains(&value))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByRunningAppSettings {
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<ByRunningAppRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByRunningAppRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_plan_guid: Option<String>,
}

impl ByRunningAppRule {
    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid
            .as_deref()
            .filter(|_| self.enabled && !self.selector.value().trim().is_empty())
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptivePressureSource {
    #[default]
    Either,
    System,
    Foreground,
    Both,
}

impl AdaptivePressureSource {
    pub(crate) const fn supports_separate_foreground_threshold(self) -> bool {
        matches!(self, Self::Either | Self::Both)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptiveRestraintPriority {
    #[default]
    BelowNormal,
    Idle,
    ProcessorPlacementOnly,
}

impl AdaptiveRestraintPriority {
    pub(crate) const fn is_placement_only(self) -> bool {
        matches!(self, Self::ProcessorPlacementOnly)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptiveRestraintIoPriority {
    #[default]
    Unchanged,
    Low,
    VeryLow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AdaptiveEngineProcessSettingsWire")]
pub struct AdaptiveEngineProcessSettings {
    pub process_priority_enabled: bool,
    #[serde(default = "default_true")]
    pub process_priority_foreground_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub process_priority_visible_window_detection_enabled: bool,
    #[serde(default)]
    pub process_priority_preserve_foreground: bool,
    #[serde(default)]
    pub process_priority_preserve_visible_window: bool,
    #[serde(default)]
    pub process_priority_preserve_background: bool,
    pub background_efficiency_enabled: bool,
    pub focus_process_background_efficiency_override_enabled: bool,
    pub visible_window_background_efficiency_override_enabled: bool,
    pub focus_process_background_efficiency_mode: bool,
    pub visible_window_background_efficiency_mode: bool,
    pub background_efficiency_mode: bool,
    pub focus_process_priority: ProcessPrioritySetting,
    pub background_priority: ProcessPrioritySetting,
    pub visible_window_priority: ProcessPrioritySetting,
    pub io_priority: IoPrioritySettings,
    pub thread_priority: ThreadPrioritySettings,
    pub dynamic_priority_boost: DynamicPriorityBoostSettings,
    pub gpu_priority: GpuPrioritySettings,
    pub memory_priority_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_foreground_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_visible_window_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_foreground: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_visible_window: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_background: bool,
    pub focus_process_memory_priority: ProcessMemoryPrioritySetting,
    pub visible_window_memory_priority: ProcessMemoryPrioritySetting,
    pub background_memory_priority: ProcessMemoryPrioritySetting,
    pub cpu_pressure_restraint_enabled: bool,
    pub limit_background_processors_enabled: bool,
    #[serde(default)]
    pub limit_background_processors_during_restraint: bool,
    pub dynamic_resource_zones_enabled: bool,
    pub dynamic_resource_zone_settings: DynamicResourceZoneSettings,
    pub cpu_allocation_method: CpuAllocationMethod,
    pub preserve_custom_affinity: bool,
    pub restore_child_affinity: bool,
    pub restore_affinity_before_managed_restart: bool,
    pub processors_to_remove: u8,
    pub background_processor_selection: BackgroundProcessorSelection,
    pub processor_limit_percent: u8,
    pub specific_processors: CpuSelection,
    pub pressure_source: AdaptivePressureSource,
    pub exclude_service_hosts: bool,
    pub foreground_or_system_cpu_threshold_percent: u8,
    pub foreground_cpu_threshold_percent: Option<u8>,
    pub background_app_cpu_threshold_percent: u8,
    pub cpu_recovery_threshold_percent: u8,
    pub reaction_time_ms: u64,
    pub restraint_trigger_time_ms: u64,
    pub pause_restraint_when_idle: bool,
    pub restraint_idle_timeout_seconds: u64,
    pub restraint_priority: AdaptiveRestraintPriority,
    pub restraint_io_priority: AdaptiveRestraintIoPriority,
    pub restraint_energy_efficient_scheduling: bool,
    pub protect_focused_app: bool,
    pub protect_focused_children: bool,
    pub protect_non_normal_priority: bool,
    #[serde(rename = "cpu_restraint_time_seconds", with = "restraint_time_seconds")]
    pub minimum_restraint_time_ms: u64,
    #[serde(
        rename = "maximum_restraint_time_seconds",
        with = "restraint_time_seconds"
    )]
    pub maximum_restraint_time_ms: u64,
    pub cpu_recovery_time_seconds: u64,
    pub maximum_restrained_apps: u8,
    pub custom_rules: Vec<AdaptiveEngineExclusionRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdaptiveEngineProcessSettingsWire {
    pub process_priority_enabled: bool,
    #[serde(default = "default_true")]
    pub process_priority_foreground_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub process_priority_visible_window_detection_enabled: bool,
    #[serde(default)]
    pub process_priority_preserve_foreground: bool,
    #[serde(default)]
    pub process_priority_preserve_visible_window: bool,
    #[serde(default)]
    pub process_priority_preserve_background: bool,
    pub background_efficiency_enabled: bool,
    pub focus_process_background_efficiency_override_enabled: bool,
    pub visible_window_background_efficiency_override_enabled: bool,
    pub focus_process_background_efficiency_mode: bool,
    pub visible_window_background_efficiency_mode: bool,
    pub background_efficiency_mode: bool,
    pub focus_process_priority: ProcessPrioritySetting,
    pub background_priority: ProcessPrioritySetting,
    pub visible_window_priority: ProcessPrioritySetting,
    pub io_priority: IoPrioritySettings,
    pub thread_priority: ThreadPrioritySettings,
    pub dynamic_priority_boost: DynamicPriorityBoostSettings,
    pub gpu_priority: GpuPrioritySettings,
    pub memory_priority_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_foreground_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_visible_window_detection_enabled: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_foreground: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_visible_window: bool,
    #[serde(default = "default_true")]
    pub memory_priority_preserve_background: bool,
    pub focus_process_memory_priority: ProcessMemoryPrioritySetting,
    pub visible_window_memory_priority: ProcessMemoryPrioritySetting,
    pub background_memory_priority: ProcessMemoryPrioritySetting,
    pub cpu_pressure_restraint_enabled: bool,
    pub limit_background_processors_enabled: bool,
    #[serde(default)]
    pub limit_background_processors_during_restraint: bool,
    pub dynamic_resource_zones_enabled: bool,
    #[serde(default)]
    pub dynamic_resource_zone_settings: Option<DynamicResourceZoneSettings>,
    pub cpu_allocation_method: CpuAllocationMethod,
    #[serde(default)]
    pub preserve_custom_affinity: bool,
    #[serde(default)]
    pub restore_child_affinity: bool,
    #[serde(default)]
    pub restore_affinity_before_managed_restart: bool,
    #[serde(default = "default_processors_to_remove")]
    pub processors_to_remove: u8,
    pub background_processor_selection: BackgroundProcessorSelection,
    pub processor_limit_percent: u8,
    pub specific_processors: CpuSelection,
    #[serde(default)]
    pub pressure_source: AdaptivePressureSource,
    #[serde(default)]
    pub exclude_service_hosts: bool,
    pub foreground_or_system_cpu_threshold_percent: u8,
    #[serde(default)]
    pub foreground_cpu_threshold_percent: Option<u8>,
    pub background_app_cpu_threshold_percent: u8,
    pub cpu_recovery_threshold_percent: u8,
    pub reaction_time_ms: u64,
    #[serde(default = "default_restraint_trigger_time_ms")]
    pub restraint_trigger_time_ms: u64,
    #[serde(default)]
    pub pause_restraint_when_idle: bool,
    #[serde(default = "default_restraint_idle_timeout_seconds")]
    pub restraint_idle_timeout_seconds: u64,
    #[serde(default)]
    pub restraint_priority: AdaptiveRestraintPriority,
    #[serde(default)]
    pub restraint_io_priority: AdaptiveRestraintIoPriority,
    #[serde(default)]
    pub restraint_energy_efficient_scheduling: bool,
    #[serde(default = "default_true")]
    pub protect_focused_app: bool,
    #[serde(default = "default_true")]
    pub protect_focused_children: bool,
    #[serde(default = "default_true")]
    pub protect_non_normal_priority: bool,
    #[serde(rename = "cpu_restraint_time_seconds", with = "restraint_time_seconds")]
    pub minimum_restraint_time_ms: u64,
    #[serde(
        default,
        rename = "maximum_restraint_time_seconds",
        with = "restraint_time_seconds"
    )]
    pub maximum_restraint_time_ms: u64,
    pub cpu_recovery_time_seconds: u64,
    pub maximum_restrained_apps: u8,
    pub custom_rules: Vec<AdaptiveEngineExclusionRule>,
}

impl TryFrom<AdaptiveEngineProcessSettingsWire> for AdaptiveEngineProcessSettings {
    type Error = String;
    fn try_from(wire: AdaptiveEngineProcessSettingsWire) -> Result<Self, Self::Error> {
        let zones = match wire.dynamic_resource_zone_settings {
            Some(zones) => zones,
            None if !wire.dynamic_resource_zones_enabled => DynamicResourceZoneSettings::default(),
            None => return Err("Dynamic Resource Zones requires an explicit dynamic_resource_zone_settings block. Disable dynamic_resource_zones_enabled or provide foreground_share_percent, background_processor_selection and specific_processors.".into()),
        };
        zones.validate(wire.dynamic_resource_zones_enabled)?;
        let settings = Self {
            dynamic_resource_zone_settings: zones,
            process_priority_enabled: wire.process_priority_enabled,
            process_priority_foreground_detection_enabled: wire
                .process_priority_foreground_detection_enabled,
            process_priority_visible_window_detection_enabled: wire
                .process_priority_visible_window_detection_enabled,
            process_priority_preserve_foreground: wire.process_priority_preserve_foreground,
            process_priority_preserve_visible_window: wire.process_priority_preserve_visible_window,
            process_priority_preserve_background: wire.process_priority_preserve_background,
            background_efficiency_enabled: wire.background_efficiency_enabled,
            focus_process_background_efficiency_override_enabled: wire
                .focus_process_background_efficiency_override_enabled,
            visible_window_background_efficiency_override_enabled: wire
                .visible_window_background_efficiency_override_enabled,
            focus_process_background_efficiency_mode: wire.focus_process_background_efficiency_mode,
            visible_window_background_efficiency_mode: wire
                .visible_window_background_efficiency_mode,
            background_efficiency_mode: wire.background_efficiency_mode,
            focus_process_priority: wire.focus_process_priority,
            background_priority: wire.background_priority,
            visible_window_priority: wire.visible_window_priority,
            io_priority: wire.io_priority,
            thread_priority: wire.thread_priority,
            dynamic_priority_boost: wire.dynamic_priority_boost,
            gpu_priority: wire.gpu_priority,
            memory_priority_enabled: wire.memory_priority_enabled,
            memory_priority_foreground_detection_enabled: wire
                .memory_priority_foreground_detection_enabled,
            memory_priority_visible_window_detection_enabled: wire
                .memory_priority_visible_window_detection_enabled,
            memory_priority_preserve_foreground: wire.memory_priority_preserve_foreground,
            memory_priority_preserve_visible_window: wire.memory_priority_preserve_visible_window,
            memory_priority_preserve_background: wire.memory_priority_preserve_background,
            focus_process_memory_priority: wire.focus_process_memory_priority,
            visible_window_memory_priority: wire.visible_window_memory_priority,
            background_memory_priority: wire.background_memory_priority,
            cpu_pressure_restraint_enabled: wire.cpu_pressure_restraint_enabled,
            limit_background_processors_enabled: wire.limit_background_processors_enabled,
            limit_background_processors_during_restraint: wire
                .limit_background_processors_during_restraint,
            dynamic_resource_zones_enabled: wire.dynamic_resource_zones_enabled,
            cpu_allocation_method: wire.cpu_allocation_method,
            preserve_custom_affinity: wire.preserve_custom_affinity,
            restore_child_affinity: wire.restore_child_affinity,
            restore_affinity_before_managed_restart: wire.restore_affinity_before_managed_restart,
            processors_to_remove: wire.processors_to_remove,
            background_processor_selection: wire.background_processor_selection,
            processor_limit_percent: wire.processor_limit_percent,
            specific_processors: wire.specific_processors,
            pressure_source: wire.pressure_source,
            exclude_service_hosts: wire.exclude_service_hosts,
            foreground_or_system_cpu_threshold_percent: wire
                .foreground_or_system_cpu_threshold_percent,
            foreground_cpu_threshold_percent: wire.foreground_cpu_threshold_percent,
            background_app_cpu_threshold_percent: wire.background_app_cpu_threshold_percent,
            cpu_recovery_threshold_percent: wire.cpu_recovery_threshold_percent,
            reaction_time_ms: wire.reaction_time_ms,
            restraint_trigger_time_ms: wire.restraint_trigger_time_ms,
            pause_restraint_when_idle: wire.pause_restraint_when_idle,
            restraint_idle_timeout_seconds: wire.restraint_idle_timeout_seconds,
            restraint_priority: wire.restraint_priority,
            restraint_io_priority: wire.restraint_io_priority,
            restraint_energy_efficient_scheduling: wire.restraint_energy_efficient_scheduling,
            protect_focused_app: wire.protect_focused_app,
            protect_focused_children: wire.protect_focused_children,
            protect_non_normal_priority: wire.protect_non_normal_priority,
            minimum_restraint_time_ms: wire.minimum_restraint_time_ms,
            maximum_restraint_time_ms: wire.maximum_restraint_time_ms,
            cpu_recovery_time_seconds: wire.cpu_recovery_time_seconds,
            maximum_restrained_apps: wire.maximum_restrained_apps,
            custom_rules: wire.custom_rules,
        };
        settings.validate_cpu_behaviour()?;
        Ok(settings)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicResourceZoneSettings {
    pub foreground_share_percent: u8,
    pub background_processor_selection: BackgroundProcessorSelection,
    pub specific_processors: CpuSelection,
}
impl Default for DynamicResourceZoneSettings {
    fn default() -> Self {
        Self {
            foreground_share_percent: 75,
            background_processor_selection: BackgroundProcessorSelection::LeastUsed,
            specific_processors: CpuSelection::default(),
        }
    }
}
impl DynamicResourceZoneSettings {
    pub fn validate(&self, enabled: bool) -> Result<(), String> {
        if !(1..=99).contains(&self.foreground_share_percent) {
            return Err(
                "Dynamic Resource Zones foreground share must be between 1 and 99 percent.".into(),
            );
        }
        if enabled
            && self.background_processor_selection == BackgroundProcessorSelection::Custom
            && self.specific_processors.is_empty()
        {
            return Err(
                "Dynamic Resource Zones requires a nonempty custom background selection.".into(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoPrioritySettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_io_priority_foreground")]
    pub foreground_priority: ProcessIoPrioritySetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_io_priority_background")]
    pub visible_window_priority: ProcessIoPrioritySetting,
    #[serde(default = "default_io_priority_background")]
    pub background_priority: ProcessIoPrioritySetting,
    #[serde(default = "default_true")]
    pub preserve_foreground_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_visible_window_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_background_priority: bool,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessPrioritySettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_process_priority_foreground")]
    pub foreground_priority: ProcessPrioritySetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_process_priority_background")]
    pub visible_window_priority: ProcessPrioritySetting,
    #[serde(default = "default_process_priority_background")]
    pub background_priority: ProcessPrioritySetting,
    #[serde(default = "default_true")]
    pub preserve_foreground_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_visible_window_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_background_priority: bool,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadPrioritySettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_thread_priority_foreground")]
    pub foreground_priority: ProcessThreadPrioritySetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_thread_priority_background")]
    pub visible_window_priority: ProcessThreadPrioritySetting,
    #[serde(default = "default_thread_priority_background")]
    pub background_priority: ProcessThreadPrioritySetting,
    #[serde(default = "default_true")]
    pub preserve_foreground_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_visible_window_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_background_priority: bool,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicPriorityBoostSettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_dynamic_priority_boost_foreground")]
    pub foreground_boost: ProcessDynamicPriorityBoostSetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_dynamic_priority_boost_background")]
    pub visible_window_boost: ProcessDynamicPriorityBoostSetting,
    #[serde(default = "default_dynamic_priority_boost_background")]
    pub background_boost: ProcessDynamicPriorityBoostSetting,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuPrioritySettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_gpu_priority_foreground")]
    pub foreground_priority: ProcessGpuPrioritySetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_gpu_priority_background")]
    pub visible_window_priority: ProcessGpuPrioritySetting,
    #[serde(default = "default_gpu_priority_background")]
    pub background_priority: ProcessGpuPrioritySetting,
    #[serde(default = "default_true")]
    pub preserve_foreground_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_visible_window_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_background_priority: bool,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPrioritySettings {
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "PriorityChildProtectionSettings::is_default"
    )]
    pub child_protection: PriorityChildProtectionSettings,
    #[serde(default = "default_true")]
    pub foreground_detection_enabled: bool,
    #[serde(default = "default_memory_priority_foreground")]
    pub foreground_priority: ProcessMemoryPrioritySetting,
    #[serde(default)]
    pub visible_window_detection_enabled: bool,
    #[serde(default = "default_memory_priority_background")]
    pub visible_window_priority: ProcessMemoryPrioritySetting,
    #[serde(default = "default_memory_priority_background")]
    pub background_priority: ProcessMemoryPrioritySetting,
    #[serde(default = "default_true")]
    pub preserve_foreground_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_visible_window_priority: bool,
    #[serde(default = "default_true")]
    pub preserve_background_priority: bool,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerResolutionSettings {
    pub enabled: bool,
    #[serde(default = "default_timer_resolution_100ns")]
    pub desired_100ns: u32,
    #[serde(default)]
    pub rules: Vec<TimerResolutionRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepPreventionSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<SleepPreventionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepPreventionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default)]
    pub keep_display_on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTrimSettings {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub exclude_foreground: bool,
    #[serde(default)]
    pub exclude_visible_windows: bool,
    #[serde(default = "default_memory_trim_system_memory_load_threshold_percent")]
    pub system_memory_load_threshold_percent: u8,
    #[serde(default = "default_memory_trim_process_working_set_threshold_mb")]
    /// Working-set threshold in decimal megabytes (1 MB = 1,000,000 bytes).
    pub process_working_set_threshold_mb: u64,
    #[serde(default = "default_memory_trim_process_idle_seconds")]
    pub process_idle_seconds: u64,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerResolutionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default = "default_timer_resolution_100ns")]
    pub desired_100ns: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessIoPriority {
    Critical,
    High,
    Normal,
    Low,
    #[default]
    VeryLow,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessIoPrioritySetting {
    #[default]
    Default,
    Critical,
    High,
    Normal,
    Low,
    VeryLow,
}

impl ProcessIoPrioritySetting {
    pub const ALL: [Self; 4] = [Self::Default, Self::VeryLow, Self::Low, Self::Normal];
    pub const ADVANCED_ALL: [Self; 6] = [
        Self::Default,
        Self::VeryLow,
        Self::Low,
        Self::Normal,
        Self::High,
        Self::Critical,
    ];

    pub const fn priority(self) -> Option<ProcessIoPriority> {
        match self {
            Self::Default => None,
            Self::Critical => Some(ProcessIoPriority::Critical),
            Self::High => Some(ProcessIoPriority::High),
            Self::Normal => Some(ProcessIoPriority::Normal),
            Self::Low => Some(ProcessIoPriority::Low),
            Self::VeryLow => Some(ProcessIoPriority::VeryLow),
        }
    }

    pub const fn safe_when_advanced_disabled(self) -> Self {
        match self {
            Self::Critical | Self::High => Self::Normal,
            _ => self,
        }
    }
}

impl From<ProcessIoPriority> for ProcessIoPrioritySetting {
    fn from(priority: ProcessIoPriority) -> Self {
        match priority {
            ProcessIoPriority::Critical => Self::Critical,
            ProcessIoPriority::High => Self::High,
            ProcessIoPriority::Normal => Self::Normal,
            ProcessIoPriority::Low => Self::Low,
            ProcessIoPriority::VeryLow => Self::VeryLow,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessGpuPriority {
    Realtime,
    High,
    AboveNormal,
    Normal,
    #[default]
    BelowNormal,
    Idle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessGpuPrioritySetting {
    #[default]
    Default,
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Idle,
}

impl ProcessGpuPrioritySetting {
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Idle,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
    ];
    pub const ADVANCED_ALL: [Self; 7] = [
        Self::Default,
        Self::Idle,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
        Self::High,
        Self::Realtime,
    ];

    pub const fn priority(self) -> Option<ProcessGpuPriority> {
        match self {
            Self::Default => None,
            Self::Realtime => Some(ProcessGpuPriority::Realtime),
            Self::High => Some(ProcessGpuPriority::High),
            Self::AboveNormal => Some(ProcessGpuPriority::AboveNormal),
            Self::Normal => Some(ProcessGpuPriority::Normal),
            Self::BelowNormal => Some(ProcessGpuPriority::BelowNormal),
            Self::Idle => Some(ProcessGpuPriority::Idle),
        }
    }

    pub const fn safe_when_advanced_disabled(self) -> Self {
        match self {
            Self::Realtime | Self::High => Self::AboveNormal,
            _ => self,
        }
    }
}

impl From<ProcessGpuPriority> for ProcessGpuPrioritySetting {
    fn from(priority: ProcessGpuPriority) -> Self {
        match priority {
            ProcessGpuPriority::Realtime => Self::Realtime,
            ProcessGpuPriority::High => Self::High,
            ProcessGpuPriority::AboveNormal => Self::AboveNormal,
            ProcessGpuPriority::Normal => Self::Normal,
            ProcessGpuPriority::BelowNormal => Self::BelowNormal,
            ProcessGpuPriority::Idle => Self::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessMemoryPriority {
    VeryLow,
    #[default]
    Low,
    Medium,
    BelowNormal,
    Normal,
}

#[cfg(test)]
impl ProcessMemoryPriority {
    pub const ALL: [Self; 5] = [
        Self::VeryLow,
        Self::Low,
        Self::Medium,
        Self::BelowNormal,
        Self::Normal,
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessMemoryPrioritySetting {
    #[default]
    Default,
    VeryLow,
    Low,
    Medium,
    BelowNormal,
    Normal,
}

impl ProcessMemoryPrioritySetting {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::VeryLow,
        Self::Low,
        Self::Medium,
        Self::BelowNormal,
        Self::Normal,
    ];

    pub const fn priority(self) -> Option<ProcessMemoryPriority> {
        match self {
            Self::Default => None,
            Self::VeryLow => Some(ProcessMemoryPriority::VeryLow),
            Self::Low => Some(ProcessMemoryPriority::Low),
            Self::Medium => Some(ProcessMemoryPriority::Medium),
            Self::BelowNormal => Some(ProcessMemoryPriority::BelowNormal),
            Self::Normal => Some(ProcessMemoryPriority::Normal),
        }
    }
}

impl From<ProcessMemoryPriority> for ProcessMemoryPrioritySetting {
    fn from(priority: ProcessMemoryPriority) -> Self {
        match priority {
            ProcessMemoryPriority::VeryLow => Self::VeryLow,
            ProcessMemoryPriority::Low => Self::Low,
            ProcessMemoryPriority::Medium => Self::Medium,
            ProcessMemoryPriority::BelowNormal => Self::BelowNormal,
            ProcessMemoryPriority::Normal => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessPrioritySetting {
    #[default]
    Default,
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Idle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessThreadPrioritySetting {
    #[default]
    Default,
    TimeCritical,
    Highest,
    AboveNormal,
    Normal,
    BelowNormal,
    Lowest,
    Idle,
}

impl ProcessThreadPrioritySetting {
    pub const ALL: [Self; 7] = [
        Self::Default,
        Self::Idle,
        Self::Lowest,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
        Self::Highest,
    ];
    pub const ADVANCED_ALL: [Self; 8] = [
        Self::Default,
        Self::Idle,
        Self::Lowest,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
        Self::Highest,
        Self::TimeCritical,
    ];

    pub const fn safe_when_advanced_disabled(self) -> Self {
        match self {
            Self::TimeCritical => Self::Highest,
            _ => self,
        }
    }
}

impl ProcessPrioritySetting {
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Idle,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
    ];

    pub const ADVANCED_ALL: [Self; 7] = [
        Self::Default,
        Self::Idle,
        Self::BelowNormal,
        Self::Normal,
        Self::AboveNormal,
        Self::High,
        Self::Realtime,
    ];

    pub const fn safe_when_advanced_disabled(self) -> Self {
        match self {
            Self::High | Self::Realtime => Self::AboveNormal,
            _ => self,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessDynamicPriorityBoostSetting {
    #[default]
    Default,
    Enabled,
    Disabled,
}

impl ProcessDynamicPriorityBoostSetting {
    pub const ALL: [Self; 3] = [Self::Default, Self::Enabled, Self::Disabled];

    pub const fn disabled_flag(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::Enabled => Some(false),
            Self::Disabled => Some(true),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_policy: Option<AppSuspensionWindowPolicy>,
    #[serde(default = "default_true")]
    pub network_wake_enabled: bool,
    #[serde(default = "default_true")]
    pub audio_wake_enabled: bool,
    #[serde(default = "default_rule_network_download_threshold_bytes")]
    pub network_download_threshold_bytes: u64,
    #[serde(default)]
    pub network_download_threshold_unit: NetworkThresholdUnit,
    #[serde(default)]
    pub network_upload_threshold_bytes: u64,
    #[serde(default)]
    pub network_upload_threshold_unit: NetworkThresholdUnit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkThresholdUnit {
    #[default]
    Bytes,
    Kilobytes,
    Megabytes,
    Gigabytes,
}

/// A By CPU Load threshold in the inclusive range 0% to 100%.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct CpuLoadPercent(u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("By CPU Load percentage must be between 0 and 100")]
pub struct CpuLoadPercentError;

impl CpuLoadPercent {
    pub const MAX: Self = Self(100);

    pub const fn new(value: u8) -> Result<Self, CpuLoadPercentError> {
        if value <= 100 {
            Ok(Self(value))
        } else {
            Err(CpuLoadPercentError)
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for CpuLoadPercent {
    type Error = CpuLoadPercentError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<CpuLoadPercent> for u8 {
    fn from(value: CpuLoadPercent) -> Self {
        value.get()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ByCpuLoadRuleWire")]
pub struct ByCpuLoadRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    pub comparison: CpuUsageComparison,
    pub threshold_percent: CpuLoadPercent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper_threshold_percent: Option<CpuLoadPercent>,
    pub duration_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<ByCpuLoadStability>,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
    #[serde(default)]
    pub else_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub else_power_plan_guid: Option<String>,
}

#[derive(Deserialize)]
struct ByCpuLoadRuleWire {
    #[serde(default = "default_true")]
    enabled: bool,
    name: String,
    comparison: CpuUsageComparison,
    threshold_percent: CpuLoadPercent,
    #[serde(default)]
    upper_threshold_percent: Option<CpuLoadPercent>,
    duration_seconds: u64,
    #[serde(default)]
    stability: Option<ByCpuLoadStability>,
    #[serde(default)]
    power_plan_guid: Option<String>,
    #[serde(default)]
    else_enabled: bool,
    #[serde(default)]
    else_power_plan_guid: Option<String>,
}

impl TryFrom<ByCpuLoadRuleWire> for ByCpuLoadRule {
    type Error = String;

    fn try_from(wire: ByCpuLoadRuleWire) -> Result<Self, Self::Error> {
        let rule = Self {
            enabled: wire.enabled,
            name: wire.name,
            comparison: wire.comparison,
            threshold_percent: wire.threshold_percent,
            upper_threshold_percent: wire.upper_threshold_percent,
            duration_seconds: wire.duration_seconds,
            stability: wire.stability,
            power_plan_guid: wire.power_plan_guid,
            else_enabled: wire.else_enabled,
            else_power_plan_guid: wire.else_power_plan_guid,
        };
        rule.validate()?;
        Ok(rule)
    }
}

impl Default for ByCpuLoadRule {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            comparison: CpuUsageComparison::AtOrBelow,
            threshold_percent: CpuLoadPercent(20),
            upper_threshold_percent: None,
            duration_seconds: 30,
            stability: None,
            power_plan_guid: None,
            else_enabled: false,
            else_power_plan_guid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByCpuLoadStability {
    pub exit_threshold_percent: CpuLoadPercent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_upper_threshold_percent: Option<CpuLoadPercent>,
    pub minimum_hold_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuUsageComparison {
    AtOrAbove,
    AtOrBelow,
    Between,
    Else,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeekdaySetting {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            process_list: super::ProcessListSettings::default(),
            general: GeneralSettings {
                enabled: true,
                startup_with_windows: false,
                start_minimized: false,
                hide_to_tray: false,
                allow_cross_session_process_control: true,
                windows_notifications: true,
                keep_running_notifications: true,
                check_for_updates: true,
                update_channel: UpdateChannel::PreRelease,
                theme_mode: AppThemeMode::System,
                accent: AccentSettings::default(),
                language: AppLanguage::English,
                show_enabled_feature_counts: true,
                show_feature_status_on_cards: true,
                animation_mode: AnimationMode::System,
                pause_power_plan_switching_while_plugged_in: false,
                restore_previous_power_plan: false,
                search_shortcut: super::SearchShortcut::default(),
                show_winderust_shortcut: None,
                feature_shortcuts: Default::default(),
                workspace_shortcuts: Default::default(),
                check_interval_ms: 1000,
            },
            advanced: AdvancedSettings::default(),
            adaptive_engine: AdaptiveEngineSettings::default(),
            adaptive_engine_presets: Vec::new(),
            adaptive_processor_power_presets: Vec::new(),
            by_activity: ByActivitySettings {
                enabled: false,
                idle_timeout_seconds: 300,
                switch_to_performance_on_resume: true,
                input_detection: InputDetectionSettings::default(),
                power_plans: PowerPlanSettings::default(),
            },
            by_focus: ByFocusSettings::default(),
            by_time: ByTimeSettings {
                enabled: false,
                rules: vec![ByTimeRule {
                    enabled: true,
                    name: "Night Idle Plan".to_owned(),
                    days: WeekdaySetting::all().to_vec(),
                    power_plan_guid: None,
                    ..ByTimeRule::default()
                }],
            },
            by_cpu_load: ByCpuLoadSettings::default(),
            efficiency_mode: EfficiencyModeSettings::default(),
            app_suspension: AppSuspensionSettings::default(),
            cpu_sets_soft: CpuAllocationSettings::default(),
            processor_affinity_hard: CpuAllocationSettings::default(),
            instance_balancing: super::InstanceBalancingSettings::default(),
            cpu_allocation_presets: Vec::new(),
            advanced_power_plan_tuning_presets: Vec::new(),
            cpu_limiter: CpuLimiterSettings::default(),
            by_running_app: ByRunningAppSettings::default(),
            adaptive_engine_process: AdaptiveEngineProcessSettings::default(),
            process_priority: ProcessPrioritySettings::default(),
            process_priority_at_launch: super::ProcessPriorityAtLaunchSettings::default(),
            thread_priority: ThreadPrioritySettings::default(),
            dynamic_priority_boost: DynamicPriorityBoostSettings::default(),
            io_priority: IoPrioritySettings::default(),
            gpu_priority: GpuPrioritySettings::default(),
            memory_priority: MemoryPrioritySettings::default(),
            memory_trim: MemoryTrimSettings::default(),
            resource_thresholds: super::ResourceThresholdsSettings::default(),
            keep_running: super::KeepRunningSettings::default(),
            instance_limits: super::InstanceLimitsSettings::default(),
            timer_resolution: TimerResolutionSettings::default(),
            sleep_prevention: SleepPreventionSettings::default(),
            on_battery: None,
        }
    }
}

impl Default for AdvancedSettings {
    fn default() -> Self {
        Self {
            action_log_mode: ActionLogMode::Full,
            execution_failure_suppression_threshold:
                default_execution_failure_suppression_threshold(),
            expose_all_priority_values: false,
            show_advanced_controls: false,
            process_guard: ProcessGuardSettings::default(),
        }
    }
}

fn default_execution_failure_suppression_threshold() -> u8 {
    DEFAULT_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD
}

impl Default for InputDetectionSettings {
    fn default() -> Self {
        Self {
            keyboard: true,
            mouse: true,
            controller: true,
        }
    }
}

pub(super) const fn default_true() -> bool {
    true
}

impl Default for ByCpuLoadSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rules: vec![
                ByCpuLoadRule {
                    enabled: true,
                    name: "Low CPU Idle".to_owned(),
                    comparison: CpuUsageComparison::AtOrBelow,
                    threshold_percent: CpuLoadPercent(15),
                    upper_threshold_percent: None,
                    duration_seconds: 60,
                    stability: None,
                    power_plan_guid: None,
                    else_enabled: false,
                    else_power_plan_guid: None,
                },
                ByCpuLoadRule {
                    enabled: true,
                    name: "High CPU Active".to_owned(),
                    comparison: CpuUsageComparison::AtOrAbove,
                    threshold_percent: CpuLoadPercent(50),
                    upper_threshold_percent: None,
                    duration_seconds: 10,
                    stability: None,
                    power_plan_guid: None,
                    else_enabled: false,
                    else_power_plan_guid: None,
                },
            ],
        }
    }
}

impl Default for EfficiencyModeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            visible_window_detection_enabled: false,
            foreground_efficiency_mode: false,
            visible_window_efficiency_mode: false,
            background_efficiency_mode: true,
            custom_rules: Vec::new(),
        }
    }
}

const fn default_io_priority_foreground() -> ProcessIoPrioritySetting {
    ProcessIoPrioritySetting::Normal
}

const fn default_io_priority_background() -> ProcessIoPrioritySetting {
    ProcessIoPrioritySetting::VeryLow
}

const fn default_process_priority_foreground() -> ProcessPrioritySetting {
    ProcessPrioritySetting::Default
}

const fn default_process_priority_background() -> ProcessPrioritySetting {
    ProcessPrioritySetting::BelowNormal
}

const fn default_thread_priority_foreground() -> ProcessThreadPrioritySetting {
    ProcessThreadPrioritySetting::Default
}

const fn default_thread_priority_background() -> ProcessThreadPrioritySetting {
    ProcessThreadPrioritySetting::BelowNormal
}

const fn default_dynamic_priority_boost_foreground() -> ProcessDynamicPriorityBoostSetting {
    ProcessDynamicPriorityBoostSetting::Default
}

const fn default_dynamic_priority_boost_background() -> ProcessDynamicPriorityBoostSetting {
    ProcessDynamicPriorityBoostSetting::Disabled
}

const fn default_gpu_priority_foreground() -> ProcessGpuPrioritySetting {
    ProcessGpuPrioritySetting::AboveNormal
}

const fn default_gpu_priority_background() -> ProcessGpuPrioritySetting {
    ProcessGpuPrioritySetting::BelowNormal
}

const fn default_memory_priority_foreground() -> ProcessMemoryPrioritySetting {
    ProcessMemoryPrioritySetting::Default
}

const fn default_memory_priority_background() -> ProcessMemoryPrioritySetting {
    ProcessMemoryPrioritySetting::Low
}

fn default_io_priority_settings() -> IoPrioritySettings {
    IoPrioritySettings {
        child_protection: PriorityChildProtectionSettings::default(),
        enabled: false,
        foreground_detection_enabled: true,
        foreground_priority: ProcessIoPrioritySetting::Normal,
        visible_window_detection_enabled: true,
        visible_window_priority: ProcessIoPrioritySetting::VeryLow,
        background_priority: ProcessIoPrioritySetting::VeryLow,
        preserve_foreground_priority: true,
        preserve_visible_window_priority: true,
        preserve_background_priority: true,
        exclusions: Vec::new(),
    }
}

fn default_thread_priority_settings() -> ThreadPrioritySettings {
    ThreadPrioritySettings {
        child_protection: PriorityChildProtectionSettings::default(),
        enabled: true,
        foreground_detection_enabled: true,
        foreground_priority: ProcessThreadPrioritySetting::Default,
        visible_window_detection_enabled: true,
        visible_window_priority: ProcessThreadPrioritySetting::BelowNormal,
        background_priority: ProcessThreadPrioritySetting::BelowNormal,
        preserve_foreground_priority: true,
        preserve_visible_window_priority: true,
        preserve_background_priority: true,
        exclusions: Vec::new(),
    }
}

fn default_dynamic_priority_boost_settings() -> DynamicPriorityBoostSettings {
    DynamicPriorityBoostSettings {
        child_protection: PriorityChildProtectionSettings::default(),
        enabled: true,
        foreground_detection_enabled: true,
        foreground_boost: ProcessDynamicPriorityBoostSetting::Enabled,
        visible_window_detection_enabled: true,
        visible_window_boost: ProcessDynamicPriorityBoostSetting::Disabled,
        background_boost: ProcessDynamicPriorityBoostSetting::Disabled,
        exclusions: Vec::new(),
    }
}

fn default_gpu_priority_settings() -> GpuPrioritySettings {
    GpuPrioritySettings {
        child_protection: PriorityChildProtectionSettings::default(),
        enabled: true,
        foreground_detection_enabled: true,
        foreground_priority: ProcessGpuPrioritySetting::Default,
        visible_window_detection_enabled: true,
        visible_window_priority: ProcessGpuPrioritySetting::BelowNormal,
        background_priority: ProcessGpuPrioritySetting::BelowNormal,
        preserve_foreground_priority: true,
        preserve_visible_window_priority: true,
        preserve_background_priority: true,
        exclusions: Vec::new(),
    }
}

const fn default_cpu_limiter_allowed_cpu_time_percent() -> u8 {
    50
}

const fn default_cpu_limiter_focus_allowed_cpu_time_percent() -> u8 {
    100
}

const fn default_memory_trim_system_memory_load_threshold_percent() -> u8 {
    80
}

const fn default_memory_trim_process_working_set_threshold_mb() -> u64 {
    256
}

const fn default_memory_trim_process_idle_seconds() -> u64 {
    300
}

const fn default_timer_resolution_100ns() -> u32 {
    10_000
}

const fn default_temporary_thaw_interval_seconds() -> u64 {
    900
}

const fn default_temporary_thaw_duration_seconds() -> u64 {
    20
}

const fn default_network_wake_duration_seconds() -> u64 {
    30
}

const fn default_audio_wake_duration_seconds() -> u64 {
    10
}

const fn default_rule_network_download_threshold_bytes() -> u64 {
    1
}

impl NetworkThresholdUnit {
    pub const ALL: [Self; 4] = [
        Self::Bytes,
        Self::Kilobytes,
        Self::Megabytes,
        Self::Gigabytes,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bytes => "B",
            Self::Kilobytes => "KB",
            Self::Megabytes => "MB",
            Self::Gigabytes => "GB",
        }
    }

    const fn threshold_scale(self) -> u64 {
        match self {
            Self::Bytes => 1,
            Self::Kilobytes => 1_000,
            Self::Megabytes => 1_000_000,
            Self::Gigabytes => 1_000_000_000,
        }
    }

    pub(crate) fn format_threshold(self, bytes: u64) -> String {
        let scale = self.threshold_scale();
        let whole = bytes / scale;
        let fraction = bytes % scale;
        if fraction == 0 {
            return whole.to_string();
        }
        let width = scale.ilog10() as usize;
        let fraction = format!("{fraction:0width$}");
        format!("{whole}.{}", fraction.trim_end_matches('0'))
    }

    pub(crate) fn parse_threshold(self, value: &str) -> Option<u64> {
        let negative = value.starts_with('-');
        let value = value.strip_prefix(['+', '-']).unwrap_or(value);
        let (mantissa, exponent) = match value.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, threshold_exponent(exponent)?),
            None => (value, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = whole.bytes().chain(fraction.bytes());
        let len = whole.len() + fraction.len();
        if len == 0 || !digits.clone().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let leading_zeros = digits.clone().take_while(|&digit| digit == b'0').count();
        if leading_zeros == len {
            return Some(0);
        }
        if negative {
            return None;
        }

        // Shift by the unit's decimal scale, then round any fractional byte up.
        let point = (whole.len() as i64 - leading_zeros as i64)
            .saturating_add(exponent)
            .saturating_add(i64::from(self.threshold_scale().ilog10()));
        if point <= 0 {
            return Some(1);
        }
        if point > 19 {
            return None;
        }

        let mut digits = digits.skip(leading_zeros);
        let bytes = digits
            .by_ref()
            .chain(std::iter::repeat(b'0'))
            .take(point as usize)
            .try_fold(0_i64, |bytes, digit| {
                bytes.checked_mul(10)?.checked_add(i64::from(digit - b'0'))
            })?;
        bytes
            .checked_add(i64::from(digits.any(|digit| digit != b'0')))
            .map(|bytes| bytes as u64)
    }
}

fn threshold_exponent(value: &str) -> Option<i64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    Some(value.parse().unwrap_or_else(|_| {
        if value.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        }
    }))
}

impl Default for AppSuspensionSettings {
    fn default() -> Self {
        let window_policy = AppSuspensionWindowPolicy::default();
        Self {
            enabled: false,
            background_delay_seconds: 300,
            suspend_visible_window_apps: window_policy.suspend_visible_window_apps,
            suspend_background_apps: window_policy.suspend_background_apps,
            temporary_thaw_enabled: false,
            temporary_thaw_interval_seconds: default_temporary_thaw_interval_seconds(),
            temporary_thaw_duration_seconds: default_temporary_thaw_duration_seconds(),
            network_wake_enabled: false,
            network_wake_duration_seconds: default_network_wake_duration_seconds(),
            audio_wake_enabled: false,
            audio_wake_duration_seconds: default_audio_wake_duration_seconds(),
            suspendable_apps: Vec::new(),
        }
    }
}

impl Default for CpuLimiterSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            focus_allowed_cpu_time_percent: default_cpu_limiter_focus_allowed_cpu_time_percent(),
            visible_window_allowed_cpu_time_percent: default_cpu_limiter_allowed_cpu_time_percent(),
            background_allowed_cpu_time_percent: default_cpu_limiter_allowed_cpu_time_percent(),
            rules: Vec::new(),
        }
    }
}

const fn default_restraint_trigger_time_ms() -> u64 {
    1_000
}

const fn default_restraint_idle_timeout_seconds() -> u64 {
    DEFAULT_ADAPTIVE_RESTRAINT_IDLE_TIMEOUT_SECONDS
}

pub(crate) const fn default_processors_to_remove() -> u8 {
    1
}

impl Default for AdaptiveEngineProcessSettings {
    fn default() -> Self {
        Self {
            process_priority_enabled: default_true(),
            process_priority_foreground_detection_enabled: true,
            process_priority_visible_window_detection_enabled: true,
            process_priority_preserve_foreground: false,
            process_priority_preserve_visible_window: false,
            process_priority_preserve_background: false,
            background_efficiency_enabled: default_true(),
            focus_process_background_efficiency_override_enabled: default_true(),
            visible_window_background_efficiency_override_enabled: default_true(),
            focus_process_background_efficiency_mode: false,
            visible_window_background_efficiency_mode: false,
            background_efficiency_mode: default_true(),
            focus_process_priority: ProcessPrioritySetting::AboveNormal,
            background_priority: ProcessPrioritySetting::BelowNormal,
            visible_window_priority: ProcessPrioritySetting::Normal,
            io_priority: default_io_priority_settings(),
            thread_priority: default_thread_priority_settings(),
            dynamic_priority_boost: default_dynamic_priority_boost_settings(),
            gpu_priority: default_gpu_priority_settings(),
            memory_priority_enabled: false,
            memory_priority_foreground_detection_enabled: true,
            memory_priority_visible_window_detection_enabled: true,
            memory_priority_preserve_foreground: true,
            memory_priority_preserve_visible_window: true,
            memory_priority_preserve_background: true,
            focus_process_memory_priority: ProcessMemoryPrioritySetting::Default,
            visible_window_memory_priority: ProcessMemoryPrioritySetting::Default,
            background_memory_priority: ProcessMemoryPrioritySetting::Low,
            cpu_pressure_restraint_enabled: false,
            limit_background_processors_enabled: false,
            limit_background_processors_during_restraint: false,
            dynamic_resource_zones_enabled: false,
            dynamic_resource_zone_settings: DynamicResourceZoneSettings::default(),
            cpu_allocation_method: CpuAllocationMethod::CpuSetsSoft,
            preserve_custom_affinity: false,
            restore_child_affinity: false,
            restore_affinity_before_managed_restart: false,
            processors_to_remove: default_processors_to_remove(),
            background_processor_selection: BackgroundProcessorSelection::LeastUsed,
            processor_limit_percent: 75,
            specific_processors: CpuSelection::default(),
            pressure_source: AdaptivePressureSource::default(),
            exclude_service_hosts: false,
            foreground_or_system_cpu_threshold_percent: 75,
            foreground_cpu_threshold_percent: None,
            background_app_cpu_threshold_percent: 30,
            cpu_recovery_threshold_percent: 10,
            reaction_time_ms: 1_000,
            restraint_trigger_time_ms: default_restraint_trigger_time_ms(),
            pause_restraint_when_idle: false,
            restraint_idle_timeout_seconds: default_restraint_idle_timeout_seconds(),
            restraint_priority: AdaptiveRestraintPriority::default(),
            restraint_io_priority: AdaptiveRestraintIoPriority::default(),
            restraint_energy_efficient_scheduling: false,
            protect_focused_app: true,
            protect_focused_children: true,
            protect_non_normal_priority: true,
            minimum_restraint_time_ms: 3_000,
            maximum_restraint_time_ms: 0,
            cpu_recovery_time_seconds: 6,
            maximum_restrained_apps: 4,
            custom_rules: Vec::new(),
        }
    }
}

impl Default for IoPrioritySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_priority: default_io_priority_foreground(),
            visible_window_detection_enabled: false,
            visible_window_priority: default_io_priority_background(),
            background_priority: default_io_priority_background(),
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: Vec::new(),
        }
    }
}

impl Default for ProcessPrioritySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_priority: default_process_priority_foreground(),
            visible_window_detection_enabled: false,
            visible_window_priority: default_process_priority_background(),
            background_priority: default_process_priority_background(),
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: Vec::new(),
        }
    }
}

impl Default for ThreadPrioritySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_priority: default_thread_priority_foreground(),
            visible_window_detection_enabled: false,
            visible_window_priority: default_thread_priority_background(),
            background_priority: default_thread_priority_background(),
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: Vec::new(),
        }
    }
}

impl Default for DynamicPriorityBoostSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_boost: default_dynamic_priority_boost_foreground(),
            visible_window_detection_enabled: false,
            visible_window_boost: default_dynamic_priority_boost_background(),
            background_boost: default_dynamic_priority_boost_background(),
            exclusions: Vec::new(),
        }
    }
}

impl Default for GpuPrioritySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_priority: default_gpu_priority_foreground(),
            visible_window_detection_enabled: false,
            visible_window_priority: default_gpu_priority_background(),
            background_priority: default_gpu_priority_background(),
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: Vec::new(),
        }
    }
}

impl Default for MemoryPrioritySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            child_protection: PriorityChildProtectionSettings::default(),
            foreground_detection_enabled: default_true(),
            foreground_priority: default_memory_priority_foreground(),
            visible_window_detection_enabled: false,
            visible_window_priority: default_memory_priority_background(),
            background_priority: default_memory_priority_background(),
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: Vec::new(),
        }
    }
}

impl Default for TimerResolutionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            desired_100ns: default_timer_resolution_100ns(),
            rules: Vec::new(),
        }
    }
}

impl Default for MemoryTrimSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            exclude_foreground: true,
            exclude_visible_windows: false,
            system_memory_load_threshold_percent:
                default_memory_trim_system_memory_load_threshold_percent(),
            process_working_set_threshold_mb: default_memory_trim_process_working_set_threshold_mb(
            ),
            process_idle_seconds: default_memory_trim_process_idle_seconds(),
            exclusions: Vec::new(),
        }
    }
}

impl IoPrioritySettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessIoPrioritySetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.io_priority_override(foreground, visible_window)
        })
    }
}

impl ProcessPrioritySettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessPrioritySetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.process_priority_override(foreground, visible_window)
        })
    }
}

impl ThreadPrioritySettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessThreadPrioritySetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.thread_priority_override(foreground, visible_window)
        })
    }
}

impl DynamicPriorityBoostSettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessDynamicPriorityBoostSetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.dynamic_priority_boost_override(foreground, visible_window)
        })
    }
}

impl GpuPrioritySettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessGpuPrioritySetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.gpu_priority_override(foreground, visible_window)
        })
    }
}

impl MemoryPrioritySettings {
    pub fn override_for(
        &self,
        process_name: &str,
        foreground: bool,
        visible_window: bool,
    ) -> Option<Option<ProcessMemoryPrioritySetting>> {
        process_custom_rule_override(&self.exclusions, process_name, |rule| {
            rule.memory_priority_override(foreground, visible_window)
        })
    }
}

fn process_exclusion_rule_matches(rule: &ProcessExclusionRule, process_name: &str) -> bool {
    rule.enabled && rule.selector.matches_path(Path::new(process_name))
}

fn process_custom_rule_override<T>(
    rules: &[ProcessExclusionRule],
    process_name: &str,
    value: impl Fn(&ProcessExclusionRule) -> T,
) -> Option<Option<T>>
where
    T: Copy + Default + PartialEq,
{
    rules
        .iter()
        .filter(|rule| process_exclusion_rule_matches(rule, process_name))
        .min_by_key(|rule| rule.selector.specificity())
        .map(|rule| {
            let value = value(rule);
            (value != T::default()).then_some(value)
        })
}

impl TimerResolutionSettings {
    pub fn desired_resolution_for_foreground(
        &self,
        process_name: &str,
        guard: &ProcessGuardSettings,
    ) -> Option<(&str, u32)> {
        if guard.excludes(process_name) || !Path::new(process_name).is_absolute() {
            return None;
        }
        self.rules
            .iter()
            .filter(|rule| rule.enabled && rule.selector.matches_path(Path::new(process_name)))
            .min_by_key(|rule| rule.selector.specificity())
            .map(|rule| (rule.selector.value(), rule.desired_100ns))
    }
}

impl MemoryTrimSettings {
    pub fn exclusion_enabled_for(&self, process_name: &str) -> bool {
        self.exclusions
            .iter()
            .any(|rule| rule.enabled && rule.selector.matches_path(Path::new(process_name)))
    }
}

impl AppSuspensionSettings {
    pub(crate) fn window_policy(&self) -> AppSuspensionWindowPolicy {
        AppSuspensionWindowPolicy {
            suspend_visible_window_apps: self.suspend_visible_window_apps,
            suspend_background_apps: self.suspend_background_apps,
        }
    }

    pub(crate) fn window_policy_for(&self, path: &str) -> AppSuspensionWindowPolicy {
        self.matching_suspendable_app(path)
            .and_then(|rule| rule.window_policy)
            .unwrap_or_else(|| self.window_policy())
    }

    pub(crate) fn matching_suspendable_app(&self, path: &str) -> Option<&AppSuspensionRule> {
        self.suspendable_apps
            .iter()
            // A disabled exact path is also used by the runtime to exclude an app after failures.
            .filter(|rule| {
                (rule.enabled || rule.selector.exact_path().is_some())
                    && rule.selector.matches_path(Path::new(path))
            })
            .min_by_key(|rule| rule.selector.specificity())
            .filter(|rule| rule.enabled)
    }

    pub fn suspendable_app_enabled_for(&self, path: &str) -> bool {
        self.matching_suspendable_app(path).is_some()
    }

    pub fn network_wake_enabled_for(&self, path: &str) -> bool {
        self.network_wake_enabled
            && self
                .matching_suspendable_app(path)
                .is_some_and(|rule| rule.network_wake_enabled)
    }

    pub fn audio_wake_enabled_for(&self, path: &str) -> bool {
        self.audio_wake_enabled
            && self
                .matching_suspendable_app(path)
                .is_some_and(|rule| rule.audio_wake_enabled)
    }

    pub fn network_wake_thresholds_for(&self, path: &str) -> Option<(u64, u64)> {
        self.network_wake_enabled.then_some(())?;
        let rule = self
            .matching_suspendable_app(path)
            .filter(|rule| rule.network_wake_enabled)?;
        Some((
            rule.network_download_threshold_bytes,
            rule.network_upload_threshold_bytes,
        ))
    }
}

impl EfficiencyModeSettings {
    pub fn custom_rule_applies_efficiency_mode(&self, rule: &EfficiencyModeRule) -> bool {
        rule.background_efficiency_mode
            .resolve(self.background_efficiency_mode)
            || self.foreground_detection_enabled
                && rule
                    .focus_efficiency_mode
                    .resolve(self.foreground_efficiency_mode)
            || self.visible_window_detection_enabled
                && rule
                    .visible_window_efficiency_mode
                    .resolve(self.visible_window_efficiency_mode)
    }

    pub fn custom_rule_for(&self, process_name: &str) -> Option<&EfficiencyModeRule> {
        self.custom_rules
            .iter()
            .filter(|rule| rule.enabled && rule.selector.matches_path(Path::new(process_name)))
            .min_by_key(|rule| rule.selector.specificity())
    }
}

impl CpuAllocationSettings {
    pub fn contains_rule_for(&self, process_name: &str) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.selector.matches_path(Path::new(process_name)))
    }
}

impl AdaptiveEngineProcessSettings {
    pub(crate) fn active_foreground_cpu_threshold(&self) -> Option<u8> {
        if self
            .pressure_source
            .supports_separate_foreground_threshold()
        {
            self.foreground_cpu_threshold_percent
        } else {
            None
        }
    }

    /// Returns the effective system and foreground thresholds, in that order.
    pub(crate) fn pressure_thresholds(&self) -> (u8, u8) {
        let shared = self.foreground_or_system_cpu_threshold_percent.min(100);
        let foreground = self
            .active_foreground_cpu_threshold()
            .unwrap_or(shared)
            .min(100);
        (shared, foreground)
    }

    pub(crate) const fn placement_only_restraint_enabled(&self) -> bool {
        self.cpu_pressure_restraint_enabled && self.restraint_priority.is_placement_only()
    }

    pub(crate) const fn background_processor_limit_scoped(&self) -> bool {
        self.limit_background_processors_during_restraint
            || self.restraint_priority.is_placement_only()
    }

    pub(crate) const fn background_processor_limit_enabled(&self) -> bool {
        if self.restraint_priority.is_placement_only() {
            self.placement_only_restraint_enabled()
        } else {
            self.limit_background_processors_enabled
                && (!self.background_processor_limit_scoped()
                    || self.cpu_pressure_restraint_enabled)
        }
    }

    pub(crate) const fn has_enabled_policies(&self) -> bool {
        self.cpu_pressure_restraint_enabled
            || self.background_processor_limit_enabled()
            || self.dynamic_resource_zones_enabled
    }

    pub(crate) fn copy_cpu_behaviour_from(&mut self, tuning: &Self) {
        self.cpu_pressure_restraint_enabled = tuning.cpu_pressure_restraint_enabled;
        self.limit_background_processors_enabled = tuning.limit_background_processors_enabled;
        self.limit_background_processors_during_restraint =
            tuning.limit_background_processors_during_restraint;
        self.dynamic_resource_zones_enabled = tuning.dynamic_resource_zones_enabled;
        self.dynamic_resource_zone_settings = tuning.dynamic_resource_zone_settings.clone();
        self.cpu_allocation_method = tuning.cpu_allocation_method;
        self.preserve_custom_affinity = tuning.preserve_custom_affinity;
        self.restore_child_affinity = tuning.restore_child_affinity;
        self.restore_affinity_before_managed_restart =
            tuning.restore_affinity_before_managed_restart;
        self.processors_to_remove = tuning.processors_to_remove;
        self.background_processor_selection = tuning.background_processor_selection;
        self.processor_limit_percent = tuning.processor_limit_percent;
        self.specific_processors = tuning.specific_processors.clone();
        self.pressure_source = tuning.pressure_source;
        self.exclude_service_hosts = tuning.exclude_service_hosts;
        self.foreground_or_system_cpu_threshold_percent =
            tuning.foreground_or_system_cpu_threshold_percent;
        self.foreground_cpu_threshold_percent = tuning.foreground_cpu_threshold_percent;
        self.background_app_cpu_threshold_percent = tuning.background_app_cpu_threshold_percent;
        self.cpu_recovery_threshold_percent = tuning.cpu_recovery_threshold_percent;
        self.reaction_time_ms = tuning.reaction_time_ms;
        self.restraint_trigger_time_ms = tuning.restraint_trigger_time_ms;
        self.pause_restraint_when_idle = tuning.pause_restraint_when_idle;
        self.restraint_idle_timeout_seconds = tuning.restraint_idle_timeout_seconds;
        self.restraint_priority = tuning.restraint_priority;
        self.restraint_io_priority = tuning.restraint_io_priority;
        self.restraint_energy_efficient_scheduling = tuning.restraint_energy_efficient_scheduling;
        self.protect_focused_app = tuning.protect_focused_app;
        self.protect_focused_children = tuning.protect_focused_children;
        self.protect_non_normal_priority = tuning.protect_non_normal_priority;
        self.minimum_restraint_time_ms = tuning.minimum_restraint_time_ms;
        self.maximum_restraint_time_ms = tuning.maximum_restraint_time_ms;
        self.cpu_recovery_time_seconds = tuning.cpu_recovery_time_seconds;
        self.maximum_restrained_apps = tuning.maximum_restrained_apps;
    }

    pub(crate) fn excludes_executable_name(&self, name: &str) -> bool {
        self.custom_rules
            .iter()
            .any(|rule| rule.enabled && rule.selector.matches_name(name))
    }

    pub(crate) fn excludes_executable_path(&self, path: &str) -> bool {
        self.custom_rules.iter().any(|rule| {
            rule.enabled
                && rule.selector.exact_path().is_some()
                && rule.selector.matches_path(Path::new(path))
        })
    }
}

impl InputDetectionSettings {
    pub const fn any_enabled(&self) -> bool {
        self.keyboard || self.mouse || self.controller
    }
}

impl WeekdaySetting {
    pub const fn all() -> [Self; 7] {
        [
            Self::Mon,
            Self::Tue,
            Self::Wed,
            Self::Thu,
            Self::Fri,
            Self::Sat,
            Self::Sun,
        ]
    }

    pub const fn from_weekday(day: Weekday) -> Self {
        match day {
            Weekday::Monday => Self::Mon,
            Weekday::Tuesday => Self::Tue,
            Weekday::Wednesday => Self::Wed,
            Weekday::Thursday => Self::Thu,
            Weekday::Friday => Self::Fri,
            Weekday::Saturday => Self::Sat,
            Weekday::Sunday => Self::Sun,
        }
    }
}

impl ByCpuLoadRule {
    pub fn automatic_stability(&self) -> Option<ByCpuLoadStability> {
        const RELEASE_MARGIN_PERCENT: u8 = 5;

        // Preserve an attainable release boundary when entry excludes an endpoint.
        let widen_down = |threshold: CpuLoadPercent| {
            let entry = threshold.get();
            CpuLoadPercent(
                entry
                    .saturating_sub(RELEASE_MARGIN_PERCENT)
                    .max(entry.min(1)),
            )
        };
        let widen_up = |threshold: CpuLoadPercent| {
            let entry = threshold.get();
            let last = CpuLoadPercent::MAX.get();
            CpuLoadPercent((entry + RELEASE_MARGIN_PERCENT).min(entry.max(last - 1)))
        };
        let entry = self.threshold_percent;
        let (exit_threshold_percent, exit_upper_threshold_percent) = match self.comparison {
            CpuUsageComparison::AtOrAbove => (widen_down(entry), None),
            CpuUsageComparison::AtOrBelow => (widen_up(entry), None),
            CpuUsageComparison::Between => (
                widen_down(entry),
                Some(widen_up(
                    self.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX),
                )),
            ),
            CpuUsageComparison::Else => return None,
        };
        Some(ByCpuLoadStability {
            exit_threshold_percent,
            exit_upper_threshold_percent,
            minimum_hold_seconds: 0,
        })
    }

    pub fn effective_stability(&self) -> Option<ByCpuLoadStability> {
        if self.is_else() {
            return None;
        }
        self.stability
            .clone()
            .or_else(|| self.automatic_stability())
    }

    pub fn matches_usage(&self, cpu_usage_percent: f32) -> bool {
        let threshold = f32::from(self.threshold_percent.get());
        match self.comparison {
            CpuUsageComparison::AtOrAbove => cpu_usage_percent >= threshold,
            CpuUsageComparison::AtOrBelow => cpu_usage_percent <= threshold,
            CpuUsageComparison::Between => {
                let upper = f32::from(
                    self.upper_threshold_percent
                        .unwrap_or(CpuLoadPercent::MAX)
                        .get(),
                );
                cpu_usage_percent >= threshold && cpu_usage_percent <= upper
            }
            CpuUsageComparison::Else => false,
        }
    }

    pub const fn is_else(&self) -> bool {
        matches!(self.comparison, CpuUsageComparison::Else)
    }
}

#[cfg(test)]
mod tests;
