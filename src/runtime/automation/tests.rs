use super::*;
use std::sync::Arc;

use crate::action_log::{ActionLogFeature, ActionLogResult};
use crate::application::settings::{RuntimeSettingsSnapshot, SettingsRevision};
use crate::config::{
    AppSuspensionRule, ByFocusRule, ByRunningAppRule, ByTimeRule, CpuAllocationRule,
    CpuLimiterRule, ExecutableSelector, ProcessRuleMode, ProcessThreadPrioritySetting,
    TimerResolutionRule, WeekdaySetting,
};

mod cpu_allocation_placement;
pub(super) mod idle_profile;
mod instance_limits_native;
mod keep_running_native;
mod memory_trim_native;
mod power_plan;
mod priority_control_native;
mod visibility_baseline;
#[cfg(not(miri))]
mod worker_lifecycle;

// The Host visibility test runs in its own process with a single worker.
pub(super) static CLASSIFIER_SAMPLES: AtomicU64 = AtomicU64::new(0);

impl RuntimeHandle {
    pub(crate) fn classifier_samples_for_test(&self) -> (u64, Duration) {
        (
            CLASSIFIER_SAMPLES.load(Ordering::Relaxed),
            BOTTLENECK_CLASSIFIER_REFRESH_INTERVAL,
        )
    }

    pub(crate) fn worker_wake_for_test(&self) -> (Option<thread::ThreadId>, u64) {
        let worker = lock_unpoisoned(&self.thread)
            .as_ref()
            .filter(|handle| !handle.is_finished())
            .map(|handle| handle.thread().id());
        (worker, self.shared.lock_state().change_generation)
    }
}

#[test]
fn priority_policy_skips_the_live_recovery_helper_without_relocking_its_journal() {
    use crate::features::priority_control::skip_priority_target;
    crate::backend::crash_recovery::with_test_watchdog(|id| {
        let current = std::process::id();
        assert!(skip_priority_target(id, current));
        assert!(skip_priority_target(current, current));
        assert!(skip_priority_target(0, current));
        assert!(!skip_priority_target(current.wrapping_add(1), current));
    });
}

fn runtime_settings(snapshot: Settings) -> RuntimeSettingsSnapshot {
    runtime_settings_with_runtime_and_persisted_revisions(
        snapshot,
        SettingsRevision::initial(),
        SettingsRevision::initial(),
    )
}

#[test]
fn resource_thresholds_alone_keeps_automation_alive_without_power_plan_rules() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    assert!(!automation_worker_required(&settings));
    settings.resource_thresholds.enabled = true;
    settings
        .resource_thresholds
        .rules
        .push(crate::config::ResourceThresholdsRule::new(
            r"C:\Apps\test.exe".into(),
        ));
    assert!(automation_worker_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeWithOptionalSession)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::SuspendResume
    ));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::SessionChanged
    ));
    for event in [
        WindowsAutomationEvent::ForegroundChanged,
        WindowsAutomationEvent::WindowCreated,
    ] {
        assert!(!windows_event_wake_required(&settings, event));
    }
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));
    assert!(!power_plan_checks_required(&settings));
    settings.battery_profile_mut();
    settings.resource_thresholds.rules[0].enabled = false;
    assert!(!automation_worker_required(&settings));
    assert_eq!(windows_event_watcher_mode(&settings), None);
    for event in [
        WindowsAutomationEvent::PowerChanged,
        WindowsAutomationEvent::SessionChanged,
    ] {
        assert!(!windows_event_wake_required(&settings, event));
    }
    settings.resource_thresholds.rules[0].enabled = true;
    settings.general.enabled = false;
    assert!(!automation_worker_required(&settings));
    assert_eq!(windows_event_watcher_mode(&settings), None);
}

#[test]
fn restored_session_notifications_leave_temporary_sleep_prevention_running() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.resource_thresholds.enabled = true;
    settings
        .resource_thresholds
        .rules
        .push(crate::config::ResourceThresholdsRule::new(
            r"C:\Apps\test.exe".into(),
        ));
    let shared = shared_automation_state(settings);
    let mut manager = SleepPreventionManager::default();
    let now = Instant::now();
    manager.set_temporary(
        TemporarySleepPrevention::KeepAwake,
        TemporarySleepPreventionDuration::from_minutes(17),
        now,
    );
    let before = shared.lock_state().change_generation;
    notify_windows_event(
        &shared,
        WindowsAutomationEvent::SessionNotificationsRestored,
    );
    notify_windows_event(
        &shared,
        WindowsAutomationEvent::SessionNotificationsRestored,
    );
    let snapshot = automation_snapshot(&shared).unwrap();
    assert_eq!(snapshot.change_generation, before + 1);
    let events = snapshot.wake_events;
    assert!(events.resource_thresholds_observations_interrupted());
    assert!(!events.session_changed);
    assert!(!manager.end_temporary_if_due(
        now,
        events.temporary_sleep_prevention_interrupted_at.is_none()
    ));
    notify_windows_event(&shared, WindowsAutomationEvent::SessionChanged);
    let events = automation_snapshot(&shared).unwrap().wake_events;
    assert!(manager.end_temporary_if_due(
        now,
        events.temporary_sleep_prevention_interrupted_at.is_none()
    ));
}

#[test]
fn sleep_prevention_rules_use_shared_settings_and_only_needed_events() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.theme_mode = AppThemeMode::Amoled;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.sleep_prevention.enabled = true;
    assert!(!automation_worker_required(&settings));
    assert_eq!(windows_event_watcher_mode(&settings), None);
    settings.battery_profile_mut().sleep_prevention.enabled = false;
    settings
        .sleep_prevention
        .rules
        .push(crate::config::SleepPreventionRule {
            enabled: true,
            selector: r"C:\Apps\worker.exe".into(),
            keep_display_on: false,
        });
    assert!(automation_worker_required(&settings));
    assert!(windows_event_watcher_required(&settings));
    for event in [
        WindowsAutomationEvent::SuspendResume,
        WindowsAutomationEvent::SessionChanged,
        WindowsAutomationEvent::WindowCreated,
    ] {
        assert!(windows_event_wake_required(&settings, event));
    }
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::ForegroundChanged,
    ));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged,
    ));
    assert!(!power_plan_checks_required(&settings));
    assert_eq!(input_hook_config(&settings), InputHookConfig::default());
    settings.sleep_prevention.rules[0].enabled = false;
    assert!(!automation_worker_required(&settings));
}

#[test]
fn temporary_sleep_events_wake_an_accepting_worker_even_before_status_is_published() {
    let shared = shared_automation_state(Settings::default());
    notify_temporary_sleep_watcher(&shared, true);
    assert_eq!(
        automation_snapshot(&shared).unwrap().wake_events,
        AutomationWakeEvents::default()
    );
    lock_unpoisoned(&shared.state).worker_accepting_work = true;
    let initial = automation_snapshot(&shared).unwrap();
    notify_temporary_sleep_watcher(&shared, false);
    let stopped = automation_snapshot(&shared).unwrap();
    assert_eq!(stopped.change_generation, initial.change_generation + 1);
    assert_eq!(stopped.wake_events, AutomationWakeEvents::default());
    let before_interruption = Instant::now();
    notify_temporary_sleep_watcher(&shared, true);
    let interrupted = automation_snapshot(&shared).unwrap();
    assert_eq!(interrupted.change_generation, stopped.change_generation + 1);
    assert!(interrupted
        .wake_events
        .temporary_sleep_prevention_interrupted_at
        .is_some_and(|time| time >= before_interruption));
}

#[test]
fn restored_watcher_retains_a_coalesced_rule_watcher_loss() {
    let shared = shared_automation_state(Settings::default());
    set_windows_event_watcher_active(&shared, true);
    set_windows_event_watcher_active(&shared, false);
    set_windows_event_watcher_active(&shared, true);

    let snapshot = automation_snapshot(&shared).unwrap();
    assert!(snapshot.windows_event_watcher_active);
    assert_eq!(
        snapshot.wake_events.windows_event_watcher_change,
        Some(WindowsEventWatcherChange::Lost)
    );
    assert!(snapshot
        .wake_events
        .temporary_sleep_prevention_interrupted_at
        .is_none());
}

#[test]
fn staged_sleep_prevention_start_rechecks_shutdown_and_clear_can_release() {
    use TemporarySleepPrevention::{KeepAwake, KeepDisplayOn};

    let shared = shared_automation_state(Settings::default());
    let mut runner = RuntimeCore::default();
    let requested_at = Instant::now();
    let duration = TemporarySleepPreventionDuration::from_minutes(17);
    let command = |kind, duration| {
        ProcessControlCommand::TemporarySleepPrevention(TemporarySleepPreventionCommand {
            kind,
            duration,
            requested_at,
            result: sync_channel(1).0,
        })
    };
    let statuses = runner.run_process_control_commands(
        &shared,
        VecDeque::from([command(KeepDisplayOn, duration), command(KeepAwake, None)]),
        &mut CycleObservations::default(),
    );
    let [start, clear] = statuses.temporary_sleep_prevention.as_slice() else {
        panic!("both commands should be staged before shutdown");
    };
    runner.sleep_prevention_manager.set_temporary(
        KeepAwake,
        TemporarySleepPreventionDuration::from_minutes(60),
        requested_at,
    );
    assert!(matches!(
        commit_temporary_sleep_prevention(
            &shared,
            &mut runner.sleep_prevention_manager,
            start,
            None,
            || {
                shared.request_session_end();
                Ok(())
            },
        ),
        Err(RuntimeCommandError::RuntimeStopped)
    ));
    assert_eq!(
        runner.sleep_prevention_manager.temporary_wait(requested_at),
        Some(Duration::from_secs(3600))
    );
    assert!(matches!(
        commit_temporary_sleep_prevention(
            &shared,
            &mut runner.sleep_prevention_manager,
            clear,
            None,
            || panic!("clearing a request does not start a watcher"),
        ),
        Ok(TemporarySleepPreventionCommit::ReleaseForShutdown)
    ));
    let cleared = runner.release_sleep_prevention();
    assert!(!cleared.temporary.any_active());
    assert!(!cleared.system_requested && !cleared.display_requested);
}

#[test]
fn staged_sleep_prevention_start_rejects_both_snapshotted_and_pending_interruptions() {
    let requested_at = Instant::now();
    let command = TemporarySleepPreventionCommand {
        kind: TemporarySleepPrevention::KeepAwake,
        duration: TemporarySleepPreventionDuration::from_minutes(17),
        requested_at,
        result: sync_channel(1).0,
    };
    for interrupted_in_snapshot in [false, true] {
        let shared = shared_automation_state(Settings::default());
        let mut manager = SleepPreventionManager::default();
        let interrupted = interrupted_in_snapshot.then_some(requested_at);
        let start_watcher = || {
            if !interrupted_in_snapshot {
                shared
                    .lock_state()
                    .pending_events
                    .temporary_sleep_prevention_interrupted_at = Some(requested_at);
            }
            Ok(())
        };
        assert!(matches!(
            commit_temporary_sleep_prevention(
                &shared,
                &mut manager,
                &command,
                interrupted,
                start_watcher
            ),
            Err(RuntimeCommandError::CommandFailed(_))
        ));
        assert!(manager.temporary_wait(requested_at).is_none());
    }
}

#[test]
fn instance_balancing_owns_a_worker_and_context_events_without_process_scans() {
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Amoled;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.instance_balancing.enabled = true;
    assert!(!instance_balancing_required(&settings));
    settings
        .instance_balancing
        .rules
        .push(crate::config::InstanceBalancingRule {
            enabled: true,
            selector: r"C:\Apps\worker.exe".into(),
        });
    assert!(instance_balancing_required(&settings));
    assert!(automation_worker_required(&settings));
    assert!(windows_event_watcher_required(&settings));
    assert!(!process_appearance_scan_required(&settings));
    assert!(!power_plan_checks_required(&settings));
    for event in [
        WindowsAutomationEvent::SuspendResume,
        WindowsAutomationEvent::SessionChanged,
    ] {
        assert!(windows_event_wake_required(&settings, event));
    }
    settings.instance_balancing.rules[0].enabled = false;
    assert!(!automation_worker_required(&settings));
    assert!(!windows_event_watcher_required(&settings));
    settings.instance_balancing.rules[0].enabled = true;
    settings.general.enabled = false;
    assert!(!instance_balancing_required(&settings));
    assert!(!automation_worker_required(&settings));
}

fn runtime_settings_with_runtime_and_persisted_revisions(
    snapshot: Settings,
    runtime_revision: SettingsRevision,
    persisted_revision: SettingsRevision,
) -> RuntimeSettingsSnapshot {
    RuntimeSettingsSnapshot {
        runtime_revision,
        persisted_revision,
        value: Arc::new(snapshot),
    }
}

fn app_suspension_rule(executable_path: &str) -> AppSuspensionRule {
    AppSuspensionRule {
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

#[test]
fn process_appearance_detector_ignores_initial_snapshot() {
    let mut known = Vec::new();
    let mut current = vec![1, 2];

    assert!(!process_ids_have_new_entries(&mut known, &mut current));
    assert_eq!(known, [1, 2]);
}

#[test]
fn process_appearance_detector_reports_new_process_ids() {
    let mut known = vec![1, 2];
    let mut current = vec![3, 1, 0, 2, 3];
    let known_buffer = known.as_ptr();
    let current_buffer = current.as_ptr();

    assert!(process_ids_have_new_entries(&mut known, &mut current));
    assert_eq!(known, [1, 2, 3]);
    assert_eq!(known.as_ptr(), current_buffer);
    assert_eq!(current, [1, 2]);
    assert_eq!(current.as_ptr(), known_buffer);
}

#[test]
fn poisoned_automation_state_rejects_queued_and_new_commands() {
    let runtime = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let (result, receiver) = sync_channel(1);
    assert!(std::panic::catch_unwind(|| {
        let mut state = runtime.shared.state.lock().expect("healthy runtime state");
        state
            .process_control_commands
            .push_back(ProcessControlCommand::DynamicPriorityBoost {
                targets: Vec::new(),
                state: DynamicPriorityBoostState::Enabled,
                result,
            });
        panic!("interrupted command admission");
    })
    .is_err());

    let generation = runtime.status_generation();
    assert!(automation_snapshot(&runtime.shared).is_none());
    assert!(matches!(
        receiver.try_recv(),
        Ok(Err(RuntimeCommandError::RuntimeStopped))
    ));
    assert_eq!(
        runtime.sync_worker(None),
        Err(RuntimeCommandError::RuntimeStopped)
    );
    let status = runtime
        .status_snapshot_since(generation)
        .expect("published failure");
    assert!(status
        .worker_error
        .unwrap()
        .contains("runtime state failure"));
}

#[test]
fn shutdown_rejects_admission_while_existing_worker_is_draining() {
    let runtime = Arc::new(RuntimeHandle::start(&runtime_settings(Settings::default())));
    let (release, blocked) = sync_channel::<()>(1);
    *lock_unpoisoned(&runtime.thread) = Some(thread::spawn(move || {
        blocked.recv().map_err(|error| error.to_string())
    }));
    let (finished, done) = sync_channel(1);
    let stopping = Arc::clone(&runtime);
    let shutdown = thread::spawn(move || {
        let _ = finished.send(stopping.shutdown());
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !runtime.shared.lock_state().stop_requested && Instant::now() < deadline {
        thread::yield_now();
    }
    let (admitted, replied) = sync_channel(1);
    let accepting = Arc::clone(&runtime);
    let admission = thread::spawn(move || {
        let _ = admitted.send(accepting.sync_worker(None));
    });
    let result = replied.recv_timeout(Duration::from_secs(2));
    assert!(done.try_recv().is_err());
    release.send(()).expect("test worker still waiting");
    shutdown.join().expect("shutdown caller");
    admission.join().expect("admission caller");
    assert_eq!(result, Ok(Err(RuntimeCommandError::RuntimeStopped)));
    assert_eq!(done.try_recv(), Ok(Ok(())));
}

#[test]
fn shutdown_rejects_a_command_already_taken_from_the_queue() {
    let runtime = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let mut runner = RuntimeCore::for_worker(&runtime.shared).expect("idle runtime");
    let (result, receiver) = sync_channel(1);
    let commands = VecDeque::from([ProcessControlCommand::DynamicPriorityBoost {
        targets: Vec::new(),
        state: DynamicPriorityBoostState::Enabled,
        result,
    }]);
    runtime.shared.lock_state().stop_requested = true;
    runner.run_process_control_commands(
        &runtime.shared,
        commands,
        &mut CycleObservations::default(),
    );
    assert!(matches!(
        receiver.try_recv(),
        Ok(Err(RuntimeCommandError::RuntimeStopped))
    ));
}

#[test]
fn automation_worker_error_is_delivered_once() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    update_worker_error(
        &automation.shared,
        Some("Background automation worker stopped unexpectedly.".to_owned()),
    );

    let snapshot = automation
        .status_snapshot_since(1)
        .expect("worker failure advances status generation");
    assert_eq!(
        snapshot.worker_error.as_deref(),
        Some("Background automation worker stopped unexpectedly.")
    );
    assert!(lock_unpoisoned(&automation.shared.state)
        .status
        .worker_error
        .is_none());
    assert!(automation
        .status_snapshot_since(snapshot.generation)
        .is_none());
}

#[test]
fn power_plan_status_is_published_as_an_independent_runtime_segment() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let status = PowerPlanStatus {
        active_plan_read_error: None,
        adaptive_processor_power_error: None,
        adaptive_processor_power_waiting_for_source: true,
        apply_failed: false,
        restoring_previous: false,
        rule_index: Some(0),
        owner: Some(crate::power::decision::PowerPlanOwner::OrdinaryAutomation),
        current_guid: Some("current".to_owned()),
        target_guid: Some("target".to_owned()),
        decision_state: Some(crate::power::decision::DecisionState::ByCpuLoad),
        reason: Some("test".to_owned()),
        cpu_load_match: Some(crate::power::decision::ByCpuLoadMatch::Condition),
        competing_modes: Vec::new(),
    };

    let configured = Arc::new(Settings::default());
    let context = PowerPlanRuleContext {
        settings: Arc::clone(&configured),
        source: PowerSourceProfile::PluggedIn,
    };
    update_power_plan_status(&automation.shared, status.clone(), Some(&context));

    let snapshot = automation
        .status_snapshot_since(1)
        .expect("power-plan status advances the status generation");
    assert_eq!(snapshot.power_plan_status.as_ref(), &status);
    assert_eq!(snapshot.power_plan_rule_context, Some(context.clone()));
    update_power_plan_status(&automation.shared, status.clone(), Some(&context));
    assert!(automation
        .status_snapshot_since(snapshot.generation)
        .is_none());

    let mut generation = snapshot.generation;
    let replacement = Arc::new((*configured).clone());
    for context in [
        Some(PowerPlanRuleContext {
            settings: Arc::clone(&replacement),
            source: PowerSourceProfile::PluggedIn,
        }),
        Some(PowerPlanRuleContext {
            settings: replacement,
            source: PowerSourceProfile::OnBattery,
        }),
        None,
    ] {
        update_power_plan_status(&automation.shared, status.clone(), context.as_ref());
        let updated = automation
            .status_snapshot_since(generation)
            .expect("context-only changes advance the status generation");
        assert!(Arc::ptr_eq(
            &updated.power_plan_status,
            &snapshot.power_plan_status
        ));
        assert_eq!(updated.power_plan_rule_context, context);
        generation = updated.generation;
    }
}

#[test]
fn power_plan_action_logs_are_attributed_to_the_winning_rule_family() {
    use crate::power::decision::DecisionState;
    assert_eq!(
        power_plan_action_log_feature(DecisionState::ByFocus),
        Some(ActionLogFeature::ByFocus)
    );
    assert_eq!(
        power_plan_action_log_feature(DecisionState::ByRunningApp),
        Some(ActionLogFeature::ByRunningApp)
    );
    assert_eq!(
        power_plan_action_log_feature(DecisionState::ByCpuLoad),
        Some(ActionLogFeature::ByCpuLoad)
    );
    assert_eq!(
        power_plan_action_log_feature(DecisionState::ByActivityIdle),
        Some(ActionLogFeature::ByActivity)
    );
    assert_eq!(
        power_plan_action_log_feature(DecisionState::ByTime),
        Some(ActionLogFeature::ByTime)
    );
    assert_eq!(
        power_plan_action_log_feature(DecisionState::PausedWhilePluggedIn),
        None
    );
}

#[test]
fn action_log_survives_worker_replacement_and_clear_prevents_stale_publication() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let record = |runner: &mut RuntimeCore| {
        runner.action_log.record(
            ActionLogFeature::ByTime,
            None,
            "",
            ActionLogResult::Applied,
            "applied",
        );
    };
    let mut first = RuntimeCore::for_worker(&automation.shared).unwrap();
    record(&mut first);
    drop(first);
    let retired = automation
        .status_snapshot_since(1)
        .expect("retiring worker publishes its final action summary");
    assert_eq!(retired.action_log_entries.len(), 1);
    assert_eq!(
        retired.action_log_summaries[&ActionLogFeature::ByTime].successful_actions,
        1
    );

    let mut second = RuntimeCore::for_worker(&automation.shared).unwrap();
    record(&mut second);
    second.publish_action_log_if_changed(&automation.shared);
    let published = automation
        .status_snapshot_since(retired.generation)
        .expect("published action summary advances status generation");
    assert_eq!(published.action_log_entries.len(), 2);
    assert_eq!(published.action_log_entries[1].sequence, 2);
    assert_eq!(
        published.action_log_summaries[&ActionLogFeature::ByTime].successful_actions,
        2
    );

    automation.clear_action_log();

    let cleared = automation
        .status_snapshot_since(published.generation)
        .expect("clearing action summaries advances status generation");
    assert!(cleared.action_log_entries.is_empty());
    assert!(cleared.action_log_summaries.is_empty());

    record(&mut second);
    second.publish_action_log_if_changed(&automation.shared);
    assert!(automation
        .status_snapshot_since(cleared.generation)
        .is_none());
    drop(second);
    let third = RuntimeCore::for_worker(&automation.shared).unwrap();
    assert!(third.action_log.entries().is_empty());
    assert!(third.action_log.summaries().is_empty());
}

#[test]
fn runtime_handle_default_settings_start_no_worker() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));

    assert!(lock_unpoisoned(&automation.thread).is_none());
}

