use super::*;
use crate::control::suspension::process_is_suspendable;

fn inert_target(process_id: u32, name: &str, executable_path: &str) -> SuspensionTarget {
    SuspensionTarget::automatic(
        process_id,
        name.to_owned(),
        Path::new(executable_path).to_path_buf(),
        u64::from(process_id) + 1,
        Some(false),
    )
}

fn target_process(name: &str, executable_path: &str) -> TargetProcess {
    TargetProcess {
        process_name: name.to_owned(),
        executable_path: executable_path.to_owned(),
        creation_time: 1,
        is_service_account: Some(false),
        wake: WakePolicy::default(),
    }
}

fn suspension_rule(executable_path: &str) -> crate::config::AppSuspensionRule {
    crate::config::AppSuspensionRule {
        enabled: true,
        selector: executable_path.to_owned().into(),
        window_policy: None,
        network_wake_enabled: false,
        audio_wake_enabled: false,
        network_download_threshold_bytes: 0,
        network_download_threshold_unit: Default::default(),
        network_upload_threshold_bytes: 0,
        network_upload_threshold_unit: Default::default(),
    }
}

fn insert_inert(
    controller: &mut SuspensionController,
    process_id: u32,
    name: &str,
    executable_path: &str,
    frozen: bool,
) {
    controller.insert_inert(inert_target(process_id, name, executable_path), frozen);
}

#[test]
fn manual_freeze_result_reports_no_target_and_partial_failure() {
    let mut manager = AppSuspensionManager::default();
    let path = r"C:\Apps\chat.exe";
    manager
        .manual_freeze_outcomes
        .insert(path.to_owned(), ManualFreezeOutcome::default());

    assert!(manager
        .manual_freeze_result(path)
        .unwrap_err()
        .starts_with("No eligible running process matched"));

    manager.record_manual_freeze_result(path, Ok(()));
    assert!(manager.manual_freeze_result(path).is_ok());
    manager.record_manual_freeze_result(path, Err("commit failed".to_owned()));
    assert_eq!(
        manager.manual_freeze_result(path).unwrap_err(),
        "1 of 2 App Suspension actions failed: commit failed"
    );
}

#[test]
fn only_ready_automatic_targets_wait_for_their_unavailable_wake_detectors() {
    let waits = |state: SuspensionLifecycleState, failures: &ExecutionFailureTracker, id| {
        let policy = WakePolicy {
            network_thresholds: matches!(id, 7 | 9).then_some(NetworkActivityThresholds {
                bytes_in: 0,
                bytes_out: 0,
            }),
            audio_enabled: matches!(id, 8 | 9),
        };
        state.waits_for_wake_detection(&policy, failures)
    };
    let blocked = |failures: &ExecutionFailureTracker| {
        (7..=10)
            .filter(|&id| waits(SuspensionLifecycleState::ReadyToSuspend, failures, id))
            .collect::<Vec<_>>()
    };
    let mut failures = ExecutionFailureTracker::default();
    assert!(blocked(&failures).is_empty());

    failures.record_key_failure(NETWORK_DETECTION_FAILURE_KEY);
    assert_eq!(blocked(&failures), [7, 9]);
    failures.suppress_key_failure(AUDIO_DETECTION_FAILURE_KEY);
    assert_eq!(blocked(&failures), [7, 8, 9]);
    for state in [
        SuspensionLifecycleState::ManualFreeze,
        SuspensionLifecycleState::BackgroundGrace,
        SuspensionLifecycleState::IntentActive,
    ] {
        assert!(!waits(state, &failures, 9));
    }

    failures.clear_key_failure(NETWORK_DETECTION_FAILURE_KEY);
    assert_eq!(blocked(&failures), [8, 9]);
    failures.clear_key_failure(AUDIO_DETECTION_FAILURE_KEY);
    assert!(blocked(&failures).is_empty());
}

#[test]
fn disabled_update_prunes_a_reconciled_compensation_record() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    let path = r"C:\Apps\chat.exe";
    let target = inert_target(7, "chat.exe", path);
    controller.insert_inert_compensation_pending(target);
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: "chat.exe".to_owned(),
            executable_path: path.into(),
            creation_time: 8,
            suspended_since: now,
            manual: true,
        },
    );
    let mut observations = CycleObservations::default();

    let status = manager.update(
        &mut controller,
        &AppSuspensionSettings::default(),
        &Default::default(),
        true,
        false,
        None,
        &[],
        &mut observations,
        &mut log,
    );

    assert_eq!(status.suspended_processes, 0);
    assert!(manager.suspended.is_empty());
    assert!(!controller.contains_process(7));
    assert!(!manager.has_suspended_processes(&controller));
}

#[test]
fn sticky_unsupported_state_does_not_repeat_action_log_entries() {
    let mut manager = AppSuspensionManager {
        job_freeze_unsupported: true,
        ..Default::default()
    };
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\Apps\chat.exe";
    let settings = AppSuspensionSettings {
        enabled: true,
        suspendable_apps: vec![suspension_rule(path)],
        ..Default::default()
    };

    for _ in 0..2 {
        manager.update(
            &mut controller,
            &settings,
            &Default::default(),
            true,
            false,
            None,
            &[],
            &mut CycleObservations::default(),
            &mut log,
        );
    }

    assert!(log.entries().is_empty());
}

#[test]
fn disabling_automation_preserves_only_manual_suspensions() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    for (process_id, manual) in [(7, true), (8, false), (9, true)] {
        let name = if process_id == 9 {
            "audiodg.exe".to_owned()
        } else {
            format!("{process_id}.exe")
        };
        let path = format!("C:/Apps/{name}");
        insert_inert(&mut controller, process_id, &name, &path, true);
        manager.suspended.insert(
            process_id,
            SuspendedProcess {
                process_name: name,
                executable_path: path.into(),
                creation_time: u64::from(process_id) + 1,
                suspended_since: now,
                manual,
            },
        );
    }
    let mut observations = CycleObservations::default();

    let status = manager.update(
        &mut controller,
        &AppSuspensionSettings::default(),
        &Default::default(),
        false,
        false,
        None,
        &[],
        &mut observations,
        &mut log,
    );

    assert_eq!(status.suspended_process_instances, vec![(7, 8)]);
    assert!(manager.suspended.contains_key(&7));
    assert!(!manager.suspended.contains_key(&8));
    assert!(controller.contains_process(7));
    assert!(!controller.contains_process(8));
    assert!(!controller.contains_process(9));
}

