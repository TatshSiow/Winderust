use std::collections::BTreeSet;

use super::{efficiency_mode::EfficiencyModeManager, process_priority::ProcessPriorityManager};
use crate::{
    action_log::ActionLog,
    config::{
        EfficiencyModeRule, EfficiencyModeSettings, ProcessExclusionRule, ProcessGuardSettings,
        ProcessPrioritySetting, ProcessPrioritySettings, ProcessRuleMode,
    },
    control::{
        priority_efficiency::{
            current_process_priority, with_disposable_priority_process,
            with_guarded_efficiency_process, PowerThrottlingState, PriorityEfficiencyController,
        },
        process::ControlOwner,
    },
    foreground::{process_list::observe_policy_process_metadata, ProcessActionTarget, ProcessInfo},
    platform::windows::process_properties::priority_efficiency::PRIORITY_IDLE,
    runtime::observations::CycleObservations,
};

#[test]
#[ignore = "modifies and restores a disposable Windows process; run in explicit integration QA"]
fn priority_efficiency_live_apply_and_clean_release() -> Result<(), String> {
    with_disposable_priority_process(verify_live_process_priority_service_guard)
}

fn verify_live_process_priority_service_guard(
    controller: &mut PriorityEfficiencyController,
    target: &ProcessActionTarget,
    baseline: ProcessPrioritySetting,
) -> Result<(), String> {
    let mut observed = ProcessInfo {
        id: target.id,
        creation_time: None,
        parent_id: Some(std::process::id()),
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: target.name.clone(),
        image_path: None,
    };
    observe_policy_process_metadata(&mut observed, true);
    let priority = if baseline == ProcessPrioritySetting::Idle {
        ProcessPrioritySetting::BelowNormal
    } else {
        ProcessPrioritySetting::Idle
    };
    let mut settings = ProcessPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_priority: priority,
        preserve_background_priority: false,
        ..Default::default()
    };
    let mut manager = ProcessPriorityManager::default();
    let mut action_log = ActionLog::default();
    let mut reconcile = |settings: &ProcessPrioritySettings, service_ids| {
        let mut observations = CycleObservations::with_processes(vec![observed.clone()])
            .with_service_process_ids(service_ids);
        manager.update(
            controller,
            settings,
            &ProcessGuardSettings::default(),
            true,
            false,
            None,
            &mut observations,
            &mut action_log,
        )
    };
    let read_priority =
        || current_process_priority(target, false).map_err(|error| error.to_string());
    let service_ids = BTreeSet::from([target.id]);

    assert_eq!(
        reconcile(&settings, service_ids.clone()).adjusted_processes,
        0
    );
    assert_eq!(read_priority()?, baseline);

    assert_eq!(reconcile(&settings, BTreeSet::new()).adjusted_processes, 1);
    assert_eq!(read_priority()?, priority);
    assert_eq!(
        reconcile(&settings, service_ids.clone()).adjusted_processes,
        0
    );
    assert_eq!(read_priority()?, baseline);

    settings.exclusions.push(ProcessExclusionRule {
        selector: target.executable_path.to_string_lossy().into_owned().into(),
        process_background_priority: Some(priority),
        ..Default::default()
    });
    assert_eq!(
        reconcile(&settings, service_ids.clone()).adjusted_processes,
        1
    );
    assert_eq!(read_priority()?, priority);
    settings.exclusions.clear();
    assert_eq!(reconcile(&settings, service_ids).adjusted_processes, 0);
    assert_eq!(read_priority()?, baseline);
    assert_eq!(
        controller.policy_managed_process_count(ControlOwner::ProcessPriority),
        0
    );
    Ok(())
}

#[test]
#[ignore = "modifies and restores a disposable Windows process; run in explicit integration QA"]
fn native_guarded_efficiency_mode_applies_and_restores_an_owned_process() {
    with_guarded_efficiency_process(verify_guarded_efficiency);
}

fn verify_guarded_efficiency(
    observed: ProcessInfo,
    target: &ProcessActionTarget,
    baseline: (u32, PowerThrottlingState),
    read_state: &dyn Fn() -> (u32, PowerThrottlingState),
) {
    let name = observed.name.as_str();
    let path = target.executable_path.to_str().unwrap();

    let mut settings = EfficiencyModeSettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_efficiency_mode: true,
        custom_rules: vec![EfficiencyModeRule {
            enabled: true,
            selector: path.to_owned().into(),
            focus_efficiency_mode: ProcessRuleMode::Default,
            visible_window_efficiency_mode: ProcessRuleMode::Default,
            background_efficiency_mode: ProcessRuleMode::Enabled,
        }],
        ..Default::default()
    };
    let mut guard = ProcessGuardSettings::default();
    let mut manager = EfficiencyModeManager::default();
    let mut controller = PriorityEfficiencyController::default();
    let mut action_log = ActionLog::default();
    let mut update = |settings: &EfficiencyModeSettings, guard: &ProcessGuardSettings| {
        manager.update(
            &mut controller,
            settings,
            guard,
            true,
            false,
            None,
            &mut CycleObservations::with_processes(vec![observed.clone()]),
            &mut action_log,
        )
    };

    assert_eq!(update(&settings, &guard).throttled_processes, 0);
    assert_eq!(read_state(), baseline);

    guard.set_enabled(name, false);
    settings.custom_rules[0].background_efficiency_mode = ProcessRuleMode::Disabled;
    assert_eq!(update(&settings, &guard).throttled_processes, 0);
    assert_eq!(read_state(), baseline);

    settings.custom_rules[0].background_efficiency_mode = ProcessRuleMode::Default;
    let active = update(&settings, &guard);
    assert_eq!(active.throttled_processes, 1, "{active:?}");
    let (priority, power) = read_state();
    assert_eq!(priority, PRIORITY_IDLE);
    assert!(power.execution_speed_enabled());

    guard.set_enabled(name, true);
    let restored = update(&settings, &guard);
    assert_eq!(restored.throttled_processes, 0, "{restored:?}");
    assert_eq!(read_state(), baseline);

    guard.set_enabled(name, false);
    controller
        .apply_process_list_efficiency_mode(target, true, true, &guard)
        .unwrap();
    assert_eq!(read_state().0, PRIORITY_IDLE);
    guard.set_enabled(name, true);
    let release = controller.release_guarded_process_list(&guard);
    assert!(release.failures.is_empty(), "{release:?}");
    assert_eq!(read_state(), baseline);
}