#[test]
fn worker_start_failure_rejects_admitted_work_and_allows_retry() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let generation = automation.status_generation();
    let (result, receiver) = sync_channel(1);
    let command = ProcessControlCommand::DynamicPriorityBoost {
        targets: Vec::new(),
        state: DynamicPriorityBoostState::Enabled,
        result,
    };
    let failure = automation
        .sync_worker_with_spawn(Some(command), |_| {
            Err(io::Error::other("simulated thread creation failure"))
        })
        .expect_err("command must report the startup failure");

    let detail = failure.to_string();
    assert!(detail.contains("simulated thread creation failure"));
    assert!(matches!(receiver.try_recv(), Ok(Err(error)) if error == failure));
    assert!(lock_unpoisoned(&automation.thread).is_none());
    {
        let state = lock_unpoisoned(&automation.shared.state);
        assert!(!state.worker_accepting_work);
        assert!(state.process_control_commands.is_empty());
    }
    let snapshot = automation
        .status_snapshot_since(generation)
        .expect("worker start failure must publish status");
    assert_eq!(snapshot.worker_error.as_deref(), Some(detail.as_str()));

    let retry = automation
        .request_dynamic_priority_boost_action(Vec::new(), DynamicPriorityBoostState::Enabled)
        .expect("another request can start the worker");
    assert!(matches!(
        retry.recv_timeout(Duration::from_secs(2)),
        Ok(Ok(batch)) if batch.results.is_empty()
    ));
}

#[test]
fn runtime_handle_rejects_commands_after_shutdown_starts() {
    let baseline = runtime_settings(Settings::default());
    let automation = RuntimeHandle::start(&baseline);
    automation.shutdown().expect("shutdown");

    let (memory_trim_result, _memory_trim_receiver) = sync_channel(1);
    let memory_trim_error = automation.request_memory_trim_now(memory_trim_result).err();
    let app_suspension_error = automation
        .request_app_suspension_path_action(r"C:\Apps\worker.exe", true)
        .err();
    let app_suspension_process_error = automation
        .request_app_suspension_process_action(Vec::new(), true)
        .err();
    let replacement = runtime_settings_with_runtime_and_persisted_revisions(
        Settings::default(),
        baseline.runtime_revision.next(),
        baseline.persisted_revision.next(),
    );
    automation.replace_settings(&replacement);
    assert_eq!(
        automation.sync_worker(None),
        Err(RuntimeCommandError::RuntimeStopped)
    );
    let dynamic_priority_boost_error = automation
        .request_dynamic_priority_boost_action(Vec::new(), DynamicPriorityBoostState::Enabled)
        .err();
    let termination_error = automation.request_process_termination(Vec::new()).err();

    let state = lock_unpoisoned(&automation.shared.state);
    assert_eq!(state.runtime_revision, baseline.runtime_revision);
    drop(state);
    assert_eq!(
        dynamic_priority_boost_error,
        Some(RuntimeCommandError::RuntimeStopped)
    );
    assert_eq!(memory_trim_error, Some(RuntimeCommandError::RuntimeStopped));
    assert_eq!(
        app_suspension_error,
        Some(RuntimeCommandError::RuntimeStopped)
    );
    assert_eq!(
        app_suspension_process_error,
        Some(RuntimeCommandError::RuntimeStopped)
    );
    assert_eq!(termination_error, Some(RuntimeCommandError::RuntimeStopped));
    assert!(lock_unpoisoned(&automation.thread).is_none());
}

#[test]
fn manual_memory_trim_request_starts_worker_and_always_replies() {
    use crate::memory_trim_values::MemoryTrimStatus;

    let mut settings = Settings::default();
    settings.general.enabled = false;
    settings.memory_trim.enabled = true;
    settings.memory_trim.process_working_set_threshold_mb = u64::MAX;
    let automation = RuntimeHandle::start(&runtime_settings(settings));
    assert!(lock_unpoisoned(&automation.thread).is_none());

    let (result, receiver) = sync_channel(1);
    automation
        .request_memory_trim_now(result)
        .expect("request should queue");
    let status = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should reply")
        .expect("runtime should process the request");

    assert!(!status.enabled);
    assert_eq!(status.trimmed_processes, 0);
    assert!(matches!(
        status.status,
        MemoryTrimStatus::ManualCompleted | MemoryTrimStatus::ForegroundUnknown
    ));
    automation.shutdown().expect("shutdown");
}

#[test]
fn process_memory_trim_reports_each_target_failure_with_automation_disabled() {
    let mut settings = Settings::default();
    settings.general.enabled = false;
    let automation = RuntimeHandle::start(&runtime_settings(settings));
    assert!(lock_unpoisoned(&automation.thread).is_none());
    let target = ProcessActionTarget {
        id: std::process::id(),
        name: "winderust.exe".into(),
        executable_path: std::env::current_exe().expect("current test executable"),
        creation_time: 0,
        session_id: None,
        is_service_account: None,
    };

    let idle_target = ProcessActionTarget {
        id: 0,
        ..target.clone()
    };
    let receiver = automation
        .request_process_memory_trim(vec![
            Ok(target),
            Err(ProcessActionTargetError::IdentityUnavailable),
            Ok(idle_target),
        ])
        .expect("request should queue");
    let outcome = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should reply")
        .expect("runtime should process the request");
    let access_denied = crate::control::process::ProcessControlError::AccessDenied(
        "Winderust cannot modify this process.".to_owned(),
    )
    .to_string();
    assert_eq!(
        outcome.results,
        [
            Err(access_denied.clone()),
            Err(ProcessActionTargetError::IdentityUnavailable.to_string()),
            Err(access_denied),
        ]
    );
    automation.shutdown().expect("shutdown");
}

#[test]
fn manual_memory_trim_uses_shared_settings_with_or_without_a_known_source() {
    use crate::memory_trim_values::MemoryTrimStatus;

    let mut settings = Settings::default();
    settings
        .battery_profile_mut()
        .memory_trim
        .exclude_foreground = false;
    let configured = Arc::new(settings);
    for plugged_in in [None, Some(true), Some(false)] {
        let mut runner = RuntimeCore::default();
        runner.note_settings(&configured, AutomationWakeEvents::default(), plugged_in);
        let (result, receiver) = sync_channel(1);
        let mut observations = CycleObservations::with_adaptive_cpu_sample(Vec::new(), None, None);
        runner.run_process_control_commands(
            &shared_automation_state((*configured).clone()),
            VecDeque::from([ProcessControlCommand::MemoryTrim { result }]),
            &mut observations,
        );
        let result = receiver.try_recv().unwrap().unwrap();
        assert_eq!(result.status, MemoryTrimStatus::ForegroundUnknown);
        assert!(!result.enabled);
    }
}

#[test]
fn only_a_bulk_trim_reply_suppresses_a_due_automatic_pass() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.memory_trim.enabled = true;
    settings.memory_trim.exclude_foreground = true;
    let shared = shared_automation_state(settings);
    let mut runner = RuntimeCore::default();
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut schedule = RefreshSchedule::default();
    schedule.set(
        RefreshDomain::MemoryTrim,
        true,
        MEMORY_TRIM_REFRESH_INTERVAL,
    );
    let mut observations = CycleObservations::with_adaptive_cpu_sample(Vec::new(), None, None);
    let (result, reply) = sync_channel(2);
    let bulk = runner.run_process_control_commands(
        &shared,
        VecDeque::from([ProcessControlCommand::MemoryTrim { result }]),
        &mut observations,
    );
    let status = reply.try_recv().unwrap().unwrap();
    assert_eq!(
        status.status,
        crate::memory_trim_values::MemoryTrimStatus::ForegroundUnknown
    );
    assert_eq!(bulk.memory_trim.as_ref(), Some(&status));
    assert_eq!(
        reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    );

    // Keep the deadline due to exercise suppression even if a wake rearmed the domain.
    assert!(schedule.is_due(&scheduler, RefreshDomain::MemoryTrim, now));
    run_scheduled_memory_trim(
        &shared,
        &schedule,
        &mut scheduler,
        now,
        bulk.memory_trim.is_some(),
        || panic!("a blocked manual pass must not trigger an automatic retry in the same pass"),
    );

    let (result, reply) = sync_channel(1);
    let selected = runner.run_process_control_commands(
        &shared,
        VecDeque::from([ProcessControlCommand::ProcessMemoryTrim {
            targets: Vec::new(),
            result,
        }]),
        &mut observations,
    );
    assert!(reply.try_recv().unwrap().unwrap().results.is_empty());
    run_scheduled_memory_trim(
        &shared,
        &schedule,
        &mut scheduler,
        now,
        selected.memory_trim.is_some(),
        MemoryTrimSnapshot::default,
    );
    assert_eq!(
        scheduler.remaining(RefreshDomain::MemoryTrim, now),
        MEMORY_TRIM_REFRESH_INTERVAL
    );
}

#[test]
fn process_termination_request_starts_worker_and_replies() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));

    let receiver = automation
        .request_process_termination(Vec::new())
        .expect("request should queue");
    let outcome = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should reply")
        .expect("runtime should process the request");

    assert_eq!(
        outcome.into_termination_result().unwrap_err(),
        "No process targets were available."
    );
    automation.shutdown().expect("shutdown");
}

#[track_caller]
fn assert_no_action_targets(request: Result<ProcessControlActionReceiver, RuntimeCommandError>) {
    let batch = request
        .expect("request should queue")
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should reply")
        .expect("runtime should process the batch");
    assert_eq!(
        batch.into_process_list_result(),
        Err(t!("process_list.no_action_targets").into_owned())
    );
}

#[test]
fn manual_process_actions_start_the_worker_and_reply_for_empty_targets() {
    #[track_caller]
    fn check(
        request: impl FnOnce(
            &RuntimeHandle,
        ) -> Result<ProcessControlActionReceiver, RuntimeCommandError>,
    ) {
        let runtime = RuntimeHandle::start(&runtime_settings(Settings::default()));
        assert_no_action_targets(request(&runtime));
        runtime.shutdown().expect("shutdown");
    }

    check(|runtime| {
        runtime
            .request_dynamic_priority_boost_action(Vec::new(), DynamicPriorityBoostState::Enabled)
    });
    check(|runtime| runtime.request_efficiency_mode_action(Vec::new(), true));
    check(|runtime| {
        runtime.request_thread_priority_action(Vec::new(), ProcessThreadPrioritySetting::Normal)
    });
    check(|runtime| runtime.request_io_priority_action(Vec::new(), ProcessIoPriority::Normal));
    check(|runtime| runtime.request_gpu_priority_action(Vec::new(), ProcessGpuPriority::Normal));
    check(|runtime| {
        runtime.request_memory_priority_action(Vec::new(), ProcessMemoryPriority::Normal)
    });
    check(|runtime| runtime.request_app_suspension_process_action(Vec::new(), true));
}

#[test]
fn empty_process_priority_request_leaves_no_override_to_restore() {
    let runtime = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let priority = ProcessPrioritySetting::Normal;
    assert_no_action_targets(runtime.request_process_priority_action(Vec::new(), priority));

    let result = runtime
        .request_restore_process_list_setting(
            Vec::new(),
            ProcessListSetting::ProcessPriority(priority),
        )
        .expect("restore should queue")
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should reply");
    assert!(matches!(
        result,
        Err(RuntimeCommandError::InvalidRequest(message))
            if message == t!("process_list.no_override_to_restore")
    ));
    runtime.shutdown().expect("shutdown");
}

#[test]
fn process_control_batch_summary_preserves_first_failure() {
    let result = ProcessControlBatchResult {
        results: vec![
            Ok(()),
            Err("first failure".to_owned()),
            Err("second failure".to_owned()),
        ],
    }
    .into_process_list_result()
    .expect_err("partial failure should be reported");

    assert_eq!(result, "2 of 3 process actions failed. first failure");
    assert!(ProcessControlBatchResult {
        results: vec![Ok(()), Ok(())],
    }
    .into_process_list_result()
    .is_ok());
    assert_eq!(
        ProcessControlBatchResult {
            results: Vec::new()
        }
        .into_process_list_result(),
        Err("No process targets were available.".to_owned())
    );
}

#[test]
fn process_control_command_queue_is_bounded_and_drained_on_shutdown() {
    fn assert_stopped_once<T>(receiver: Receiver<Result<T, RuntimeCommandError>>) {
        assert!(matches!(
            receiver.try_recv(),
            Ok(Err(RuntimeCommandError::RuntimeStopped))
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    // Exercise real admission while the worker waits for shutdown without executing commands.
    let (result, trim) = sync_channel(2);
    automation
        .sync_worker_with_spawn(
            Some(ProcessControlCommand::MemoryTrim { result }),
            |shared| {
                thread::Builder::new().spawn(move || {
                    let _stopped = shared
                        .changed
                        .wait_while(shared.lock_state(), |state| !state.stop_requested)
                        .unwrap();
                    Ok(())
                })
            },
        )
        .unwrap();
    let stop = automation.request_process_termination(Vec::new()).unwrap();
    let mut receivers = Vec::new();
    for _ in 2..PROCESS_CONTROL_COMMAND_QUEUE_CAPACITY {
        receivers.push(
            automation
                .request_dynamic_priority_boost_action(
                    Vec::new(),
                    DynamicPriorityBoostState::Enabled,
                )
                .unwrap(),
        );
    }
    assert_eq!(
        automation
            .shared
            .lock_state()
            .process_control_commands
            .len(),
        32
    );
    let (result, rejected) = sync_channel(1);
    assert_eq!(
        automation.request_memory_trim_now(result),
        Err(RuntimeCommandError::QueueFull)
    );
    assert_eq!(
        rejected.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    );
    automation.shutdown().expect("shutdown");
    automation.shutdown().expect("shutdown");
    assert_stopped_once(trim);
    assert_stopped_once(stop);
    for receiver in receivers {
        assert_stopped_once(receiver);
    }
}

#[test]
fn automation_snapshot_drains_process_commands_once_in_fifo_order() {
    use ProcessControlCommand::*;

    let shared = shared_automation_state(Settings::default());
    let commands = [
        ProcessPriority {
            targets: Vec::new(),
            priority: ProcessPrioritySetting::Normal,
            result: sync_channel(1).0,
        },
        EfficiencyMode {
            targets: Vec::new(),
            enabled: true,
            result: sync_channel(1).0,
        },
        DynamicPriorityBoost {
            targets: Vec::new(),
            state: DynamicPriorityBoostState::Enabled,
            result: sync_channel(1).0,
        },
        ThreadPriority {
            targets: Vec::new(),
            priority: ProcessThreadPrioritySetting::Normal,
            result: sync_channel(1).0,
        },
        IoPriority {
            targets: Vec::new(),
            priority: ProcessIoPriority::Normal,
            result: sync_channel(1).0,
        },
        GpuPriority {
            targets: Vec::new(),
            priority: ProcessGpuPriority::Normal,
            result: sync_channel(1).0,
        },
        MemoryPriority {
            targets: Vec::new(),
            priority: ProcessMemoryPriority::Normal,
            result: sync_channel(1).0,
        },
        AppSuspension {
            targets: Vec::new(),
            suspend: true,
            result: sync_channel(1).0,
        },
        AppSuspensionPathAction {
            executable_path: r"C:\Apps\app.exe".to_owned(),
            freeze: true,
            result: sync_channel(1).0,
        },
        MemoryTrim {
            result: sync_channel(1).0,
        },
        StopProcesses {
            targets: Vec::new(),
            result: sync_channel(1).0,
        },
    ];
    let expected = commands.each_ref().map(std::mem::discriminant);
    shared
        .lock_state()
        .process_control_commands
        .extend(commands);

    let snapshot = automation_snapshot(&shared).expect("active runtime");
    let received = snapshot
        .process_control_commands
        .iter()
        .map(std::mem::discriminant)
        .collect::<Vec<_>>();
    assert_eq!(received, expected);
    assert!(shared.lock_state().process_control_commands.is_empty());
}

#[test]
fn managed_process_state_keeps_an_otherwise_idle_worker_alive() {
    assert!(!automation_worker_can_exit(None, || false, || true));
    assert!(automation_worker_can_exit(None, || false, || false));
    assert!(!automation_worker_can_exit(
        None,
        || true,
        || panic!("already required")
    ));
}

#[test]
fn a_scheduled_wake_skips_exit_only_scans_even_when_due_now() {
    for delay in [Duration::ZERO, Duration::from_secs(1)] {
        assert!(!automation_worker_can_exit(
            Some(delay),
            || panic!("scheduled pass rescanned settings for exit"),
            || panic!("scheduled pass queried managed process state for exit"),
        ));
    }
}

#[test]
fn sleep_adjusts_only_the_deadlines_captured_before_publication() {
    let elapsed = Duration::from_secs(3);
    let retry = Duration::from_millis(400);
    assert_eq!(remaining_worker_wait(None, elapsed, None, false), None);
    assert_eq!(
        remaining_worker_wait(None, elapsed, None, true),
        Some(POWER_SOURCE_RECHECK_INTERVAL)
    );
    assert_eq!(
        remaining_worker_wait(None, elapsed, Some(retry), true),
        Some(retry)
    );
    assert_eq!(
        remaining_worker_wait(
            Some(elapsed + Duration::from_millis(10)),
            elapsed,
            Some(retry),
            true
        ),
        Some(Duration::from_millis(10)),
    );
    assert_eq!(
        remaining_worker_wait(Some(Duration::from_secs(1)), elapsed, Some(retry), false),
        Some(Duration::ZERO),
    );
}

#[test]
fn cpu_allocation_reconciliation_retry_backoff_is_bounded() {
    let mut interval = CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL;
    for expected in [2, 4, 8, 16, 32, 60, 60] {
        interval = next_cpu_allocation_reconciliation_retry_interval(interval);
        assert_eq!(interval, Duration::from_secs(expected));
    }
}

#[test]
fn worker_exit_commit_yields_to_a_concurrent_request_generation() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let original_generation = {
        let mut state = lock_unpoisoned(&automation.shared.state);
        state.worker_accepting_work = true;
        let generation = state.change_generation;
        state.change_generation = state.change_generation.wrapping_add(1);
        generation
    };

    assert!(!worker_exit_is_still_idle(
        &automation.shared,
        original_generation
    ));
    assert!(!commit_worker_exit(&automation.shared, original_generation));
    assert!(lock_unpoisoned(&automation.shared.state).worker_accepting_work);
    let current_generation = lock_unpoisoned(&automation.shared.state).change_generation;
    assert!(commit_worker_exit(&automation.shared, current_generation));
    assert!(!lock_unpoisoned(&automation.shared.state).worker_accepting_work);
}

#[test]
fn unexpected_worker_exit_rejects_queued_commands() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let (result, receiver) = sync_channel(1);
    {
        let mut state = lock_unpoisoned(&automation.shared.state);
        state.worker_accepting_work = true;
        state
            .process_control_commands
            .push_back(ProcessControlCommand::DynamicPriorityBoost {
                targets: Vec::new(),
                state: DynamicPriorityBoostState::Enabled,
                result,
            });
    }

    drop(AutomationWorkerExitGuard {
        shared: &automation.shared,
    });

    assert!(!lock_unpoisoned(&automation.shared.state).worker_accepting_work);
    assert!(matches!(
        receiver.recv_timeout(Duration::from_secs(1)),
        Ok(Err(RuntimeCommandError::WorkerExited))
    ));
}

#[test]
fn committed_worker_exit_leaves_newer_commands_for_the_replacement() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let (result, receiver) = sync_channel(1);
    {
        let mut state = lock_unpoisoned(&automation.shared.state);
        state.worker_accepting_work = false;
        state
            .process_control_commands
            .push_back(ProcessControlCommand::ThreadPriority {
                targets: Vec::new(),
                priority: ProcessThreadPrioritySetting::Normal,
                result,
            });
    }

    drop(AutomationWorkerExitGuard {
        shared: &automation.shared,
    });

    assert_eq!(
        lock_unpoisoned(&automation.shared.state)
            .process_control_commands
            .len(),
        1
    );
    assert!(matches!(
        receiver.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
}

#[test]
fn worker_exit_clears_the_last_instance_balancing_rule_status() {
    let shared = shared_automation_state(Settings::default());
    let rule = crate::config::InstanceBalancingRule {
        enabled: true,
        selector: r"C:\Apps\example.exe".into(),
    };
    {
        let mut state = lock_unpoisoned(&shared.state);
        let status = &mut Arc::make_mut(&mut state.status.feature_status).instance_balancing;
        status.enabled = true;
        status.record_rule(
            Arc::new(rule.clone()),
            ActionLogResult::Applied,
            InstanceBalancingDetail::Assigned(2),
        );
    }
    drop(AutomationWorkerExitGuard { shared: &shared });
    let state = lock_unpoisoned(&shared.state);
    assert_eq!(
        state
            .status
            .feature_status
            .instance_balancing
            .rule_result(&rule),
        None
    );
    assert_eq!(shared.status_generation.load(Ordering::Acquire), 1);
}

#[test]
fn runtime_handle_shutdown_surfaces_thread_panic() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    {
        let mut thread = lock_unpoisoned(&automation.thread);
        *thread = Some(std::thread::spawn(|| -> Result<(), String> {
            panic!("simulated worker panic");
        }));
    }

    let error = automation
        .shutdown()
        .expect_err("worker panic should surface on shutdown");
    assert!(error.contains("panicked during shutdown"));
}

#[test]
fn worker_panic_stops_admission_even_without_poisoning_shared_state() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let shared = Arc::clone(&automation.shared);
    let crashed = thread::spawn(move || {
        let _exit = AutomationWorkerExitGuard { shared: &shared };
        panic!("simulated panic while owning runtime state");
    });
    assert!(crashed.join().is_err());
    assert!(!automation.shared.state.is_poisoned());

    assert_eq!(
        automation.sync_worker_with_spawn(None, |_| panic!("must not start a replacement worker")),
        Err(RuntimeCommandError::RuntimeStopped)
    );
    assert!(automation.shared.lock_state().status.worker_error.is_some());
}

#[test]
fn process_appearance_detector_does_not_report_only_exits() {
    let mut known = vec![1, 2, 3];

    assert!(!process_ids_have_new_entries(
        &mut known,
        &mut vec![2, 0, 2, 1]
    ));
    assert_eq!(known, [1, 2]);
}

#[test]
fn process_appearance_scan_sleeps_when_process_features_are_off() {
    let settings = Settings::default();

    assert!(!process_appearance_scan_required(&settings));
}

