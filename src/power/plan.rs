use std::time::Duration;

use serde::{Deserialize, Serialize};

pub(crate) const ADAPTIVE_PLAN_NAME: &str = "Winderust Adaptive";

pub const ADAPTIVE_POWER_DEESCALATION_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdaptivePowerDemand {
    pub focus_and_launch_profile_active: bool,
    pub total_cpu_percent: Option<f32>,
    pub peak_cpu_percent: Option<f32>,
    pub performance_peak_cpu_percent: Option<f32>,
    pub efficiency_peak_cpu_percent: Option<f32>,
    pub foreground_cpu_percent: Option<f32>,
    pub io_bytes_per_second: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AdaptivePowerProfile {
    Idle,
    Responsive,
    BackgroundPressure,
    FocusAndLaunch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerPlan {
    pub guid: String,
    pub name: String,
    pub active: bool,
    pub managed_adaptive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerPlanPersonality {
    PowerSaver,
    HighPerformance,
    Balanced,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectivePowerMode {
    Unknown,
    BatterySaver,
    BetterBattery,
    Balanced,
    HighPerformance,
    MaxPerformance,
    GameMode,
    MixedReality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessorPowerPreset {
    Performance,
    Balanced,
    Saver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessorBoostMode {
    Disabled,
    Enabled,
    Aggressive,
    EfficientEnabled,
    EfficientAggressive,
    AggressiveAtGuaranteed,
    EfficientAggressiveAtGuaranteed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessorPowerValues<B = ProcessorBoostMode> {
    pub core_parking_min: u32,
    pub performance_min: u32,
    pub performance_max: u32,
    pub boost_policy: u32,
    pub boost_mode: B,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptivePowerBoostValues {
    pub ac_policy: u32,
    pub ac_mode: ProcessorBoostMode,
    pub battery_policy: u32,
    pub battery_mode: ProcessorBoostMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessorPowerSourceValues {
    pub ac: ProcessorPowerValues,
    pub battery: ProcessorPowerValues,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum ProcessorSchedulingPolicy {
    AllProcessors = 0,
    PerformanceProcessors = 1,
    PreferPerformanceProcessors = 2,
    EfficiencyProcessors = 3,
    PreferEfficiencyProcessors = 4,
    Automatic = 5,
}

impl ProcessorSchedulingPolicy {
    pub const ALL: [Self; 6] = [
        Self::AllProcessors,
        Self::PerformanceProcessors,
        Self::PreferPerformanceProcessors,
        Self::EfficiencyProcessors,
        Self::PreferEfficiencyProcessors,
        Self::Automatic,
    ];

    pub const fn power_value(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerSettingReadback<T> {
    Known(T),
    Missing,
    Unknown(u32),
    Unreadable,
}

impl<T> PowerSettingReadback<T> {
    pub(crate) fn from_optional_read(
        read: Result<Option<u32>, String>,
        decode: impl FnOnce(u32) -> Option<T>,
    ) -> Self {
        match read {
            Ok(Some(value)) => decode(value).map_or(Self::Unknown(value), Self::Known),
            Ok(None) => Self::Missing,
            Err(_) => Self::Unreadable,
        }
    }

    pub(crate) fn known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Missing | Self::Unknown(_) | Self::Unreadable => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct EnergyPerformancePreference(u8);

impl TryFrom<u32> for EnergyPerformancePreference {
    type Error = &'static str;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        if value <= 100 {
            Ok(Self(value as u8))
        } else {
            Err("Energy performance preference must be between 0 and 100")
        }
    }
}

impl From<EnergyPerformancePreference> for u32 {
    fn from(value: EnergyPerformancePreference) -> Self {
        u32::from(value.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedPowerPlanTuningValues<B = ProcessorBoostMode> {
    #[serde(flatten)]
    pub processor: ProcessorPowerValues<B>,
    // Optional settings omitted from a preset leave the selected plan values alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_performance_preference: Option<EnergyPerformancePreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduling_policy: Option<ProcessorSchedulingPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_scheduling_policy: Option<ProcessorSchedulingPolicy>,
}

impl<B> From<ProcessorPowerValues<B>> for AdvancedPowerPlanTuningValues<B> {
    fn from(processor: ProcessorPowerValues<B>) -> Self {
        Self {
            processor,
            energy_performance_preference: None,
            scheduling_policy: None,
            short_scheduling_policy: None,
        }
    }
}

impl AdvancedPowerPlanTuningValues {
    pub fn for_preset(preset: ProcessorPowerPreset) -> Self {
        ProcessorPowerValues::for_preset(preset).into()
    }
}

impl<B> AdvancedPowerPlanTuningValues<B> {
    pub fn normalized(self) -> Self {
        Self {
            processor: self.processor.normalized(),
            ..self
        }
    }

    pub(crate) fn with_boost_mode<C>(self, mode: C) -> AdvancedPowerPlanTuningValues<C> {
        AdvancedPowerPlanTuningValues {
            processor: self.processor.with_boost_mode(mode),
            energy_performance_preference: self.energy_performance_preference,
            scheduling_policy: self.scheduling_policy,
            short_scheduling_policy: self.short_scheduling_policy,
        }
    }
}

pub(crate) type EditableTuningValues = AdvancedPowerPlanTuningValues<Option<ProcessorBoostMode>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdvancedPowerPlanTuningSourceValues {
    pub ac: EditableTuningValues,
    pub battery: EditableTuningValues,
}

impl From<ProcessorPowerSourceValues> for AdvancedPowerPlanTuningSourceValues {
    fn from(ProcessorPowerSourceValues { ac, battery }: ProcessorPowerSourceValues) -> Self {
        Self {
            ac: ac.with_boost_mode(Some(ac.boost_mode)).into(),
            battery: battery.with_boost_mode(Some(battery.boost_mode)).into(),
        }
    }
}

impl AdvancedPowerPlanTuningSourceValues {
    #[cfg(test)]
    pub fn same(values: AdvancedPowerPlanTuningValues) -> Self {
        let values = values.with_boost_mode(Some(values.processor.boost_mode));
        Self {
            ac: values,
            battery: values,
        }
    }

    pub fn normalized(self) -> Self {
        Self {
            ac: self.ac.normalized(),
            battery: self.battery.normalized(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdvancedPowerPlanTuningSourceReadback {
    pub processor: ProcessorPowerValues<PowerSettingReadback<ProcessorBoostMode>>,
    pub energy_performance_preference: PowerSettingReadback<EnergyPerformancePreference>,
    pub scheduling_policy: PowerSettingReadback<ProcessorSchedulingPolicy>,
    pub short_scheduling_policy: PowerSettingReadback<ProcessorSchedulingPolicy>,
}

impl AdvancedPowerPlanTuningSourceReadback {
    pub(crate) fn writable(self) -> EditableTuningValues {
        let processor = self.processor;
        AdvancedPowerPlanTuningValues {
            processor: processor.with_boost_mode(processor.boost_mode.known()),
            energy_performance_preference: self.energy_performance_preference.known(),
            scheduling_policy: self.scheduling_policy.known(),
            short_scheduling_policy: self.short_scheduling_policy.known(),
        }
    }

    fn with_requested(self, requested: EditableTuningValues) -> Self {
        Self {
            processor: requested.processor.with_boost_mode(
                requested
                    .processor
                    .boost_mode
                    .map_or(self.processor.boost_mode, PowerSettingReadback::Known),
            ),
            energy_performance_preference: requested.energy_performance_preference.map_or(
                self.energy_performance_preference,
                PowerSettingReadback::Known,
            ),
            scheduling_policy: requested
                .scheduling_policy
                .map_or(self.scheduling_policy, PowerSettingReadback::Known),
            short_scheduling_policy: requested
                .short_scheduling_policy
                .map_or(self.short_scheduling_policy, PowerSettingReadback::Known),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdvancedPowerPlanTuningReadback {
    pub ac: AdvancedPowerPlanTuningSourceReadback,
    pub battery: AdvancedPowerPlanTuningSourceReadback,
}

impl AdvancedPowerPlanTuningReadback {
    pub(crate) fn writable(self) -> AdvancedPowerPlanTuningSourceValues {
        AdvancedPowerPlanTuningSourceValues {
            ac: self.ac.writable(),
            battery: self.battery.writable(),
        }
    }

    pub(crate) fn with_requested(self, requested: AdvancedPowerPlanTuningSourceValues) -> Self {
        Self {
            ac: self.ac.with_requested(requested.ac),
            battery: self.battery.with_requested(requested.battery),
        }
    }
}

#[cfg(test)]
impl From<AdvancedPowerPlanTuningSourceValues> for AdvancedPowerPlanTuningReadback {
    fn from(values: AdvancedPowerPlanTuningSourceValues) -> Self {
        let make_readback = |values: EditableTuningValues| AdvancedPowerPlanTuningSourceReadback {
            processor: values.processor.with_boost_mode(
                values
                    .processor
                    .boost_mode
                    .map_or(PowerSettingReadback::Missing, PowerSettingReadback::Known),
            ),
            energy_performance_preference: values
                .energy_performance_preference
                .map_or(PowerSettingReadback::Missing, PowerSettingReadback::Known),
            scheduling_policy: values
                .scheduling_policy
                .map_or(PowerSettingReadback::Missing, PowerSettingReadback::Known),
            short_scheduling_policy: values
                .short_scheduling_policy
                .map_or(PowerSettingReadback::Missing, PowerSettingReadback::Known),
        };
        Self {
            ac: make_readback(values.ac),
            battery: make_readback(values.battery),
        }
    }
}

impl<B> ProcessorPowerValues<B> {
    pub(crate) fn with_boost_mode<C>(self, mode: C) -> ProcessorPowerValues<C> {
        ProcessorPowerValues {
            core_parking_min: self.core_parking_min,
            performance_min: self.performance_min,
            performance_max: self.performance_max,
            boost_policy: self.boost_policy,
            boost_mode: mode,
        }
    }

    pub fn normalized(self) -> Self {
        let performance_min = self.performance_min.min(100);
        Self {
            core_parking_min: self.core_parking_min.min(100),
            performance_min,
            performance_max: self.performance_max.min(100).max(performance_min),
            boost_policy: self.boost_policy.min(100),
            boost_mode: self.boost_mode,
        }
    }
}

impl ProcessorPowerValues {
    pub const fn for_preset(preset: ProcessorPowerPreset) -> Self {
        match preset {
            ProcessorPowerPreset::Performance => Self {
                core_parking_min: 100,
                performance_min: 100,
                performance_max: 100,
                boost_policy: 100,
                boost_mode: ProcessorBoostMode::Aggressive,
            },
            ProcessorPowerPreset::Balanced => Self {
                core_parking_min: 50,
                performance_min: 5,
                performance_max: 100,
                boost_policy: 60,
                boost_mode: ProcessorBoostMode::Enabled,
            },
            ProcessorPowerPreset::Saver => Self {
                core_parking_min: 0,
                performance_min: 5,
                performance_max: 60,
                boost_policy: 0,
                boost_mode: ProcessorBoostMode::Disabled,
            },
        }
    }
}

impl AdaptivePowerBoostValues {
    pub const BACKGROUND_PRESSURE: Self = Self {
        ac_policy: 80,
        ac_mode: ProcessorBoostMode::EfficientAggressive,
        battery_policy: 60,
        battery_mode: ProcessorBoostMode::EfficientEnabled,
    };
    pub const FOCUS_AND_LAUNCH: Self = Self {
        ac_policy: 100,
        ac_mode: ProcessorBoostMode::Aggressive,
        battery_policy: 80,
        battery_mode: ProcessorBoostMode::EfficientAggressive,
    };

    pub fn normalized(self) -> Self {
        Self {
            ac_policy: self.ac_policy.min(100),
            battery_policy: self.battery_policy.min(100),
            ..self
        }
    }
}

impl ProcessorBoostMode {
    pub const ALL: [Self; 7] = [
        Self::Disabled,
        Self::Enabled,
        Self::Aggressive,
        Self::EfficientEnabled,
        Self::EfficientAggressive,
        Self::AggressiveAtGuaranteed,
        Self::EfficientAggressiveAtGuaranteed,
    ];

    pub(crate) fn from_power_value(value: u32) -> Option<Self> {
        Self::ALL.get(value as usize).copied()
    }

    pub const fn power_value(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Enabled => 1,
            Self::Aggressive => 2,
            Self::EfficientEnabled => 3,
            Self::EfficientAggressive => 4,
            Self::AggressiveAtGuaranteed => 5,
            Self::EfficientAggressiveAtGuaranteed => 6,
        }
    }
}

impl ProcessorPowerSourceValues {
    pub const fn new(ac: ProcessorPowerValues, battery: ProcessorPowerValues) -> Self {
        Self { ac, battery }
    }

    pub const fn same(values: ProcessorPowerValues) -> Self {
        Self {
            ac: values,
            battery: values,
        }
    }

    pub fn normalized(self) -> Self {
        Self {
            ac: self.ac.normalized(),
            battery: self.battery.normalized(),
        }
    }
}

impl AdaptivePowerProfile {
    pub fn for_demand(demand: AdaptivePowerDemand) -> Self {
        if demand.focus_and_launch_profile_active
            || demand
                .foreground_cpu_percent
                .is_some_and(|usage| usage >= 25.0)
        {
            Self::FocusAndLaunch
        } else if demand.total_cpu_percent.is_some_and(|usage| usage >= 75.0)
            && demand.foreground_cpu_percent.is_some()
        {
            Self::BackgroundPressure
        } else if demand.total_cpu_percent.is_some_and(|usage| usage >= 85.0)
            || demand.peak_cpu_percent.is_some_and(|usage| usage >= 85.0)
            || demand
                .performance_peak_cpu_percent
                .is_some_and(|usage| usage >= 85.0)
        {
            Self::FocusAndLaunch
        } else if demand.total_cpu_percent.is_some_and(|usage| usage >= 55.0)
            || demand.peak_cpu_percent.is_some_and(|usage| usage >= 55.0)
            || demand
                .performance_peak_cpu_percent
                .is_some_and(|usage| usage >= 55.0)
            || demand
                .efficiency_peak_cpu_percent
                .is_some_and(|usage| usage >= 85.0)
            || demand
                .foreground_cpu_percent
                .is_some_and(|usage| usage >= 8.0)
        {
            Self::BackgroundPressure
        } else if demand.total_cpu_percent.is_some_and(|usage| usage >= 20.0)
            || demand.peak_cpu_percent.is_some_and(|usage| usage >= 20.0)
            || demand
                .foreground_cpu_percent
                .is_some_and(|usage| usage >= 2.0)
            || demand
                .performance_peak_cpu_percent
                .is_some_and(|usage| usage >= 20.0)
            || demand
                .efficiency_peak_cpu_percent
                .is_some_and(|usage| usage >= 55.0)
            || demand
                .io_bytes_per_second
                .is_some_and(|throughput| throughput >= 8.0 * 1024.0 * 1024.0)
        {
            Self::Responsive
        } else {
            Self::Idle
        }
    }

    pub const fn power_values(self) -> ProcessorPowerSourceValues {
        match self {
            Self::Idle => ProcessorPowerSourceValues::new(
                ProcessorPowerValues {
                    core_parking_min: 0,
                    performance_min: 5,
                    performance_max: 55,
                    boost_policy: 0,
                    boost_mode: ProcessorBoostMode::Disabled,
                },
                ProcessorPowerValues {
                    core_parking_min: 0,
                    performance_min: 5,
                    performance_max: 45,
                    boost_policy: 0,
                    boost_mode: ProcessorBoostMode::Disabled,
                },
            ),
            Self::Responsive => ProcessorPowerSourceValues::new(
                ProcessorPowerValues {
                    core_parking_min: 25,
                    performance_min: 10,
                    performance_max: 85,
                    boost_policy: 45,
                    boost_mode: ProcessorBoostMode::EfficientEnabled,
                },
                ProcessorPowerValues {
                    core_parking_min: 10,
                    performance_min: 5,
                    performance_max: 70,
                    boost_policy: 30,
                    boost_mode: ProcessorBoostMode::EfficientEnabled,
                },
            ),
            Self::BackgroundPressure => ProcessorPowerSourceValues::new(
                ProcessorPowerValues {
                    core_parking_min: 60,
                    performance_min: 20,
                    performance_max: 100,
                    boost_policy: AdaptivePowerBoostValues::BACKGROUND_PRESSURE.ac_policy,
                    boost_mode: AdaptivePowerBoostValues::BACKGROUND_PRESSURE.ac_mode,
                },
                ProcessorPowerValues {
                    core_parking_min: 30,
                    performance_min: 10,
                    performance_max: 90,
                    boost_policy: AdaptivePowerBoostValues::BACKGROUND_PRESSURE.battery_policy,
                    boost_mode: AdaptivePowerBoostValues::BACKGROUND_PRESSURE.battery_mode,
                },
            ),
            Self::FocusAndLaunch => ProcessorPowerSourceValues::new(
                ProcessorPowerValues {
                    core_parking_min: 100,
                    performance_min: 35,
                    performance_max: 100,
                    boost_policy: AdaptivePowerBoostValues::FOCUS_AND_LAUNCH.ac_policy,
                    boost_mode: AdaptivePowerBoostValues::FOCUS_AND_LAUNCH.ac_mode,
                },
                ProcessorPowerValues {
                    core_parking_min: 60,
                    performance_min: 20,
                    performance_max: 100,
                    boost_policy: AdaptivePowerBoostValues::FOCUS_AND_LAUNCH.battery_policy,
                    boost_mode: AdaptivePowerBoostValues::FOCUS_AND_LAUNCH.battery_mode,
                },
            ),
        }
    }

    pub fn calibrated_power_values(
        self,
        baseline: ProcessorPowerValues,
        has_efficiency_cores: bool,
        background_pressure_profile: AdaptivePowerBoostValues,
        focus_and_launch_profile: AdaptivePowerBoostValues,
    ) -> ProcessorPowerSourceValues {
        let baseline = baseline.normalized();
        if self == Self::Idle {
            return ProcessorPowerSourceValues::same(baseline);
        }

        fn apply_floor(
            values: ProcessorPowerValues,
            baseline: ProcessorPowerValues,
        ) -> ProcessorPowerValues {
            ProcessorPowerValues {
                core_parking_min: values.core_parking_min.max(baseline.core_parking_min),
                performance_min: values.performance_min.max(baseline.performance_min),
                performance_max: values.performance_max.max(baseline.performance_max),
                boost_policy: values.boost_policy.max(baseline.boost_policy),
                boost_mode: values.boost_mode,
            }
            .normalized()
        }

        let mut values = self.power_values();
        let boost = match self {
            Self::BackgroundPressure => Some(background_pressure_profile.normalized()),
            Self::FocusAndLaunch => Some(focus_and_launch_profile.normalized()),
            Self::Idle | Self::Responsive => None,
        };
        if let Some(boost) = boost {
            values.ac.boost_policy = boost.ac_policy;
            values.ac.boost_mode = boost.ac_mode;
            values.battery.boost_policy = boost.battery_policy;
            values.battery.boost_mode = boost.battery_mode;
        }
        if has_efficiency_cores {
            match self {
                Self::Idle | Self::Responsive => {}
                Self::BackgroundPressure => {
                    values.ac.core_parking_min = 40;
                    values.ac.performance_min = 15;
                }
                Self::FocusAndLaunch => {
                    values.ac.core_parking_min = 50;
                    values.ac.performance_min = 20;
                    values.battery.core_parking_min = 40;
                    values.battery.performance_min = 15;
                }
            }
        }
        ProcessorPowerSourceValues::new(
            apply_floor(values.ac, baseline),
            apply_floor(values.battery, baseline),
        )
    }
}

pub fn adaptive_power_profile_transition(
    current: AdaptivePowerProfile,
    desired: AdaptivePowerProfile,
    time_in_current_profile: Duration,
) -> AdaptivePowerProfile {
    if desired > current
        || (desired < current && time_in_current_profile >= ADAPTIVE_POWER_DEESCALATION_DELAY)
    {
        desired
    } else {
        current
    }
}

impl PowerPlanPersonality {
    pub const fn from_power_value(value: u32) -> Self {
        match value {
            0 => Self::PowerSaver,
            1 => Self::HighPerformance,
            2 => Self::Balanced,
            _ => Self::Unknown,
        }
    }
}

impl EffectivePowerMode {
    pub const fn from_raw(value: i32) -> Self {
        match value {
            0 => Self::BatterySaver,
            1 => Self::BetterBattery,
            2 => Self::Balanced,
            3 => Self::HighPerformance,
            4 => Self::MaxPerformance,
            5 => Self::GameMode,
            6 => Self::MixedReality,
            _ => Self::Unknown,
        }
    }
}

#[cfg(test)]
mod adaptive_tests {
    use super::*;

    fn demand() -> AdaptivePowerDemand {
        AdaptivePowerDemand {
            focus_and_launch_profile_active: false,
            total_cpu_percent: Some(0.0),
            peak_cpu_percent: Some(0.0),
            performance_peak_cpu_percent: None,
            efficiency_peak_cpu_percent: None,
            foreground_cpu_percent: Some(0.0),
            io_bytes_per_second: Some(0.0),
        }
    }

    #[test]
    fn boost_modes_distinguish_known_and_unavailable_native_values() {
        let readback = |read| {
            PowerSettingReadback::from_optional_read(read, ProcessorBoostMode::from_power_value)
        };
        for mode in ProcessorBoostMode::ALL {
            assert_eq!(
                readback(Ok(Some(mode.power_value()))),
                PowerSettingReadback::Known(mode)
            );
        }
        for unknown in [7, 100, u32::MAX] {
            assert_eq!(
                readback(Ok(Some(unknown))),
                PowerSettingReadback::Unknown(unknown)
            );
        }
        assert_eq!(readback(Ok(None)), PowerSettingReadback::Missing);
        assert_eq!(
            readback(Err("access denied".into())),
            PowerSettingReadback::Unreadable
        );
    }

    #[test]
    fn scheduling_policy_values_and_presets_round_trip_without_changing_adaptive_tuning() {
        let processor = ProcessorPowerValues::for_preset(ProcessorPowerPreset::Balanced);
        let mut tuning = AdvancedPowerPlanTuningValues::from(processor);
        let saved = toml::to_string(&tuning).unwrap();
        assert!(!saved.contains("scheduling_policy"));
        assert!(!saved.contains("energy_performance_preference"));
        assert!(saved.contains("boost_mode = \"enabled\""));
        assert_eq!(
            toml::from_str::<AdvancedPowerPlanTuningValues>(&saved).unwrap(),
            tuning
        );
        let readback = |read| {
            PowerSettingReadback::from_optional_read(read, |value| {
                ProcessorSchedulingPolicy::ALL.get(value as usize).copied()
            })
        };
        for (index, policy) in ProcessorSchedulingPolicy::ALL.into_iter().enumerate() {
            assert_eq!(policy.power_value(), index as u32);
            assert_eq!(
                readback(Ok(Some(index as u32))),
                PowerSettingReadback::Known(policy)
            );
            tuning.scheduling_policy = Some(policy);
            tuning.short_scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
            let saved = toml::to_string(&tuning).unwrap();
            assert_eq!(
                toml::from_str::<AdvancedPowerPlanTuningValues>(&saved).unwrap(),
                tuning
            );
        }
        for unknown in [6, 100, u32::MAX] {
            assert_eq!(
                readback(Ok(Some(unknown))),
                PowerSettingReadback::Unknown(unknown)
            );
        }
        let automatic: AdvancedPowerPlanTuningSourceValues =
            ProcessorPowerSourceValues::same(processor).into();
        for source in [automatic.ac, automatic.battery] {
            assert_eq!(
                source.processor,
                processor.with_boost_mode(Some(processor.boost_mode))
            );
            assert_eq!(source.scheduling_policy, None);
            assert_eq!(source.short_scheduling_policy, None);
            assert_eq!(source.energy_performance_preference, None);
        }
    }

    #[test]
    fn advanced_power_preset_parses_only_valid_energy_preferences() {
        let mut preset = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        for value in [0, 100] {
            preset.energy_performance_preference = Some(value.try_into().unwrap());
            let saved = toml::to_string(&preset).unwrap();
            assert_eq!(
                toml::from_str::<AdvancedPowerPlanTuningValues>(&saved).unwrap(),
                preset
            );
        }
        let preset = toml::to_string(&preset).unwrap();
        let invalid = preset.replace(
            "energy_performance_preference = 100",
            "energy_performance_preference = 101",
        );
        assert!(toml::from_str::<AdvancedPowerPlanTuningValues>(&invalid).is_err());
    }

    #[test]
    fn io_cannot_change_a_profile_already_selected_by_cpu_demand() {
        for cpu in [2.0, 8.0, 25.0, 100.0] {
            let input = AdaptivePowerDemand {
                foreground_cpu_percent: Some(cpu),
                io_bytes_per_second: None,
                ..demand()
            };
            let selected = AdaptivePowerProfile::for_demand(input);
            assert_ne!(selected, AdaptivePowerProfile::Idle);
            for io in [0.0, 8.0 * 1024.0 * 1024.0, f64::MAX] {
                assert_eq!(
                    AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                        io_bytes_per_second: Some(io),
                        ..input
                    }),
                    selected
                );
            }
        }
    }

    #[test]
    fn adaptive_demand_selects_cpu_foreground_io_and_focus_and_launch_profiles() {
        assert_eq!(
            AdaptivePowerProfile::for_demand(demand()),
            AdaptivePowerProfile::Idle
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                io_bytes_per_second: Some(16.0 * 1024.0 * 1024.0),
                ..demand()
            }),
            AdaptivePowerProfile::Responsive
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                io_bytes_per_second: Some(256.0 * 1024.0 * 1024.0),
                ..demand()
            }),
            AdaptivePowerProfile::Responsive
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                foreground_cpu_percent: Some(9.0),
                ..demand()
            }),
            AdaptivePowerProfile::BackgroundPressure
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                peak_cpu_percent: Some(90.0),
                ..demand()
            }),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                total_cpu_percent: Some(95.0),
                peak_cpu_percent: Some(100.0),
                foreground_cpu_percent: Some(5.0),
                ..demand()
            }),
            AdaptivePowerProfile::BackgroundPressure
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                total_cpu_percent: Some(95.0),
                foreground_cpu_percent: None,
                ..demand()
            }),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                foreground_cpu_percent: Some(25.0),
                ..demand()
            }),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                efficiency_peak_cpu_percent: Some(90.0),
                peak_cpu_percent: None,
                ..demand()
            }),
            AdaptivePowerProfile::BackgroundPressure
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                performance_peak_cpu_percent: Some(90.0),
                peak_cpu_percent: None,
                ..demand()
            }),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                focus_and_launch_profile_active: true,
                ..demand()
            }),
            AdaptivePowerProfile::FocusAndLaunch
        );
    }

    #[test]
    fn adaptive_profiles_scale_every_processor_control() {
        let idle = AdaptivePowerProfile::Idle.power_values().ac;
        let responsive = AdaptivePowerProfile::Responsive.power_values().ac;
        let background_pressure = AdaptivePowerProfile::BackgroundPressure.power_values().ac;
        let focus_and_launch = AdaptivePowerProfile::FocusAndLaunch.power_values().ac;

        assert!(idle.core_parking_min < responsive.core_parking_min);
        assert!(responsive.core_parking_min < background_pressure.core_parking_min);
        assert!(background_pressure.core_parking_min < focus_and_launch.core_parking_min);
        assert!(idle.performance_min < responsive.performance_min);
        assert!(responsive.performance_min < background_pressure.performance_min);
        assert!(background_pressure.performance_min < focus_and_launch.performance_min);
        assert!(idle.performance_max < responsive.performance_max);
        assert!(responsive.performance_max < background_pressure.performance_max);
        assert!(idle.boost_policy < responsive.boost_policy);
        assert!(responsive.boost_policy < background_pressure.boost_policy);
        assert!(background_pressure.boost_policy < focus_and_launch.boost_policy);
        assert_ne!(idle.boost_mode, responsive.boost_mode);
        assert_ne!(responsive.boost_mode, background_pressure.boost_mode);
        assert_ne!(background_pressure.boost_mode, focus_and_launch.boost_mode);
    }

    #[test]
    fn adaptive_profiles_preserve_the_configured_baseline() {
        let baseline = ProcessorPowerValues {
            core_parking_min: 30,
            performance_min: 15,
            performance_max: 95,
            boost_policy: 60,
            boost_mode: ProcessorBoostMode::EfficientEnabled,
        };

        assert_eq!(
            AdaptivePowerProfile::Idle.calibrated_power_values(
                baseline,
                false,
                AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
                AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
            ),
            ProcessorPowerSourceValues::same(baseline)
        );
        let focus_and_launch = AdaptivePowerProfile::FocusAndLaunch
            .calibrated_power_values(
                baseline,
                false,
                AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
                AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
            )
            .ac;
        assert_eq!(focus_and_launch.performance_max, 100);
        assert!(focus_and_launch.core_parking_min >= baseline.core_parking_min);
        assert!(focus_and_launch.performance_min >= baseline.performance_min);
        assert!(focus_and_launch.boost_policy >= baseline.boost_policy);
    }

    #[test]
    fn adaptive_profiles_preserve_hybrid_turbo_headroom() {
        let baseline = ProcessorPowerValues {
            core_parking_min: 0,
            performance_min: 5,
            performance_max: 45,
            boost_policy: 0,
            boost_mode: ProcessorBoostMode::Disabled,
        };
        let background_pressure = AdaptivePowerProfile::BackgroundPressure
            .calibrated_power_values(
                baseline,
                true,
                AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
                AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
            )
            .ac;
        let focus_and_launch = AdaptivePowerProfile::FocusAndLaunch
            .calibrated_power_values(
                baseline,
                true,
                AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
                AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
            )
            .ac;

        assert_eq!(
            (
                background_pressure.core_parking_min,
                background_pressure.performance_min
            ),
            (40, 15)
        );
        assert_eq!(
            (
                focus_and_launch.core_parking_min,
                focus_and_launch.performance_min
            ),
            (50, 20)
        );
        assert!(
            focus_and_launch.core_parking_min
                < AdaptivePowerProfile::FocusAndLaunch
                    .power_values()
                    .ac
                    .core_parking_min
        );
        assert_eq!(focus_and_launch.performance_max, 100);
        assert_eq!(focus_and_launch.boost_policy, 100);
        assert_eq!(focus_and_launch.boost_mode, ProcessorBoostMode::Aggressive);
    }

    #[test]
    fn adaptive_pressure_and_focus_boost_values_are_tunable() {
        let baseline = ProcessorPowerValues {
            core_parking_min: 0,
            performance_min: 5,
            performance_max: 45,
            boost_policy: 0,
            boost_mode: ProcessorBoostMode::Disabled,
        };
        let background = AdaptivePowerBoostValues {
            ac_policy: 72,
            ac_mode: ProcessorBoostMode::EfficientEnabled,
            battery_policy: 42,
            battery_mode: ProcessorBoostMode::Disabled,
        };
        let focus = AdaptivePowerBoostValues {
            ac_policy: 91,
            ac_mode: ProcessorBoostMode::AggressiveAtGuaranteed,
            battery_policy: 63,
            battery_mode: ProcessorBoostMode::EfficientAggressiveAtGuaranteed,
        };

        let background_pressure = AdaptivePowerProfile::BackgroundPressure
            .calibrated_power_values(baseline, false, background, focus);
        let focus_and_launch = AdaptivePowerProfile::FocusAndLaunch
            .calibrated_power_values(baseline, false, background, focus);

        assert_eq!(
            (
                background_pressure.ac.boost_policy,
                background_pressure.ac.boost_mode
            ),
            (72, ProcessorBoostMode::EfficientEnabled)
        );
        assert_eq!(
            (
                background_pressure.battery.boost_policy,
                background_pressure.battery.boost_mode
            ),
            (42, ProcessorBoostMode::Disabled)
        );
        assert_eq!(
            (
                focus_and_launch.ac.boost_policy,
                focus_and_launch.ac.boost_mode
            ),
            (91, ProcessorBoostMode::AggressiveAtGuaranteed)
        );
        assert_eq!(
            (
                focus_and_launch.battery.boost_policy,
                focus_and_launch.battery.boost_mode
            ),
            (63, ProcessorBoostMode::EfficientAggressiveAtGuaranteed)
        );
    }

    #[test]
    fn adaptive_profiles_rise_immediately_and_fall_after_hysteresis() {
        assert_eq!(
            adaptive_power_profile_transition(
                AdaptivePowerProfile::Idle,
                AdaptivePowerProfile::FocusAndLaunch,
                Duration::ZERO,
            ),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            adaptive_power_profile_transition(
                AdaptivePowerProfile::FocusAndLaunch,
                AdaptivePowerProfile::Idle,
                Duration::from_secs(4),
            ),
            AdaptivePowerProfile::FocusAndLaunch
        );
        assert_eq!(
            adaptive_power_profile_transition(
                AdaptivePowerProfile::FocusAndLaunch,
                AdaptivePowerProfile::Idle,
                ADAPTIVE_POWER_DEESCALATION_DELAY,
            ),
            AdaptivePowerProfile::Idle
        );
    }
}
