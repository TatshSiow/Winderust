use std::sync::{Arc, Mutex};

use super::*;
use crate::control::suspension::SuspensionController;
use crate::features::cpu_control::cpu_limiter::tests::rule;
use crate::foreground::ProcessInfo;
use crate::process_values::ProcessControlError;
use crate::process_values::SuspensionError;

fn limited_process(process_id: u32) -> (ProcessTargetKey, LimitedProcess) {
    let executable_path = Path::new(r"C:\Apps\encoder.exe").to_path_buf();
    let target = SuspensionTarget::automatic(
        process_id,
        "encoder.exe".to_owned(),
        executable_path.clone(),
        u64::from(process_id),
        Some(false),
    );
    (
        target.key(),
        LimitedProcess {
            process_id,
            process_name: "encoder.exe".to_owned(),
            executable_path: executable_path.to_string_lossy().into_owned(),
        },
    )
}

#[test]
fn recovery_failures_are_reportable_without_suppressing_cpu_limiter_targets() {
    use crate::action_log::MUTATION_RECOVERY_BLOCKED;

    let mut manager = CpuLimiterManager::default();
    let path = r"C:\Apps\encoder.exe";
    let job = SuspensionError::Recovery(MUTATION_RECOVERY_BLOCKED.into());
    let thread = CpuLimiterTargetError::Recovery(MUTATION_RECOVERY_BLOCKED.into());
    let verification = ProcessControlError::IdentityUnavailable("thread fallback".into());
    let unverified_job = SuspensionError::IdentityUnavailable("job membership".into());
    let cleanup = CpuLimiterTargetError::Rollback {
        cause: Box::new(job.clone().into()),
        rollback: Box::new(verification.clone().into()),
    };
    for error in [
        thread,
        job.into(),
        cleanup,
        verification.into(),
        unverified_job.clone().into(),
    ] {
        assert!(error.should_report());
        manager.track_target_failure(path, &error);
    }
    assert!(manager.failure_suppression.is_empty());

    let mixed = CpuLimiterTargetError::Rollback {
        cause: Box::new(CpuLimiterTargetError::Recovery("commit failed".into())),
        rollback: Box::new(SuspensionError::Failed("thaw failed".into()).into()),
    };
    manager.track_target_failure(path, &mixed);
    assert!(!manager.failure_suppression.is_empty());
    let history = manager.failure_suppression.clone();
    manager.track_target_failure(path, &unverified_job.into());
    assert_eq!(manager.failure_suppression, history);
    manager.track_target_failure(path, &SuspensionError::AccessDenied.into());
    assert!(
        manager
            .failure_suppression
            .process_suppression(path)
            .suppressed
    );
}

#[test]
fn detected_tier_groups_processes_from_the_same_app() {
    let app_path = Path::new(r"C:\Apps\Browser\browser.exe");
    let visible_process = ProcessInfo {
        id: 7,
        creation_time: Some(7),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "browser.exe".to_owned(),
        image_path: Some(Path::new("c:/apps/browser/browser.exe").to_path_buf()),
    };
    let sibling = ProcessInfo {
        id: 8,
        creation_time: Some(8),
        image_path: Some(app_path.to_path_buf()),
        ..visible_process.clone()
    };
    let mut pass = CycleObservations::with_processes(vec![visible_process, sibling])
        .with_visible_windows(BTreeSet::from([7]));
    let processes = pass.processes_with_paths().unwrap();
    let foreground_path = pass.foreground_path_in(&processes, 7);
    let owners = pass.visible_window_process_ids().unwrap();
    let visible = pass.visible_apps_for_owners(&processes, owners);

    assert_eq!(
        pass.process_window_flags(
            1,
            &processes[1],
            app_path,
            Some(7),
            foreground_path.as_deref(),
            Some(&visible),
        ),
        (true, false)
    );
    assert_eq!(
        pass.process_window_flags(1, &processes[1], app_path, Some(9), None, Some(&visible)),
        (false, true)
    );
}

