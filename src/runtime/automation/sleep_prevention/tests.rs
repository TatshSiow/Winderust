use super::*;
use crate::config::{SleepPreventionRule, SleepPreventionSettings};
use crate::features::watchdog::sleep_prevention::tests::{process, settings};
use crate::platform::windows::sleep_prevention::{
    RequestKind, SleepPreventionError, SleepPreventionPlatform,
};
use crate::process_values::ProcessInfo;
use std::cell::Cell;

#[derive(Default)]
struct TemporaryRequestPlatform {
    system_set_count: Cell<usize>,
    display_set_count: Cell<usize>,
    display_clear_count: Cell<usize>,
    reject_set: Option<RequestKind>,
    reject_clear_display: bool,
}

impl SleepPreventionPlatform for &TemporaryRequestPlatform {
    type Handle = ();

    fn create(&self, _reason: &str) -> Result<(), SleepPreventionError> {
        Ok(())
    }

    fn set(&self, _handle: &(), kind: RequestKind) -> Result<(), SleepPreventionError> {
        if self.reject_set == Some(kind) {
            return Err(SleepPreventionError {
                operation: "set",
                code: 5,
            });
        }
        if kind == RequestKind::System {
            self.system_set_count.set(self.system_set_count.get() + 1);
        } else {
            self.display_set_count.set(self.display_set_count.get() + 1);
        }
        Ok(())
    }

    fn clear(&self, _handle: &(), kind: RequestKind) -> Result<(), SleepPreventionError> {
        if self.reject_clear_display && kind == RequestKind::Display {
            return Err(SleepPreventionError {
                operation: "clear",
                code: 5,
            });
        }
        if kind == RequestKind::Display {
            self.display_clear_count
                .set(self.display_clear_count.get() + 1);
        }
        Ok(())
    }
}

#[test]
fn temporary_timers_expire_independently_and_preserve_active_rule_requests() {
    use TemporarySleepPrevention::{KeepAwake, KeepDisplayOn};

    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut manager = SleepPreventionManager::default();
    let mut log = ActionLog::default();
    let now = Instant::now();
    let awake = TemporarySleepPreventionDuration::from_minutes(47).unwrap();
    let display = TemporarySleepPreventionDuration::from_minutes(17).unwrap();
    assert_eq!(manager.temporary_wait(now), None);
    manager.set_temporary(KeepAwake, Some(awake), now);
    manager.set_temporary(KeepDisplayOn, Some(display), now);

    let apply = |manager: &mut SleepPreventionManager, controller: &mut _, log: &mut _, mode| {
        manager.apply(controller, mode, SleepPreventionSnapshot::default(), log)
    };
    let both = apply(
        &mut manager,
        &mut controller,
        &mut log,
        SleepPreventionMode::Off,
    );
    assert!(both.system_requested && both.display_requested);
    assert_eq!(
        both.temporary.until(KeepAwake),
        Some(now + awake.duration())
    );
    assert_eq!(
        both.temporary.until(KeepDisplayOn),
        Some(now + display.duration())
    );
    assert_eq!(manager.temporary_wait(now), Some(display.duration()));
    let before_expiry = now + display.duration() - Duration::from_millis(1);
    assert!(!manager.end_temporary_if_due(before_expiry, true));
    assert!(manager.end_temporary_if_due(now + display.duration(), true));

    let awake_only = apply(
        &mut manager,
        &mut controller,
        &mut log,
        SleepPreventionMode::Off,
    );
    assert!(awake_only.system_requested && !awake_only.display_requested);
    assert_eq!(awake_only.temporary.until(KeepDisplayOn), None);

    assert!(manager.end_temporary_if_due(now + awake.duration(), true));
    let rules = apply(
        &mut manager,
        &mut controller,
        &mut log,
        SleepPreventionMode::SystemAndDisplay,
    );
    assert!(rules.system_requested && rules.display_requested);
    assert!(!rules.temporary.any_active());
    assert_eq!(platform.system_set_count.get(), 1);
}