#[test]
fn foreground_lookup_runs_only_for_configured_by_focus() {
    let mut settings = Settings::default();

    assert!(!by_focus_required(&settings));

    settings.by_focus.enabled = true;
    assert!(!by_focus_required(&settings));

    settings.by_focus.rules.push(ByFocusRule {
        enabled: true,
        name: "editor.exe".to_owned(),
        selector: ExecutableSelector::ExactPath {
            executable_path: String::new(),
        },
        power_plan_guid: None,
    });
    assert!(!by_focus_required(&settings));

    settings.by_focus.rules[0].power_plan_guid = Some("active-guid".to_owned());
    assert!(!by_focus_required(&settings));

    settings.by_focus.rules[0].selector = ExecutableSelector::ExactPath {
        executable_path: "editor.exe".to_owned(),
    };
    assert!(!by_focus_required(&settings));

    settings.by_focus.rules[0].selector = ExecutableSelector::ExactPath {
        executable_path: r"C:\Apps\editor.exe".to_owned(),
    };
    assert!(by_focus_required(&settings));

    settings.by_focus.rules[0].selector = ExecutableSelector::ExactName {
        executable_name: "editor.exe".to_owned(),
    };
    assert!(by_focus_required(&settings));

    settings.by_focus.rules[0].enabled = false;
    assert!(!by_focus_required(&settings));
}

#[test]
fn enabled_empty_rule_features_do_not_poll() {
    let mut settings = Settings::default();
    settings.app_suspension.enabled = true;
    settings.cpu_sets_soft.enabled = true;
    settings.cpu_limiter.enabled = true;
    settings.by_running_app.enabled = true;
    settings.timer_resolution.enabled = true;
    settings.by_focus.enabled = true;

    assert!(!automation_worker_required(&settings));

    settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(" "));
    settings.cpu_sets_soft.rules.push(CpuAllocationRule {
        enabled: true,
        selector: " ".into(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: crate::cpu_topology::test_selection(1),
        background_selection: crate::cpu_topology::test_selection(1),
    });
    settings.cpu_limiter.rules.push(CpuLimiterRule {
        enabled: true,
        selector: " ".into(),
        focus_mode: ProcessRuleMode::Disabled,
        visible_window_mode: ProcessRuleMode::Disabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    });
    settings.by_running_app.rules.push(ByRunningAppRule {
        enabled: true,
        name: "Empty".to_owned(),
        selector: ExecutableSelector::ExactPath {
            executable_path: " ".to_owned(),
        },
        power_plan_guid: Some("active-guid".to_owned()),
    });
    settings.timer_resolution.rules.push(TimerResolutionRule {
        enabled: true,
        selector: " ".to_owned().into(),
        desired_100ns: 5_000,
    });
    settings.by_focus.rules.push(ByFocusRule {
        enabled: true,
        name: "Empty".to_owned(),
        selector: ExecutableSelector::ExactPath {
            executable_path: " ".to_owned(),
        },
        power_plan_guid: Some("active-guid".to_owned()),
    });

    assert!(!app_suspension_required(&settings));
    assert!(!cpu_sets_soft_required(&settings));
    assert!(!cpu_limiter_required(&settings));
    assert!(!by_running_app_required(&settings));
    assert!(!timer_resolution_required(&settings));
    assert!(!by_focus_required(&settings));
    assert!(!process_appearance_scan_required(&settings));
    assert!(!event_driven_process_work_required(&settings));
    assert!(!automation_worker_required(&settings));
}

#[test]
fn enabled_nonempty_rule_features_require_runtime_work() {
    let mut settings = Settings::default();
    settings.app_suspension.enabled = true;
    settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\chat.exe"));
    settings.cpu_sets_soft.enabled = true;
    settings.cpu_sets_soft.rules.push(CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: crate::cpu_topology::test_selection(1),
        background_selection: crate::cpu_topology::test_selection(1),
    });
    settings.cpu_limiter.enabled = true;
    settings.cpu_limiter.rules.push(CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_mode: ProcessRuleMode::Disabled,
        visible_window_mode: ProcessRuleMode::Disabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    });
    settings.by_running_app.enabled = true;
    settings.by_running_app.rules.push(ByRunningAppRule {
        enabled: true,
        name: "Chat".to_owned(),
        selector: ExecutableSelector::ExactPath {
            executable_path: r"C:\Apps\chat.exe".to_owned(),
        },
        power_plan_guid: Some("active-guid".to_owned()),
    });
    settings.timer_resolution.enabled = true;
    settings.timer_resolution.rules.push(TimerResolutionRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".to_owned().into(),
        desired_100ns: 5_000,
    });
    settings.by_focus.enabled = true;
    settings.by_focus.rules.push(ByFocusRule {
        enabled: true,
        name: "Chat".to_owned(),
        selector: ExecutableSelector::ExactPath {
            executable_path: r"C:\Apps\chat.exe".to_owned(),
        },
        power_plan_guid: Some("active-guid".to_owned()),
    });

    assert!(app_suspension_required(&settings));
    assert!(cpu_sets_soft_required(&settings));
    assert!(cpu_limiter_required(&settings));
    assert!(by_running_app_required(&settings));
    assert!(timer_resolution_required(&settings));
    assert!(by_focus_required(&settings));
    assert!(process_appearance_scan_required(&settings));
    assert!(event_driven_process_work_required(&settings));
    assert!(automation_worker_required(&settings));

    settings.by_running_app.rules[0].selector = ExecutableSelector::ExactPath {
        executable_path: "chat.exe".to_owned(),
    };
    assert!(!by_running_app_required(&settings));

    settings.by_running_app.rules[0].selector = ExecutableSelector::ExactName {
        executable_name: "chat.exe".to_owned(),
    };
    assert!(by_running_app_required(&settings));
}

#[test]
fn all_unlimited_cpu_limiter_rules_do_not_require_runtime_work() {
    let mut settings = Settings::default();
    settings.cpu_limiter.enabled = true;
    settings.cpu_limiter.focus_allowed_cpu_time_percent = 100;
    settings.cpu_limiter.visible_window_allowed_cpu_time_percent = 100;
    settings.cpu_limiter.background_allowed_cpu_time_percent = 100;
    settings.cpu_limiter.rules.push(CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_mode: ProcessRuleMode::Default,
        visible_window_mode: ProcessRuleMode::Default,
        background_mode: ProcessRuleMode::Default,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    });

    assert!(!cpu_limiter_required(&settings));
    assert!(!process_appearance_scan_required(&settings));

    settings.cpu_limiter.rules[0].background_mode = ProcessRuleMode::Enabled;
    settings.cpu_limiter.rules[0].background_allowed_cpu_time_percent = 5;

    assert!(cpu_limiter_required(&settings));
    assert!(process_appearance_scan_required(&settings));
}

#[test]
fn cpu_sets_soft_owns_duplicate_cpu_allocation_rules() {
    let mut settings = Settings::default();
    let rule = CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: crate::cpu_topology::test_selection(1),
        background_selection: crate::cpu_topology::test_selection(1),
    };
    settings.cpu_sets_soft.rules.push(rule.clone());
    settings.processor_affinity_hard.rules.push(rule);

    assert!(processor_affinity_hard_settings(&settings).rules.is_empty());
    settings.processor_affinity_hard.enabled = true;
    assert!(!processor_affinity_hard_required(&settings));
}

#[test]
fn explicit_cpu_allocation_source_wait_accounts_for_configured_soft_precedence() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    let rule = CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: crate::cpu_topology::test_selection(1),
        background_selection: crate::cpu_topology::test_selection(1),
    };
    let mut disabled_soft = rule.clone();
    disabled_soft.enabled = false;
    settings
        .battery_profile_mut()
        .cpu_sets_soft
        .rules
        .push(disabled_soft.clone());
    assert!(cpu_allocation_source_difference(&settings).is_none());
    settings.processor_affinity_hard.enabled = true;
    settings.processor_affinity_hard.rules.push(rule);
    settings.battery_profile_mut().processor_affinity_hard =
        settings.processor_affinity_hard.clone();
    let waiting = cpu_allocation_source_difference(&settings).unwrap();
    assert!(!waiting.soft && waiting.hard);
    assert!(processor_affinity_hard_required(&settings));
    assert!(!processor_affinity_hard_required(
        settings.battery_profile()
    ));
    assert!(!process_appearance_scan_required_for_runtime(
        &settings, false, false, false, false, false
    ));
    settings.cpu_sets_soft.rules.push(disabled_soft);
    assert!(cpu_allocation_source_difference(&settings).is_none());
}

#[test]
fn explicit_cpu_allocation_rules_exclude_only_active_usable_rules() {
    let mut settings = Settings::default();
    settings.cpu_sets_soft.enabled = true;
    settings.cpu_sets_soft.rules.push(CpuAllocationRule {
        enabled: true,
        selector: r"  C:\Apps\soft.exe ".into(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: crate::cpu_topology::test_selection(1),
        background_selection: crate::cpu_topology::test_selection(1),
    });
    let mut alternate = Settings::default();
    alternate.processor_affinity_hard.enabled = true;
    alternate
        .processor_affinity_hard
        .rules
        .push(CpuAllocationRule {
            selector: r"C:\Apps\hard.exe".into(),
            ..settings.cpu_sets_soft.rules[0].clone()
        });
    settings.processor_affinity_hard.enabled = true;
    settings
        .processor_affinity_hard
        .rules
        .push(CpuAllocationRule {
            enabled: false,
            selector: r"C:\Apps\disabled.exe".into(),
            focus_selection: crate::cpu_topology::test_selection(1),
            visible_window_selection: crate::cpu_topology::test_selection(1),
            background_selection: crate::cpu_topology::test_selection(1),
        });
    settings
        .processor_affinity_hard
        .rules
        .push(CpuAllocationRule {
            enabled: true,
            selector: r"C:\Apps\empty.exe".into(),
            focus_selection: crate::cpu_topology::test_selection(0),
            visible_window_selection: crate::cpu_topology::test_selection(0),
            background_selection: crate::cpu_topology::test_selection(0),
        });

    let rules = explicit_cpu_allocation_rules(&settings, None);
    assert_eq!(rules, [settings.cpu_sets_soft.rules.as_slice()]);
    assert!(cpu_allocation::contains_process(
        &rules,
        r"C:\Apps\soft.exe "
    ));
    assert!(!cpu_allocation::contains_process(
        &rules,
        r"C:\Apps\soft.exe"
    ));
    assert_eq!(
        explicit_cpu_allocation_rules(&settings, Some(&alternate)),
        [
            settings.cpu_sets_soft.rules.as_slice(),
            alternate.processor_affinity_hard.rules.as_slice()
        ]
    );
}

#[test]
fn only_active_priority_controls_request_visible_windows() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.gpu_priority.visible_window_detection_enabled = true;
    settings.io_priority.enabled = true;
    settings.io_priority.visible_window_detection_enabled = false;
    let needed = |settings: &Settings, blocked| {
        PriorityPlan::new(settings, settings, Some(true), true, false, blocked)
            .needs_visible_windows(settings)
    };
    assert!(!needed(&settings, false));
    settings.gpu_priority.enabled = true;
    assert!(needed(&settings, false));
    assert!(!needed(&settings, true));
}

#[test]
fn priority_plan_keeps_each_domain_independent_across_source_changes() {
    fn enablement(settings: &mut Settings) -> [&mut bool; 7] {
        [
            &mut settings.efficiency_mode.enabled,
            &mut settings.process_priority.enabled,
            &mut settings.thread_priority.enabled,
            &mut settings.dynamic_priority_boost.enabled,
            &mut settings.io_priority.enabled,
            &mut settings.gpu_priority.enabled,
            &mut settings.memory_priority.enabled,
        ]
    }
    for selected in 0..7 {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.efficiency_mode.background_efficiency_mode = true;
        *enablement(settings.battery_profile_mut())[selected] = true;
        let plan = |source, watcher, changed, blocked| {
            PriorityPlan::new(
                &settings,
                active_power_source_settings(&settings, source),
                source,
                watcher,
                changed,
                blocked,
            )
        };
        let ac = plan(Some(true), false, false, false);
        assert!(!ac.any_active() && ac.source_recheck());
        assert!(!plan(Some(true), true, false, false).source_recheck());

        let battery = plan(Some(false), false, false, false);
        assert!(battery.any_active() && !battery.source_recheck());
        let paused = plan(Some(false), false, false, true);
        assert!(!paused.any_active() && paused.source_recheck());
        let unknown = plan(None, true, true, false);
        assert!(!unknown.any_active() && unknown.source_recheck());
        let schedules = |plan: PriorityPlan| {
            [
                plan.efficiency_mode,
                plan.process_priority,
                plan.thread_priority,
                plan.dynamic_priority_boost,
                plan.io_priority,
                plan.gpu_priority,
                plan.memory_priority,
            ]
        };
        for (index, (active, waiting)) in schedules(battery)
            .into_iter()
            .zip(schedules(unknown))
            .enumerate()
        {
            assert_eq!(active.active, index == selected);
            assert_eq!(active.refresh_required, index == selected);
            assert_eq!(waiting.waiting_for_source, index == selected);
            assert!(
                waiting.refresh_required,
                "a transition must withdraw obsolete claims"
            );
        }
    }
}

#[test]
fn priority_plan_ignores_inactive_efficiency_mode_tiers_on_an_unknown_source() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    let battery = &mut settings.battery_profile_mut().efficiency_mode;
    battery.enabled = true;
    battery.background_efficiency_mode = false;
    let plan = PriorityPlan::new(&settings, &settings, None, false, false, false);
    assert!(!plan.any_active() && !plan.source_recheck());
    assert!(!plan.efficiency_mode.waiting_for_source);
}

#[test]
fn blocked_recovery_pauses_priority_scans_but_keeps_withdrawals_and_source_checks() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.process_priority.enabled = true;
    settings.battery_profile_mut().process_priority.enabled = false;
    let schedule = |source, watcher, changed, blocked| {
        PriorityPlan::new(
            &settings,
            active_power_source_settings(&settings, source),
            source,
            watcher,
            changed,
            blocked,
        )
        .process_priority
    };
    let healthy = schedule(Some(true), false, false, false);
    assert!(healthy.active && healthy.refresh_required && !healthy.source_recheck);
    let paused = schedule(Some(true), false, false, true);
    assert!(!paused.active && !paused.refresh_required && paused.source_recheck);
    let watched = schedule(Some(true), true, false, true);
    assert!(!watched.active && !watched.refresh_required && !watched.source_recheck);
    let withdraw = schedule(Some(false), true, true, true);
    assert!(!withdraw.active && withdraw.refresh_required);
    let unknown = schedule(None, true, false, true);
    assert!(unknown.waiting_for_source && unknown.source_recheck && !unknown.refresh_required);
}

#[test]
fn blocked_recovery_does_not_wake_an_idle_worker_for_helper_checks() {
    let mut runner = RuntimeCore::default();
    let now = Instant::now();
    assert!(!runner.recovery_blocked());
    runner.pause_priority_updates(now);
    assert!(runner.recovery_blocked());
    let shared = shared_automation_state(Settings::default());
    for time in [now, now + Duration::from_secs(2)] {
        assert_eq!(runner.control_release_retry_delay(time), None);
        assert_eq!(runner.retry_control_releases(&shared, time), None);
    }
}

#[test]
fn priority_source_schedule_preserves_verified_and_common_policy_cadence() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.battery_profile_mut().process_priority.enabled = true;
    let schedule = |settings: &Settings, source, watcher, changed| {
        PriorityPlan::new(
            settings,
            active_power_source_settings(settings, source),
            source,
            watcher,
            changed,
            false,
        )
        .process_priority
    };
    assert!(!schedule(&settings, Some(true), true, false).source_recheck);
    assert!(schedule(&settings, Some(true), false, false).source_recheck);
    assert!(schedule(&settings, Some(false), false, false).refresh_required);
    assert!(!schedule(&settings, Some(false), false, false).source_recheck);

    let entering = schedule(&settings, None, true, true);
    assert!(entering.refresh_required && entering.waiting_for_source && entering.source_recheck);
    assert!(!entering.active);
    let stable = schedule(&settings, None, false, false);
    assert!(!stable.refresh_required && stable.waiting_for_source && stable.source_recheck);

    settings.process_priority.enabled = true;
    settings
        .battery_profile_mut()
        .process_priority
        .background_priority = ProcessPrioritySetting::Idle;
    let differing_enabled = schedule(&settings, None, true, true);
    assert!(process_appearance_scan_required(&settings));
    assert!(!process_appearance_scan_required_for_runtime(
        &settings,
        false,
        false,
        false,
        differing_enabled.active,
        false
    ));

    settings.process_priority = settings.battery_profile().process_priority.clone();
    let common = schedule(&settings, None, false, false);
    assert!(common.refresh_required && !common.waiting_for_source && !common.source_recheck);
    assert!(process_appearance_scan_required_for_runtime(
        &settings,
        false,
        false,
        false,
        common.active,
        false
    ));
}

#[test]
fn efficiency_mode_source_difference_needs_an_enabled_policy() {
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    assert!(!efficiency_mode_policy_varies_by_source(&settings));
    let efficiency = &mut settings.battery_profile_mut().efficiency_mode;
    efficiency.enabled = true;
    efficiency.background_efficiency_mode = false;
    assert!(!efficiency_mode_policy_varies_by_source(&settings));

    settings
        .battery_profile_mut()
        .efficiency_mode
        .background_efficiency_mode = true;
    assert!(efficiency_mode_policy_varies_by_source(&settings));
    assert!(automation_worker_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));

    settings.efficiency_mode.enabled = true;
    assert!(!efficiency_mode_policy_varies_by_source(&settings));
    settings
        .battery_profile_mut()
        .efficiency_mode
        .visible_window_detection_enabled = true;
    assert!(efficiency_mode_policy_varies_by_source(&settings));
}

#[test]
fn timer_resolution_wakes_on_focus_for_usable_rules_in_either_profile() {
    use WindowsAutomationEvent::{ForegroundChanged, WindowCreated};

    let assert_focus = |settings: &Settings| {
        assert_eq!(
            windows_event_watcher_mode(settings),
            Some(WindowsEventWatcherMode::Full)
        );
        assert!(windows_event_wake_required(settings, ForegroundChanged));
        assert!(!windows_event_wake_required(settings, WindowCreated));
    };
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.timer_resolution.enabled = true;
    settings.timer_resolution.rules.push(TimerResolutionRule {
        enabled: true,
        selector: r"C:\Apps\editor.exe".to_owned().into(),
        desired_100ns: 10_000,
    });
    settings.general.accent.source = AccentColorSource::Windows;
    assert_focus(&settings);
    settings.general.accent.source = AccentColorSource::Custom;
    assert_focus(&settings);
    assert!(!timer_resolution_policy_varies_by_source(&settings));

    let battery = &mut settings.battery_profile_mut().timer_resolution;
    battery.rules[0].selector = r" C:\Apps\editor.exe".into();
    battery.rules.push(TimerResolutionRule {
        enabled: false,
        selector: r"C:\Apps\unused.exe".to_owned().into(),
        desired_100ns: 100_000,
    });
    assert!(!timer_resolution_policy_varies_by_source(&settings));
    assert_focus(&settings);
    settings.adaptive_engine.enabled = true;
    settings.battery_profile_mut().adaptive_engine.enabled = true;
    assert_focus(&settings);

    settings.battery_profile_mut().timer_resolution.rules[0].desired_100ns = 100_000;
    assert!(timer_resolution_policy_varies_by_source(&settings));
    assert_focus(&settings);

    let rule = &mut settings.battery_profile_mut().timer_resolution.rules[0];
    rule.desired_100ns = 10_000;
    rule.selector = "C:\\Apps\\editor.exe\u{3000}".into();
    assert!(timer_resolution_policy_varies_by_source(&settings));
    assert_focus(&settings);

    settings.battery_profile_mut().timer_resolution.enabled = false;
    assert!(timer_resolution_policy_varies_by_source(&settings));
    assert_focus(&settings);
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));

    settings.timer_resolution.rules[0].enabled = false;
    assert_eq!(windows_event_watcher_mode(&settings), None);
    assert!(!windows_event_wake_required(&settings, ForegroundChanged));
    settings.battery_profile_mut().timer_resolution.enabled = true;
    assert_focus(&settings);
}

#[test]
fn automation_worker_runs_for_adaptive_power_plan_alone() {
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.adaptive_engine.adaptive_processor_power_enabled = true;

    assert!(automation_worker_required(&settings));
    assert!(!adaptive_engine_process_required(&settings));
    assert!(!process_appearance_scan_required(&settings));
    assert!(!bottleneck_classifier_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeOnly)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::SuspendResume
    ));

    settings
        .battery_profile_mut()
        .adaptive_engine
        .adaptive_processor_power_enabled = false;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));
    assert!(adaptive_power_plan_required(active_power_source_settings(
        &settings,
        Some(true)
    )));
    assert!(!adaptive_power_plan_required(active_power_source_settings(
        &settings,
        Some(false)
    )));

    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    settings
        .battery_profile_mut()
        .adaptive_engine
        .adaptive_processor_power_enabled = true;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(automation_worker_required(&settings));
    assert!(!adaptive_power_plan_required(active_power_source_settings(
        &settings,
        Some(true)
    )));
    assert!(adaptive_power_plan_required(active_power_source_settings(
        &settings,
        Some(false)
    )));
}

#[test]
fn adaptive_processor_power_waits_only_for_source_dependent_policy() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = true;
    settings
        .adaptive_engine
        .base_processor_policy
        .core_parking_min = 100;
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));

    let battery = &mut settings.battery_profile_mut().adaptive_engine;
    battery.enabled = true;
    battery.base_processor_policy.core_parking_min = 101;
    battery.restraint_core_parking_min = 75;
    battery.restraint_core_parking_min_class1 = 85;
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine
        .base_processor_policy
        .performance_max = 60;
    assert!(adaptive_power_plan_waits_for_source(&settings, None));
    assert!(!adaptive_power_plan_waits_for_source(&settings, Some(true)));
    assert!(!adaptive_power_plan_waits_for_source(
        &settings,
        Some(false)
    ));

    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    assert!(adaptive_power_plan_waits_for_source(&settings, None));
    settings.general.enabled = false;
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));
    settings.general.enabled = true;
    settings
        .battery_profile_mut()
        .adaptive_engine
        .adaptive_processor_power_enabled = false;
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));
}

#[test]
fn automation_worker_runs_for_bottleneck_classifier_alone() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = false;
    settings.by_focus.enabled = false;
    settings.adaptive_engine.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = false;

    assert!(bottleneck_classifier_required(&settings));
    assert!(automation_worker_required(&settings));
}

#[test]
fn adaptive_engine_uses_low_power_refresh_cadence() {
    assert_eq!(
        automation_refresh_interval(false, true, Duration::from_secs(1)),
        ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL
    );
    assert_eq!(
        automation_refresh_interval(false, true, PROCESS_APPEARANCE_SCAN_INTERVAL),
        ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL
    );
    assert_eq!(
        automation_refresh_interval(false, true, APP_SUSPENSION_FOREGROUND_RELEASE_INTERVAL),
        ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL
    );
    assert_eq!(
        automation_refresh_interval(true, false, Duration::from_secs(1)),
        HIDDEN_AUTOMATION_REFRESH_INTERVAL
    );
}

