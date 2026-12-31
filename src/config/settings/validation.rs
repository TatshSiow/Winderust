use super::{
    AdaptiveEngineProcessSettings, Settings, TimerResolutionSettings,
    ADAPTIVE_AFFINITY_REMOVAL_MAX, ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS,
    ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS, ADAPTIVE_RESTRAINT_MAX_TIME_MS,
    ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS, ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS,
    NESTED_BATTERY_PROFILE_ERROR,
};
use crate::config::{
    is_valid_executable_name, ExecutableIdentity, ExecutableSelector, ExecutableValidation,
    ShortcutAssignmentError,
};
use std::collections::HashSet;

impl Settings {
    pub(crate) fn validate(&self, identity: &impl ExecutableValidation) -> Result<(), String> {
        self.validate_power_source_profiles()?;
        self.process_priority_at_launch.validate(identity)?;
        self.validate_resource_thresholds()?;
        self.validate_keep_running(identity)?;
        self.validate_instance_limits(identity)?;
        self.validate_instance_balancing(identity)?;
        self.validate_dynamic_resource_zones()?;
        self.validate_by_cpu_load_rules()?;
        self.app_suspension.validate()?;
        self.memory_trim.validate()?;
        self.sleep_prevention.validate()?;
        for profile in self.profiles() {
            if profile.by_activity.idle_timeout_seconds == 0 {
                return Err(rust_i18n::t!("by_activity.zero_idle_timeout").into_owned());
            }
            profile.timer_resolution.validate()?;
            let processor_power = &profile.adaptive_engine;
            if processor_power.restraint_core_parking_min > 100
                || processor_power.restraint_core_parking_min_class1 > 100
            {
                return Err(rust_i18n::t!(
                    "adaptive_processor_power.restraint_core_parking_min_invalid"
                )
                .into_owned());
            }
            profile.adaptive_engine_process.validate_cpu_behaviour()?;
            profile.validate_adaptive_game_profiles(identity)?;
            for preset in &profile.adaptive_engine_presets {
                preset
                    .adaptive_engine_process
                    .validate_cpu_behaviour()
                    .map_err(|error| format!("Preset '{}': {error}", preset.name))?;
            }
            if profile
                .general
                .show_winderust_shortcut
                .is_some_and(|shortcut| {
                    shortcut.conflicts_with_search(&profile.general.search_shortcut.primary)
                })
            {
                return Err(
                    rust_i18n::t!("settings.show_winderust_shortcut_search_conflict").into_owned(),
                );
            }
            profile
                .general
                .validate_shortcuts()
                .map_err(ShortcutAssignmentError::localized)?;
            let mut preset_names = HashSet::new();
            for preset in &profile.adaptive_processor_power_presets {
                preset.validate()?;
                if !preset_names.insert(preset.name.trim().to_ascii_lowercase()) {
                    return Err(format!(
                        "Adaptive Processor Power preset name '{}' is already in use.",
                        preset.name
                    ));
                }
            }
            let limiter = &profile.cpu_limiter;
            if [
                limiter.focus_allowed_cpu_time_percent,
                limiter.visible_window_allowed_cpu_time_percent,
                limiter.background_allowed_cpu_time_percent,
            ]
            .into_iter()
            .any(|value| !(1..=100).contains(&value))
                || limiter
                    .rules
                    .iter()
                    .any(|rule| rule.affinity_limit.is_none() && !rule.has_valid_allowed_cpu_time())
            {
                return Err(rust_i18n::t!("cpu_limiter.invalid_limit").into_owned());
            }
            for rule in &limiter.rules {
                if let Some(limit) = &rule.affinity_limit {
                    if !rule.selector.is_configured() {
                        return Err(
                            "CPU Limiter affinity rules require a valid executable target.".into(),
                        );
                    }
                    if !limit.is_valid() {
                        return Err(format!(
                            "CPU Limiter affinity rule '{}' requires a trigger of 1–100%, a duration of 1–600 seconds, and at least one processor in group 0.",
                            rule.selector.value()
                        ));
                    }
                }
            }
            let focus = profile
                .by_focus
                .rules
                .iter()
                .map(|rule| ("By Focus", &rule.selector));
            let running = profile
                .by_running_app
                .rules
                .iter()
                .map(|rule| ("By Running App", &rule.selector));
            for (mode, selector) in focus.chain(running) {
                if let ExecutableSelector::ExactName { executable_name } = selector {
                    if !is_valid_executable_name(executable_name) {
                        return Err(format!("{mode} requires an exact executable filename."));
                    }
                }
            }
        }
        Ok(())
    }