#[test]
fn enabled_without_rules_preserves_only_manual_suspensions() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    for (process_id, manual) in [(7, true), (8, false)] {
        let name = format!("{process_id}.exe");
        let path = format!("C:/Apps/{process_id}.exe");
        insert_inert(&mut controller, process_id, &name, &path, true);
        manager.suspended.insert(
            process_id,
            SuspendedProcess {
                process_name: format!("{process_id}.exe"),
                executable_path: format!("C:/Apps/{process_id}.exe").into(),
                creation_time: u64::from(process_id) + 1,
                suspended_since: now,
                manual,
            },
        );
    }
    let settings = AppSuspensionSettings {
        enabled: true,
        ..Default::default()
    };
    let mut observations = CycleObservations::default();

    let status = manager.update(
        &mut controller,
        &settings,
        &Default::default(),
        true,
        false,
        None,
        &[],
        &mut observations,
        &mut log,
    );

    assert_eq!(status.suspended_process_instances, vec![(7, 8)]);
    assert!(manager.suspended.contains_key(&7));
    assert!(!manager.suspended.contains_key(&8));
}

#[test]
fn target_churn_does_not_release_manual_suspension() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    for (process_id, manual) in [(7, true), (8, false)] {
        let name = format!("{process_id}.exe");
        let path = format!("C:/Apps/{process_id}.exe");
        insert_inert(&mut controller, process_id, &name, &path, true);
        manager.suspended.insert(
            process_id,
            SuspendedProcess {
                process_name: format!("{process_id}.exe"),
                executable_path: format!("C:/Apps/{process_id}.exe").into(),
                creation_time: u64::from(process_id) + 1,
                suspended_since: now,
                manual,
            },
        );
    }

    manager.release_non_targets(
        &mut controller,
        &BTreeSet::new(),
        &mut log,
        "test target churn",
    );

    assert!(manager.suspended.contains_key(&7));
    assert!(!manager.suspended.contains_key(&8));
    assert!(controller.contains_process(7));
    assert!(!controller.contains_process(8));
}

#[test]
fn manual_freeze_matching_handles_path_case_and_slashes() {
    let suspendable_apps = vec![r"C:\Apps\chat.exe".to_owned()];

    assert!(matching_process_path(&suspendable_apps, r"c:/apps/CHAT.exe").is_some());
    assert!(matching_process_path(&suspendable_apps, r"C:\Other\chat.exe").is_none());
}

#[test]
fn suspension_observes_paths_only_for_foreground_and_possible_rule_matches() {
    const FOREGROUND: u32 = u32::MAX;
    const MATCHED: u32 = FOREGROUND - 1;
    const UNRESOLVED: u32 = FOREGROUND - 2;
    const UNRELATED: u32 = FOREGROUND - 3;
    const VERIFIED_PATH: &str = r"C:\Apps\éditeur.exe";
    const UNRESOLVED_PATH: &str = r"C:\Apps\unresolved.exe";
    let settings = AppSuspensionSettings {
        enabled: true,
        background_delay_seconds: 60,
        suspendable_apps: vec![
            suspension_rule(VERIFIED_PATH),
            suspension_rule(UNRESOLVED_PATH),
        ],
        ..Default::default()
    };
    let process = |id, name: &str| crate::foreground::ProcessInfo {
        id,
        name: name.into(),
        image_path: None,
        creation_time: (id != UNRESOLVED).then_some(u64::from(id) + 1),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: (id != UNRESOLVED).then_some(false),
        can_set_information: true,
    };
    let mut observations = CycleObservations::with_processes(vec![
        process(FOREGROUND, "foreground.exe"),
        process(MATCHED, "Éditeur.exe"),
        process(UNRESOLVED, "unresolved.exe"),
        process(UNRELATED, "unrelated.exe"),
    ])
    .with_process_path_source(|process| {
        process.image_path = match process.id {
            FOREGROUND => Some(r"C:\Apps\foreground.exe".into()),
            MATCHED => Some(VERIFIED_PATH.into()),
            UNRESOLVED => None,
            _ => panic!("an unrelated executable must not require a path"),
        };
    })
    .with_visible_windows(BTreeSet::new());
    let mut log = ActionLog::default();
    let status = AppSuspensionManager::default().update(
        &mut SuspensionController::default(),
        &settings,
        &Default::default(),
        true,
        true,
        Some(FOREGROUND),
        &[],
        &mut observations,
        &mut log,
    );
    assert_eq!(
        status.observed_rule_paths.as_deref().unwrap(),
        [VERIFIED_PATH]
    );
    assert_eq!(status.running_apps.len(), 1);
    assert_eq!(status.grace_apps, 1);
    assert_eq!(status.suspended_processes, 0);
    assert!(log.entries().is_empty());
}