#[test]
fn explicit_priority_discovery_uses_only_matching_enabled_tiers() {
    use crate::config::{
        ProcessDynamicPriorityBoostSetting, ProcessExclusionRule, ProcessGpuPrioritySetting,
        ProcessIoPrioritySetting, ProcessMemoryPrioritySetting,
    };
    use RefreshDomain::*;

    let mut settings = Settings::default();
    let selector_rule = ProcessExclusionRule {
        selector: ExecutableSelector::from_name("worker*.exe").unwrap(),
        ..Default::default()
    };
    settings.process_priority.exclusions = vec![ProcessExclusionRule {
        process_visible_window_priority: Some(ProcessPrioritySetting::Normal),
        ..selector_rule.clone()
    }];
    settings.thread_priority.exclusions = vec![ProcessExclusionRule {
        thread_background_priority: Some(ProcessThreadPrioritySetting::BelowNormal),
        ..selector_rule.clone()
    }];
    settings.dynamic_priority_boost.exclusions = vec![ProcessExclusionRule {
        dynamic_priority_boost_background: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        ..selector_rule.clone()
    }];
    settings.io_priority.exclusions = vec![ProcessExclusionRule {
        io_background_priority: Some(ProcessIoPrioritySetting::Low),
        ..selector_rule.clone()
    }];
    settings.gpu_priority.exclusions = vec![ProcessExclusionRule {
        gpu_background_priority: Some(ProcessGpuPrioritySetting::Normal),
        ..selector_rule.clone()
    }];
    settings.memory_priority.exclusions = vec![ProcessExclusionRule {
        memory_background_priority: Some(ProcessMemoryPrioritySetting::Low),
        ..selector_rule
    }];
    for domain in [
        ThreadPriority,
        DynamicPriorityBoost,
        IoPriority,
        GpuPriority,
        MemoryPriority,
    ] {
        assert!(has_actionable_process_rule(&settings, domain), "{domain:?}");
    }
    settings.process_priority.visible_window_detection_enabled = false;
    assert!(!has_actionable_process_rule(&settings, ProcessPriority));
    settings.process_priority.visible_window_detection_enabled = true;
    assert!(has_actionable_process_rule(&settings, ProcessPriority));
    settings.process_priority.exclusions[0].enabled = false;
    assert!(!has_actionable_process_rule(&settings, ProcessPriority));
    settings.process_priority.exclusions[0].enabled = true;
    settings.process_priority.exclusions[0].process_visible_window_priority =
        Some(ProcessPrioritySetting::Default);
    settings.process_priority.background_priority = ProcessPrioritySetting::AboveNormal;
    assert!(!has_actionable_process_rule(&settings, ProcessPriority));
}

#[test]
fn explicit_priority_discovery_rechecks_on_source_recovery() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.process_priority.enabled = true;
    settings
        .process_priority
        .exclusions
        .push(crate::config::ProcessExclusionRule {
            selector: r"C:\Apps\worker.exe".into(),
            process_background_priority: Some(ProcessPrioritySetting::Normal),
            ..Default::default()
        });
    settings.battery_profile_mut().process_priority.enabled = false;
    let configured = Arc::new(settings);
    let mut runner = RuntimeCore::default();
    for (source, changed, interval) in [
        (None, true, ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL),
        (Some(true), true, PROCESS_APPEARANCE_SCAN_INTERVAL),
        (Some(true), false, PROCESS_APPEARANCE_SCAN_INTERVAL),
        (
            Some(false),
            true,
            ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL,
        ),
    ] {
        assert_eq!(
            runner.note_settings(&configured, AutomationWakeEvents::default(), source),
            changed
        );
        let effective = active_power_source_settings(&configured, source);
        let schedule = PriorityPlan::new(&configured, effective, source, true, changed, false)
            .process_priority;
        let fast = schedule.active
            && has_actionable_process_rule(effective, RefreshDomain::ProcessPriority);
        assert_eq!(
            process_appearance_refresh_interval(true, true, fast),
            interval
        );
    }
}

#[test]
fn explicit_cpu_and_efficiency_discovery_respects_usable_rules_and_process_guard() {
    use crate::config::EfficiencyModeRule;
    use RefreshDomain::*;

    let mut settings = Settings::default();
    let selector: ExecutableSelector = r"C:\Windows\System32\audiodg.exe".into();
    let cpu_rule = CpuAllocationRule {
        enabled: true,
        selector: selector.clone(),
        focus_selection: crate::cpu_topology::test_selection(1),
        visible_window_selection: Default::default(),
        background_selection: Default::default(),
    };
    settings
        .processor_affinity_hard
        .rules
        .push(cpu_rule.clone());
    settings
        .efficiency_mode
        .custom_rules
        .push(EfficiencyModeRule {
            enabled: true,
            selector,
            focus_efficiency_mode: ProcessRuleMode::Disabled,
            visible_window_efficiency_mode: ProcessRuleMode::Disabled,
            background_efficiency_mode: ProcessRuleMode::Enabled,
        });
    assert!(!has_actionable_process_rule(
        &settings,
        ProcessorAffinityHard
    ));
    assert!(!has_actionable_process_rule(&settings, EfficiencyMode));
    settings
        .advanced
        .process_guard
        .set_enabled("audiodg.exe", false);
    assert!(has_actionable_process_rule(
        &settings,
        ProcessorAffinityHard
    ));
    assert!(has_actionable_process_rule(&settings, EfficiencyMode));
    settings.cpu_sets_soft.rules.push(cpu_rule);
    assert!(has_actionable_process_rule(&settings, CpuSetsSoft));
    assert!(!has_actionable_process_rule(
        &settings,
        ProcessorAffinityHard
    ));
    settings.cpu_sets_soft.rules[0].focus_selection = Default::default();
    assert!(!has_actionable_process_rule(&settings, CpuSetsSoft));
    settings.efficiency_mode.custom_rules[0].background_efficiency_mode = ProcessRuleMode::Disabled;
    assert!(!has_actionable_process_rule(&settings, EfficiencyMode));
}

#[test]
fn active_cpu_limiter_keeps_process_discovery_at_one_second() {
    let mut settings = Settings::default();
    settings.cpu_limiter.enabled = true;
    settings.cpu_limiter.rules.push(CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\chat.exe".into(),
        focus_mode: ProcessRuleMode::Disabled,
        visible_window_mode: ProcessRuleMode::Disabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    });

    for (hidden_to_tray, adaptive_engine_enabled) in [(false, false), (true, false), (false, true)]
    {
        assert_eq!(
            process_appearance_refresh_interval(
                hidden_to_tray,
                adaptive_engine_enabled,
                cpu_limiter_required(&settings),
            ),
            PROCESS_APPEARANCE_SCAN_INTERVAL
        );
    }

    assert!(process_appearance_scan_required(&settings));
    assert!(!process_appearance_scan_required_for_runtime(
        &settings, false, false, false, false, false
    ));
    assert_eq!(
        process_appearance_refresh_interval(false, true, false),
        ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL
    );

    settings.adaptive_engine.enabled = true;
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    let battery = settings.battery_profile_mut();
    battery.cpu_limiter.background_allowed_cpu_time_percent = 50;
    battery.cpu_limiter.rules[0].background_mode = ProcessRuleMode::Default;
    assert!(!cpu_limiter_policy_varies_by_source(&settings));

    settings.cpu_limiter.enabled = false;
    assert!(cpu_limiter_policy_varies_by_source(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));
    settings.general.enabled = false;
    assert!(!cpu_limiter_policy_varies_by_source(&settings));
}

#[test]
fn status_snapshot_since_skips_unchanged_status() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let snapshot = automation
        .status_snapshot_since(0)
        .expect("initial status snapshot should be visible");

    assert!(automation
        .status_snapshot_since(snapshot.generation)
        .is_none());
}

#[test]
fn runtime_settings_snapshot_revision_noop_update_does_not_bump_worker_settings() {
    let settings = Settings::default();
    let base = runtime_settings(settings.clone());
    let mut settings_v2 = settings.clone();
    settings_v2.general.check_interval_ms = 4_200;
    let revisioned = runtime_settings_with_runtime_and_persisted_revisions(
        settings_v2,
        base.runtime_revision.next(),
        base.persisted_revision,
    );

    let automation = RuntimeHandle::start(&base);
    let generation = {
        let state = lock_unpoisoned(&automation.shared.state);
        state.change_generation
    };
    automation.replace_settings(&base);

    let same_generation = {
        let state = lock_unpoisoned(&automation.shared.state);
        state.change_generation
    };
    assert_eq!(same_generation, generation);

    automation.replace_settings(&revisioned);
    let changed = {
        let state = lock_unpoisoned(&automation.shared.state);
        state.change_generation != generation
            && state.runtime_revision == revisioned.runtime_revision
            && state.settings.as_ref() == revisioned.value.as_ref()
    };
    assert!(changed);
}

#[test]
fn sleep_prevention_preserves_a_whole_feature_reset_after_complex_history_overflows() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.theme_mode = AppThemeMode::Amoled;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.sleep_prevention.enabled = true;
    settings
        .sleep_prevention
        .rules
        .push(crate::config::SleepPreventionRule {
            enabled: true,
            selector: r"C:\Apps\worker.exe".into(),
            keep_display_on: false,
        });
    settings.app_suspension.enabled = true;
    settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\other.exe"));

    let mut pending = PendingSleepPreventionSettings::default();
    let mut previous = Arc::new(settings);
    for index in 0..5 {
        let mut next = previous.as_ref().clone();
        next.sleep_prevention.rules[0].selector = format!(r"C:\Apps\worker{index}.exe").into();
        pending.record(&previous, &next);
        previous = Arc::new(next);
    }
    assert!(pending.replay().is_empty());

    let mut disabled = previous.clone();
    Arc::make_mut(&mut disabled).sleep_prevention.enabled = false;
    pending.record(&previous, &disabled);
    pending.record(&disabled, &previous);
    assert_eq!(pending.replay(), std::slice::from_ref(&disabled));

    let mut uncovered = disabled.as_ref().clone();
    uncovered.app_suspension.enabled = false;
    pending.record(&Arc::new(uncovered), &previous);
    pending.record(&disabled, &previous);
    assert!(pending.replay().is_empty());
}

#[test]
fn sleep_prevention_rearms_only_the_changed_rule_after_many_saves() {
    use super::sleep_prevention::SleepPreventionEnvironment;
    use crate::{
        config::SleepPreventionRule,
        foreground::ProcessInfo,
        platform::windows::sleep_prevention::{
            RequestKind, SleepPreventionError, SleepPreventionPlatform,
        },
    };

    struct RequestPlatform;

    impl SleepPreventionPlatform for RequestPlatform {
        type Handle = ();

        fn create(&self, _: &str) -> Result<(), SleepPreventionError> {
            Ok(())
        }

        fn set(&self, _: &(), _: RequestKind) -> Result<(), SleepPreventionError> {
            Ok(())
        }

        fn clear(&self, _: &(), _: RequestKind) -> Result<(), SleepPreventionError> {
            Ok(())
        }
    }

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.allow_cross_session_process_control = true;
    settings.sleep_prevention.enabled = true;
    let processes: Vec<_> = [(1, "worker.exe", false), (2, "video.exe", true)]
        .into_iter()
        .map(|(id, name, keep_display_on)| {
            let path = format!(r"C:\Apps\{name}");
            settings.sleep_prevention.rules.push(SleepPreventionRule {
                enabled: true,
                selector: ExecutableSelector::from(path.clone()),
                keep_display_on,
            });
            ProcessInfo {
                id,
                creation_time: Some(u64::from(id)),
                parent_id: None,
                session_id: Some(1),
                user_name: None,
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
                name: name.into(),
                image_path: Some(path.into()),
            }
        })
        .collect();
    let settings = Arc::new(settings);
    let mut runner = RuntimeCore::default();
    runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
    let mut controller = SleepPreventionController::new(RequestPlatform);
    let mut action_log = ActionLog::default();
    let mut observe = |runner: &mut RuntimeCore| {
        runner.sleep_prevention_manager.update(
            &mut controller,
            &settings,
            SleepPreventionEnvironment {
                windows_event_watcher_active: true,
                suspended_instances: &[],
            },
            &mut CycleObservations::with_processes(processes.clone()),
            &mut action_log,
        )
    };
    assert!(observe(&mut runner).display_requested);
    runner.sleep_prevention_manager.suppress_and_release(
        &mut SleepPreventionController::default(),
        &settings,
        &mut ActionLog::default(),
    );
    assert!(!observe(&mut runner).system_requested);

    let shared = shared_automation_state(settings.as_ref().clone());
    {
        let mut state = lock_unpoisoned(&shared.state);
        let pending = &mut state.pending_sleep_prevention_settings;
        let mut previous = Arc::clone(&settings);
        for interval in 5_000..5_008 {
            let mut unrelated = settings.as_ref().clone();
            unrelated.general.check_interval_ms = interval;
            unrelated.sleep_prevention.rules[0].keep_display_on = interval % 2 == 0;
            pending.record(&previous, &unrelated);
            previous = Arc::new(unrelated);
        }
        let mut disabled = previous.as_ref().clone();
        disabled.sleep_prevention.rules[0].enabled = false;
        pending.record(&previous, &disabled);
        pending.record(&Arc::new(disabled), &settings);
    }
    let mut snapshot = automation_snapshot(&shared).unwrap();
    for events in [
        AutomationWakeEvents {
            suspend_resume: true,
            ..Default::default()
        },
        AutomationWakeEvents {
            session_changed: true,
            ..Default::default()
        },
        AutomationWakeEvents {
            windows_event_watcher_change: Some(WindowsEventWatcherChange::Lost),
            ..Default::default()
        },
    ] {
        snapshot.wake_events = events;
        runner.replay_sleep_prevention_settings(&snapshot);
        assert!(!observe(&mut runner).system_requested);
    }
    snapshot.wake_events = AutomationWakeEvents::default();
    runner.replay_sleep_prevention_settings(&snapshot);
    let reapplied = observe(&mut runner);
    assert!(reapplied.system_requested);
    assert!(!reapplied.display_requested);
}

#[test]
fn pending_auto_exclusions_are_taken_only_after_generation_change() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let wakes = Arc::new(AtomicU64::new(0));
    let wake_count = wakes.clone();
    automation.set_auto_exclusion_wake(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::Relaxed);
    }));
    let mut generation = 0;

    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());

    update_cpu_sets_soft_status(
        &automation.shared,
        CpuAllocationSnapshot {
            auto_excluded_processes: vec![r"D:\Games\Game.exe".to_owned()],
            ..CpuAllocationSnapshot::default()
        },
    );

    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    let pending = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .expect("new pending affinity exclusions should be visible");
    assert_eq!(pending.base_revision, SettingsRevision::initial());
    assert_eq!(pending.cpu_sets_soft, vec![r"D:\Games\Game.exe"]);
    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());

    automation.finish_auto_exclusion_patch(pending, ExclusionSave::Retry);
    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    lock_unpoisoned(&automation.shared.state).exclusion_retry = ExclusionRetry::Scheduled {
        at: Instant::now(),
        delay: AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
    };
    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_some());
}

#[test]
fn pending_auto_exclusion_patch_keeps_base_revision_for_coalesced_paths() {
    let mut baseline_settings = Settings::default();
    baseline_settings.app_suspension.enabled = true;
    baseline_settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\watch.exe"));
    let base = runtime_settings_with_runtime_and_persisted_revisions(
        baseline_settings.clone(),
        SettingsRevision::initial(),
        SettingsRevision::initial(),
    );
    let mut stale = baseline_settings.clone();
    stale.app_suspension.suspendable_apps[0].enabled = false;
    let revisioned = runtime_settings_with_runtime_and_persisted_revisions(
        stale,
        base.runtime_revision.next(),
        base.persisted_revision.next(),
    );

    let automation = RuntimeHandle::start(&base);
    automation.replace_settings(&revisioned);

    update_process_priority_status(
        &automation.shared,
        ProcessPrioritySnapshot {
            auto_excluded_processes: vec![r"C:\Apps\first.exe".to_owned()],
            ..ProcessPrioritySnapshot::default()
        },
    );

    update_app_suspension_status(
        &automation.shared,
        AppSuspensionSnapshot {
            auto_excluded_processes: vec![r"C:\Apps\second.exe".to_owned()],
            ..AppSuspensionSnapshot::default()
        },
    );

    let mut patch_generation = 0;
    let patch = automation
        .take_auto_exclusion_patch_since(&mut patch_generation)
        .expect("pending exclusions should combine paths");
    assert_eq!(patch.base_revision, base.persisted_revision.next());
    assert_eq!(patch.app_suspension, vec![r"C:\Apps\second.exe"]);
    assert_eq!(patch.process_priority, vec![r"C:\Apps\first.exe"]);
}

#[test]
fn pending_auto_exclusion_patch_rebases_when_persisted_settings_advance() {
    let persisted_revision = SettingsRevision::initial().next();
    let base = runtime_settings_with_runtime_and_persisted_revisions(
        Settings::default(),
        SettingsRevision::initial(),
        persisted_revision,
    );
    let automation = RuntimeHandle::start(&base);
    update_process_priority_status(
        &automation.shared,
        ProcessPrioritySnapshot {
            auto_excluded_processes: vec![r"C:\Apps\worker.exe".to_owned()],
            ..ProcessPrioritySnapshot::default()
        },
    );

    let next = runtime_settings_with_runtime_and_persisted_revisions(
        Settings::default(),
        base.runtime_revision,
        persisted_revision.next(),
    );
    automation.replace_settings(&next);

    let mut generation = 0;
    let patch = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .expect("pending exclusion should remain queued");
    assert_eq!(patch.base_revision, next.persisted_revision);
    assert_eq!(patch.process_priority, vec![r"C:\Apps\worker.exe"]);
}

#[cfg(not(miri))]
impl RuntimeHandle {
    pub(crate) fn suppress_for_test(&self, path: &str) {
        update_process_priority_status(
            &self.shared,
            ProcessPrioritySnapshot {
                auto_excluded_processes: vec![path.into()],
                ..Default::default()
            },
        );
    }

    pub(crate) fn retry_for_test(&self) -> (Option<Instant>, Option<thread::ThreadId>) {
        let worker = lock_unpoisoned(&self.thread)
            .as_ref()
            .map(|owner| owner.thread().id());
        (self.shared.lock_state().exclusion_retry.deadline(), worker)
    }

    pub(crate) fn expire_retry_for_test(&self) {
        let mut state = self.shared.lock_state();
        let ExclusionRetry::Scheduled { at, .. } = &mut state.exclusion_retry else {
            panic!("retry is not scheduled");
        };
        *at = Instant::now();
        self.shared.changed.notify_one();
    }

    pub(crate) fn assert_retry_retired_for_test(&self) {
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.lock_state(), Duration::from_secs(5), |state| {
                state.worker_accepting_work
            })
            .unwrap();
        assert!(!state.worker_accepting_work);
        assert!(!state.exclusion_retry.keeps_worker());
    }
}

#[cfg(not(miri))]
#[test]
fn parked_auto_exclusion_retry_wakes_once_without_another_event() {
    let automation = idle_runtime();
    let (wake, updates) = std::sync::mpsc::channel();
    automation.set_auto_exclusion_wake(Arc::new(move || {
        let _ = wake.send(Instant::now());
    }));
    let path = r"C:\Apps\worker.exe";
    update_process_priority_status(
        &automation.shared,
        ProcessPrioritySnapshot {
            auto_excluded_processes: vec![path.into()],
            ..Default::default()
        },
    );
    updates.try_recv().expect("new patch");
    let mut generation = 0;
    let patch = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    let failed_at = Instant::now();
    automation.finish_auto_exclusion_patch(patch, ExclusionSave::Retry);
    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());

    // A parked workspace only gets another update when the registered callback fires.
    let woke_at = updates
        .recv_timeout(AUTO_EXCLUSION_PATCH_RETRY_INTERVAL + Duration::from_secs(5))
        .expect("persistence retry never woke the parked workspace");
    assert!(woke_at >= failed_at + AUTO_EXCLUSION_PATCH_RETRY_INTERVAL);
    let retry = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    assert_eq!(retry.process_priority, [path]);
    automation.finish_auto_exclusion_patch(retry, ExclusionSave::Applied);
    let (state, _) = automation
        .shared
        .changed
        .wait_timeout_while(
            automation.shared.lock_state(),
            Duration::from_secs(5),
            |state| state.worker_accepting_work,
        )
        .unwrap();
    assert!(!state.worker_accepting_work);
    assert!(state.idle_action_log.is_some());
    drop(state);
    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());
    automation.shutdown().unwrap();
    assert!(updates.try_recv().is_err());
}

#[cfg(not(miri))]
#[test]
fn parked_exclusion_save_ignores_late_suppression_after_session_end() {
    let runtime = idle_runtime();
    runtime.set_auto_exclusion_wake(Arc::new(|| panic!("late exclusion woke the workspace")));
    runtime.request_session_end();
    runtime.suppress_for_test(r"C:\Apps\late.exe");
    {
        let state = runtime.shared.lock_state();
        assert!(state.pending_auto_exclusions_revision.is_none());
        assert!(state.pending_auto_exclusions.process_priority.is_empty());
    }
    runtime.shutdown().unwrap();
}

#[cfg(not(miri))]
#[test]
fn parked_exclusion_save_delivers_paths_added_during_retry_and_stops_without_ack() {
    let runtime = idle_runtime();
    let (wake, updates) = std::sync::mpsc::channel();
    runtime.set_auto_exclusion_wake(Arc::new(move || {
        let _ = wake.send(());
    }));
    let mut generation = 0;
    runtime.suppress_for_test(r"C:\Apps\first.exe");
    updates.try_recv().unwrap();
    let initial = runtime
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    runtime.finish_auto_exclusion_patch(initial, ExclusionSave::Retry);
    runtime.expire_retry_for_test();
    updates.recv_timeout(Duration::from_secs(5)).unwrap();
    let retry = runtime
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    let second = r"C:\Apps\second.exe";
    runtime.suppress_for_test(second);
    assert!(updates.try_recv().is_err());
    runtime.finish_auto_exclusion_patch(retry, ExclusionSave::Applied);
    updates.try_recv().unwrap();
    runtime.assert_retry_retired_for_test();

    let next = runtime
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    assert_eq!(next.process_priority, [second]);
    runtime.finish_auto_exclusion_patch(next, ExclusionSave::Retry);
    assert!(matches!(
        runtime.shared.lock_state().exclusion_retry,
        ExclusionRetry::Scheduled {
            delay: AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
            ..
        }
    ));
    runtime.expire_retry_for_test();
    updates.recv_timeout(Duration::from_secs(5)).unwrap();
    runtime.shutdown().unwrap();
    runtime.assert_retry_retired_for_test();
    assert!(runtime
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());
    assert!(updates.try_recv().is_err());
}

