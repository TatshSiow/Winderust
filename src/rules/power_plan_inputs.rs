//! Which observations ordinary Power Plan Control can use. Runtime owns acquisition and deadlines.
use crate::config::{PowerPlanSettings, Settings};
use crate::power::decision::DecisionState;

pub(crate) fn ordinary_power_plan_stop(
    settings: &Settings,
    plugged_in: Option<bool>,
) -> Option<(DecisionState, &'static str)> {
    if !settings.general.enabled {
        Some((DecisionState::Disabled, "Automation is disabled."))
    } else if settings.general.pause_power_plan_switching_while_plugged_in
        && plugged_in == Some(true)
    {
        Some((
            DecisionState::PausedWhilePluggedIn,
            "Power-plan switching is paused while plugged in.",
        ))
    } else {
        None
    }
}

pub(crate) fn power_plan_checks_required(settings: &Settings) -> bool {
    settings.general.enabled
        && (activity_power_plan_required(settings)
            || by_focus_required(settings)
            || by_time_rules_required(settings)
            || by_cpu_load_rules_required(settings)
            || by_running_app_required(settings))
}

pub(crate) fn ordinary_power_plan_waits_for_source(
    settings: &Settings,
    plugged_in: Option<bool>,
) -> bool {
    plugged_in.is_none() && ordinary_power_plan_policy_varies_by_source(settings)
}

pub(crate) fn ordinary_power_plan_policy_varies_by_source(settings: &Settings) -> bool {
    if !settings.general.enabled {
        return false;
    }

    let battery = settings.battery_profile();
    (settings.general.pause_power_plan_switching_while_plugged_in
        || settings.on_battery.as_deref().is_some_and(|battery| {
            settings.by_activity != battery.by_activity
                || settings.by_focus != battery.by_focus
                || settings.by_running_app != battery.by_running_app
                || settings.by_cpu_load != battery.by_cpu_load
                || settings.by_time != battery.by_time
        }))
        && (power_plan_checks_required(settings) || power_plan_checks_required(battery))
}

pub(crate) fn activity_power_plan_required(settings: &Settings) -> bool {
    settings.by_activity.enabled
        && (has_idle_plan(&settings.by_activity.power_plans)
            || (settings.by_activity.switch_to_performance_on_resume
                && settings.by_activity.input_detection.any_enabled()
                && has_active_plan(&settings.by_activity.power_plans)))
}

pub(crate) fn controller_activity_poll_required(settings: &Settings) -> bool {
    settings.general.enabled
        && settings.by_activity.enabled
        && settings.by_activity.input_detection.controller
        && (has_idle_plan(&settings.by_activity.power_plans)
            || (settings.by_activity.switch_to_performance_on_resume
                && has_active_plan(&settings.by_activity.power_plans)))
}

pub(crate) fn by_focus_required(settings: &Settings) -> bool {
    settings.by_focus.enabled
        && settings
            .by_focus
            .rules
            .iter()
            .any(|rule| rule.configured_plan().is_some())
}

pub(crate) fn by_time_rules_required(settings: &Settings) -> bool {
    settings.by_time.enabled
        && settings
            .by_time
            .rules
            .iter()
            .any(|rule| rule.configured_plan().is_some())
}

pub(crate) fn by_cpu_load_sample_required(settings: &Settings, plugged_in: Option<bool>) -> bool {
    ordinary_power_plan_stop(settings, plugged_in).is_none() && by_cpu_load_rules_required(settings)
}

pub(crate) fn by_cpu_load_rules_required(settings: &Settings) -> bool {
    settings.by_cpu_load.enabled
        && settings.by_cpu_load.rules.iter().any(|rule| {
            rule.enabled
                && (rule.power_plan_guid.is_some()
                    || (rule.else_enabled && rule.else_power_plan_guid.is_some()))
        })
}

// Acquisition also needs a usable selector. An unresolved configured rule can still hold a plan.
pub(crate) fn by_running_app_required(settings: &Settings) -> bool {
    settings.by_running_app.enabled
        && settings.by_running_app.rules.iter().any(|rule| {
            rule.configured_plan().is_some()
                && rule
                    .selector
                    .exact_path()
                    .is_none_or(|path| std::path::Path::new(path.trim()).is_absolute())
        })
}

pub(crate) fn has_idle_plan(power_plans: &PowerPlanSettings) -> bool {
    power_plans.power_save_guid.is_some()
}

fn has_active_plan(power_plans: &PowerPlanSettings) -> bool {
    power_plans.performance_guid.is_some()
}