#[test]
fn wake_policy_follows_the_matched_rule_for_each_installation() {
    const PATTERN_APP: &str = r"C:\Apps\Chat.exe";
    const EXACT_APP: &str = r"C:\Other\Chat.exe";
    const EXCLUDED_APP: &str = r"C:\Excluded\Chat.exe";
    let mut pattern = suspension_rule(PATTERN_APP);
    pattern.selector = crate::config::ExecutableSelector::from_name("chat.exe").unwrap();
    pattern.network_wake_enabled = true;
    pattern.audio_wake_enabled = true;
    pattern.network_download_threshold_bytes = 120;
    let mut exact = suspension_rule(EXACT_APP);
    exact.audio_wake_enabled = true;
    let mut excluded = suspension_rule(EXCLUDED_APP);
    excluded.enabled = false;
    let mut settings = AppSuspensionSettings {
        enabled: true,
        suspend_visible_window_apps: true,
        suspend_background_apps: true,
        network_wake_enabled: true,
        audio_wake_enabled: true,
        suspendable_apps: vec![pattern, exact, excluded],
        ..Default::default()
    };
    let process = |id, executable_path: &str| crate::foreground::ProcessInfo {
        id,
        name: Path::new(executable_path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        image_path: Some(executable_path.into()),
        creation_time: Some(u64::from(id) + 50),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
    };
    let mut observations = CycleObservations::with_processes(vec![
        process(40, r"C:\Apps\foreground.exe"),
        process(41, PATTERN_APP),
        process(42, EXACT_APP),
        process(43, EXCLUDED_APP),
    ])
    .with_visible_window_source(|| panic!("identical window tiers need no visibility read"));
    let mut manager = AppSuspensionManager::default();
    let mut plan = |settings: &AppSuspensionSettings| {
        manager
            .match_targets(
                settings,
                &Default::default(),
                TargetContext {
                    foreground_process_id: 40,
                    current_process_id: 99,
                    current_session_id: 1,
                    allow_cross_session_process_control: true,
                },
                &[],
                &mut observations,
            )
            .unwrap_or_else(|_| panic!("synthetic observations should match"))
    };
    let targets = plan(&settings);
    assert_eq!(targets.keys().copied().collect::<Vec<_>>(), [41, 42]);
    assert_eq!(targets[&41].creation_time, 91);
    assert_eq!(
        targets[&41].wake.network_thresholds,
        Some(NetworkActivityThresholds {
            bytes_in: 120,
            bytes_out: 0,
        })
    );
    assert!(targets[&41].wake.audio_enabled);
    assert!(targets[&42].wake.network_thresholds.is_none());
    assert!(targets[&42].wake.audio_enabled);

    settings.network_wake_enabled = false;
    settings.audio_wake_enabled = false;
    let targets = plan(&settings);
    assert_eq!(targets.keys().copied().collect::<Vec<_>>(), [41, 42]);
    assert!(targets
        .values()
        .all(|process| process.wake.network_thresholds.is_none() && !process.wake.audio_enabled));
}

#[test]
fn builtin_exclusions_cover_sensitive_windows_shell_processes() {
    for process_name in [
        "AppActions.exe",
        "ApplicationFrameHost.exe",
        "backgroundTaskHost.exe",
        "CrossDeviceResume.exe",
        "dllhost.exe",
        "explorer.exe",
        "LockApp.exe",
        "RuntimeBroker.exe",
        "SearchApp.exe",
        "SearchHost.exe",
        "ShellHost.exe",
        "svchost.exe",
        "SystemSettings.exe",
        "taskhostw.exe",
        "TextInputHost.exe",
        "unsecapp.exe",
        "WmiPrvSE.exe",
    ] {
        assert!(is_builtin_process_excluded(process_name), "{process_name}");
    }

    assert!(!is_builtin_process_excluded("chat.exe"));

    let mut target = ProcessActionTarget {
        id: 42,
        name: "chat.exe".to_owned(),
        executable_path: std::path::PathBuf::from("chat.exe"),
        creation_time: 1,
        session_id: Some(1),
        is_service_account: Some(false),
    };
    assert!(process_is_suspendable(&target));
    target.is_service_account = Some(true);
    assert!(!process_is_suspendable(&target));
    target.is_service_account = None;
    assert!(!process_is_suspendable(&target));
    target.is_service_account = Some(false);
    target.session_id = Some(0);
    assert!(!process_is_suspendable(&target));
}

#[test]
fn foreground_skip_matches_pid_or_exact_executable_path() {
    assert!(should_skip_foreground_process(
        42,
        Path::new(r"C:\Other\helper.exe"),
        42,
        Path::new(r"C:\Apps\app.exe"),
    ));
    assert!(should_skip_foreground_process(
        99,
        Path::new(r"c:/apps/APP.exe"),
        42,
        Path::new(r"C:\Apps\app.exe"),
    ));
    assert!(!should_skip_foreground_process(
        99,
        Path::new(r"C:\Other\app.exe"),
        42,
        Path::new(r"C:\Apps\app.exe"),
    ));
}

#[test]
fn focused_app_resumes_and_cannot_be_suspended_by_its_rule() {
    let process_id = u32::MAX - 1;
    let name = "chat.exe";
    let path = r"C:\Apps\chat.exe";
    let target = inert_target(process_id, name, path);
    let mut controller = SuspensionController::default();
    controller.insert_inert(target, true);
    let mut manager = AppSuspensionManager::default();
    let now = Instant::now();
    manager.suspended.insert(
        process_id,
        SuspendedProcess {
            process_name: name.into(),
            executable_path: path.into(),
            creation_time: u64::from(process_id) + 1,
            suspended_since: now,
            manual: false,
        },
    );
    manager.tracked.insert(
        path.into(),
        TrackedApp {
            background_since: now,
        },
    );

    let settings = AppSuspensionSettings {
        enabled: true,
        suspendable_apps: vec![AppSuspensionRule {
            window_policy: Some(crate::config::AppSuspensionWindowPolicy {
                suspend_visible_window_apps: true,
                suspend_background_apps: false,
            }),
            ..suspension_rule(path)
        }],
        ..Default::default()
    };
    let mut log = ActionLog::default();
    let mut observations =
        CycleObservations::with_processes(vec![crate::foreground::ProcessInfo {
            id: process_id,
            name: name.into(),
            image_path: Some(path.into()),
            creation_time: Some(u64::from(process_id) + 1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
        }])
        .with_visible_windows(BTreeSet::from([process_id]));

    let requests = [path.to_owned()];
    let status = manager.update(
        &mut controller,
        &settings,
        &Default::default(),
        true,
        true,
        Some(process_id),
        &requests,
        &mut observations,
        &mut log,
    );
    assert!(!controller.is_frozen_process(process_id));
    assert_eq!(status.suspended_processes, 0);
    assert!(manager.tracked.is_empty());
    assert!(manager.manual_freeze_result(path).is_err());
}

#[test]
fn visible_window_policy_applies_to_all_instances_of_the_same_executable() {
    const FOCUSED: u32 = u32::MAX;
    const WINDOW_OWNER: u32 = FOCUSED - 1;
    const OTHER_INSTANCE: u32 = FOCUSED - 2;
    let path = r"C:\Apps\chat.exe";
    let process = |id, name: &str, path: &str| crate::foreground::ProcessInfo {
        id,
        name: name.into(),
        image_path: Some(path.into()),
        creation_time: Some(u64::from(id) + 1),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
    };
    let processes = vec![
        process(FOCUSED, "focused.exe", r"C:\Apps\focused.exe"),
        process(WINDOW_OWNER, "chat.exe", path),
        process(OTHER_INSTANCE, "chat.exe", path),
    ];
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::default();
    let mut settings = AppSuspensionSettings {
        enabled: true,
        suspendable_apps: vec![suspension_rule(path)],
        ..Default::default()
    };
    let update = |manager: &mut AppSuspensionManager,
                  controller: &mut SuspensionController,
                  settings: &AppSuspensionSettings,
                  log: &mut ActionLog,
                  visible_windows| {
        let observations = CycleObservations::with_processes(processes.clone());
        let mut observations = match visible_windows {
            Some(ids) => observations.with_visible_windows(ids),
            None => observations.with_visible_window_source(|| None),
        };
        manager.update(
            controller,
            settings,
            &Default::default(),
            true,
            true,
            Some(FOCUSED),
            &[],
            &mut observations,
            log,
        )
    };

    let background = update(
        &mut manager,
        &mut controller,
        &settings,
        &mut log,
        Some(BTreeSet::new()),
    );
    assert_eq!(background.background_grace_apps, [path]);

    let freeze_fixture = |manager: &mut AppSuspensionManager,
                          controller: &mut SuspensionController| {
        insert_inert(controller, OTHER_INSTANCE, "chat.exe", path, true);
        manager.suspended.insert(
            OTHER_INSTANCE,
            SuspendedProcess {
                process_name: "chat.exe".into(),
                executable_path: path.into(),
                creation_time: u64::from(OTHER_INSTANCE) + 1,
                suspended_since: Instant::now(),
                manual: false,
            },
        );
    };
    freeze_fixture(&mut manager, &mut controller);
    let window = Some(BTreeSet::from([WINDOW_OWNER]));
    let visible = update(
        &mut manager,
        &mut controller,
        &settings,
        &mut log,
        window.clone(),
    );
    assert_eq!(visible.running_apps, [path]);
    assert_eq!(visible.grace_apps, 0);
    assert!(!controller.is_frozen_process(OTHER_INSTANCE));

    settings.suspend_visible_window_apps = true;
    settings.suspendable_apps[0].window_policy = Some(crate::config::AppSuspensionWindowPolicy {
        suspend_background_apps: false,
        ..settings.window_policy()
    });
    let visible = update(&mut manager, &mut controller, &settings, &mut log, window);
    assert_eq!(visible.background_grace_apps, [path]);
    let unavailable = update(&mut manager, &mut controller, &settings, &mut log, None);
    assert_eq!(
        unavailable.status,
        AppSuspensionStatus::VisibleWindowsUnknown
    );
    assert_eq!(unavailable.grace_apps, 0);

    settings.suspendable_apps.push(AppSuspensionRule {
        window_policy: Some(Default::default()),
        ..suspension_rule(r"C:\Apps\other.exe")
    });
    settings.suspendable_apps[0]
        .window_policy
        .as_mut()
        .unwrap()
        .suspend_visible_window_apps = false;
    freeze_fixture(&mut manager, &mut controller);
    let unavailable = update(&mut manager, &mut controller, &settings, &mut log, None);
    assert_eq!(unavailable.suspended_processes, 0);
    assert!(!controller.is_frozen_process(OTHER_INSTANCE));

    settings.suspendable_apps.pop();
    settings.suspendable_apps[0].window_policy = None;
    let equivalent = update(&mut manager, &mut controller, &settings, &mut log, None);
    assert_eq!(equivalent.background_grace_apps, [path]);
}

#[test]
fn blocked_suspension_is_reported_without_auto_excluding_the_app() {
    use crate::action_log::MUTATION_RECOVERY_BLOCKED;

    let mut manager = AppSuspensionManager::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\Apps\app.exe";
    for _ in 0..crate::config::MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD {
        assert_eq!(
            manager.record_freeze_failure(
                42,
                target_process("app.exe", path),
                SuspensionError::Recovery(MUTATION_RECOVERY_BLOCKED.into()),
                &mut log,
            ),
            MUTATION_RECOVERY_BLOCKED
        );
    }
    assert!(manager.failure_suppression.is_empty());
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].reason, MUTATION_RECOVERY_BLOCKED);
    manager.record_freeze_failure(
        42,
        target_process("app.exe", path),
        SuspensionError::Failed("freeze failed".into()),
        &mut log,
    );
    assert!(!manager.failure_suppression.is_empty());
    assert_eq!(log.entries()[1].reason, "freeze failed");

    let history = manager.failure_suppression.clone();
    let unavailable = SuspensionError::IdentityUnavailable("identity unreadable".into());
    assert!(unavailable.should_report());
    manager.record_freeze_failure(42, target_process("app.exe", path), unavailable, &mut log);
    assert_eq!(manager.failure_suppression, history);
    assert_eq!(log.entries()[2].reason, "identity unreadable");
}