#[cfg(not(miri))]
#[test]
fn dormant_auto_exclusion_retry_needs_no_pass_for_tray_or_log_changes() {
    let automation = Arc::new(idle_runtime());
    let parked = Arc::downgrade(&automation);
    automation.set_auto_exclusion_wake(Arc::new(move || {
        // Simulate both callbacks during delivery, with the intake lock released.
        let runtime = parked.upgrade().unwrap();
        notify_tray_visibility_changed(&runtime.shared, true);
        runtime.clear_action_log();
        runtime.finish_auto_exclusion_patch(AutoExclusionPatch::default(), ExclusionSave::Applied);
    }));
    {
        let mut state = automation.shared.lock_state();
        state.tray_power = None;
        state.worker_accepting_work = true;
        state.exclusion_retry = ExclusionRetry::Scheduled {
            at: Instant::now(),
            delay: AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
        };
    }
    run_background_automation(
        Arc::clone(&automation.shared),
        || panic!("a retry-only worker queried power"),
        || panic!("a retry-only worker sampled the tray"),
        |_| panic!("a retry-only worker sampled the classifier"),
    )
    .unwrap();
    let state = automation.shared.lock_state();
    assert!(state.pending_events.tray_visibility_changed);
    assert!(!state.worker_accepting_work);
    assert!(state.idle_action_log.is_some());
}

#[test]
fn dormant_auto_exclusion_retry_yields_to_settings_and_commands() {
    for settings_changed in [false, true] {
        let shared = shared_automation_state(Settings::default());
        let observed = {
            let mut state = shared.lock_state();
            state.worker_accepting_work = true;
            state.exclusion_retry.schedule();
            if settings_changed {
                state.pending_events.settings_changed = true;
            } else {
                state
                    .process_control_commands
                    .push_back(ProcessControlCommand::MemoryTrim {
                        result: sync_channel(1).0,
                    });
            }
            let observed = state.change_generation;
            state.change_generation = observed.wrapping_add(1);
            observed
        };
        assert!(!commit_worker_exit(&shared, observed));
        assert!(shared.lock_state().worker_accepting_work);
    }
}

#[cfg(not(miri))]
#[test]
fn active_auto_exclusion_retry_wakes_only_the_workspace_and_cancels_on_shutdown() {
    let automation = idle_runtime();
    let (wake, updates) = std::sync::mpsc::channel();
    automation.set_auto_exclusion_wake(Arc::new(move || {
        let _ = wake.send(());
    }));
    let suppress = |path: &str| {
        update_process_priority_status(
            &automation.shared,
            ProcessPrioritySnapshot {
                auto_excluded_processes: vec![path.into()],
                ..Default::default()
            },
        )
    };
    let first = r"C:\Apps\worker.exe";
    let second = r"C:\Apps\another.exe";
    suppress(first);
    updates.try_recv().unwrap();
    let mut generation = 0;
    let patch = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();

    // Simulate an active event-driven automation with no ordinary pass due.
    let shared = Arc::clone(&automation.shared);
    let observed = {
        let mut state = shared.lock_state();
        state.worker_accepting_work = true;
        state.change_generation
    };
    let (exited, done) = sync_channel(1);
    *lock_unpoisoned(&automation.thread) = Some(thread::spawn(move || {
        let _guard = AutomationWorkerExitGuard { shared: &shared };
        let stopped = wait_for_wake(&shared, None, observed);
        exited.send(stopped).unwrap();
        Ok(())
    }));
    automation.finish_auto_exclusion_patch(patch, ExclusionSave::Retry);
    suppress(second);
    assert!(updates.try_recv().is_err());
    {
        let mut state = automation.shared.lock_state();
        assert_eq!(state.change_generation, observed);
        state.exclusion_retry = ExclusionRetry::Scheduled {
            at: Instant::now(),
            delay: AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
        };
        automation.shared.changed.notify_one();
    }
    updates.recv_timeout(Duration::from_secs(5)).unwrap();
    let retry = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .unwrap();
    assert_eq!(retry.process_priority, [first, second]);
    assert!(done.try_recv().is_err());
    automation.finish_auto_exclusion_patch(retry, ExclusionSave::Retry);
    automation.shutdown().unwrap();
    assert!(done.try_recv().unwrap());
    assert!(automation
        .shared
        .lock_state()
        .exclusion_retry
        .deadline()
        .is_none());
    assert!(updates.try_recv().is_err());
}

#[test]
fn failed_auto_exclusion_delivery_is_requeued_with_bounded_retry() {
    let base = runtime_settings_with_runtime_and_persisted_revisions(
        Settings::default(),
        SettingsRevision::initial(),
        SettingsRevision::initial().next(),
    );
    let automation = RuntimeHandle::start(&base);
    update_process_priority_status(
        &automation.shared,
        ProcessPrioritySnapshot {
            auto_excluded_processes: vec![r"C:\Apps\worker.exe".to_owned()],
            ..ProcessPrioritySnapshot::default()
        },
    );

    let mut generation = 0;
    let patch = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .expect("first delivery");
    automation.finish_auto_exclusion_patch(patch, ExclusionSave::Retry);

    assert!(automation
        .take_auto_exclusion_patch_since(&mut generation)
        .is_none());
    {
        let mut state = lock_unpoisoned(&automation.shared.state);
        state.exclusion_retry = ExclusionRetry::Scheduled {
            at: Instant::now(),
            delay: AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
        };
    }

    let retry = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .expect("delivery after retry deadline");
    assert_eq!(retry.base_revision, base.persisted_revision);
    assert_eq!(retry.process_priority, vec![r"C:\Apps\worker.exe"]);
}

#[test]
fn status_feature_status_arc_is_stable_when_feature_updates_are_no_op() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let snapshot = automation
        .status_snapshot_since(0)
        .expect("initial status snapshot should be visible");

    let snapshot_ptr = Arc::as_ptr(&snapshot.feature_status);

    update_cpu_sets_soft_status(
        &automation.shared,
        CpuAllocationSnapshot {
            auto_excluded_processes: vec![r"D:\Apps\game.exe".to_owned()],
            ..CpuAllocationSnapshot::default()
        },
    );

    let changed = automation
        .status_snapshot_since(snapshot.generation)
        .expect("feature changes should advance generation");
    let changed_ptr = Arc::as_ptr(&changed.feature_status);
    assert_ne!(snapshot_ptr, changed_ptr);

    update_cpu_sets_soft_status(
        &automation.shared,
        CpuAllocationSnapshot {
            auto_excluded_processes: vec![r"D:\Apps\game.exe".to_owned()],
            ..CpuAllocationSnapshot::default()
        },
    );
    let same = automation
        .status_snapshot_since(changed.generation)
        .is_none();
    assert!(same);
    let retained_ptr = {
        let state = lock_unpoisoned(&automation.shared.state);
        Arc::as_ptr(&state.status.feature_status)
    };
    assert_eq!(retained_ptr, changed_ptr);
}

#[test]
fn runtime_status_snapshot_default_dormancy() {
    let snapshot = RuntimeStatusSnapshot::default();
    assert_eq!(snapshot.generation, 0);
    assert_eq!(snapshot.appearance_change_generation, 0);
    assert_eq!(snapshot.worker_error, None);
    assert!(snapshot.action_log_entries.is_empty());
    assert!(snapshot.feature_status.as_ref() == &RuntimeFeatureStatus::default());
}

#[test]
fn runtime_settings_update_noop_uses_runtime_revision_only() {
    let settings = Settings::default();
    let baseline = runtime_settings_with_runtime_and_persisted_revisions(
        settings.clone(),
        SettingsRevision::initial(),
        SettingsRevision::initial(),
    );
    let runtime_unchanged_persisted_updated = runtime_settings_with_runtime_and_persisted_revisions(
        settings,
        baseline.runtime_revision,
        baseline.persisted_revision.next(),
    );

    let automation = RuntimeHandle::start(&baseline);
    let generation = {
        let state = lock_unpoisoned(&automation.shared.state);
        state.change_generation
    };

    automation.replace_settings(&runtime_unchanged_persisted_updated);

    let after = {
        let state = lock_unpoisoned(&automation.shared.state);
        (
            state.change_generation,
            state.persisted_revision,
            state.runtime_revision,
        )
    };
    assert_eq!(after.0, generation);
    assert_eq!(
        after.1,
        runtime_unchanged_persisted_updated.persisted_revision
    );
    assert_eq!(after.2, baseline.runtime_revision);
}

#[test]
fn pending_auto_exclusions_keep_same_named_executable_paths_distinct() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
    let mut generation = 0;

    update_process_priority_status(
        &automation.shared,
        ProcessPrioritySnapshot {
            auto_excluded_processes: vec![
                r"C:\Apps\Editor.exe".to_owned(),
                r"D:\Tools\Editor.exe".to_owned(),
            ],
            ..ProcessPrioritySnapshot::default()
        },
    );

    let pending = automation
        .take_auto_exclusion_patch_since(&mut generation)
        .expect("absolute executable paths should reach the pending queue");
    assert_eq!(
        pending.process_priority,
        vec![r"C:\Apps\Editor.exe", r"D:\Tools\Editor.exe"]
    );
}

#[test]
fn app_suspension_path_action_rejects_relative_paths_and_always_replies() {
    let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));

    assert!(matches!(
        automation.request_app_suspension_path_action("Editor.exe", true),
        Err(RuntimeCommandError::InvalidRequest(_))
    ));
    let receiver = automation
        .request_app_suspension_path_action(r"C:/Apps/Editor.exe", true)
        .expect("absolute path should be queued");
    assert!(matches!(
        receiver.recv_timeout(Duration::from_secs(2)),
        Ok(Err(RuntimeCommandError::CommandFailed(_)))
    ));
    automation.shutdown().expect("shutdown");
}

#[test]
fn manual_app_suspension_request_starts_worker_without_automatic_rules() {
    let mut settings = Settings::default();
    settings.app_suspension.enabled = true;
    let automation = RuntimeHandle::start(&runtime_settings(settings));

    assert!(automation
        .thread
        .lock()
        .expect("automation thread state should remain available")
        .is_none());

    let _receiver = automation
        .request_app_suspension_path_action(r"C:\Apps\Editor.exe", true)
        .expect("request should be queued");

    assert!(automation
        .thread
        .lock()
        .expect("automation thread state should remain available")
        .is_some());
}

#[test]
fn automation_worker_runs_for_enabled_process_feature() {
    let mut settings = Settings::default();
    settings.efficiency_mode.enabled = true;

    assert!(automation_worker_required(&settings));
}

#[test]
fn automation_worker_runs_for_enabled_memory_trim() {
    let mut settings = Settings::default();
    settings.memory_trim.enabled = true;

    assert!(automation_worker_required(&settings));
}

#[test]
fn adaptive_engine_process_polling_requires_the_engine_and_a_cpu_policy() {
    for priority_and_efficiency in [false, true] {
        for (pressure, limit) in [(false, false), (true, false), (false, true)] {
            let mut settings = Settings::default();
            settings.general.enabled = true;
            let policies = &mut settings.adaptive_engine_process;
            policies.process_priority_enabled = priority_and_efficiency;
            policies.background_efficiency_enabled = priority_and_efficiency;
            policies.cpu_pressure_restraint_enabled = pressure;
            policies.limit_background_processors_enabled = limit;

            assert!(
                !adaptive_engine_process_required(&settings),
                "engine disabled"
            );
            settings.adaptive_engine.enabled = true;
            assert_eq!(
                adaptive_engine_process_required(&settings),
                pressure || limit,
                "priority/efficiency={priority_and_efficiency}, pressure={pressure}, limit={limit}"
            );
        }
    }
}

#[test]
fn battery_only_feature_keeps_automation_and_power_events_available() {
    let mut settings = Settings::default();
    let mut battery = settings.clone();
    battery.process_priority.enabled = true;
    battery.on_battery = None;
    settings.on_battery = Some(Box::new(battery));

    assert!(automation_worker_required(&settings));
    assert!(windows_event_watcher_required(&settings));
}

#[test]
fn active_power_source_selects_the_matching_feature_profile() {
    let mut settings = Settings::default();
    settings.process_priority.enabled = false;
    settings.battery_profile_mut().process_priority.enabled = true;

    assert!(
        !active_power_source_settings(&settings, Some(true))
            .process_priority
            .enabled
    );
    assert!(
        active_power_source_settings(&settings, Some(false))
            .process_priority
            .enabled
    );
    assert!(
        !active_power_source_settings(&settings, None)
            .process_priority
            .enabled
    );
}

#[test]
fn default_settings_do_not_poll_power_plans_without_plan_targets() {
    let settings = Settings::default();

    assert!(!power_plan_checks_required(&settings));
}

#[test]
fn input_hook_is_needed_for_activity_input_or_app_suspension() {
    let mut settings = Settings::default();
    let inactive = InputHookConfig::default();

    assert_eq!(input_hook_config(&settings), inactive);

    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.performance_guid = Some("active-guid".to_owned());
    assert_ne!(input_hook_config(&settings), inactive);

    settings.by_activity.enabled = false;
    assert_eq!(input_hook_config(&settings), inactive);

    settings.by_activity.enabled = true;
    settings.general.enabled = false;
    assert_eq!(input_hook_config(&settings), inactive);

    settings.general.enabled = true;
    settings.by_activity.switch_to_performance_on_resume = false;
    assert_eq!(input_hook_config(&settings), inactive);

    settings.by_activity.switch_to_performance_on_resume = true;
    settings.by_activity.input_detection.keyboard = false;
    settings.by_activity.input_detection.mouse = false;
    settings.by_activity.input_detection.controller = true;
    assert_eq!(input_hook_config(&settings), inactive);

    settings.app_suspension.enabled = true;
    assert_ne!(input_hook_config(&settings), inactive);

    settings.general.enabled = false;
    assert_eq!(input_hook_config(&settings), inactive);
}

#[test]
fn input_hook_config_tracks_enabled_input_devices() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.power_save_guid = Some("idle-guid".to_owned());

    settings.by_activity.input_detection.keyboard = true;
    settings.by_activity.input_detection.mouse = false;
    assert_eq!(
        input_hook_config(&settings),
        InputHookConfig {
            keyboard: true,
            mouse: false,
        }
    );

    settings.by_activity.input_detection.keyboard = false;
    settings.by_activity.input_detection.mouse = true;
    assert_eq!(
        input_hook_config(&settings),
        InputHookConfig {
            keyboard: false,
            mouse: true,
        }
    );

    settings.by_activity.input_detection.mouse = false;
    settings.by_activity.input_detection.controller = true;
    assert_eq!(
        input_hook_config(&settings),
        InputHookConfig {
            keyboard: false,
            mouse: false,
        }
    );

    settings.app_suspension.enabled = true;
    assert_eq!(
        input_hook_config(&settings),
        InputHookConfig {
            keyboard: true,
            mouse: true,
        }
    );
}

#[test]
fn input_hook_config_ignores_inactive_power_profile_devices() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.power_save_guid = Some("idle-guid".to_owned());
    settings.by_activity.input_detection.keyboard = true;
    settings.by_activity.input_detection.mouse = false;
    let battery = settings.battery_profile_mut();
    battery.by_activity.input_detection.keyboard = false;
    battery.by_activity.input_detection.mouse = true;
    battery.by_activity.power_plans.power_save_guid = None;
    let keyboard_only = InputHookConfig {
        keyboard: true,
        mouse: false,
    };
    assert_eq!(input_hook_config(&settings), keyboard_only);

    let battery = settings.battery_profile_mut();
    battery.by_activity.power_plans.power_save_guid = Some("battery-idle-guid".to_owned());
    battery.by_activity.enabled = false;
    assert_eq!(input_hook_config(&settings), keyboard_only);

    settings.battery_profile_mut().by_activity.enabled = true;
    let both_devices = InputHookConfig {
        keyboard: true,
        mouse: true,
    };
    assert_eq!(input_hook_config(&settings), both_devices);

    let battery = settings.battery_profile_mut();
    battery.general.enabled = false;
    battery.app_suspension.enabled = true;
    assert_eq!(input_hook_config(&settings), keyboard_only);

    settings.battery_profile_mut().general.enabled = true;
    settings.battery_profile_mut().by_activity.enabled = false;
    assert_eq!(input_hook_config(&settings), keyboard_only);

    settings.app_suspension.enabled = true;
    assert_eq!(input_hook_config(&settings), both_devices);
}

#[test]
fn app_suspension_uses_own_refresh_without_process_appearance_scan() {
    let mut settings = Settings::default();
    settings.app_suspension.enabled = true;
    settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\chat.exe"));

    assert!(app_suspension_required(&settings));
    assert!(!process_appearance_scan_required(&settings));
}

#[test]
fn app_suspension_uses_shared_policy_for_windows_events_without_process_scan() {
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    let battery = settings.battery_profile_mut();
    battery.app_suspension.enabled = true;
    battery
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\chat.exe"));

    assert!(!automation_worker_required(&settings));
    assert!(!windows_event_watcher_required(&settings));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::WindowCreated
    ));

    settings.app_suspension = std::mem::take(&mut settings.battery_profile_mut().app_suspension);
    assert!(automation_worker_required(&settings));
    assert!(windows_event_watcher_required(&settings));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::WindowCreated
    ));
    assert!(!process_appearance_scan_required(&settings));
}

#[test]
fn system_appearance_uses_windows_events_without_power_automation() {
    let mut settings = Settings::default();
    settings.general.enabled = false;
    settings.general.accent.source = AccentColorSource::Windows;

    assert!(!automation_worker_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::AppearanceOnly)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::AppearanceChanged
    ));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));

    let shared = shared_automation_state(settings.clone());
    let before = lock_unpoisoned(&shared.state).change_generation;
    let visible_generation = shared.status_generation.load(Ordering::Acquire);
    notify_windows_event(&shared, WindowsAutomationEvent::AppearanceChanged);
    assert_eq!(
        shared.status_generation.load(Ordering::Acquire),
        visible_generation + 1
    );
    {
        let state = lock_unpoisoned(&shared.state);
        assert_eq!(state.status.appearance_change_generation, 1);
        assert_eq!(state.change_generation, before);
        assert_eq!(state.pending_events, AutomationWakeEvents::default());
    }

    settings.general.theme_mode = AppThemeMode::Amoled;
    assert!(appearance_events_required(&settings));
    settings.general.accent.source = AccentColorSource::Custom;
    assert!(!appearance_events_required(&settings));
    assert_eq!(windows_event_watcher_mode(&settings), None);
}

#[test]
fn adaptive_engine_skips_appearance_only_windows_events() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    settings.general.accent.source = AccentColorSource::Windows;

    assert_eq!(windows_event_watcher_mode(&settings), None);
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::AppearanceChanged
    ));

    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeOnly)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::SuspendResume
    ));

    settings.app_suspension.enabled = true;
    settings
        .app_suspension
        .suspendable_apps
        .push(app_suspension_rule(r"C:\Apps\chat.exe"));

    assert!(automation_worker_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::WindowCreated
    ));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::AppearanceChanged
    ));

    let input_events = InputHookEvents {
        app_switch: true,
        mouse_click: true,
        ..InputHookEvents::default()
    };
    assert!(input_hook_should_check_app_switch(&settings, input_events));
    assert!(input_hook_should_check_app_switch_mouse_click(
        &settings,
        input_events
    ));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::ForegroundChanged
    ));

    settings.app_suspension.enabled = false;
    assert!(!input_hook_should_check_app_switch(&settings, input_events));
    assert!(!input_hook_should_check_app_switch_mouse_click(
        &settings,
        input_events
    ));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::ForegroundChanged
    ));
}

#[test]
fn adaptive_engine_keeps_priority_focus_events_in_either_profile() {
    use WindowsAutomationEvent::{ForegroundChanged, WindowCreated};

    let mut base = Settings::default();
    base.adaptive_engine.enabled = true;
    base.adaptive_engine.adaptive_processor_power_enabled = false;
    let check = |settings: Settings, expected: bool| {
        assert_eq!(
            windows_event_watcher_mode(&settings),
            expected.then_some(WindowsEventWatcherMode::Full)
        );
        let shared = shared_automation_state(settings);
        notify_windows_event(&shared, WindowCreated);
        notify_windows_event(&shared, ForegroundChanged);
        let events = automation_snapshot(&shared).unwrap().wake_events;
        assert_eq!(events.foreground_changed, expected);
        assert!(!events.window_created);
    };
    macro_rules! check_policy {
        ($feature:ident) => {
            for (focus, visible) in [(true, false), (false, true), (false, false)] {
                let mut settings = base.clone();
                let policy = &mut settings.$feature;
                policy.enabled = true;
                policy.foreground_detection_enabled = focus;
                policy.visible_window_detection_enabled = visible;
                check(settings.clone(), focus || visible);
                settings.battery_profile_mut();
                settings.$feature.enabled = false;
                check(settings, focus || visible);
            }
        };
    }
    check_policy!(efficiency_mode);
    check_policy!(process_priority);
    check_policy!(thread_priority);
    check_policy!(dynamic_priority_boost);
    check_policy!(io_priority);
    check_policy!(gpu_priority);
    check_policy!(memory_priority);
}

#[test]
fn event_driven_power_checks_drop_idle_polling_for_focus_only_rules() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = false;
    settings.by_focus.enabled = true;
    settings.by_focus.rules.push(ByFocusRule {
        enabled: true,
        name: "chat.exe".to_owned(),
        selector: ExecutableSelector::ExactName {
            executable_name: "chat.exe".to_owned(),
        },
        power_plan_guid: Some("active-guid".to_owned()),
    });

    assert!(power_plan_checks_required(&settings));
    assert!(windows_event_watcher_required(&settings));
    assert!(power_plan_check_delay(&settings, true, None, None, None).is_none());
    assert!(power_plan_check_delay(&settings, false, None, None, None).is_some());
}