#[test]
fn failed_display_request_does_not_leave_an_unclaimed_system_request() {
    let platform = TemporaryRequestPlatform {
        reject_set: Some(RequestKind::Display),
        ..Default::default()
    };
    let mut controller = SleepPreventionController::new(&platform);
    let mut manager = SleepPreventionManager::default();
    let now = Instant::now();
    let duration = TemporarySleepPreventionDuration::from_minutes(22).unwrap();
    for awake in [true, false] {
        manager.set_temporary(TemporarySleepPrevention::KeepDisplayOn, Some(duration), now);
        manager.set_temporary(
            TemporarySleepPrevention::KeepAwake,
            awake.then_some(duration),
            now,
        );
        let status = manager.apply(
            &mut controller,
            SleepPreventionMode::Off,
            SleepPreventionSnapshot::default(),
            &mut ActionLog::default(),
        );
        assert_eq!(status.system_requested, awake);
        assert!(!status.display_requested && status.last_error.is_some());
        assert_eq!(status.temporary.any_active(), awake);
    }
}

#[test]
fn failed_display_release_closes_the_shared_request() {
    let platform = TemporaryRequestPlatform {
        reject_clear_display: true,
        ..Default::default()
    };
    let mut controller = SleepPreventionController::new(&platform);
    let mut manager = SleepPreventionManager::default();
    let mut log = ActionLog::default();
    let now = Instant::now();
    let duration = TemporarySleepPreventionDuration::from_minutes(15).unwrap();
    manager.set_temporary(TemporarySleepPrevention::KeepAwake, Some(duration), now);
    manager.set_temporary(TemporarySleepPrevention::KeepDisplayOn, Some(duration), now);
    let active = manager.apply(
        &mut controller,
        SleepPreventionMode::Off,
        SleepPreventionSnapshot::default(),
        &mut log,
    );
    assert!(active.system_requested && active.display_requested);
    manager.set_temporary(TemporarySleepPrevention::KeepDisplayOn, None, now);
    let stopped = manager.apply(
        &mut controller,
        SleepPreventionMode::Off,
        SleepPreventionSnapshot::default(),
        &mut log,
    );
    assert!(!stopped.temporary.any_active());
    assert!(!stopped.system_requested && !stopped.display_requested);
    assert!(stopped.last_error.is_some());
    assert_eq!(platform.system_set_count.get(), 1);
}

fn environment(windows_event_watcher_active: bool) -> SleepPreventionEnvironment<'static> {
    SleepPreventionEnvironment {
        windows_event_watcher_active,
        suspended_instances: &[],
    }
}

fn pass(
    manager: &mut SleepPreventionManager,
    controller: &mut SleepPreventionController<&TemporaryRequestPlatform>,
    configured: &Settings,
    log: &mut ActionLog,
    apps: Vec<ProcessInfo>,
    frozen: &[(u32, u64)],
    watcher: bool,
) -> SleepPreventionSnapshot {
    manager.update(
        controller,
        configured,
        SleepPreventionEnvironment {
            windows_event_watcher_active: watcher,
            suspended_instances: frozen,
        },
        &mut CycleObservations::with_processes(apps).with_process_session_source(|_| Some(1)),
        log,
    )
}

#[test]
fn missing_sleep_events_before_any_accepted_request_does_not_suppress_apps() {
    let configured = Settings {
        sleep_prevention: settings(),
        ..Default::default()
    };
    let mut manager = SleepPreventionManager::default();
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut log = ActionLog::new(4);
    let worker = process(7, r"C:\Apps\worker.exe");
    let unavailable = pass(
        &mut manager,
        &mut controller,
        &configured,
        &mut log,
        vec![worker.clone()],
        &[],
        false,
    );
    assert!(!unavailable.observation_known && !unavailable.system_requested);
    assert!(!manager.interrupted(false, true));
    let resumed = pass(
        &mut manager,
        &mut controller,
        &configured,
        &mut log,
        vec![worker],
        &[],
        true,
    );
    assert!(resumed.system_requested);
    assert!(manager.interrupted(false, true));
}

