use crate::config::{AdaptiveEngineSettings, PowerSourceProfile};
use crate::power::{AdaptivePowerBoostValues, ProcessorBoostMode, ProcessorPowerValues};
use rust_i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltInPreset {
    PowerSave,
    Balanced,
    Performance,
}

impl BuiltInPreset {
    pub(crate) const ALL: [Self; 3] = [Self::PowerSave, Self::Balanced, Self::Performance];

    pub(crate) fn label(self) -> String {
        match self {
            Self::PowerSave => t!("adaptive_engine.preset_power_save"),
            Self::Balanced => t!("processor_power.balanced"),
            Self::Performance => t!("processor_power.performance"),
        }
        .to_string()
    }

    pub(crate) fn apply(self, settings: &mut AdaptiveEngineSettings, source: PowerSourceProfile) {
        settings.base_processor_policy = match self {
            Self::PowerSave => ProcessorPowerValues {
                core_parking_min: 0,
                performance_min: 5,
                performance_max: 45,
                boost_policy: 0,
                boost_mode: ProcessorBoostMode::Disabled,
            },
            Self::Balanced => ProcessorPowerValues {
                core_parking_min: 25,
                performance_min: 5,
                performance_max: match source {
                    PowerSourceProfile::PluggedIn => 100,
                    PowerSourceProfile::OnBattery => 95,
                },
                boost_policy: 60,
                boost_mode: ProcessorBoostMode::EfficientEnabled,
            },
            Self::Performance => ProcessorPowerValues {
                core_parking_min: 100,
                performance_min: 25,
                performance_max: 100,
                boost_policy: 85,
                boost_mode: ProcessorBoostMode::EfficientAggressive,
            },
        };
        settings.restraint_core_parking_min = 0;
        settings.restraint_core_parking_min_class1 = 0;
        for (profile, defaults) in [
            (
                &mut settings.background_pressure_profile,
                AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
            ),
            (
                &mut settings.focus_and_launch_profile,
                AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
            ),
        ] {
            match source {
                PowerSourceProfile::PluggedIn => {
                    profile.ac_policy = defaults.ac_policy;
                    profile.ac_mode = defaults.ac_mode;
                }
                PowerSourceProfile::OnBattery => {
                    profile.battery_policy = defaults.battery_policy;
                    profile.battery_mode = defaults.battery_mode;
                }
            }
        }
    }

    pub(crate) fn matches(
        self,
        settings: &AdaptiveEngineSettings,
        source: PowerSourceProfile,
    ) -> bool {
        let mut preset = settings.clone();
        self.apply(&mut preset, source);
        preset == *settings
    }
}