#[test]
fn duty_cycle_skips_only_the_matching_affinity_generation_and_path() {
    let settings = CpuLimiterSettings {
        enabled: true,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        rules: vec![rule()],
    };
    // A guarded row reaches eligibility only if affinity did not already cover it.
    // No variant may send a target to the controller.
    let process = ProcessInfo {
        creation_time: Some(7),
        image_path: Some(r"C:\Apps\encoder.exe".into()),
        ..ProcessInfo::from_entry(42, 0, "encoder.exe".into())
    };
    let mut controller =
        CpuLimiterController::new(Arc::new(Mutex::new(SuspensionController::default()))).unwrap();
    let mut manager = CpuLimiterManager::default();
    let key = |creation, path: &str| ProcessTargetKey::new(42, creation, Path::new(path));
    for (owner, skipped) in [
        (None, 1),
        (Some(key(7, "c:/APPS/encoder.exe")), 0),
        (Some(key(8, "c:/APPS/encoder.exe")), 1),
        (Some(key(7, "c:/Other/encoder.exe")), 1),
    ] {
        let status = manager.update(
            &mut controller,
            DutyLimiterCycle {
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                process_guard: &Default::default(),
                affinity_targets: &owner.into_iter().collect(),
            },
            &mut CycleObservations::with_processes(vec![process.clone()]),
            &mut ActionLog::default(),
        );
        assert_eq!(status.skipped_processes, skipped);
        assert_eq!(status.tracked_processes, 0);
    }
}

#[test]
fn unverified_foreground_executable_pauses_focus_dependent_limits() {
    let process_id = std::process::id();
    let process = ProcessInfo {
        id: process_id,
        creation_time: None,
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: "test process".to_owned(),
        image_path: None,
    };
    let mut manager = CpuLimiterManager::default();
    let (key, limited) = limited_process(42);
    manager.limited.insert(key, limited);
    let mut controller =
        CpuLimiterController::new(Arc::new(Mutex::new(SuspensionController::default()))).unwrap();
    let mut action_log = ActionLog::default();
    let mut settings = CpuLimiterSettings {
        enabled: true,
        focus_allowed_cpu_time_percent: 100,
        visible_window_allowed_cpu_time_percent: 25,
        background_allowed_cpu_time_percent: 25,
        rules: vec![rule()],
    };
    let mut update = |settings: &CpuLimiterSettings, foreground_source: fn() -> Option<u32>| {
        let mut observations = CycleObservations::with_processes(vec![process.clone()])
            .with_foreground_source(foreground_source);
        manager.update(
            &mut controller,
            DutyLimiterCycle {
                process_guard: &Default::default(),
                settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                affinity_targets: &BTreeSet::new(),
            },
            &mut observations,
            &mut action_log,
        )
    };

    let foreground = || Some(std::process::id());
    assert!(update(&settings, foreground).observation_paused);

    settings.visible_window_allowed_cpu_time_percent = 100;
    assert!(update(&settings, foreground).observation_paused);

    settings.focus_allowed_cpu_time_percent = 25;
    settings.visible_window_allowed_cpu_time_percent = 25;
    assert!(!requires_foreground_observation(&settings));
    assert!(!requires_visible_window_observation(&settings));
    let independent = update(&settings, || {
        panic!("uniform limits do not need foreground")
    });
    assert!(!independent.observation_paused);
    assert_eq!(independent.scanned_processes, 1);
    assert!(manager.limited.is_empty());
    let restored = action_log.entries();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].process_id, Some(42));
    assert_eq!(restored[0].result, ActionLogResult::Restored);
}

#[test]
fn only_confirmed_release_is_reported_as_restored() {
    let (key, process) = limited_process(42);
    let mut limited = BTreeMap::from([(key.clone(), process)]);
    let managed_keys = BTreeSet::from([key.clone()]);
    let mut action_log = ActionLog::default();

    retain_owned_limits(
        &mut limited,
        &BTreeMap::new(),
        |key| managed_keys.contains(key),
        &mut action_log,
    );

    assert!(limited.contains_key(&key));
    assert!(action_log.entries().is_empty());

    retain_owned_limits(&mut limited, &BTreeMap::new(), |_| false, &mut action_log);

    assert!(limited.is_empty());
    let entries = action_log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_id, Some(42));
    assert_eq!(entries[0].process_name, "encoder.exe");
    assert_eq!(entries[0].result, ActionLogResult::Restored);
}

#[test]
fn activation_detail_identifies_automatic_thread_fallback_once() {
    assert_eq!(
        limiter_activation_detail(CpuLimiterActivation::Job(1)),
        "Set the managed app group's Allowed CPU Time target to 1%."
    );
    assert_eq!(
            limiter_activation_detail(CpuLimiterActivation::ThreadFallback(1)),
            "Set the managed app group's Allowed CPU Time target to 1%. Automatic thread fallback was used because Windows kept the app in another Job Object."
        );
    assert_eq!(
        limiter_activation_detail(CpuLimiterActivation::AncestorJob(1)),
        "Managed under its ancestor app group's CPU Limiter target."
    );
}