#[test]
fn suspend_before_first_observation_suppresses_running_apps_and_disabling_rearms() {
    let mut configured = Settings {
        sleep_prevention: settings(),
        ..Default::default()
    };
    let mut manager = SleepPreventionManager::default();
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut log = ActionLog::new(4);
    manager.suppress_and_release(&mut controller, &configured, &mut log);
    let worker = process(7, r"C:\Apps\worker.exe");
    for _ in 0..2 {
        let snapshot = pass(
            &mut manager,
            &mut controller,
            &configured,
            &mut log,
            vec![worker.clone()],
            &[],
            true,
        );
        assert_eq!(snapshot.matched_processes, 1);
        assert!(!snapshot.system_requested);
        manager.reset(&mut controller, &mut log);
    }
    configured.sleep_prevention.enabled = false;
    assert!(
        !pass(
            &mut manager,
            &mut controller,
            &configured,
            &mut log,
            vec![worker.clone()],
            &[],
            true
        )
        .enabled
    );
    configured.sleep_prevention.enabled = true;
    assert!(
        pass(
            &mut manager,
            &mut controller,
            &configured,
            &mut log,
            vec![worker],
            &[],
            true
        )
        .system_requested
    );
}

#[test]
fn missing_session_evidence_blocks_new_requests_and_preserves_accepted_counts() {
    let mut configured = Settings {
        sleep_prevention: settings(),
        ..Default::default()
    };
    configured.general.allow_cross_session_process_control = false;
    let mut manager = SleepPreventionManager::default();
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut log = ActionLog::new(4);
    let worker = process(7, r"C:\Apps\worker.exe");
    let mut run = |apps, session| {
        manager.update(
            &mut controller,
            &configured,
            environment(true),
            &mut CycleObservations::with_processes(apps).with_process_session_source(session),
            &mut log,
        )
    };
    let empty = run(vec![], |_| panic!("session read on empty catalog"));
    assert!(empty.observation_known && !empty.system_requested);
    let missing = run(vec![worker.clone()], |_| None);
    assert!(!missing.observation_known && !missing.system_requested);
    assert_eq!(platform.system_set_count.get(), 0);
    let known = run(vec![worker.clone()], |_| Some(1));
    assert!(known.observation_known && known.system_requested);
    let retained = run(vec![worker.clone()], |_| None);
    assert!(!retained.observation_known && retained.system_requested);
    let recovered = run(vec![worker], |_| Some(1));
    assert!(recovered.observation_known && recovered.system_requested);
    assert_eq!(platform.system_set_count.get(), 1);
}

#[test]
fn only_confirmed_generations_withdraw_requests_and_unknown_thaw_cannot_restart_one() {
    let configured = Settings {
        sleep_prevention: settings(),
        ..Default::default()
    };
    let mut manager = SleepPreventionManager::default();
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut log = ActionLog::new(8);
    let worker = process(7, r"C:\Apps\worker.exe");
    let video = process(8, r"C:\Apps\video.exe");
    let mut run = |apps, frozen: &[(u32, u64)]| {
        pass(
            &mut manager,
            &mut controller,
            &configured,
            &mut log,
            apps,
            frozen,
            true,
        )
    };
    let both = run(vec![worker.clone(), video.clone()], &[(8, 7)]);
    assert!(both.system_requested && both.display_requested);
    let sibling = run(vec![worker.clone(), video.clone()], &[(8, 8)]);
    assert!(sibling.system_requested && !sibling.display_requested);
    let frozen = run(vec![worker.clone(), video.clone()], &[(7, 7), (8, 8)]);
    assert!(!frozen.system_requested && !frozen.display_requested);
    let mut unknown = video.clone();
    unknown.creation_time = None;
    let missing = run(vec![unknown], &[]);
    assert!(!missing.observation_known && !missing.system_requested && !missing.display_requested);
    let recovered = run(vec![video], &[]);
    assert!(
        recovered.observation_known && recovered.system_requested && recovered.display_requested
    );
    assert_eq!(platform.system_set_count.get(), 2);
}

struct RuleFixture<'a> {
    manager: SleepPreventionManager,
    controller: SleepPreventionController<&'a TemporaryRequestPlatform>,
    configured: Settings,
    log: ActionLog,
}