#[test]
fn paused_cpu_load_readback_keeps_earlier_deadlines_and_watcher_fallback() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = false;
    settings.by_cpu_load.enabled = true;
    settings
        .by_cpu_load
        .rules
        .push(crate::config::ByCpuLoadRule {
            enabled: true,
            power_plan_guid: Some("cpu-plan".into()),
            ..Default::default()
        });
    let readback = Some(Duration::from_secs(10));
    assert_eq!(
        power_plan_check_delay(&settings, true, None, None, readback),
        readback
    );
    assert_eq!(
        power_plan_check_delay(&settings, false, None, None, readback),
        Some(configured_check_interval(&settings))
    );
    assert_eq!(
        power_plan_check_delay(&settings, true, None, None, None),
        Some(CPU_USAGE_REFRESH_INTERVAL)
    );

    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.power_save_guid = Some("idle-plan".into());
    let earlier = Duration::from_millis(250);
    let idle_for = Duration::from_secs(settings.by_activity.idle_timeout_seconds) - earlier;
    assert_eq!(
        power_plan_check_delay(&settings, true, Some(idle_for), None, readback),
        Some(earlier)
    );
}

#[test]
fn activity_input_resume_waits_for_hook_event() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.performance_guid = Some("active-guid".to_owned());

    assert!(power_plan_checks_required(&settings));
    assert!(windows_event_watcher_required(&settings));
    assert!(power_plan_check_delay(&settings, true, None, None, None).is_none());
    assert!(power_plan_check_delay(&settings, false, None, None, None).is_some());
}

#[test]
fn configured_check_interval_clamps_imported_values() {
    let mut settings = Settings::default();
    settings.general.check_interval_ms = 0;
    assert_eq!(
        configured_check_interval(&settings),
        Duration::from_millis(CHECK_INTERVAL_MIN_MS)
    );

    settings.general.check_interval_ms = u64::MAX;
    assert_eq!(
        configured_check_interval(&settings),
        Duration::from_millis(CHECK_INTERVAL_MAX_MS)
    );
}

#[test]
fn schedule_checks_sleep_until_next_time_boundary() {
    let boundary_delay = Duration::from_secs(17);
    let delay = bounded_by_time_check_delay(Some(boundary_delay), Duration::from_secs(1));
    assert_eq!(delay, boundary_delay);
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    assert_eq!(
        run_scheduled_power_plan_check(&mut scheduler, now, || Some(delay)),
        Some(delay)
    );
    assert!(!scheduler.is_due(RefreshDomain::PowerPlanCheck, now + delay / 2));
    assert!(scheduler.is_due(RefreshDomain::PowerPlanCheck, now + delay));
}

#[test]
fn schedule_checks_recheck_within_a_minute_without_clock_events() {
    assert_eq!(
        bounded_by_time_check_delay(None, Duration::from_secs(120)),
        Duration::from_secs(60)
    );
    let mut settings = Settings::default();
    settings.by_activity.enabled = false;
    settings.by_time.enabled = true;
    let clock = ByTimeClock::fixture(
        crate::platform::windows::local_clock::test_zone("UTC"),
        "2026-05-28T12:00:00Z".parse().unwrap(),
    );
    settings.by_time.rules = vec![ByTimeRule {
        enabled: true,
        name: "Tomorrow".to_owned(),
        days: vec![WeekdaySetting::Fri],
        start_time: "12:00".parse().unwrap(),
        end_time: "12:01".parse().unwrap(),
        power_plan_guid: Some("scheduled-guid".to_owned()),
    }];

    let delay = power_plan_check_delay(&settings, true, None, Some(&clock), None).unwrap();
    assert_eq!(
        power_plan_check_delay(&settings, true, None, None, None),
        Some(configured_check_interval(&settings)),
    );
    assert_eq!(delay, Duration::from_secs(60));
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    assert_eq!(
        run_scheduled_power_plan_check(&mut scheduler, now, || Some(delay)),
        Some(delay)
    );
    assert!(!scheduler.is_due(RefreshDomain::PowerPlanCheck, now + Duration::from_secs(59)));
    assert!(scheduler.is_due(RefreshDomain::PowerPlanCheck, now + Duration::from_secs(60)));
}

#[test]
fn by_activity_polls_when_it_can_target_a_power_plan() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.power_save_guid = Some("idle-guid".to_owned());

    assert!(power_plan_checks_required(&settings));
}

#[test]
fn controller_activity_poll_requires_a_usable_plan() {
    let mut settings = Settings::default();
    settings.by_activity.enabled = true;
    settings.by_activity.power_plans.power_save_guid = None;
    settings.by_activity.power_plans.performance_guid = Some("active-guid".to_owned());
    settings.by_activity.switch_to_performance_on_resume = false;

    assert!(!controller_activity_poll_required(&settings));

    settings.by_activity.switch_to_performance_on_resume = true;

    assert!(controller_activity_poll_required(&settings));
}

#[test]
fn process_appearance_scan_runs_for_enabled_process_features() {
    let mut settings = Settings::default();
    settings.efficiency_mode.enabled = true;

    assert!(process_appearance_scan_required(&settings));
    assert!(!power_plan_checks_required(&settings));
}

#[test]
fn disabled_automation_suppresses_worker_refreshes() {
    let mut settings = Settings::default();
    settings.general.enabled = false;
    settings.efficiency_mode.enabled = true;

    assert!(!feature_refresh_required(
        &settings,
        settings.efficiency_mode.enabled
    ));
    assert!(!process_appearance_scan_required(&settings));
    assert!(!power_plan_checks_required(&settings));
}

#[test]
fn adaptive_processor_power_and_process_policies_can_run_independently() {
    let mut settings = Settings::default();
    settings.adaptive_engine.adaptive_processor_power_enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;

    assert!(adaptive_power_plan_required(&settings));
    assert!(!adaptive_engine_process_required(&settings));

    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    settings.adaptive_engine.enabled = true;
    assert!(!adaptive_power_plan_required(&settings));
    assert!(adaptive_engine_process_required(&settings));
}

#[test]
fn adaptive_processor_demand_separates_hybrid_core_classes() {
    let processors = [
        LogicalProcessorInfo {
            index: 0,
            core_index: 0,
            kind: LogicalProcessorKind::Performance,
            efficiency_class: 1,
        },
        LogicalProcessorInfo {
            index: 1,
            core_index: 1,
            kind: LogicalProcessorKind::Efficiency,
            efficiency_class: 0,
        },
    ];

    let demand = adaptive_processor_demand(&[72.0, 91.0], &processors);

    assert_eq!(demand.peak_cpu_percent, None);
    assert_eq!(demand.performance_peak_cpu_percent, Some(72.0));
    assert_eq!(demand.efficiency_peak_cpu_percent, Some(91.0));
}

#[test]
fn workload_reaction_interval_is_independent_from_adaptive_power_sampling() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = true;
    settings.adaptive_engine_process.reaction_time_ms = 1_500;

    assert_eq!(
        adaptive_engine_process_refresh_interval(&settings),
        Duration::from_millis(1_500)
    );
    assert_eq!(
        ADAPTIVE_POWER_PLAN_REFRESH_INTERVAL,
        Duration::from_millis(500)
    );
    assert!(ADAPTIVE_IO_REFRESH_INTERVAL > ADAPTIVE_POWER_PLAN_REFRESH_INTERVAL);

    settings.adaptive_engine_process.reaction_time_ms = 1;
    assert_eq!(
        adaptive_engine_process_refresh_interval(&settings),
        Duration::from_millis(crate::config::ADAPTIVE_ENGINE_PROCESS_REACTION_INTERVAL_MIN_MS)
    );
}

#[test]
fn cpu_allocation_handoffs_bypass_release_retry_deadlines() {
    let now = Instant::now();
    let delay = Duration::from_secs(1);
    let mut scheduler = RefreshScheduler::new(now);
    scheduler.schedule_after(RefreshDomain::CpuAllocationReconciliation, now, delay);

    let dispatch = |immediate, retry, time| {
        CpuAllocationReconciliation::for_pass(immediate, retry, &scheduler, time)
    };
    assert_eq!(dispatch(false, true, now), None);
    assert_eq!(
        dispatch(true, true, now),
        Some(CpuAllocationReconciliation::Immediate)
    );
    for immediate in [false, true] {
        assert_eq!(
            dispatch(immediate, true, now + delay),
            Some(CpuAllocationReconciliation::IncludeReleaseRetries)
        );
    }
    assert_eq!(dispatch(false, false, now + delay), None);
}

#[test]
fn stop_tree_intent_and_failed_preflight_do_not_prove_running_app_loss() {
    use crate::foreground::ProcessInfo;
    let shared = shared_automation_state(Settings::default());
    let mut runner = RuntimeCore::default();
    let row = ProcessInfo {
        id: u32::MAX,
        creation_time: Some(42),
        name: "game.exe".into(),
        image_path: Some(r"C:\Apps\game.exe".into()),
        session_id: Some(1),
        parent_id: None,
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
    };
    let winner = (row.id, 42);
    let mut pass = CycleObservations::with_processes(vec![row.clone()]);
    let target = ProcessActionTarget {
        id: row.id,
        name: row.name.clone(),
        executable_path: row.image_path.clone().unwrap(),
        creation_time: 42,
        session_id: row.session_id,
        is_service_account: row.is_service_account,
    };
    let (result, reply) = sync_channel(1);
    runner.run_process_control_commands(
        &shared,
        VecDeque::from([
            ProcessControlCommand::StopTreeIntent {
                roots: vec![target.clone()],
            },
            ProcessControlCommand::StopProcesses {
                targets: vec![target],
                result,
            },
        ]),
        &mut pass,
    );
    assert!(reply.try_recv().unwrap().unwrap().preflight_failed);
    assert_eq!(pass.process_generation_lost(winner), Some(false));
    assert_eq!(
        CycleObservations::default().process_generation_lost(winner),
        None
    );
    for (generation, lost) in [(None, None), (Some(43), Some(true))] {
        let fresh = CycleObservations::with_processes(vec![ProcessInfo {
            creation_time: generation,
            ..row.clone()
        }]);
        assert_eq!(fresh.process_generation_lost(winner), lost);
    }
    assert_eq!(
        CycleObservations::with_processes(vec![]).process_generation_lost(winner),
        Some(true)
    );
}

#[cfg(not(miri))]
fn idle_runtime() -> RuntimeHandle {
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    let runtime = RuntimeHandle::start(&runtime_settings(settings));
    assert!(lock_unpoisoned(&runtime.thread).is_none());
    assert!(lock_unpoisoned(&runtime.event_watcher).is_none());
    runtime
}

#[cfg(not(miri))]
#[test]
fn settings_admitted_before_session_end_cannot_publish_tray_power_after_close() {
    for close_first in [false, true] {
        let runtime = idle_runtime();
        let (watcher, probe) = SelfPowerRetryWatcher::for_settings_test();
        runtime.shared.lock_state().tray_power = Some(watcher.request());
        let mut original = lock_unpoisoned(&runtime.self_power)
            .replace(watcher)
            .unwrap();
        original.shutdown().unwrap();
        notify_tray_visibility_changed(&runtime.shared, true);
        assert!(probe.wait_for_update());
        assert_eq!(probe.policy_and_writes(), (false, 1, 1));

        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.adaptive_engine.enabled = true;
        settings
            .adaptive_engine_process
            .cpu_pressure_restraint_enabled = true;
        assert!(preserve_self_priority_in_tray(&settings));
        let revision = SettingsRevision::initial().next();
        let saved =
            runtime_settings_with_runtime_and_persisted_revisions(settings, revision, revision);
        thread::scope(|scope| {
            // Pause watcher and worker startup in both orders. The owner slot gates
            // only the gap between accepting the revision and publishing tray power.
            let lifecycle = lock_unpoisoned(&runtime.lifecycle);
            let owner = lock_unpoisoned(&runtime.self_power);
            let save = scope.spawn(|| runtime.replace_settings(&saved));
            let (state, _) = runtime
                .shared
                .changed
                .wait_timeout_while(
                    runtime.shared.lock_state(),
                    Duration::from_secs(5),
                    |state| state.runtime_revision != revision,
                )
                .unwrap();
            let admitted = state.runtime_revision == revision && !state.stop_requested;
            drop(state);
            if close_first {
                runtime.request_session_end();
            }
            drop(owner);
            let updated = !close_first && probe.wait_for_update();
            if !close_first {
                runtime.request_session_end();
            }
            drop(lifecycle);
            save.join().unwrap();
            assert!(admitted);
            assert_eq!(updated, !close_first);
        });

        // If a late request escaped, collect its verified writes before comparing.
        if close_first && probe.policy_and_writes().0 {
            assert!(probe.wait_for_update());
        }
        let during_drain = probe.policy_and_writes();
        runtime.shutdown().unwrap();
        assert_eq!(
            during_drain,
            if close_first {
                (false, 1, 1)
            } else {
                (true, 1, 2)
            }
        );
        // Restoration is still owed when the saved policy could not be published.
        let (_, power, priority) = probe.policy_and_writes();
        assert_eq!((power, priority), (2, 2));
    }
}

#[cfg(not(miri))]
#[test]
fn stalled_windows_watcher_must_exit_before_replacement() {
    let runtime = idle_runtime();
    let (release, blocked) = sync_channel(1);
    let (exited, done) = sync_channel(1);
    let retiring = WindowsEventWatcher::for_shutdown_test(move || {
        blocked.recv_timeout(Duration::from_secs(10)).unwrap();
        exited.send(()).unwrap();
    });
    *lock_unpoisoned(&runtime.event_watcher) = Some(retiring);
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::System;
    let next = runtime_settings(settings);
    assert_eq!(
        windows_event_watcher_mode(&next.value),
        Some(WindowsEventWatcherMode::AppearanceOnly)
    );

    runtime.sync_windows_event_watcher(&next);
    {
        let slot = lock_unpoisoned(&runtime.event_watcher);
        let retained = slot
            .as_ref()
            .expect("watcher kept for the next reconciliation");
        assert_eq!(
            retained.mode(),
            WindowsEventWatcherMode::SuspendResumeAndSession
        );
        assert!(!retained.is_running() && !retained.has_finished());
    }
    assert!(runtime
        .status_snapshot_since(0)
        .unwrap()
        .worker_error
        .unwrap()
        .contains("still stopping"));
    release.send(()).unwrap();
    runtime.sync_windows_event_watcher(&next);
    assert_eq!(done.try_recv(), Ok(()));
    {
        let slot = lock_unpoisoned(&runtime.event_watcher);
        let replacement = slot.as_ref().unwrap();
        assert_eq!(replacement.mode(), WindowsEventWatcherMode::AppearanceOnly);
        assert!(replacement.is_running());
    }
    runtime.shutdown().unwrap();
    assert!(lock_unpoisoned(&runtime.event_watcher).is_none());
}

