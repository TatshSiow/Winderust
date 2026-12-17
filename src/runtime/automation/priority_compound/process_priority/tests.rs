use super::*;
use crate::{
    config::{PriorityChildProtectionSettings, ProcessExclusionRule, ProcessPrioritySetting},
    foreground::ProcessInfo,
};

use crate::features::priority_control::process_priority::prepared_target;

#[test]
fn uncertain_handoff_and_direct_priority_checks_retry_without_auto_exclusion() {
    use crate::{
        config::MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
        control::priority_efficiency::EfficiencyVerificationFixture,
    };
    let attempts = usize::from(MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD) + 1;
    let mut fixture = EfficiencyVerificationFixture::new(7, attempts, false);
    let mut manager = ProcessPriorityManager::default();
    let mut log = ActionLog::default();
    for attempt in 0..=attempts + 1 {
        let mut target = prepared_target(7, r"C:\Apps\app7.exe");
        target.process_name = "app7.exe".into();
        target.creation_time = 1;
        // First consume a failed handoff without a second acquisition. Subsequent
        // eligible passes use the ordinary apply path against the same instance.
        let mut results = ProcessPriorityResults::default();
        if attempt == 0 {
            results.completed.insert(
                process_priority_target_key(&target),
                Err(ProcessControlError::IdentityUnavailable(
                    "unverified".into(),
                )),
            );
        }
        let status = manager.apply_plan(
            fixture.controller(),
            ProcessPriorityPlan::new(Selection::Ready {
                targets: vec![target],
                scanned_processes: 1,
            }),
            &ProcessGuardSettings::default(),
            true,
            &mut log,
            &mut results,
        );
        assert!(manager.failure_suppression.is_empty());
        assert!(status.auto_excluded_processes.is_empty());
        assert_eq!(status.skipped_processes, 0);
        if attempt <= attempts {
            assert_eq!(status.failed_processes, 1);
            assert_eq!(status.adjusted_processes, 0);
            fixture.assert_activity(attempt, 0);
        } else {
            assert_eq!(status.failed_processes, 0);
            assert_eq!(status.adjusted_processes, 1);
            assert!(status.last_error.is_none());
            fixture.assert_activity(attempt, 1);
        }
    }
}

#[test]
fn an_already_suppressed_path_cannot_replay_a_changed_shadow_on_release() {
    use crate::control::priority_efficiency::{
        BlockedHandoffFixture, EfficiencyModeClaim, PriorityClassValue,
    };
    let mut fixture = BlockedHandoffFixture::new();
    let controller = fixture.controller();
    let guard = ProcessGuardSettings::default();
    let path = r"C:\Apps\app7.exe";
    let mut target = prepared_target(7, path);
    target.process_name = "app7.exe".into();
    target.creation_time = 1;
    let mut old = priority_claim(&target, &guard);
    old.priority = PriorityClassValue::BelowNormal;
    controller
        .apply_efficiency_claim(
            EfficiencyModeClaim {
                target: old.target.clone(),
                owner: ControlOwner::EfficiencyMode,
                ignore_timer_resolution: false,
            },
            false,
        )
        .unwrap();
    assert_eq!(
        controller.apply_priority_claim(old, false),
        Ok(ProcessPropertyApplyOutcome::Shadowed)
    );
    let mut manager = ProcessPriorityManager::default();
    manager.failure_suppression.suppress_process_failure(path);
    let plan = ProcessPriorityPlan::new(Selection::Ready {
        targets: vec![target],
        scanned_processes: 1,
    });
    let mut results = ProcessPriorityResults::default();
    ProcessPriorityHandoff {
        manager: &manager,
        plan: &plan,
        results: &mut results,
    }
    .release_efficiency_mode(controller, &BTreeSet::new(), Some((&guard, false)));
    assert!(results.completed.is_empty());
    assert_eq!(results.deferred.len(), 1);
    let status = manager.apply_plan(
        controller,
        plan,
        &guard,
        false,
        &mut ActionLog::default(),
        &mut results,
    );
    assert_eq!(status.skipped_processes, 1);
    assert_eq!(status.adjusted_processes, 0);
    assert_eq!(results.release.unwrap().restored_processes, 1);
}