impl<'a> RuleFixture<'a> {
    fn new(platform: &'a TemporaryRequestPlatform) -> Self {
        Self {
            manager: SleepPreventionManager::default(),
            controller: SleepPreventionController::new(platform),
            configured: Settings {
                sleep_prevention: settings(),
                ..Default::default()
            },
            log: ActionLog::new(8),
        }
    }

    fn run(&mut self, apps: Vec<ProcessInfo>, frozen: &[(u32, u64)]) -> SleepPreventionSnapshot {
        pass(
            &mut self.manager,
            &mut self.controller,
            &self.configured,
            &mut self.log,
            apps,
            frozen,
            true,
        )
    }
}

#[test]
fn unavailable_catalog_still_withdraws_a_confirmed_freeze_and_waits_for_fresh_evidence() {
    use crate::runtime::observations::ObservationSources;

    let platform = TemporaryRequestPlatform::default();
    let mut fixture = RuleFixture::new(&platform);
    let apps = vec![
        process(7, r"C:\Apps\worker.exe"),
        process(8, r"C:\Apps\video.exe"),
    ];
    assert!(fixture.run(apps.clone(), &[]).display_requested);
    for frozen in [&[(8, 8)][..], &[]] {
        let mut missing = CycleObservations::with_sources(ObservationSources {
            process_entries: || Err("catalog unavailable".into()),
            ..Default::default()
        });
        let status = fixture.manager.update(
            &mut fixture.controller,
            &fixture.configured,
            SleepPreventionEnvironment {
                windows_event_watcher_active: true,
                suspended_instances: frozen,
            },
            &mut missing,
            &mut fixture.log,
        );
        assert_eq!(status.last_error.as_deref(), Some("catalog unavailable"));
        assert!(!status.observation_known && status.system_requested && !status.display_requested);
        assert_eq!(platform.display_clear_count.get(), 1);
        assert_eq!(platform.display_set_count.get(), 1);
    }
    let restored = fixture.run(apps, &[]);
    assert!(restored.observation_known && restored.display_requested);
    assert_eq!(platform.display_set_count.get(), 2);
    assert_eq!(platform.system_set_count.get(), 1);
}

#[test]
fn mixed_observations_release_only_the_frozen_video_until_complete_post_thaw_evidence() {
    let platform = TemporaryRequestPlatform::default();
    let mut rules = RuleFixture::new(&platform);
    let worker = process(7, r"C:\Apps\worker.exe");
    let video = process(8, r"C:\Apps\video.exe");
    let mut unknown = worker.clone();
    unknown.creation_time = None;

    let accepted = rules.run(vec![worker.clone(), video.clone()], &[]);
    assert!(accepted.observation_known && accepted.system_requested && accepted.display_requested);
    let frozen = rules.run(vec![unknown.clone(), video.clone()], &[(8, 8)]);
    assert!(!frozen.observation_known && frozen.system_requested && !frozen.display_requested);
    let thawed = rules.run(vec![unknown, video.clone()], &[]);
    assert!(!thawed.observation_known && thawed.system_requested && !thawed.display_requested);
    assert_eq!(platform.display_clear_count.get(), 1);
    assert_eq!(platform.display_set_count.get(), 1);

    let restored = rules.run(vec![worker, video], &[]);
    assert!(restored.observation_known && restored.system_requested && restored.display_requested);
    assert_eq!(platform.system_set_count.get(), 1);
    assert_eq!(platform.display_set_count.get(), 2);
}

#[test]
fn mixed_observations_cannot_transfer_a_siblings_display_request_to_an_unverified_thaw() {
    let platform = TemporaryRequestPlatform::default();
    let mut rules = RuleFixture::new(&platform);
    let mut apps = vec![
        process(7, r"C:\Apps\worker.exe"),
        process(8, r"C:\Apps\video.exe"),
        process(9, r"C:\Apps\video.exe"),
    ];
    assert!(rules.run(apps.clone(), &[]).display_requested);
    apps[0].creation_time = None;
    let sibling = rules.run(apps.clone(), &[(8, 8), (9, 90)]);
    assert!(!sibling.observation_known && sibling.display_requested);
    assert_eq!(platform.display_clear_count.get(), 0);

    // The second owner freezes as the first thaws. A partial pass cannot rearm the first.
    let both_withdrawn = rules.run(apps.clone(), &[(9, 9)]);
    assert!(both_withdrawn.system_requested && !both_withdrawn.display_requested);
    apps[1].creation_time = Some(80);
    let stale = [(8, 8), (9, 9)];
    let reused = rules.run(apps.clone(), &stale);
    assert!(!reused.observation_known && !reused.display_requested);
    apps[0].creation_time = Some(7);
    let fresh = rules.run(apps, &stale);
    assert!(fresh.observation_known && fresh.display_requested);
    assert_eq!(platform.system_set_count.get(), 1);
    assert_eq!(platform.display_clear_count.get(), 1);
    assert_eq!(platform.display_set_count.get(), 2);
}