#[test]
fn repeated_failures_suppress_future_suspension_attempts_once() {
    let mut manager = AppSuspensionManager::default();
    let mut log = ActionLog::new(8);

    manager
        .failure_suppression
        .record_process_failure(r"C:\Apps\app.exe");
    manager
        .failure_suppression
        .record_process_failure(r"C:\Apps\app.exe");
    assert!(!manager.is_process_suppressed(
        42,
        "app.exe",
        r"C:\Apps\app.exe",
        &mut log,
        &mut BTreeSet::new(),
    ));
    assert!(log.entries().is_empty());

    manager
        .failure_suppression
        .record_process_failure(r"C:\Apps\app.exe");
    let mut auto_excluded_processes = BTreeSet::new();
    assert!(manager.is_process_suppressed(
        42,
        "app.exe",
        r"C:\Apps\app.exe",
        &mut log,
        &mut auto_excluded_processes,
    ));
    assert!(!manager.is_process_suppressed(
        43,
        "app.exe",
        r"C:\Other\app.exe",
        &mut log,
        &mut auto_excluded_processes,
    ));

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_name, "app.exe");
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
    assert_eq!(
        auto_excluded_processes,
        BTreeSet::from([r"C:\Apps\app.exe".to_owned()])
    );
}

#[test]
fn repeated_action_failures_suppress_future_suspension_detection_once() {
    let mut manager = AppSuspensionManager::default();
    let mut log = ActionLog::new(8);

    manager
        .action_failure_suppression
        .record_key_failure(NETWORK_DETECTION_FAILURE_KEY);
    manager
        .action_failure_suppression
        .record_key_failure(NETWORK_DETECTION_FAILURE_KEY);
    assert!(!manager.is_action_suppressed(
        NETWORK_DETECTION_FAILURE_KEY,
        "network activity detection",
        &mut log,
    ));
    assert!(log.entries().is_empty());

    manager
        .action_failure_suppression
        .record_key_failure(NETWORK_DETECTION_FAILURE_KEY);
    assert!(manager.is_action_suppressed(
        NETWORK_DETECTION_FAILURE_KEY,
        "network activity detection",
        &mut log,
    ));
    assert!(manager.is_action_suppressed(
        NETWORK_DETECTION_FAILURE_KEY,
        "network activity detection",
        &mut log,
    ));

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
}