    fn profiles(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(self.on_battery.as_deref())
    }

    pub fn validate_power_source_profiles(&self) -> Result<(), String> {
        if self
            .on_battery
            .as_deref()
            .is_some_and(|profile| profile.on_battery.is_some())
        {
            return Err(NESTED_BATTERY_PROFILE_ERROR.into());
        }
        Ok(())
    }

    pub fn validate_by_cpu_load_rules(&self) -> Result<(), String> {
        for profile in self.profiles() {
            for rule in &profile.by_cpu_load.rules {
                rule.validate()
                    .map_err(|error| format!("By CPU Load rule '{}': {error}", rule.name))?;
            }
        }
        Ok(())
    }

    pub fn validate_resource_thresholds(&self) -> Result<(), String> {
        self.resource_thresholds.validate()
    }

    pub(crate) fn validate_keep_running(
        &self,
        identity: &impl ExecutableIdentity,
    ) -> Result<(), String> {
        self.keep_running.validate(identity)
    }

    pub(crate) fn validate_instance_limits(
        &self,
        identity: &impl ExecutableValidation,
    ) -> Result<(), String> {
        self.instance_limits.validate(identity)
    }

    pub(crate) fn validate_instance_balancing(
        &self,
        identity: &impl ExecutableValidation,
    ) -> Result<(), String> {
        for profile in self.profiles() {
            profile.instance_balancing.validate(identity)?;
        }
        Ok(())
    }

    pub fn validate_dynamic_resource_zones(&self) -> Result<(), String> {
        for profile in self.profiles() {
            let process = &profile.adaptive_engine_process;
            process
                .dynamic_resource_zone_settings
                .validate(process.dynamic_resource_zones_enabled)?;
            for preset in &profile.adaptive_engine_presets {
                let process = &preset.adaptive_engine_process;
                process
                    .dynamic_resource_zone_settings
                    .validate(process.dynamic_resource_zones_enabled)
                    .map_err(|error| format!("Preset '{}': {error}", preset.name))?;
            }
        }
        Ok(())
    }
}

impl AdaptiveEngineProcessSettings {
    pub(crate) fn validate_cpu_behaviour(&self) -> Result<(), String> {
        if self
            .foreground_cpu_threshold_percent
            .is_some_and(|threshold| !(1..=100).contains(&threshold))
        {
            return Err(
                rust_i18n::t!("adaptive_engine_process.foreground_cpu_threshold_invalid")
                    .into_owned(),
            );
        }
        if !(ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS..=ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS)
            .contains(&self.restraint_trigger_time_ms)
        {
            return Err(format!(
                "CPU Pressure Restraint time above threshold must be between {ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS} and {ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS} milliseconds."
            ));
        }
        if !(ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS..=ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS)
            .contains(&self.restraint_idle_timeout_seconds)
        {
            return Err(format!(
                "CPU Pressure Restraint idle timeout must be between {ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS} and {ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS} seconds."
            ));
        }
        let minimum = self.minimum_restraint_time_ms;
        let maximum = self.maximum_restraint_time_ms;
        if maximum != 0 && !(minimum..=ADAPTIVE_RESTRAINT_MAX_TIME_MS).contains(&maximum) {
            return Err(
                rust_i18n::t!("adaptive_engine_process.maximum_restraint_time_invalid")
                    .into_owned(),
            );
        }
        if !(1..=ADAPTIVE_AFFINITY_REMOVAL_MAX).contains(&self.processors_to_remove) {
            return Err(
                rust_i18n::t!("adaptive_engine_process.processors_to_remove_invalid").into_owned(),
            );
        }
        if self.custom_rules.iter().any(|rule| {
            matches!(&rule.selector, ExecutableSelector::ExactName { executable_name }
                if !is_valid_executable_name(executable_name))
        }) {
            return Err(
                rust_i18n::t!("adaptive_engine_process.custom_rule_name_invalid").into_owned(),
            );
        }
        Ok(())
    }
}

impl TimerResolutionSettings {
    fn validate(&self) -> Result<(), String> {
        if self.desired_100ns == 0 || self.rules.iter().any(|rule| rule.desired_100ns == 0) {
            return Err(rust_i18n::t!("timer_resolution.invalid_request").into_owned());
        }
        Ok(())
    }
}