#[cfg(not(miri))]
#[test]
fn shutdown_during_sampling_rejects_late_callbacks_and_taken_command() {
    let runtime = idle_runtime();
    // Exercise the real callback with a mailbox that cannot change native state.
    let power = SelfPowerRequest::without_worker();
    runtime.shared.lock_state().tray_power = Some(power.clone());
    let visibility = Arc::clone(
        &lock_unpoisoned(&runtime.tray_visibility_watcher)
            .as_ref()
            .unwrap()
            .callback,
    );
    visibility(true);
    assert!(power.hidden_for_test());
    visibility(false);
    assert!(!power.hidden_for_test());
    {
        let mut state = runtime.shared.lock_state();
        let settings = Arc::make_mut(&mut state.settings);
        settings.general.enabled = true;
        settings.adaptive_engine.enabled = true;
        settings.adaptive_engine.adaptive_processor_power_enabled = false;
        assert!(!process_appearance_scan_required(settings));
        assert!(!power_plan_checks_required(settings));
        assert!(windows_event_wake_required(
            settings,
            WindowsAutomationEvent::SuspendResume
        ));
    }
    let (result, reply) = sync_channel(1);
    let command = ProcessControlCommand::DynamicPriorityBoost {
        targets: Vec::new(),
        state: DynamicPriorityBoostState::Enabled,
        result,
    };
    let (sampled, ready) = sync_channel(1);
    let timeout = Duration::from_secs(5);
    runtime
        .sync_worker_with_spawn(Some(command), |shared| {
            thread::Builder::new().spawn(move || {
                run_background_automation(
                    Arc::clone(&shared),
                    || Some(true),
                    || false,
                    |_| {
                        // The worker has taken the command but has not reached dispatch.
                        let state = shared.lock_state();
                        assert!(state.process_control_commands.is_empty());
                        assert!(state.worker_accepting_work);
                        let before = (state.change_generation, state.pending_events);
                        sampled.send(()).unwrap();
                        let (state, _) = shared
                            .changed
                            .wait_timeout_while(state, timeout, |state| !state.stop_requested)
                            .unwrap();
                        assert!(state.stop_requested);
                        drop(state);

                        visibility(true);
                        assert!(!power.hidden_for_test());
                        notify_windows_event(&shared, WindowsAutomationEvent::SuspendResume);
                        notify_temporary_sleep_watcher(&shared, true);
                        let state = shared.lock_state();
                        assert_eq!((state.change_generation, state.pending_events), before);
                        BottleneckSnapshot {
                            enabled: true,
                            ..Default::default()
                        }
                    },
                )
            })
        })
        .unwrap();
    ready.recv_timeout(timeout).unwrap();
    assert!(matches!(
        reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    runtime.shutdown().unwrap();
    assert!(matches!(
        reply.try_recv(),
        Ok(Err(RuntimeCommandError::RuntimeStopped))
    ));
    let state = runtime.shared.lock_state();
    assert!(state.status.feature_status.bottleneck_classifier.enabled);
    assert!(!state.worker_accepting_work);
}

#[cfg(not(miri))]
fn shutdown_with_temporary_watcher(
    watcher: WindowsEventWatcher,
    panic_owner: bool,
) -> Result<(), String> {
    let runtime = idle_runtime();
    let shared = Arc::clone(&runtime.shared);
    *lock_unpoisoned(&runtime.thread) = Some(thread::spawn(move || {
        let _guard = AutomationWorkerExitGuard { shared: &shared };
        let mut runner = RuntimeCore::for_worker(&shared)?;
        runner.temporary_sleep_watcher = Some(watcher);
        drop(
            shared
                .changed
                .wait_while(shared.lock_state(), |state| !state.stop_requested)
                .unwrap(),
        );
        if panic_owner {
            panic!("simulated automation owner panic");
        }
        runner.shutdown()
    }));

    let result = runtime.shutdown();
    assert_eq!(runtime.shutdown(), result);
    result
}

#[cfg(not(miri))]
#[test]
fn temporary_sleep_watcher_shutdown_reports_an_unconfirmed_join() {
    let (resume, blocked) = sync_channel(1);
    let (finished, done) = sync_channel(1);
    let watcher = WindowsEventWatcher::for_shutdown_test(move || {
        blocked.recv_timeout(Duration::from_secs(10)).unwrap();
        finished.send(()).unwrap();
    });
    let result = shutdown_with_temporary_watcher(watcher, false);
    resume.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    let error = result.unwrap_err();
    assert!(error.contains("Temporary sleep watcher shutdown failed"));
    assert!(error.contains("still stopping"));
}

#[cfg(not(miri))]
#[test]
fn temporary_sleep_watcher_shutdown_reports_a_thread_panic() {
    let watcher = WindowsEventWatcher::for_shutdown_test(|| panic!("watcher cleanup failed"));
    let error = shutdown_with_temporary_watcher(watcher, false).unwrap_err();
    assert!(error.contains("Temporary sleep watcher shutdown failed"));
    assert!(error.contains("thread panicked"));
}

#[cfg(not(miri))]
#[test]
fn temporary_sleep_watcher_shutdown_joins_on_normal_exit_and_owner_unwind() {
    for panic_owner in [false, true] {
        let (finished, done) = sync_channel(1);
        let watcher = WindowsEventWatcher::for_shutdown_test(move || finished.send(()).unwrap());
        let result = shutdown_with_temporary_watcher(watcher, panic_owner);
        assert_eq!(done.try_recv(), Ok(()));
        if panic_owner {
            assert!(result
                .unwrap_err()
                .contains("simulated automation owner panic"));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn shutdown_retains_terminal_worker_results() {
    for failure in [false, true] {
        let automation = RuntimeHandle::start(&runtime_settings(Settings::default()));
        automation.shutdown().expect("initial idle shutdown");
        *lock_unpoisoned(&automation.shutdown_result) = None;
        *lock_unpoisoned(&automation.thread) = Some(thread::spawn(move || {
            if failure {
                Err("injected cleanup failure".into())
            } else {
                Ok(())
            }
        }));
        let first = automation.shutdown();
        assert_eq!(first.is_err(), failure);
        assert_eq!(automation.shutdown(), first);
        assert!(lock_unpoisoned(&automation.shared.state).stop_requested);
        if failure {
            assert!(first.unwrap_err().contains("injected cleanup failure"));
            let first_status = automation.status_snapshot_since(0).unwrap();
            let second_status = automation.status_snapshot_since(0).unwrap();
            assert_eq!(first_status.worker_error, second_status.worker_error);
            assert!(second_status.worker_error.is_some());
        }
    }
}

#[test]
fn unrelated_wakes_preserve_periodic_power_plan_checks() {
    let start = Instant::now();
    let mut scheduler = RefreshScheduler::new(start);
    let mut checks = Vec::new();
    for ms in [
        0, 250, 370, 500, 750, 1000, 1250, 1500, 1750, 2000, 2250, 2500, 2750, 3000,
    ] {
        let now = start + Duration::from_millis(ms);
        let wait = run_scheduled_power_plan_check(&mut scheduler, now, || {
            checks.push(ms);
            Some(Duration::from_secs(1))
        });
        assert_eq!(wait, Some(Duration::from_millis(1000 - ms % 1000)));
        scheduler.schedule_after(
            RefreshDomain::ControllerActivity,
            now,
            Duration::from_millis(250),
        );
        let mut plan = RefreshSchedule::default();
        plan.set(
            RefreshDomain::ControllerActivity,
            true,
            Duration::from_millis(250),
        );
        assert!(plan.minimum_wait(&scheduler, wait, now).unwrap() <= Duration::from_millis(250));
    }
    assert_eq!(checks, [0, 1000, 2000, 3000]);
    let now = start + Duration::from_millis(3100);
    scheduler.invalidate(SchedulerEvent::SettingsChanged, now);
    assert_eq!(
        run_scheduled_power_plan_check(&mut scheduler, now, || None),
        None
    );
    assert!(scheduler.is_due(RefreshDomain::PowerPlanCheck, now));
}

pub(super) fn shared_automation_state(settings: Settings) -> SharedAutomationState {
    SharedAutomationState {
        diagnostics: crate::runtime::RuntimeDiagnostics::SILENT,
        notify: TrayDelivery::DETACHED.notify,
        report_active_plan_read_error: |_| {},
        report_suspension_cleanup_error: |_, _| {},
        state: Mutex::new(AutomationWorkerState {
            settings: Arc::new(settings),
            runtime_revision: SettingsRevision::initial(),
            persisted_revision: SettingsRevision::initial(),
            change_generation: 0,
            status: RuntimeStatusSnapshot::default(),
            pending_auto_exclusions: AutoExclusionPatch::default(),
            pending_auto_exclusions_revision: None,
            exclusion_retry: Default::default(),
            process_control_commands: VecDeque::new(),
            idle_action_log: Some(ActionLog::default()),
            action_log_clear_requested: false,
            pending_events: AutomationWakeEvents::default(),
            pending_guarded_thresholds: Default::default(),
            pending_keep_running_resets: Default::default(),
            pending_instance_limits_resets: instance_limits::PendingResets::default(),
            pending_instance_balancing_resets: instance_balancing::PendingResets::default(),
            pending_sleep_prevention_settings: Default::default(),
            input_activity: InputActivityTracker::default(),
            input_hook_source: None,
            windows_event_watcher_active: true,
            tray_power: None,
            worker_accepting_work: false,
            stop_requested: false,
        }),
        changed: Condvar::new(),
        status_generation: AtomicU64::new(0),
        pending_auto_exclusions_generation: AtomicU64::new(0),
        auto_exclusion_wake: Mutex::new(None),
        session_ending: AtomicBool::new(false),
    }
}

#[test]
fn instance_balancing_status_rejects_samples_from_superseded_intake() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.instance_balancing.enabled = true;
    settings
        .instance_balancing
        .rules
        .push(crate::config::InstanceBalancingRule {
            enabled: true,
            selector: r"C:\Apps\original.exe".into(),
        });
    settings
        .instance_balancing
        .rules
        .push(crate::config::InstanceBalancingRule {
            enabled: true,
            selector: r"C:\Before\original.exe".into(),
        });
    let shared = shared_automation_state(settings.clone());
    let old = automation_snapshot(&shared).unwrap();
    let mut observed = InstanceBalancingSnapshot {
        enabled: true,
        scanned_processes: 2,
        adjusted_processes: 2,
        detail: Some(InstanceBalancingDetail::Assigned(2)),
        ..Default::default()
    };
    let original_rule = settings.instance_balancing.rules[0].clone();
    observed.record_rule(
        Arc::new(original_rule.clone()),
        ActionLogResult::Applied,
        InstanceBalancingDetail::Assigned(2),
    );
    settings.instance_balancing.rules[1].selector = r"C:\Other\original.exe".into();
    let current_rule = settings.instance_balancing.rules[1].clone();
    {
        let mut state = lock_unpoisoned(&shared.state);
        instance_balancing::record_settings_changes(&mut state, &settings);
        state.settings = Arc::new(settings);
    }
    instance_balancing::publish_status(&shared, &old.settings, true, observed.clone());
    assert_eq!(shared.status_generation.load(Ordering::Acquire), 0);

    let current = automation_snapshot(&shared).unwrap();
    let error = "incomplete observation".to_owned();
    let detail = InstanceBalancingDetail::Diagnostic(error.clone());
    observed.last_error = Some(error);
    observed.detail = Some(detail.clone());
    observed.record_rule(
        Arc::new(current_rule.clone()),
        ActionLogResult::Skipped,
        detail,
    );
    instance_balancing::publish_status(&shared, &current.settings, true, observed);
    assert_eq!(shared.status_generation.load(Ordering::Acquire), 1);
    {
        let state = lock_unpoisoned(&shared.state);
        let status = &state.status.feature_status.instance_balancing;
        assert!(!status.process_activity_known);
        assert_eq!(
            status.rule_result(&original_rule),
            Some((
                ActionLogResult::Applied,
                &InstanceBalancingDetail::Assigned(2)
            ))
        );
        assert!(matches!(
            status.rule_result(&current_rule),
            Some((
                ActionLogResult::Skipped,
                InstanceBalancingDetail::Diagnostic(_)
            ))
        ));
        let unsaved = crate::config::InstanceBalancingRule {
            selector: r"C:\Draft\original.exe".into(),
            ..current_rule.clone()
        };
        assert_eq!(status.rule_result(&unsaved), None);
        let disabled = crate::config::InstanceBalancingRule {
            enabled: false,
            ..current_rule.clone()
        };
        assert_eq!(status.rule_result(&disabled), None);
    }

    set_windows_event_watcher_active(&shared, false);
    {
        let state = lock_unpoisoned(&shared.state);
        assert_eq!(
            state
                .status
                .feature_status
                .instance_balancing
                .rule_result(&original_rule),
            None
        );
    }
    set_windows_event_watcher_active(&shared, true);
    instance_balancing::publish_status(
        &shared,
        &current.settings,
        true,
        InstanceBalancingSnapshot::default(),
    );
    assert_eq!(shared.status_generation.load(Ordering::Acquire), 2);
}

#[test]
fn self_power_survives_automation_failure_until_session_end() {
    let shared = shared_automation_state(Settings::default());
    let power = SelfPowerRequest::without_worker();
    {
        let mut state = shared.lock_state();
        state.tray_power = Some(power.clone());
        shared.stop_after_state_failure(&mut state);
    }
    notify_tray_visibility_changed(&shared, true);
    assert!(power.hidden_for_test());
    notify_tray_visibility_changed(&shared, false);
    assert!(!power.hidden_for_test());
    shared.request_session_end();
    notify_tray_visibility_changed(&shared, true);
    assert!(!power.hidden_for_test());
}

#[test]
fn tray_visibility_edges_remain_pending_before_the_worker_waits() {
    let shared = shared_automation_state(Settings::default());
    lock_unpoisoned(&shared.state).worker_accepting_work = true;
    let before = automation_snapshot(&shared).unwrap().change_generation;

    notify_tray_visibility_changed(&shared, true);
    notify_tray_visibility_changed(&shared, false);

    assert_eq!(lock_unpoisoned(&shared.state).change_generation, before + 2);
    assert!(!wait_for_wake(&shared, None, before));
    let snapshot = automation_snapshot(&shared).unwrap();
    assert_eq!(
        snapshot.wake_events,
        AutomationWakeEvents {
            tray_visibility_changed: true,
            ..Default::default()
        }
    );
    assert_eq!(
        automation_snapshot(&shared).unwrap().wake_events,
        AutomationWakeEvents::default()
    );
}

#[test]
fn system_bottleneck_sampling_restarts_after_a_tray_restore() {
    use std::sync::mpsc;

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    assert!(automation_worker_required(&settings));
    assert!(!process_appearance_scan_required(&settings));
    assert!(!power_plan_checks_required(&settings));

    let shared = Arc::new(shared_automation_state(settings));
    lock_unpoisoned(&shared.state).worker_accepting_work = true;
    let (entered, passes) = mpsc::channel();
    let (advance, visibility) = mpsc::channel();
    let (sampled, samples) = mpsc::channel();
    let worker_shared = Arc::clone(&shared);
    let worker = thread::spawn(move || {
        run_background_automation(
            worker_shared,
            || Some(true),
            || {
                let _ = entered.send(());
                visibility.recv().unwrap_or(true)
            },
            |_| {
                let _ = sampled.send(());
                BottleneckSnapshot {
                    enabled: true,
                    ..BottleneckSnapshot::default()
                }
            },
        )
    });
    let timeout = Duration::from_secs(3);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        passes.recv_timeout(timeout).unwrap();
        for (hidden, sample_count) in [(true, 0), (false, 1), (true, 0), (false, 1)] {
            // Queue the next visibility edge before the current pass waits. The next pass
            // must observe that edge and can only begin after this one has published.
            notify_tray_visibility_changed(&shared, hidden);
            advance.send(hidden).unwrap();
            passes
                .recv_timeout(timeout)
                .expect("worker did not process the tray event");
            let state = lock_unpoisoned(&shared.state);
            assert_eq!(
                state.status.feature_status.bottleneck_classifier.enabled,
                !hidden
            );
            assert_eq!(samples.try_iter().count(), sample_count);
        }
    }));
    {
        let mut state = lock_unpoisoned(&shared.state);
        state.stop_requested = true;
        shared.changed.notify_one();
    }
    drop(advance);
    worker.join().unwrap().unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn battery_only_system_bottleneck_detects_source_changes_without_full_event_coverage() {
    use std::sync::{atomic::AtomicBool, mpsc};

    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    let battery = settings.battery_profile_mut();
    battery.adaptive_engine.enabled = true;
    assert!(!adaptive_engine_process_required(battery));
    assert!(!adaptive_power_plan_required(battery));

    let shared = Arc::new(shared_automation_state(settings));
    {
        let mut state = lock_unpoisoned(&shared.state);
        state.worker_accepting_work = true;
        state.windows_event_watcher_active = false;
    }
    let plugged_in = Arc::new(AtomicBool::new(true));
    let (pass, passes) = mpsc::channel();
    let worker_shared = Arc::clone(&shared);
    let worker_plugged_in = Arc::clone(&plugged_in);
    let worker = thread::spawn(move || {
        run_background_automation(
            worker_shared,
            || {
                let plugged_in = worker_plugged_in.load(Ordering::Acquire);
                let _ = pass.send(plugged_in);
                Some(plugged_in)
            },
            || false,
            |_| BottleneckSnapshot {
                enabled: true,
                ..BottleneckSnapshot::default()
            },
        )
    });
    let timeout = Duration::from_secs(4);
    let classifier_enabled = || {
        lock_unpoisoned(&shared.state)
            .status
            .feature_status
            .bottleneck_classifier
            .enabled
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Let the otherwise idle worker get past its startup refreshes.
        for _ in 0..3 {
            assert!(passes.recv_timeout(timeout).unwrap());
        }
        assert!(!classifier_enabled());

        for new_source in [false, true] {
            plugged_in.store(new_source, Ordering::Release);
            let deadline = Instant::now() + timeout;
            while classifier_enabled() == new_source {
                assert!(Instant::now() < deadline, "source change was not processed");
                thread::sleep(Duration::from_millis(5));
            }
        }
    }));
    {
        let mut state = lock_unpoisoned(&shared.state);
        state.stop_requested = true;
        shared.changed.notify_one();
    }
    worker.join().unwrap().unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn resource_thresholds_requalify_after_policy_edits_that_restore_the_original_settings() {
    use std::collections::BTreeMap;

    use crate::{
        config::{ResourceThresholdsAction, ResourceThresholdsRule},
        cpu::ProcessCpuSample,
        foreground::{ProcessInfo, ProcessResourceSample},
    };

    let path = r"C:\Apps\test.exe";
    let mut rule = ResourceThresholdsRule::new(path.into());
    rule.cpu.enabled = false;
    rule.memory.enabled = true;
    rule.memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.resource_thresholds.enabled = true;
    settings.resource_thresholds.sustained_seconds = 2;
    settings.resource_thresholds.rules.push(rule);

    let process = ProcessInfo {
        id: u32::MAX,
        creation_time: Some(10),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "test.exe".into(),
        image_path: Some(path.into()),
    };
    let shared = shared_automation_state(settings.clone());
    let save = |next: &Settings| {
        let mut state = shared.lock_state();
        let previous = Arc::clone(&state.settings);
        state
            .pending_events
            .record_resource_thresholds_policy_change(&previous, next);
        state.pending_events.settings_changed = true;
        state.settings = Arc::new(next.clone());
    };
    let mut runner = RuntimeCore::default();
    let start = Instant::now();
    for second in 0..=6 {
        match second {
            1 => {
                let mut disabled = settings.clone();
                disabled.resource_thresholds.enabled = false;
                save(&disabled);
                save(&settings);
            }
            2 => {
                settings.resource_thresholds.rules[0].notify = false;
                settings.memory_trim.enabled = true;
                save(&settings);
            }
            4 => {
                let mut edited = settings.clone();
                edited.resource_thresholds.rules[0].memory.critical.action =
                    ResourceThresholdsAction::Alert;
                save(&edited);
                save(&settings);
            }
            _ => {}
        }
        let snapshot = automation_snapshot(&shared).expect("automation remains open");
        runner.note_settings(&snapshot.settings, snapshot.wake_events, Some(true));
        let now = start + Duration::from_secs(second);
        let sample = ProcessResourceSample {
            cpu: ProcessCpuSample {
                cpu_time_100ns: 1,
                sampled_at: now,
            },
            creation_time: 10,
            working_set_bytes: Some(950),
            private_commit_bytes: None,
            efficiency_mode: None,
        };
        let (_, events) = runner.resource_thresholds_manager.policy.evaluate(
            &snapshot.settings.resource_thresholds,
            std::slice::from_ref(&process),
            &BTreeMap::from([(process.id, sample)]),
            Some(1000),
            now,
        );
        assert_eq!(
            events.len(),
            usize::from(matches!(second, 3 | 6)),
            "t={second}s"
        );
    }
}

#[test]
fn resource_thresholds_restart_qualification_after_interruptions_and_preserve_fired_incidents() {
    use std::collections::BTreeMap;

    use crate::{
        config::{ResourceThresholdsMetric, ResourceThresholdsRule},
        cpu::ProcessCpuSample,
        foreground::{ProcessInfo, ProcessResourceSample},
    };
    use ResourceThresholdsMetric::{CpuPercent, MemoryPercent};
    use WindowsAutomationEvent::{SessionChanged, SessionNotificationsRestored, SuspendResume};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.resource_thresholds.enabled = true;
    settings.resource_thresholds.sustained_seconds = 2;
    let processes = ["fired.exe", "qualifying.exe"].map(|name| {
        let path = format!(r"C:\Apps\{name}");
        let mut rule = ResourceThresholdsRule::new(path.clone());
        rule.memory.enabled = true;
        let id = u32::MAX - settings.resource_thresholds.rules.len() as u32;
        settings.resource_thresholds.rules.push(rule);
        ProcessInfo {
            id,
            creation_time: Some(10),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: name.into(),
            image_path: Some(path.into()),
        }
    });
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeWithOptionalSession)
    );
    // Timer Resolution needs full coverage for power changes but does not request session wakes.
    let mut full_settings = settings.clone();
    full_settings.timer_resolution.enabled = true;
    full_settings
        .timer_resolution
        .rules
        .push(TimerResolutionRule {
            enabled: true,
            selector: r"C:\Apps\editor.exe".into(),
            desired_100ns: 10_000,
        });
    full_settings.battery_profile_mut().timer_resolution.enabled = false;
    assert_eq!(
        windows_event_watcher_mode(&full_settings),
        Some(WindowsEventWatcherMode::Full)
    );
    for (settings, event) in [
        (&settings, Some(SuspendResume)),
        (&settings, Some(SessionChanged)),
        (&settings, Some(SessionNotificationsRestored)),
        (&full_settings, Some(SessionChanged)),
        (&settings, None),
    ] {
        let shared = shared_automation_state(settings.clone());
        let mode = windows_event_watcher_mode(settings).expect("event watcher is required");
        shared.lock_state().windows_event_watcher_active = mode == WindowsEventWatcherMode::Full;
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        for second in 0..=8 {
            if second == 4 {
                match event {
                    Some(event) => notify_windows_event(&shared, event),
                    None => {
                        let before_loss = shared.lock_state().change_generation;
                        notify_windows_event_watcher_lost(&shared, mode);
                        notify_windows_event_watcher_lost(&shared, mode);
                        assert_eq!(shared.lock_state().change_generation, before_loss + 1);
                    }
                }
                assert!(current_resource_thresholds_settings(
                    &shared,
                    settings,
                    None,
                    "qualifying.exe"
                )
                .is_none());
            }
            let snapshot = automation_snapshot(&shared).expect("automation remains open");
            assert_eq!(
                snapshot
                    .wake_events
                    .resource_thresholds_observations_interrupted(),
                second == 4
            );
            runner.note_settings(&snapshot.settings, snapshot.wake_events, Some(true));
            let now = start + Duration::from_secs(second);
            let samples =
                BTreeMap::from_iter(processes.iter().enumerate().map(|(index, process)| {
                    let active_seconds = if index == 0 {
                        second
                    } else {
                        second.saturating_sub(2)
                    };
                    (
                        process.id,
                        ProcessResourceSample {
                            cpu: ProcessCpuSample {
                                cpu_time_100ns: active_seconds * 100_000_000_000,
                                sampled_at: now,
                            },
                            creation_time: 10,
                            working_set_bytes: Some(if index == 0 || second >= 3 {
                                950
                            } else {
                                0
                            }),
                            private_commit_bytes: None,
                            efficiency_mode: None,
                        },
                    )
                }));
            let (_, events) = runner.resource_thresholds_manager.policy.evaluate(
                &snapshot.settings.resource_thresholds,
                &processes,
                &samples,
                Some(1000),
                now,
            );
            let expected = match second {
                2 => &[("fired.exe", MemoryPercent)][..],
                3 => &[("fired.exe", CpuPercent)][..],
                6 => &[("qualifying.exe", MemoryPercent)][..],
                7 => &[("qualifying.exe", CpuPercent)][..],
                _ => &[],
            };
            assert_eq!(
                events
                    .iter()
                    .map(|event| (event.name.as_str(), event.metric))
                    .collect::<Vec<_>>(),
                expected,
                "t={second}s"
            );
        }
    }
}

#[test]
fn resource_thresholds_actions_require_current_policy_and_ongoing_observation_context() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.resource_thresholds.enabled = true;
    settings
        .resource_thresholds
        .rules
        .push(crate::config::ResourceThresholdsRule::new(
            r"C:\Apps\test.exe".into(),
        ));
    let shared = shared_automation_state(settings.clone());
    assert!(current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_some());

    {
        let mut state = lock_unpoisoned(&shared.state);
        state.pending_events.settings_changed = true;
        state.pending_events.power_changed = true;
        let current = Arc::make_mut(&mut state.settings);
        current.memory_trim.enabled = !current.memory_trim.enabled;
    }
    let current = current_resource_thresholds_settings(&shared, &settings, None, "test.exe")
        .expect("unrelated changes retain the qualified response");
    assert_ne!(current.memory_trim.enabled, settings.memory_trim.enabled);

    let mut guard_off = settings.clone();
    guard_off
        .advanced
        .process_guard
        .set_enabled("searchhost.exe", false);
    let saved = shared_automation_state(guard_off.clone());
    assert!(
        current_resource_thresholds_settings(&saved, &guard_off, None, "SearchHost.exe").is_some()
    );
    lock_unpoisoned(&saved.state)
        .pending_guarded_thresholds
        .insert("searchhost.exe");
    assert!(
        current_resource_thresholds_settings(&saved, &guard_off, None, "SearchHost.exe").is_none()
    );
    assert!(current_resource_thresholds_settings(&saved, &guard_off, None, "other.exe").is_some());
    assert!(
        current_resource_thresholds_settings(&shared, &guard_off, None, "SearchHost.exe").is_none()
    );

    type Change<T> = (&'static str, fn(&mut T));
    let settings_changes: [Change<Settings>; 4] = [
        ("master disabled", |current| current.general.enabled = false),
        ("Resource Thresholds disabled", |current| {
            current.resource_thresholds.enabled = false
        }),
        ("rule disabled", |current| {
            current.resource_thresholds.rules[0].enabled = false
        }),
        ("cross-session permission changed", |current| {
            current.general.allow_cross_session_process_control =
                !current.general.allow_cross_session_process_control;
        }),
    ];
    for (name, change) in settings_changes {
        let mut current = settings.clone();
        change(&mut current);
        let shared = shared_automation_state(current.clone());
        assert!(
            current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_none(),
            "{name}"
        );
        let restored = shared_automation_state(settings.clone());
        {
            let mut state = restored.lock_state();
            state
                .pending_events
                .record_resource_thresholds_policy_change(&settings, &current);
            state
                .pending_events
                .record_resource_thresholds_policy_change(&current, &settings);
        }
        assert!(
            current_resource_thresholds_settings(&restored, &settings, None, "test.exe").is_none(),
            "{name} followed by restoring the original policy"
        );
    }

    let intents: [Change<AutomationWorkerState>; 4] = [
        ("shutdown", |state| state.stop_requested = true),
        ("suspend or resume", |state| {
            state.pending_events.suspend_resume = true
        }),
        ("session change", |state| {
            state.pending_events.session_changed = true
        }),
        ("full watcher loss", |state| {
            state.pending_events.windows_event_watcher_change =
                Some(WindowsEventWatcherChange::Lost)
        }),
    ];
    for (name, queue) in intents {
        let shared = shared_automation_state(settings.clone());
        queue(&mut lock_unpoisoned(&shared.state));
        assert!(
            current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_none(),
            "{name}"
        );
    }
}

#[test]
fn resource_thresholds_notification_rechecks_saved_flags_without_blocking_actions() {
    use crate::config::ResourceThresholdsRule;

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.resource_thresholds.enabled = true;
    settings.resource_thresholds.notify = true;
    settings.resource_thresholds.rules = [r"C:\Apps\worker.exe", r"C:\Apps\editor.exe"]
        .into_iter()
        .map(|path| ResourceThresholdsRule::new(path.into()))
        .collect();
    let shared = shared_automation_state(settings.clone());
    assert!(
        current_resource_thresholds_settings(&shared, &settings, Some(0), "test.exe").is_some()
    );

    Arc::make_mut(&mut lock_unpoisoned(&shared.state).settings)
        .resource_thresholds
        .rules[0]
        .notify = false;
    assert!(
        current_resource_thresholds_settings(&shared, &settings, Some(0), "test.exe").is_none()
    );
    assert!(
        current_resource_thresholds_settings(&shared, &settings, Some(1), "test.exe").is_some()
    );
    assert!(current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_some());

    Arc::make_mut(&mut lock_unpoisoned(&shared.state).settings)
        .resource_thresholds
        .notify = false;
    assert!(
        current_resource_thresholds_settings(&shared, &settings, Some(1), "test.exe").is_none()
    );
    assert!(current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_some());

    {
        let mut state = lock_unpoisoned(&shared.state);
        let current = Arc::make_mut(&mut state.settings);
        current.resource_thresholds.notify = true;
        current.general.windows_notifications = false;
    }
    assert!(
        current_resource_thresholds_settings(&shared, &settings, Some(1), "test.exe").is_none()
    );
    assert!(current_resource_thresholds_settings(&shared, &settings, None, "test.exe").is_some());
}