#[test]
fn user_intent_release_supports_targeted_and_shell_fallback() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", true);
    insert_inert(&mut controller, 8, "mail.exe", r"C:\Mail\mail.exe", true);
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            creation_time: 8,
            suspended_since: now,
            manual: false,
        },
    );
    manager.suspended.insert(
        8,
        SuspendedProcess {
            process_name: "mail.exe".to_owned(),
            executable_path: r"C:\Mail\mail.exe".into(),
            creation_time: 9,
            suspended_since: now,
            manual: false,
        },
    );

    let status = manager
        .release_window_owner_processes_for_user_intent(
            &mut controller,
            &BTreeSet::from([7]),
            &mut log,
        )
        .unwrap();

    assert_eq!(status.suspended_processes, 1);
    assert_eq!(status.temporary_thawed_processes, 1);
    assert!(!manager.suspended.contains_key(&7));
    assert!(manager.suspended.contains_key(&8));
    assert!(manager.temporary_thawed.contains_key(&7));

    let status = manager
        .release_all_suspended_processes_for_user_intent(&mut controller, &mut log)
        .unwrap();
    assert_eq!(status.suspended_processes, 0);
    assert!(manager.suspended.is_empty());
    assert!(manager.temporary_thawed.contains_key(&8));
}

#[test]
fn user_intent_release_by_path_thaws_only_matching_instances() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    for (process_id, name, path) in [
        (7, "chat.exe", r"C:\Apps\chat.exe"),
        (8, "chat.exe", r"C:\Apps\chat.exe"),
        (9, "mail.exe", r"C:\Mail\mail.exe"),
    ] {
        insert_inert(&mut controller, process_id, name, path, true);
        manager.suspended.insert(
            process_id,
            SuspendedProcess {
                process_name: name.to_owned(),
                executable_path: path.into(),
                creation_time: u64::from(process_id) + 1,
                suspended_since: now,
                manual: true,
            },
        );
    }

    let status = manager.release_suspended_path_for_user_intent(
        &mut controller,
        Path::new(r"c:/apps/CHAT.exe"),
        &mut log,
    );

    assert_eq!(status.suspended_process_instances, vec![(9, 10)]);
    assert_eq!(status.temporary_thawed_processes, 2);
    assert_eq!(status.failed_actions, 0);
    assert!(status.last_error.is_none());
}

#[test]
fn user_intent_release_does_not_extend_existing_temporary_thaw() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::UserIntent,
        },
    );

    assert!(manager
        .release_window_owner_processes_for_user_intent(
            &mut controller,
            &BTreeSet::from([7]),
            &mut log,
        )
        .is_none());
    assert_eq!(
        manager.temporary_thawed.get(&7).unwrap().thaw_until,
        now + Duration::from_secs(5)
    );
}

#[test]
fn user_intent_release_returns_none_without_matching_window_owner() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);

    assert!(manager
        .release_window_owner_processes_for_user_intent(
            &mut controller,
            &BTreeSet::from([42]),
            &mut log,
        )
        .is_none());
}

#[test]
fn temporary_thaw_state_preserves_path_after_expiration() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", false);
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::Fallback,
        },
    );

    assert_eq!(
        manager.temporary_thaw_state(&mut controller, 7, "CHAT.EXE", r"c:/apps/CHAT.exe", now,),
        TemporaryThawState::Active
    );
    assert_eq!(
        manager.temporary_thawed.get(&7).unwrap().process_name,
        "CHAT.EXE"
    );
    assert_eq!(
        manager.temporary_thaw_state(
            &mut controller,
            7,
            "chat.exe",
            r"C:\Apps\chat.exe",
            now + Duration::from_secs(6),
        ),
        TemporaryThawState::Expired
    );
    assert_eq!(
        manager.temporary_thawed.get(&7).unwrap().executable_path,
        Path::new(r"C:\Apps\chat.exe")
    );
}

#[test]
fn temporary_thaw_state_reports_none_without_entry() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();

    assert_eq!(
        manager.temporary_thaw_state(
            &mut controller,
            99,
            "chat.exe",
            r"C:\Apps\chat.exe",
            Instant::now(),
        ),
        TemporaryThawState::None
    );
}

#[test]
fn suspension_lifecycle_keeps_intent_above_delay_unless_manual_freeze() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", false);
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::NetworkWake,
        },
    );

    assert_eq!(
        manager.suspension_lifecycle_state(
            &mut controller,
            7,
            &target_process("chat.exe", r"C:\Apps\chat.exe"),
            now,
            Duration::ZERO,
            false,
        ),
        SuspensionLifecycleState::IntentActive
    );
    assert_eq!(
        manager.suspension_lifecycle_state(
            &mut controller,
            7,
            &target_process("chat.exe", r"C:\Apps\chat.exe"),
            now,
            Duration::ZERO,
            true,
        ),
        SuspensionLifecycleState::ManualFreeze
    );
    assert!(!manager.temporary_thawed.contains_key(&7));
}

#[test]
fn suspension_lifecycle_tracks_background_grace_by_executable_path() {
    use SuspensionLifecycleState::{BackgroundGrace, ReadyToSuspend};

    let original = r"C:\Apps\chat.exe";
    let delay = Duration::from_secs(10);
    for (pid, name, path, expected) in [
        (7, "chat.exe", original, ReadyToSuspend),
        (8, "CHAT.EXE", original, ReadyToSuspend),
        (8, "chat.exe", r"C:\Other\chat.exe", BackgroundGrace),
    ] {
        let mut manager = AppSuspensionManager::default();
        let mut controller = SuspensionController::default();
        let start = Instant::now();
        assert_eq!(
            manager.suspension_lifecycle_state(
                &mut controller,
                7,
                &target_process("chat.exe", original),
                start,
                delay,
                false,
            ),
            BackgroundGrace,
            "initial grace before PID {pid}, {path}"
        );
        assert_eq!(
            manager.suspension_lifecycle_state(
                &mut controller,
                pid,
                &target_process(name, path),
                start + Duration::from_secs(11),
                delay,
                false,
            ),
            expected,
            "PID {pid}, {name}, {path}"
        );
    }
}

#[test]
fn snapshot_reports_paths_owned_by_lifecycle_records() {
    let mut manager = AppSuspensionManager::default();
    let now = Instant::now();
    manager.running_apps.insert(r"C:\Apps\chat.exe".to_owned());
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            creation_time: 8,
            suspended_since: now,
            manual: false,
        },
    );
    manager.temporary_thawed.insert(
        8,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Other\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::NetworkWake,
        },
    );

    let status = manager.snapshot(true, false, 0, 0, AppSuspensionStatus::Active, None);

    assert_eq!(status.running_apps, vec![r"C:\Apps\chat.exe".to_owned()]);
    assert_eq!(status.suspended_apps, vec![r"C:\Apps\chat.exe".to_owned()]);
    assert_eq!(
        status.temporary_thawed_apps,
        vec![r"C:\Other\chat.exe".to_owned()]
    );
    assert_eq!(
        status.network_wake_apps,
        vec![r"C:\Other\chat.exe".to_owned()]
    );
}

