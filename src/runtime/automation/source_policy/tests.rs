use super::*;
use crate::{
    config::{CpuAllocationRule, CpuLimiterRule, ProcessRuleMode, TimerResolutionRule},
    cpu_topology::test_selection,
    runtime::automation::{
        active_power_source_settings, power_plan_checks_required, timer_resolution_required,
    },
};

fn observe(
    configured: &Settings,
    plugged_in: Option<bool>,
    watcher_active: bool,
    owns_timer_request: bool,
) -> (SourcePolicy, bool) {
    let settings = active_power_source_settings(configured, plugged_in);
    let source = SourcePolicy::new(configured, settings, plugged_in, watcher_active);
    let timer_resolution_active = (!source.timer_resolution_waits_for_source
        && feature_refresh_required(settings, timer_resolution_required(settings)))
        || owns_timer_request;
    let ordinary_checks_required =
        source.power_plan_waits_for_source || power_plan_checks_required(settings);
    let priority = PriorityPlan::new(
        configured,
        settings,
        plugged_in,
        watcher_active,
        false,
        false,
    );
    let recheck = source.recheck_required(
        configured,
        &priority,
        timer_resolution_active,
        ordinary_checks_required,
    );
    (source, recheck)
}

#[test]
fn explicit_allocation_waits_for_unknown_source_and_recovers_a_missed_event() {
    let mut settings = Settings::default();
    settings.cpu_sets_soft.enabled = true;
    settings.cpu_sets_soft.rules.push(CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\editor.exe".into(),
        focus_selection: test_selection(1),
        visible_window_selection: test_selection(1),
        background_selection: test_selection(1),
    });
    settings.battery_profile_mut().cpu_sets_soft.enabled = false;

    let (unknown, recheck) = observe(&settings, None, true, false);
    let wait = unknown.cpu_allocation_wait.unwrap();
    assert!(wait.soft && !wait.hard);
    assert!(!unknown.cpu_sets_soft_active && !unknown.processor_affinity_hard_active);
    assert!(recheck);

    let (plugged_in, recheck) = observe(&settings, Some(true), false, false);
    assert!(plugged_in.cpu_allocation_wait.is_none());
    assert!(plugged_in.cpu_sets_soft_active);
    assert!(!recheck);

    let (battery, recheck) = observe(&settings, Some(false), true, false);
    assert!(!battery.cpu_sets_soft_active);
    assert!(!recheck);
    assert!(observe(&settings, Some(false), false, false).1);

    settings.battery_profile_mut().cpu_sets_soft.enabled = true;
    let (same_policy, recheck) = observe(&settings, None, false, false);
    assert!(same_policy.cpu_allocation_wait.is_none());
    assert!(same_policy.cpu_sets_soft_active);
    assert!(!recheck);
}

#[test]
fn cpu_limiter_waits_for_unknown_source_with_different_limits() {
    let mut settings = Settings::default();
    let battery = settings.battery_profile_mut();
    battery.cpu_limiter.enabled = true;
    battery.cpu_limiter.rules.push(CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".into(),
        focus_mode: ProcessRuleMode::Disabled,
        visible_window_mode: ProcessRuleMode::Disabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 100,
        visible_window_allowed_cpu_time_percent: 100,
        background_allowed_cpu_time_percent: 25,
        affinity_limit: None,
    });

    let (unknown, _) = observe(&settings, None, true, false);
    assert!(unknown.cpu_limiter_waits_for_source);
    assert!(!unknown.cpu_limiter_active);
    let (battery, _) = observe(&settings, Some(false), true, false);
    assert!(!battery.cpu_limiter_waits_for_source);
    assert!(battery.cpu_limiter_active);
    assert!(!observe(&settings, Some(true), true, false).1);
    assert!(observe(&settings, Some(true), false, false).1);
}

#[test]
fn owned_timer_request_avoids_redundant_fallback_but_cannot_resolve_unknown_source() {
    let mut settings = Settings::default();
    let battery = settings.battery_profile_mut();
    battery.timer_resolution.enabled = true;
    battery.timer_resolution.rules.push(TimerResolutionRule {
        enabled: true,
        selector: r"C:\Apps\editor.exe".into(),
        desired_100ns: 10_000,
    });

    let (unknown, recheck) = observe(&settings, None, true, true);
    assert!(unknown.timer_resolution_waits_for_source);
    assert!(recheck);
    assert!(!observe(&settings, Some(true), true, false).1);
    assert!(observe(&settings, Some(true), false, false).1);
    assert!(!observe(&settings, Some(true), false, true).1);
    assert!(!observe(&settings, Some(false), false, false).1);
}

#[test]
fn adaptive_engine_uses_the_selected_profile_and_rechecks_after_watcher_loss() {
    let mut settings = Settings::default();
    let battery = settings.battery_profile_mut();
    battery.adaptive_engine.enabled = true;
    battery
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;

    let (unknown, _) = observe(&settings, None, true, false);
    assert!(unknown.adaptive_engine_process_waits_for_source);
    assert!(!unknown.adaptive_engine_process_active);
    let (battery, _) = observe(&settings, Some(false), true, false);
    assert!(!battery.adaptive_engine_process_waits_for_source);
    assert!(battery.adaptive_engine_process_active);
    assert!(!observe(&settings, Some(true), true, false).1);
    assert!(observe(&settings, Some(true), false, false).1);
}

#[test]
fn ordinary_plan_schedule_replaces_power_source_fallback_when_active() {
    let mut settings = Settings::default();
    let battery = settings.battery_profile_mut();
    battery.by_activity.enabled = true;
    battery.by_activity.power_plans.power_save_guid = Some("idle-plan".into());

    let (unknown, recheck) = observe(&settings, None, false, false);
    assert!(unknown.power_plan_waits_for_source);
    assert!(!recheck);
    let (plugged_in, recheck) = observe(&settings, Some(true), false, false);
    assert!(!plugged_in.power_plan_waits_for_source);
    assert!(recheck);
    assert!(!observe(&settings, Some(false), false, false).1);
}