#[test]
fn foreground_changes_skip_power_plan_rules_that_do_not_use_focus() {
    let defaults = Settings::default();
    let mut activity = defaults.clone();
    activity.by_activity.enabled = true;
    activity.by_activity.input_detection.keyboard = true;
    activity.by_activity.power_plans.power_save_guid = Some("idle-plan".into());
    activity.by_activity.power_plans.performance_guid = Some("active-plan".into());
    let mut time = defaults.clone();
    time.by_time.enabled = true;
    time.by_time.rules[0].power_plan_guid = Some("time-plan".into());
    let mut cpu = defaults;
    cpu.by_cpu_load.enabled = true;
    cpu.by_cpu_load.rules.push(crate::config::ByCpuLoadRule {
        enabled: true,
        power_plan_guid: Some("cpu-plan".into()),
        ..Default::default()
    });

    for (name, settings) in [
        ("By Activity", activity),
        ("By Time", time),
        ("By CPU Load", cpu),
    ] {
        assert!(power_plan_checks_required(&settings), "{name}");
        assert_eq!(
            windows_event_watcher_mode(&settings),
            Some(WindowsEventWatcherMode::Full)
        );
        let shared = shared_automation_state(settings);
        notify_windows_event(&shared, WindowsAutomationEvent::ForegroundChanged);
        let snapshot = automation_snapshot(&shared).unwrap();
        assert_eq!(snapshot.change_generation, 0, "{name}");
        assert_eq!(
            snapshot.wake_events,
            AutomationWakeEvents::default(),
            "{name}"
        );

        notify_windows_event(&shared, WindowsAutomationEvent::PowerChanged);
        let snapshot = automation_snapshot(&shared).unwrap();
        assert_eq!(snapshot.change_generation, 1, "{name}");
        assert!(snapshot.wake_events.power_changed, "{name}");
    }
}

#[test]
fn callbacks_deliver_events_for_either_profile_without_polling() {
    let shared = shared_automation_state(Settings::default());
    let source = Arc::new(AtomicBool::new(false));
    configure_input_activity(
        &shared,
        Some((
            Arc::clone(&source),
            InputHookConfig {
                keyboard: true,
                mouse: true,
            },
        )),
    );
    let _ = automation_snapshot(&shared);
    for battery_only in [true, false] {
        let mut settings = Settings::default();
        settings.battery_profile_mut();
        let profile = if battery_only {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.general.enabled = true;
        profile.by_time.enabled = true;
        profile.by_time.rules.push(crate::config::ByTimeRule {
            enabled: true,
            days: vec![WeekdaySetting::Mon],
            power_plan_guid: Some("time-plan".into()),
            ..Default::default()
        });
        profile.by_focus.enabled = true;
        profile.by_focus.rules.push(ByFocusRule {
            enabled: true,
            name: String::new(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\test.exe".into(),
            },
            power_plan_guid: Some("test-plan".into()),
        });
        assert!(windows_event_watcher_required(&settings));
        lock_unpoisoned(&shared.state).settings = Arc::new(settings.clone());
        for event in [
            WindowsAutomationEvent::ForegroundChanged,
            WindowsAutomationEvent::PowerChanged,
            WindowsAutomationEvent::SuspendResume,
            WindowsAutomationEvent::SessionChanged,
            WindowsAutomationEvent::ClockChanged,
        ] {
            let before = lock_unpoisoned(&shared.state).change_generation;
            let notified_at = Instant::now();
            notify_windows_event(&shared, event);
            assert_eq!(lock_unpoisoned(&shared.state).change_generation, before + 1);
            assert!(!wait_for_wake(&shared, None, before));
            let snapshot = automation_snapshot(&shared).unwrap();
            let mut expected = AutomationWakeEvents::default();
            expected.insert_windows_event(event);
            if expected.temporary_sleep_prevention_interrupted_at.is_some() {
                let interrupted_at = snapshot
                    .wake_events
                    .temporary_sleep_prevention_interrupted_at
                    .expect("a session or suspend event records its receipt time");
                assert!((notified_at..=Instant::now()).contains(&interrupted_at));
                expected.temporary_sleep_prevention_interrupted_at = Some(interrupted_at);
            }
            assert_eq!(snapshot.wake_events, expected);
            assert_eq!(snapshot.change_generation, before + 1);
        }
        let profile = if battery_only {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.by_focus.enabled = false;
        profile.process_priority.enabled = true;
        lock_unpoisoned(&shared.state).settings = Arc::new(settings.clone());
        notify_windows_event(&shared, WindowsAutomationEvent::ForegroundChanged);
        notify_windows_event(&shared, WindowsAutomationEvent::PowerChanged);
        let events = automation_snapshot(&shared).unwrap().wake_events;
        assert!(events.foreground_changed && events.power_changed);

        let profile = if battery_only {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.by_activity.enabled = true;
        profile.by_activity.input_detection.keyboard = true;
        profile.by_activity.input_detection.mouse = false;
        settings.app_suspension.enabled = true;
        lock_unpoisoned(&shared.state).settings = Arc::new(settings.clone());
        let before = lock_unpoisoned(&shared.state).change_generation;
        notify_input_event(
            &shared,
            &source,
            InputHookEvents {
                keyboard: true,
                ..Default::default()
            },
        );
        assert_eq!(lock_unpoisoned(&shared.state).change_generation, before);

        let profile = if battery_only {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.by_activity.power_plans.power_save_guid = Some("idle-guid".to_owned());
        lock_unpoisoned(&shared.state).settings = Arc::new(settings.clone());
        notify_input_event(
            &shared,
            &source,
            InputHookEvents {
                mouse: true,
                ..Default::default()
            },
        );
        assert_eq!(
            automation_snapshot(&shared).unwrap().wake_events,
            AutomationWakeEvents::default()
        );
        notify_input_event(
            &shared,
            &source,
            InputHookEvents {
                keyboard: true,
                app_switch: true,
                mouse_click: true,
                ..Default::default()
            },
        );
        let events = automation_snapshot(&shared).unwrap().wake_events;
        assert!(events.input_activity && events.app_switch && events.app_switch_mouse_click);

        settings.general.enabled = false;
        settings.battery_profile_mut().general.enabled = false;
        lock_unpoisoned(&shared.state).settings = Arc::new(settings);
        let before = lock_unpoisoned(&shared.state).change_generation;
        notify_windows_event(&shared, WindowsAutomationEvent::ForegroundChanged);
        notify_input_event(
            &shared,
            &source,
            InputHookEvents {
                keyboard: true,
                app_switch: true,
                mouse_click: true,
                ..Default::default()
            },
        );
        assert_eq!(lock_unpoisoned(&shared.state).change_generation, before);
    }
    lock_unpoisoned(&shared.state).stop_requested = true;
    let before = lock_unpoisoned(&shared.state).change_generation;
    notify_windows_event(&shared, WindowsAutomationEvent::AppearanceChanged);
    assert_eq!(lock_unpoisoned(&shared.state).change_generation, before);
}

#[test]
fn input_hook_loss_clears_activity_without_displacing_a_replacement() {
    use crate::config::InputDetectionSettings;

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.app_suspension.enabled = true;
    let shared = shared_automation_state(settings);
    let config = InputHookConfig {
        keyboard: true,
        mouse: true,
    };
    let selected = InputDetectionSettings {
        keyboard: true,
        mouse: true,
        controller: false,
    };
    let idle_for = |snapshot: &AutomationSnapshot| {
        snapshot
            .input_activity
            .idle_for(&selected, None, Instant::now())
    };
    let switch = InputHookEvents {
        keyboard: true,
        app_switch: true,
        ..InputHookEvents::default()
    };

    let first = Arc::new(AtomicBool::new(false));
    configure_input_activity(&shared, Some((Arc::clone(&first), config)));
    assert!(idle_for(&automation_snapshot(&shared).unwrap()).is_some());
    notify_input_event(&shared, &first, switch);
    input_hook_stopped(&shared, &first);
    let stopped = automation_snapshot(&shared).unwrap();
    assert_eq!(idle_for(&stopped), None);
    assert!(stopped.wake_events.input_activity);
    assert!(!stopped.wake_events.app_switch);

    let replacement = Arc::new(AtomicBool::new(false));
    configure_input_activity(&shared, Some((Arc::clone(&replacement), config)));
    let installed = automation_snapshot(&shared).unwrap();
    assert!(idle_for(&installed).is_some());

    notify_input_event(&shared, &first, switch);
    input_hook_stopped(&shared, &first);
    let failed_start = Arc::new(AtomicBool::new(false));
    input_hook_stopped(&shared, &failed_start);
    configure_input_activity(&shared, Some((failed_start, config)));
    let unchanged = automation_snapshot(&shared).unwrap();
    assert_eq!(unchanged.change_generation, installed.change_generation);
    assert!(idle_for(&unchanged).is_some());
    assert!(!unchanged.wake_events.app_switch);

    notify_input_event(&shared, &replacement, switch);
    assert!(automation_snapshot(&shared).unwrap().wake_events.app_switch);
}

#[test]
fn idle_battery_worker_survives_source_changes_without_settings_updates() {
    use std::sync::{atomic::AtomicBool, mpsc};

    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-power-source-audit-{}.exe",
        std::process::id()
    ));
    assert!(path.is_absolute() && !path.exists());
    settings.by_focus.enabled = true;
    settings.by_focus.rules.push(ByFocusRule {
        enabled: true,
        name: "nonexistent audit target".into(),
        selector: ExecutableSelector::ExactPath {
            executable_path: path.to_str().unwrap().to_owned(),
        },
        power_plan_guid: Some("invalid-audit-plan".into()),
    });
    assert!(automation_worker_required(&settings));
    assert!(!automation_worker_required(settings.battery_profile()));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));

    for watcher_active in [true, false] {
        let shared = Arc::new(shared_automation_state(settings.clone()));
        {
            let mut state = lock_unpoisoned(&shared.state);
            state.worker_accepting_work = true;
            state.windows_event_watcher_active = watcher_active;
        }
        let source = Arc::new(AtomicBool::new(false));
        let worker_source = Arc::clone(&source);
        let worker_shared = Arc::clone(&shared);
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            run_background_automation(
                worker_shared,
                || {
                    let plugged_in = worker_source.load(Ordering::Acquire);
                    let _ = tx.send(plugged_in);
                    Some(plugged_in)
                },
                || false,
                RuntimeCore::run_bottleneck_classifier_update,
            )
        });
        let timeout = Duration::from_secs(4);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // A profile change schedules one refresh of disabled controls.
            for _ in 0..2 {
                assert!(!rx.recv_timeout(timeout).unwrap());
            }
            for plugged_in in [true, false, true] {
                assert!(!worker.is_finished());
                source.store(plugged_in, Ordering::Release);
                if watcher_active {
                    notify_windows_event(&shared, WindowsAutomationEvent::PowerChanged);
                }
                let deadline = Instant::now() + timeout;
                loop {
                    let observed = rx
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(|error| {
                            panic!("source {plugged_in} not observed with watcher={watcher_active}: {error}")
                        });
                    if observed == plugged_in {
                        break;
                    }
                }
                if !plugged_in {
                    assert!(!rx.recv_timeout(timeout).unwrap());
                }
            }
        }));
        {
            let mut state = lock_unpoisoned(&shared.state);
            state.stop_requested = true;
            shared.changed.notify_one();
        }
        worker.join().unwrap().unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }
}

#[test]
fn all_adaptive_allocation_gates_and_battery_only_zones_schedule_independently() {
    for master in [false, true] {
        for bits in 0..8 {
            let mut settings = Settings::default();
            settings.general.enabled = master;
            settings.adaptive_engine.enabled = true;
            settings.adaptive_engine.adaptive_processor_power_enabled = false;
            let process = &mut settings.adaptive_engine_process;
            process.cpu_pressure_restraint_enabled = bits & 1 != 0;
            process.limit_background_processors_enabled = bits & 2 != 0;
            process.dynamic_resource_zones_enabled = bits & 4 != 0;
            assert_eq!(
                feature_refresh_required(&settings, adaptive_engine_process_required(&settings)),
                master && bits != 0
            );
            settings.adaptive_engine.enabled = false;
            assert!(!adaptive_engine_process_required(&settings));
        }
    }
    let mut settings = Settings::default();
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    settings.adaptive_engine.enabled = false;
    let battery = settings.battery_profile_mut();
    battery.adaptive_engine.enabled = true;
    battery.adaptive_engine.adaptive_processor_power_enabled = false;
    battery
        .adaptive_engine_process
        .dynamic_resource_zones_enabled = true;
    assert!(automation_worker_required(&settings));
    assert!(!windows_event_watcher_required(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));
    assert!(!adaptive_engine_process_required(
        active_power_source_settings(&settings, Some(true))
    ));
    assert!(adaptive_engine_process_required(
        active_power_source_settings(&settings, Some(false))
    ));

    // The diagnostic pauses while hidden, so it cannot wake A/C when only Battery runs policies.
    settings.adaptive_engine.enabled = true;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::Full)
    );

    settings
        .adaptive_engine_process
        .dynamic_resource_zones_enabled = true;
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeOnly)
    );
}

#[test]
fn game_profiles_follow_existing_adaptive_demand_and_source_gates() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = false;
    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    settings.general.theme_mode = AppThemeMode::Dark;
    settings.general.accent.source = AccentColorSource::Custom;
    let game = crate::config::AdaptiveGameProfile {
        enabled: true,
        name: "Game".into(),
        executable_path: r"C:\Games\play.exe".into(),
        background_app_cpu_threshold_percent: 20,
        cpu_recovery_threshold_percent: 5,
    };
    let battery = settings.battery_profile_mut();
    battery.adaptive_game_profiles.push(game.clone());
    assert!(!adaptive_engine_process_required(battery));
    assert!(!automation_worker_required(&settings));
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::ForegroundChanged
    ));
    settings.adaptive_engine.enabled = true;
    settings.battery_profile_mut().adaptive_engine.enabled = true;
    assert!(!windows_event_watcher_required(&settings));
    assert!(!adaptive_engine_process_required(
        settings.battery_profile()
    ));
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::PowerChanged
    ));
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    for source in [true, false] {
        assert!(!adaptive_engine_process_waits_for_source(
            &settings,
            Some(source)
        ));
        assert_eq!(
            active_power_source_settings(&settings, Some(source))
                .adaptive_game_profiles
                .is_empty(),
            source
        );
    }
    settings.battery_profile_mut().adaptive_game_profiles[0].enabled = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    let watcher = |settings: &Settings| {
        (
            windows_event_watcher_mode(settings),
            windows_event_wake_required(settings, WindowsAutomationEvent::ForegroundChanged),
        )
    };
    let inert = (Some(WindowsEventWatcherMode::SuspendResumeOnly), false);
    assert_eq!(watcher(&settings), inert);
    let battery = settings.battery_profile_mut();
    battery.adaptive_game_profiles[0].enabled = true;
    battery.adaptive_game_profiles[0].background_app_cpu_threshold_percent = battery
        .adaptive_engine_process
        .background_app_cpu_threshold_percent;
    battery.adaptive_game_profiles[0].cpu_recovery_threshold_percent = battery
        .adaptive_engine_process
        .cpu_recovery_threshold_percent;
    assert_eq!(watcher(&settings), inert);
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    settings.battery_profile_mut().adaptive_game_profiles[0] = game.clone();
    assert_eq!(
        watcher(&settings),
        (Some(WindowsEventWatcherMode::Full), true)
    );
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::WindowCreated
    ));
    settings.adaptive_game_profiles.push(game);
    settings.adaptive_game_profiles[0].name = "Renamed".into();
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_game_profiles[0].cpu_recovery_threshold_percent = 9;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_waits_only_for_unverified_source_dependent_cpu_behaviour() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    let battery = settings.battery_profile_mut();
    battery.adaptive_engine.adaptive_processor_power_enabled = true;
    battery.adaptive_engine_process.processor_limit_percent = 99;
    battery.adaptive_engine_process.process_priority_enabled = true;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    assert!(adaptive_power_plan_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine
        .adaptive_processor_power_enabled = false;
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .background_app_cpu_threshold_percent = 99;
    assert!(!adaptive_enablement_varies_by_source(&settings));
    assert_eq!(
        windows_event_watcher_mode(&settings),
        Some(WindowsEventWatcherMode::SuspendResumeOnly)
    );
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(!adaptive_power_plan_waits_for_source(&settings, None));
    assert!(process_appearance_scan_required(&settings));
    assert!(!process_appearance_scan_required_for_runtime(
        &settings, false, false, false, false, false
    ));
    assert!(!adaptive_engine_process_waits_for_source(
        &settings,
        Some(true)
    ));
    assert!(!adaptive_engine_process_waits_for_source(
        &settings,
        Some(false)
    ));

    settings.adaptive_engine.enabled = false;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(adaptive_enablement_varies_by_source(&settings));
    settings.battery_profile_mut().adaptive_engine.enabled = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_waits_for_source_dependent_running_app_exclusions() {
    use crate::config::{ByRunningAppRule, ExecutableSelector};

    let name = |value: &str, plan: Option<&str>| ByRunningAppRule {
        enabled: true,
        name: value.to_owned(),
        selector: ExecutableSelector::ExactName {
            executable_name: value.to_owned(),
        },
        power_plan_guid: plan.map(str::to_owned),
    };
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings.by_running_app.enabled = true;
    settings.by_running_app.rules = vec![
        name("game.exe", Some("ac-plan")),
        name("editor.exe", Some("ac-plan")),
    ];
    let battery = settings.battery_profile_mut();
    let mut relative = name("relative", Some("battery-plan"));
    relative.selector = ExecutableSelector::ExactPath {
        executable_path: "relative.exe".into(),
    };
    battery.by_running_app.rules = vec![
        name("unconfigured.exe", None),
        name("GAME.EXE", Some("battery-plan")),
        relative,
        name("editor.exe", Some("battery-plan")),
    ];
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    assert!(ordinary_power_plan_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .by_running_app
        .rules
        .swap(1, 3);
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    for source in [Some(true), Some(false)] {
        assert!(!adaptive_engine_process_waits_for_source(&settings, source));
    }

    settings.adaptive_engine.enabled = false;
    settings.battery_profile_mut().adaptive_engine.enabled = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_uses_effective_restraint_timing() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .restraint_idle_timeout_seconds = 60;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .pause_restraint_when_idle = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.pause_restraint_when_idle = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .adaptive_engine_process
        .restraint_idle_timeout_seconds = 60;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.restraint_trigger_time_ms = 2_700;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.restraint_trigger_time_ms = 2_700;
    battery.minimum_restraint_time_ms = 2_100;
    settings.adaptive_engine_process.minimum_restraint_time_ms = 2_101;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(!adaptive_engine_process_waits_for_source(
        &settings,
        Some(true)
    ));
    assert!(!adaptive_engine_process_waits_for_source(
        &settings,
        Some(false)
    ));
    settings.adaptive_engine_process.minimum_restraint_time_ms = 2_100;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_checks_pressure_and_restraint_actions() {
    use crate::config::{
        AdaptivePressureSource, AdaptiveRestraintIoPriority, AdaptiveRestraintPriority,
    };

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.restraint_priority = AdaptiveRestraintPriority::Idle;
    battery.restraint_io_priority = AdaptiveRestraintIoPriority::VeryLow;
    battery.restraint_energy_efficient_scheduling = true;
    battery.maximum_restraint_time_ms = 30_000;
    battery.protect_focused_app = false;
    battery.protect_focused_children = false;
    battery.protect_non_normal_priority = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .pressure_source = AdaptivePressureSource::System;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.pressure_source = AdaptivePressureSource::System;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.restraint_priority = AdaptiveRestraintPriority::Idle;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.restraint_io_priority = AdaptiveRestraintIoPriority::VeryLow;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings
        .adaptive_engine_process
        .restraint_energy_efficient_scheduling = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.maximum_restraint_time_ms = 30_000;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.protect_focused_app = false;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.protect_focused_children = false;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.protect_non_normal_priority = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    let placement_only = AdaptiveRestraintPriority::ProcessorPlacementOnly;
    settings.adaptive_engine_process.restraint_priority = placement_only;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.restraint_priority = placement_only;
    battery.limit_background_processors_enabled = false;
    battery.limit_background_processors_during_restraint = true;
    battery.restraint_io_priority = AdaptiveRestraintIoPriority::Unchanged;
    battery.restraint_energy_efficient_scheduling = false;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .processor_limit_percent = 73;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_checks_only_effective_foreground_thresholds() {
    use crate::config::AdaptivePressureSource;

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings
        .adaptive_engine_process
        .foreground_or_system_cpu_threshold_percent = 70;
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .foreground_cpu_threshold_percent = Some(35);

    for source in [
        AdaptivePressureSource::System,
        AdaptivePressureSource::Foreground,
        AdaptivePressureSource::Either,
        AdaptivePressureSource::Both,
    ] {
        settings.adaptive_engine_process.pressure_source = source;
        settings
            .battery_profile_mut()
            .adaptive_engine_process
            .pressure_source = source;
        assert_eq!(
            adaptive_engine_process_waits_for_source(&settings, None),
            source.supports_separate_foreground_threshold()
        );
    }

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .foreground_cpu_threshold_percent = Some(70);
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_compares_enabled_exclusion_selectors() {
    use crate::config::AdaptiveEngineExclusionRule;

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    let name = AdaptiveEngineExclusionRule::exact_name("worker.exe");
    let path = AdaptiveEngineExclusionRule::exact_path(r"C:\Apps\worker.exe");
    settings.adaptive_engine_process.custom_rules = vec![path.clone()];
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .custom_rules = vec![name.clone()];
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    assert!(!adaptive_engine_process_waits_for_source(
        &settings,
        Some(true)
    ));

    settings.adaptive_engine_process.custom_rules = vec![name];
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
    settings
        .adaptive_engine_process
        .custom_rules
        .push(AdaptiveEngineExclusionRule {
            enabled: false,
            ..path
        });
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_checks_effective_affinity_and_service_guard() {
    use crate::config::{BackgroundProcessorSelection, CpuAllocationMethod};

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    settings.adaptive_engine_process.cpu_allocation_method = CpuAllocationMethod::ReduceAffinity;
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.background_processor_selection = BackgroundProcessorSelection::Custom;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .processors_to_remove = 2;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.processors_to_remove = 2;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .preserve_custom_affinity = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
    settings.adaptive_engine_process.preserve_custom_affinity = true;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings.adaptive_engine_process.exclude_service_hosts = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));
}

#[test]
fn adaptive_engine_source_selection_only_compares_effective_placement_scope() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .limit_background_processors_during_restraint = true;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    assert!(adaptive_engine_process_waits_for_source(&settings, None));

    settings
        .adaptive_engine_process
        .limit_background_processors_during_restraint = true;
    assert!(!adaptive_engine_process_waits_for_source(&settings, None));
}