#[test]
fn release_non_targets_closes_thawed_jobs() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", false);
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::Fallback,
        },
    );

    assert_eq!(
        manager.release_non_targets(&mut controller, &BTreeSet::new(), &mut log, "test"),
        0
    );
    assert!(!controller.contains_process(7));
    assert!(manager.temporary_thawed.is_empty());
}

#[test]
fn release_non_targets_keeps_target_thawed_jobs() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", false);
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::Fallback,
        },
    );

    assert_eq!(
        manager.release_non_targets(&mut controller, &BTreeSet::from([7]), &mut log, "test",),
        0
    );
    assert!(controller.contains_process(7));
    assert!(manager.temporary_thawed.contains_key(&7));
}

#[test]
fn foreground_unknown_releases_expired_rule_freezes_and_preserves_other_freezes() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let settings = AppSuspensionSettings {
        enabled: true,
        suspendable_apps: vec![
            suspension_rule(r"C:\Apps\chat.exe"),
            crate::config::AppSuspensionRule {
                enabled: false,
                ..suspension_rule(r"C:\Apps\disabled.exe")
            },
        ],
        ..Default::default()
    };
    let now = Instant::now();
    manager.tracked.insert(
        r"C:\Apps\chat.exe".to_owned(),
        TrackedApp {
            background_since: now,
        },
    );
    for (process_id, name, manual) in [
        (7, "chat.exe", false),
        (8, "disabled.exe", false),
        (9, "removed.exe", false),
        (10, "manual.exe", true),
    ] {
        let path = format!(r"C:\Apps\{name}");
        insert_inert(&mut controller, process_id, name, &path, true);
        manager.suspended.insert(
            process_id,
            SuspendedProcess {
                process_name: name.to_owned(),
                executable_path: path.into(),
                creation_time: u64::from(process_id) + 1,
                suspended_since: now,
                manual,
            },
        );
    }

    let mut observations = CycleObservations::with_processes(Vec::new());
    let status = manager.update(
        &mut controller,
        &settings,
        &Default::default(),
        true,
        false,
        Some(u32::MAX),
        &[],
        &mut observations,
        &mut log,
    );

    assert_eq!(status.status, AppSuspensionStatus::ForegroundUnknown);
    assert!(status.status_unknown);
    assert_eq!(status.grace_apps, 0);
    assert_eq!(status.failed_actions, 0);
    assert_eq!(status.suspended_process_instances, vec![(7, 8), (10, 11)]);
    assert!(manager.tracked.is_empty());
    assert_eq!(
        controller.managed_process_ids().collect::<Vec<_>>(),
        vec![7, 10]
    );
    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    for (entry, process_id) in entries.iter().zip([8, 9]) {
        assert_eq!(entry.process_id, Some(process_id));
        assert_eq!(entry.result, ActionLogResult::Restored);
        assert_eq!(entry.reason, RULE_NO_LONGER_MATCHES);
    }
}

#[test]
fn interactive_release_matches_executable_path_group() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    manager.tracked.insert(
        r"C:\Apps\chat.exe".to_owned(),
        TrackedApp {
            background_since: now,
        },
    );
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            creation_time: 8,
            suspended_since: now,
            manual: false,
        },
    );
    manager.suspended.insert(
        8,
        SuspendedProcess {
            process_name: "CHAT.EXE".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            creation_time: 9,
            suspended_since: now,
            manual: false,
        },
    );
    manager.suspended.insert(
        9,
        SuspendedProcess {
            process_name: "mail.exe".to_owned(),
            executable_path: r"C:\Mail\mail.exe".into(),
            creation_time: 10,
            suspended_since: now,
            manual: false,
        },
    );

    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", true);
    insert_inert(&mut controller, 8, "CHAT.EXE", r"C:\Apps\chat.exe", true);
    insert_inert(&mut controller, 9, "mail.exe", r"C:\Mail\mail.exe", true);

    let status = manager
        .release_interactive_process(
            &mut controller,
            7,
            Some(Path::new(r"c:/apps/CHAT.exe")),
            &mut log,
        )
        .unwrap();

    assert_eq!(status.grace_apps, 0);
    assert_eq!(status.suspended_processes, 1);
    assert!(!manager.tracked.contains_key(r"C:\Apps\chat.exe"));
    assert!(!manager.suspended.contains_key(&7));
    assert!(!manager.suspended.contains_key(&8));
    assert!(manager.suspended.contains_key(&9));
}

#[test]
fn interactive_release_uses_managed_executable_path_when_lookup_is_unavailable() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: "browser.exe".to_owned(),
            executable_path: r"C:\Apps\browser.exe".into(),
            creation_time: 8,
            suspended_since: now,
            manual: false,
        },
    );
    manager.suspended.insert(
        8,
        SuspendedProcess {
            process_name: "BROWSER.EXE".to_owned(),
            executable_path: r"C:\Apps\browser.exe".into(),
            creation_time: 9,
            suspended_since: now,
            manual: false,
        },
    );

    insert_inert(
        &mut controller,
        7,
        "browser.exe",
        r"C:\Apps\browser.exe",
        true,
    );
    insert_inert(
        &mut controller,
        8,
        "BROWSER.EXE",
        r"C:\Apps\browser.exe",
        true,
    );

    let status = manager
        .release_interactive_process(&mut controller, 7, None, &mut log)
        .unwrap();

    assert_eq!(status.suspended_processes, 0);
    assert!(manager.suspended.is_empty());
}