#[test]
fn mixed_observations_cannot_inherit_a_temporary_display_request_after_expiry() {
    let platform = TemporaryRequestPlatform::default();
    let mut rules = RuleFixture::new(&platform);
    let mut apps = vec![
        process(7, r"C:\Apps\worker.exe"),
        process(8, r"C:\Apps\video.exe"),
    ];
    assert!(rules.run(apps.clone(), &[]).display_requested);
    let now = Instant::now();
    let duration = TemporarySleepPreventionDuration::from_minutes(1).unwrap();
    rules
        .manager
        .set_temporary(TemporarySleepPrevention::KeepDisplayOn, Some(duration), now);
    apps[0].creation_time = None;
    let timer = rules.run(apps.clone(), &[(8, 8)]);
    assert!(!timer.observation_known && timer.temporary.any_active() && timer.display_requested);
    assert_eq!(platform.display_clear_count.get(), 0);

    assert!(rules
        .manager
        .end_temporary_if_due(now + duration.duration(), true));
    let expired = rules.run(apps, &[]);
    assert!(
        !expired.temporary.any_active() && expired.system_requested && !expired.display_requested
    );
    assert_eq!(platform.system_set_count.get(), 1);
    assert_eq!(platform.display_set_count.get(), 1);
    assert_eq!(platform.display_clear_count.get(), 1);
}

#[test]
fn cpu_limiter_only_freeze_does_not_withdraw_sleep_prevention() {
    use crate::{
        control::suspension::{SuspensionController, SuspensionTarget},
        foreground::ProcessActionTarget,
        runtime::automation::app_suspension::AppSuspensionManager,
    };
    let platform = TemporaryRequestPlatform::default();
    let mut rules = RuleFixture::new(&platform);
    let video = process(8, r"C:\Apps\video.exe");
    let action = ProcessActionTarget {
        id: video.id,
        name: video.name.clone(),
        executable_path: video.image_path.clone().unwrap(),
        creation_time: video.creation_time.unwrap(),
        session_id: video.session_id,
        is_service_account: video.is_service_account,
    };
    let target = SuspensionTarget::from_action_target(&action);
    let mut controller = SuspensionController::default();
    controller.insert_inert(target.clone(), true);
    controller.set_inert_limiter_claim(&target, true);
    let mut manager = AppSuspensionManager::default();
    for suspend in [true, false] {
        manager
            .apply_manual_process_action(
                &mut controller,
                &action,
                suspend,
                true,
                &Default::default(),
                &mut rules.log,
            )
            .unwrap();
        assert!(controller.is_frozen_target(&target.key()));
        let frozen: Vec<_> = manager.frozen_instances(&controller).collect();
        let status = rules.run(vec![video.clone()], &frozen);
        assert!(status.observation_known);
        assert_eq!(status.system_requested, !suspend);
        assert_eq!(status.display_requested, !suspend);
    }
    controller.set_inert_limiter_claim(&target, false);
    assert!(rules.run(vec![video], &[]).display_requested);
    assert_eq!(platform.system_set_count.get(), 1);
    assert_eq!(platform.display_set_count.get(), 1);
}