#[test]
fn completed_handoff_is_reported_even_if_subsequent_suppression_is_present() {
    let path = r"C:\Apps\test.exe";
    let target = prepared_target(8, path);
    let mut results = ProcessPriorityResults::default();
    results.completed.insert(
        process_priority_target_key(&target),
        Ok(ProcessPropertyApplyOutcome::Applied),
    );
    let mut manager = ProcessPriorityManager::default();
    manager.failure_suppression.suppress_process_failure(path);
    let mut action_log = ActionLog::new(8);
    let status = manager.apply_plan(
        &mut PriorityEfficiencyController::default(),
        ProcessPriorityPlan::new(Selection::Ready {
            targets: vec![target],
            scanned_processes: 1,
        }),
        &ProcessGuardSettings::default(),
        true,
        &mut action_log,
        &mut results,
    );
    assert_eq!(status.skipped_processes, 0);
    let entries = action_log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].feature, ActionLogFeature::ProcessPriority);
    assert_eq!(entries[0].result, ActionLogResult::Applied);
}

#[test]
fn guarded_access_denial_stays_visible_until_the_process_instance_changes() {
    let windows = std::env::var_os("SystemRoot").expect("Windows system directory");
    let path = PathBuf::from(windows).join("System32").join("audiodg.exe");
    let settings = ProcessPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        exclusions: vec![ProcessExclusionRule {
            selector: path.to_string_lossy().into_owned().into(),
            process_background_priority: Some(ProcessPrioritySetting::High),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut process_guard = ProcessGuardSettings::default();
    process_guard.set_enabled("audiodg.exe", false);
    let mut process = ProcessInfo {
        id: u32::MAX,
        name: "audiodg.exe".to_owned(),
        creation_time: Some(1),
        image_path: Some(path.clone()),
        is_critical: Some(false),
        can_set_information: false,
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
    };
    let mut manager = ProcessPriorityManager::default();
    let mut controller = PriorityEfficiencyController::default();
    let mut log = ActionLog::new(8);
    let original = ProcessTargetKey::new(process.id, 1, &path);
    manager
        .guarded_access_denials
        .insert(original.clone(), "Cached access denial".to_owned());
    let mut update = |process| {
        manager.update(
            &mut controller,
            &settings,
            &process_guard,
            true,
            true,
            None,
            &mut CycleObservations::with_processes(vec![process]),
            &mut log,
        )
    };
    let denied = update(process.clone());
    assert_eq!(denied.failed_processes, 1);
    assert_eq!(denied.last_error.as_deref(), Some("Cached access denial"));
    process.creation_time = Some(2);
    let replacement = update(process);
    assert_eq!(
        replacement.failed_processes + replacement.skipped_processes,
        1
    );
    assert_ne!(
        replacement.last_error.as_deref(),
        Some("Cached access denial")
    );
    assert!(!manager.guarded_access_denials.contains_key(&original));
}

#[test]
fn unverified_focus_pauses_only_focus_dependent_priority_policy() {
    let mut manager = ProcessPriorityManager::default();
    let mut controller = PriorityEfficiencyController::default();
    let mut log = ActionLog::new(8);
    let mut update = |settings: &ProcessPrioritySettings, processes| {
        let mut observations = CycleObservations::with_processes(processes);
        manager.update(
            &mut controller,
            settings,
            &ProcessGuardSettings::default(),
            true,
            true,
            Some(std::process::id()),
            &mut observations,
            &mut log,
        )
    };
    let mut settings = ProcessPrioritySettings {
        enabled: true,
        child_protection: PriorityChildProtectionSettings {
            focused_app_children: false,
            visible_window_app_children: false,
        },
        ..Default::default()
    };
    assert!(update(&settings, vec![]).observation_paused);

    settings.foreground_detection_enabled = false;
    settings.child_protection.focused_app_children = true;
    assert!(!update(&settings, vec![]).observation_paused);

    settings.foreground_detection_enabled = true;
    settings.background_priority = settings.foreground_priority;
    let path = r"C:\Apps\helper.exe";
    let helper = ProcessInfo {
        id: u32::MAX,
        creation_time: Some(1),
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: Some(false),
        can_set_information: true,
        name: "helper.exe".to_owned(),
        image_path: Some(path.into()),
    };
    assert!(update(&settings, vec![helper.clone()]).observation_paused);
    settings.child_protection.focused_app_children = false;
    assert!(!update(&settings, vec![helper.clone()]).observation_paused);

    settings.exclusions.push(ProcessExclusionRule {
        selector: path.to_owned().into(),
        process_foreground_priority: Some(ProcessPrioritySetting::AboveNormal),
        ..Default::default()
    });
    assert!(update(&settings, vec![helper]).observation_paused);
    assert!(log.entries().is_empty());
}

#[test]
fn child_protection_omits_background_rules_and_keeps_direct_window_policy() {
    // Nonexistent PIDs keep the fixture independent of live process metadata and control.
    let app_id = u32::MAX - 1;
    let child_id = u32::MAX;
    let app = ProcessInfo {
        id: app_id,
        creation_time: Some(1),
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: Some(false),
        can_set_information: false,
        name: "app.exe".to_owned(),
        image_path: Some(r"C:\Apps\app.exe".into()),
    };
    let child_path = r"C:\Apps\helper.exe";
    let child = ProcessInfo {
        id: child_id,
        creation_time: Some(2),
        parent_id: Some(app_id),
        can_set_information: true,
        name: "helper.exe".to_owned(),
        image_path: Some(child_path.into()),
        ..app.clone()
    };
    for (
        focus,
        window_owner,
        focused_app_children,
        visible_window_app_children,
        expected_attempts,
    ) in [
        (true, None, false, true, 1),
        (true, None, true, false, 0),
        (false, Some(app_id), true, false, 1),
        (false, Some(app_id), false, true, 0),
        (true, Some(child_id), true, true, 1),
    ] {
        let mut observations = CycleObservations::with_processes(vec![app.clone(), child.clone()])
            .with_visible_windows(window_owner.into_iter().collect());
        let settings = ProcessPrioritySettings {
            enabled: true,
            foreground_detection_enabled: focus,
            visible_window_detection_enabled: window_owner.is_some(),
            child_protection: PriorityChildProtectionSettings {
                focused_app_children,
                visible_window_app_children,
            },
            background_priority: ProcessPrioritySetting::Default,
            exclusions: vec![ProcessExclusionRule {
                selector: child_path.to_owned().into(),
                process_visible_window_priority: Some(ProcessPrioritySetting::Idle),
                process_background_priority: Some(ProcessPrioritySetting::Idle),
                ..Default::default()
            }],
            ..Default::default()
        };
        let status = ProcessPriorityManager::default().update(
            &mut PriorityEfficiencyController::default(),
            &settings,
            &ProcessGuardSettings::default(),
            true,
            true,
            focus.then_some(app_id),
            &mut observations,
            &mut ActionLog::new(8),
        );
        assert!(!status.observation_paused);
        assert_eq!(
            status.skipped_processes + status.failed_processes,
            expected_attempts
        );
    }
}

#[test]
fn repeated_failures_emit_one_process_priority_auto_exclusion_and_success_resets_it() {
    let mut manager = ProcessPriorityManager::default();
    let mut log = ActionLog::new(8);
    let mut auto_excluded = BTreeSet::new();
    let path = r"C:\Apps\app.exe";

    manager.failure_suppression.record_process_failure(path);
    manager
        .failure_suppression
        .record_process_failure(r"C:/Apps/app.exe");
    assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
    manager.failure_suppression.record_process_failure(path);
    assert!(manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
    assert!(manager.is_process_suppressed(
        43,
        "app.exe",
        r"C:/Apps/app.exe",
        &mut log,
        &mut auto_excluded,
    ));
    assert_eq!(auto_excluded, BTreeSet::from([path.to_owned()]));
    assert_eq!(log.entries().len(), 1);
    assert_eq!(log.entries()[0].feature, ActionLogFeature::ProcessPriority);

    manager.failure_suppression.clear_process_failure(path);
    auto_excluded.clear();
    assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
}