#[test]
fn interactive_release_clears_matching_thawed_jobs() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    insert_inert(&mut controller, 7, "chat.exe", r"C:\Apps\chat.exe", false);
    insert_inert(&mut controller, 8, "CHAT.EXE", r"C:\Apps\chat.exe", false);
    manager.temporary_thawed.insert(
        7,
        TemporaryThaw {
            process_name: "chat.exe".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::Fallback,
        },
    );
    manager.temporary_thawed.insert(
        8,
        TemporaryThaw {
            process_name: "CHAT.EXE".to_owned(),
            executable_path: r"C:\Apps\chat.exe".into(),
            thaw_until: now + Duration::from_secs(5),
            reason: TemporaryThawReason::Fallback,
        },
    );
    let status = manager
        .release_interactive_process(
            &mut controller,
            7,
            Some(Path::new(r"C:\Apps\chat.exe")),
            &mut log,
        )
        .unwrap();

    assert_eq!(status.temporary_thawed_processes, 0);
    assert!(!controller.contains_process(7));
    assert!(!manager.temporary_thawed.contains_key(&7));
    assert!(!controller.contains_process(8));
    assert!(!manager.temporary_thawed.contains_key(&8));
}

#[test]
fn interactive_release_returns_none_without_matching_controlled_process() {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(8);

    assert!(manager
        .release_interactive_process(
            &mut controller,
            42,
            Some(Path::new(r"C:\Apps\chat.exe")),
            &mut log,
        )
        .is_none());
}

#[test]
fn network_wake_window_extends_until_quiet_or_cycle_cap() {
    let mut manager = AppSuspensionManager::default();
    let settings = AppSuspensionSettings {
        network_wake_enabled: true,
        network_wake_duration_seconds: 10,
        ..Default::default()
    };
    let now = Instant::now();
    let names = BTreeSet::from(["chrome.exe".to_owned()]);

    manager.extend_network_wake_windows(&settings, &names, now);
    let first_window = manager.network_wake_windows["chrome.exe"];
    manager.extend_network_wake_windows(&settings, &names, now + Duration::from_secs(5));
    let second_window = manager.network_wake_windows["chrome.exe"];

    assert_eq!(first_window.wake_until, now + Duration::from_secs(10));
    assert_eq!(second_window.wake_until, now + Duration::from_secs(15));
    assert_eq!(
        manager.activity_wake_until(
            WakeActivity::Network,
            "chrome.exe",
            now + Duration::from_secs(14)
        ),
        Some(second_window.wake_until)
    );

    manager.extend_network_wake_windows(&settings, &names, now + Duration::from_secs(18));
    let capped_window = manager.network_wake_windows["chrome.exe"];
    assert_eq!(capped_window.wake_until, now + Duration::from_secs(20));

    manager.extend_network_wake_windows(&settings, &names, now + Duration::from_secs(21));
    let suppressed_window = manager.network_wake_windows["chrome.exe"];
    assert_eq!(suppressed_window.wake_until, now + Duration::from_secs(20));
    assert!(manager
        .activity_wake_until(
            WakeActivity::Network,
            "chrome.exe",
            now + Duration::from_secs(21)
        )
        .is_none());

    manager.prune_network_wake_windows(|path| names.contains(path), now + Duration::from_secs(29));
    assert!(manager.network_wake_windows.contains_key("chrome.exe"));

    manager.prune_network_wake_windows(|path| names.contains(path), now + Duration::from_secs(30));
    assert!(manager.network_wake_windows.is_empty());
}

#[test]
fn audio_wake_window_extends_until_quiet() {
    let mut manager = AppSuspensionManager::default();
    let settings = AppSuspensionSettings {
        audio_wake_enabled: true,
        audio_wake_duration_seconds: 10,
        ..Default::default()
    };
    let now = Instant::now();
    let names = BTreeSet::from(["music.exe".to_owned()]);

    manager.extend_audio_wake_windows(&settings, &names, now);
    assert_eq!(
        manager.activity_wake_until(
            WakeActivity::Audio,
            "music.exe",
            now + Duration::from_secs(9)
        ),
        Some(now + Duration::from_secs(10))
    );

    manager.extend_audio_wake_windows(&settings, &names, now + Duration::from_secs(8));
    assert_eq!(
        manager.activity_wake_until(
            WakeActivity::Audio,
            "music.exe",
            now + Duration::from_secs(17)
        ),
        Some(now + Duration::from_secs(18))
    );

    manager.prune_audio_wake_windows(&names, now + Duration::from_secs(18));
    assert!(manager.audio_wake_windows.is_empty());
}

fn shared_music_job(
    now: Instant,
) -> (AppSuspensionManager, SuspensionController, SuspensionTarget) {
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let target = inert_target(7, "music.exe", r"C:\Apps\music.exe");
    controller.insert_inert(target.clone(), true);
    controller.set_inert_limiter_claim(&target, true);
    manager.suspended.insert(
        7,
        SuspendedProcess {
            process_name: target.process.name.clone(),
            executable_path: target.process.executable_path.clone(),
            creation_time: target.process.creation_time,
            suspended_since: now,
            manual: false,
        },
    );
    (manager, controller, target)
}

fn manual_resume(
    manager: &mut AppSuspensionManager,
    controller: &mut SuspensionController,
    target: &SuspensionTarget,
    log: &mut ActionLog,
) -> Result<(), String> {
    manager.apply_manual_process_action(
        controller,
        &ProcessActionTarget {
            id: target.process.id,
            name: target.process.name.clone(),
            executable_path: target.process.executable_path.clone(),
            creation_time: target.process.creation_time,
            session_id: Some(1),
            is_service_account: Some(false),
        },
        false,
        true,
        &Default::default(),
        log,
    )
}

fn check_shared_release(
    controller: &mut SuspensionController,
    target: &SuspensionTarget,
    log: &ActionLog,
    limiter_first: bool,
) {
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_id, Some(7));
    assert_eq!(entries[0].feature, ActionLogFeature::AppSuspension);
    assert_eq!(controller.is_frozen_target(&target.key()), !limiter_first);
    if limiter_first {
        assert_eq!(entries[0].result, ActionLogResult::Restored);
    } else {
        assert_eq!(entries[0].result, ActionLogResult::SkippedInfo);
        assert!(entries[0].reason.contains("CPU Limiter"));
        assert!(log.summaries().is_empty());
        controller.set_inert_limiter_claim(target, false);
        assert!(!controller.is_frozen_target(&target.key()));
    }
}