#[test]
fn pending_sleep_takes_precedence_over_a_saved_opt_in() {
    let mut configured = Settings {
        sleep_prevention: settings(),
        ..Settings::default()
    };
    let mut manager = SleepPreventionManager::default();
    configured.sleep_prevention.rules[0].enabled = false;
    manager.note_configuration(&configured);

    configured.sleep_prevention.rules[0].enabled = true;
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut log = ActionLog::new(4);
    manager.suppress_and_release(&mut controller, &configured, &mut log);
    manager.note_configuration(&configured);
    let status = pass(
        &mut manager,
        &mut controller,
        &configured,
        &mut log,
        vec![process(7, r"C:\Apps\worker.exe")],
        &[],
        true,
    );
    assert_eq!(status.matched_processes, 1);
    assert!(!status.system_requested);
}

#[test]
fn disabled_automation_preserves_manual_requests() {
    let mut configured = Settings::default();
    configured.general.enabled = false;
    let platform = TemporaryRequestPlatform::default();
    let mut controller = SleepPreventionController::new(&platform);
    let mut manager = SleepPreventionManager::default();
    let mut log = ActionLog::new(4);
    let now = Instant::now();
    let duration = TemporarySleepPreventionDuration::from_minutes(37).unwrap();
    manager.set_temporary(TemporarySleepPrevention::KeepDisplayOn, Some(duration), now);
    let active = manager.update(
        &mut controller,
        &configured,
        environment(false),
        &mut CycleObservations::default(),
        &mut log,
    );
    assert!(!active.enabled);
    assert!(active.system_requested && active.display_requested);
    assert!(manager.end_temporary_if_due(now, false));
    let stopped = manager.update(
        &mut controller,
        &configured,
        environment(false),
        &mut CycleObservations::default(),
        &mut log,
    );
    assert!(!stopped.temporary.any_active());
    assert!(!stopped.system_requested && !stopped.display_requested);
}

#[test]
#[ignore = "Creates one hidden bounded-lifetime worker and temporary Windows power requests."]
fn native_running_app_requests_and_releases_system_sleep_prevention() {
    use std::{
        os::windows::process::CommandExt,
        process::{Child, Command, Stdio},
    };

    struct Ping(Child);
    impl Drop for Ping {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let executable = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32\\ping.exe");
    let worker = Ping(
        Command::new(&executable)
            .args(["127.0.0.1", "-n", "30", "-w", "1000"])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut settings = Settings {
        sleep_prevention: SleepPreventionSettings {
            enabled: true,
            rules: vec![SleepPreventionRule {
                enabled: true,
                selector: executable.to_string_lossy().into_owned().into(),
                keep_display_on: false,
            }],
        },
        ..Settings::default()
    };
    let mut manager = SleepPreventionManager::default();
    let mut controller = SleepPreventionController::default();
    let mut log = ActionLog::new(4);
    let snapshot = manager.update(
        &mut controller,
        &settings,
        environment(true),
        &mut CycleObservations::default(),
        &mut log,
    );
    assert!(manager.policy.observed_pid(worker.0.id()));
    assert!(snapshot.system_requested, "{snapshot:?}");
    assert!(!snapshot.display_requested);
    assert!(snapshot.last_error.is_none(), "{snapshot:?}");

    for watcher_active in [false, true] {
        let snapshot = manager.update(
            &mut controller,
            &settings,
            environment(watcher_active),
            &mut CycleObservations::default(),
            &mut log,
        );
        assert!(!snapshot.system_requested, "{snapshot:?}");
        assert!(manager.policy.suppressed_pid(worker.0.id()));
    }

    settings.sleep_prevention.enabled = false;
    manager.update(
        &mut controller,
        &settings,
        environment(true),
        &mut CycleObservations::default(),
        &mut log,
    );
    settings.sleep_prevention.enabled = true;
    let snapshot = manager.update(
        &mut controller,
        &settings,
        environment(true),
        &mut CycleObservations::default(),
        &mut log,
    );
    assert!(snapshot.system_requested, "{snapshot:?}");

    settings.sleep_prevention.enabled = false;
    let snapshot = manager.update(
        &mut controller,
        &settings,
        environment(true),
        &mut CycleObservations::default(),
        &mut log,
    );
    assert!(!snapshot.system_requested);
    assert!(!snapshot.display_requested);
    assert!(snapshot.last_error.is_none(), "{snapshot:?}");
}