#[test]
fn release_paths_report_only_the_last_owners_physical_thaw() {
    #[derive(Clone, Copy)]
    enum Release {
        Manual,
        Window,
        Scheduled,
        Foreground,
        Rule,
    }
    for release in [
        Release::Manual,
        Release::Window,
        Release::Scheduled,
        Release::Foreground,
        Release::Rule,
    ] {
        for limiter_first in [false, true] {
            let now = Instant::now();
            let (mut manager, mut controller, target) = shared_music_job(now);
            let mut log = ActionLog::new(8);
            if limiter_first {
                controller.set_inert_limiter_claim(&target, false);
            }
            match release {
                Release::Manual => {
                    manual_resume(&mut manager, &mut controller, &target, &mut log).unwrap();
                }
                Release::Window => {
                    let status = manager
                        .release_window_owner_processes_for_user_intent(
                            &mut controller,
                            &BTreeSet::from([7]),
                            &mut log,
                        )
                        .unwrap();
                    assert_eq!(status.failed_actions, 0);
                }
                Release::Scheduled => {
                    let settings = AppSuspensionSettings {
                        temporary_thaw_enabled: true,
                        temporary_thaw_interval_seconds: 10,
                        temporary_thaw_duration_seconds: 5,
                        ..Default::default()
                    };
                    assert_eq!(
                        manager.release_for_temporary_thaw(
                            &mut controller,
                            &settings,
                            &BTreeSet::from([7]),
                            now + Duration::from_secs(10),
                            &mut log,
                        ),
                        0
                    );
                    assert_eq!(
                        manager.temporary_thawed[&7].thaw_until,
                        now + Duration::from_secs(15)
                    );
                }
                Release::Foreground => {
                    let status = manager
                        .release_interactive_process(&mut controller, 7, None, &mut log)
                        .unwrap();
                    assert_eq!(status.failed_actions, 0);
                }
                Release::Rule => {
                    assert_eq!(
                        manager.release_processes(
                            &mut controller,
                            &[7],
                            &mut log,
                            RULE_NO_LONGER_MATCHES
                        ),
                        0
                    );
                }
            }
            assert!(manager.suspended.is_empty());
            let hold = match release {
                Release::Manual | Release::Window => Some(TemporaryThawReason::UserIntent),
                Release::Scheduled => Some(TemporaryThawReason::Fallback),
                Release::Foreground | Release::Rule => None,
            };
            assert_eq!(manager.temporary_thawed.get(&7).map(|t| t.reason), hold);
            assert_eq!(controller.matches_target(&target), hold.is_some());
            check_shared_release(&mut controller, &target, &log, limiter_first);
            if hold.is_some() {
                log.clear();
                manual_resume(&mut manager, &mut controller, &target, &mut log).unwrap();
                assert!(log.entries().is_empty());
            }
        }
    }
}

#[test]
fn failed_manual_resume_retains_the_job_until_a_successful_retry() {
    let (mut manager, mut controller, target) = shared_music_job(Instant::now());
    let mut log = ActionLog::new(8);
    controller.set_inert_limiter_claim(&target, false);
    controller.fail_next_inert_thaw(&target);
    assert!(manual_resume(&mut manager, &mut controller, &target, &mut log).is_err());
    assert!(controller.is_frozen_target(&target.key()));
    assert!(manager.suspended.contains_key(&7));
    assert!(manager.temporary_thawed.is_empty());
    assert_eq!(log.entries()[0].result, ActionLogResult::Failed);
    manual_resume(&mut manager, &mut controller, &target, &mut log).unwrap();
    assert!(!controller.is_frozen_target(&target.key()));
    assert!(manager.temporary_thawed.contains_key(&7));
    assert_eq!(log.entries()[1].result, ActionLogResult::Restored);
}

#[test]
fn missing_job_activity_wake_keeps_the_hold_without_reporting_a_thaw() {
    let now = Instant::now();
    let (mut manager, _job, target) = shared_music_job(now);
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::new(4);
    let settings = AppSuspensionSettings {
        network_wake_enabled: true,
        network_wake_duration_seconds: 10,
        ..Default::default()
    };
    let names = BTreeSet::from([r"C:\Apps\music.exe".to_owned()]);
    manager.extend_network_wake_windows(&settings, &names, now);
    let mut music = target_process("music.exe", "C:/Apps/music.exe");
    music.creation_time = target.process.creation_time;
    let targets = BTreeMap::from([(7, music)]);
    assert_eq!(
        manager.apply_activity_wake(
            &mut controller,
            &targets,
            WakeActivity::Network,
            now,
            &mut log
        ),
        0
    );
    assert!(manager.suspended.is_empty());
    assert_eq!(
        manager.temporary_thawed[&7].thaw_until,
        now + Duration::from_secs(10)
    );
    assert!(log.entries().is_empty());
}

#[test]
fn activity_wake_thaws_once_and_extends_the_later_deadline() {
    for limiter_first in [false, true] {
        for first in [WakeActivity::Network, WakeActivity::Audio] {
            let now = Instant::now();
            let (mut manager, mut controller, target) = shared_music_job(now);
            if limiter_first {
                controller.set_inert_limiter_claim(&target, false);
            }
            let mut log = ActionLog::new(8);
            let names = BTreeSet::from([r"C:\Apps\music.exe".to_owned()]);
            let settings = AppSuspensionSettings {
                network_wake_enabled: true,
                network_wake_duration_seconds: 10,
                audio_wake_enabled: true,
                audio_wake_duration_seconds: 20,
                ..Default::default()
            };
            manager.extend_network_wake_windows(&settings, &names, now);
            manager.extend_audio_wake_windows(&settings, &names, now);
            let mut music = target_process("music.exe", "C:/Apps/music.exe");
            music.creation_time = target.process.creation_time;
            let targets = BTreeMap::from([
                (7, music),
                (8, target_process("music.exe", "C:/Other/music.exe")),
            ]);
            let (second, reason) = match first {
                WakeActivity::Network => (WakeActivity::Audio, "Resumed: network activity."),
                WakeActivity::Audio => (WakeActivity::Network, "Resumed: audio activity."),
            };
            for activity in [first, second] {
                assert_eq!(
                    manager.apply_activity_wake(&mut controller, &targets, activity, now, &mut log),
                    0
                );
            }

            assert!(manager.suspended.is_empty());
            assert_eq!(manager.temporary_thawed.len(), 1);
            let temporary = &manager.temporary_thawed[&7];
            assert_eq!(temporary.thaw_until, now + Duration::from_secs(20));
            assert_eq!(temporary.reason, TemporaryThawReason::AudioWake);
            check_shared_release(&mut controller, &target, &log, limiter_first);
            if limiter_first {
                assert_eq!(log.entries()[0].reason, reason);
            }
        }
    }
}

#[test]
fn built_in_exclusions_include_system_processes() {
    assert!(is_builtin_process_excluded("csrss.exe"));
    assert!(is_builtin_process_excluded("winlogon.exe"));
    assert!(!is_builtin_process_excluded("browser.exe"));
    assert!(!is_builtin_process_excluded("ms-teams.exe"));
}
