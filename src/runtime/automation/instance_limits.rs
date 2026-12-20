//! Acquire one fresh count catalog, reject stale results and dispatch accepted events.
use super::*;
use crate::{
    action_log::{ActionLogFeature, ActionLogResult},
    config::{ExecutableIdentity, ExecutableSelector, ProcessGuardSettings},
    control::instance_limits::collect_counts,
    features::watchdog::instance_limits::{
        enabled_selectors, ordered_counts, project_counts, PathEvent,
    },
    platform::windows::executable_identity::instance_limits_paths,
    process_values::instance_limits::PathCounts,
    runtime::observations::ExecutableObservations,
};
use rust_i18n::t;

pub(super) use crate::features::watchdog::instance_limits::PendingResets;

pub(super) fn record_settings_changes(state: &mut AutomationWorkerState, settings: &Settings) {
    state
        .pending_instance_limits_resets
        .record(&state.settings, settings, &ExecutableObservations);
}

fn collect_selectors(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
) -> Vec<PathCounts> {
    collect_counts(selectors, guard)
        .zip(selectors)
        .map(|((total, paths), selector)| {
            project_counts(selector, total, paths, &instance_limits_paths())
        })
        .collect()
}

impl RuntimeCore {
    fn accept_instance_limits_sample(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Arc<Settings>,
        watcher_active: bool,
        counts: &[PathCounts],
        identity: &impl ExecutableIdentity,
    ) -> Vec<PathEvent> {
        let resolved = self.instance_limits.resolve_counts(counts, identity);
        let state = shared.lock_state();
        if sample_is_current(&state, settings, watcher_active) {
            self.instance_limits.commit_counts(
                resolved,
                Instant::now(),
                state.settings.general.windows_notifications,
            )
        } else {
            self.instance_limits.invalidate();
            Vec::new()
        }
    }

    pub(super) fn run_instance_limits_update(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Arc<Settings>,
        watcher_active: bool,
    ) {
        if !instance_limits_required(settings) {
            return;
        }
        if !watcher_active {
            self.instance_limits.invalidate();
            return;
        }
        let selectors = enabled_selectors(&settings.instance_limits);
        // Native queries use one fresh catalog and never hold the shared intake mutex.
        let observed = collect_selectors(&selectors, &settings.advanced.process_guard);
        #[cfg(test)]
        super::tests::idle_profile::record_scan(&observed);
        let counts = ordered_counts(&settings.instance_limits, selectors.len(), observed);
        let events = self.accept_instance_limits_sample(
            shared,
            settings,
            watcher_active,
            &counts,
            &instance_limits_paths(),
        );
        for entry in events {
            let index = match &entry.event {
                InstanceLimitsEvent::Excess(index)
                | InstanceLimitsEvent::Recovered(index)
                | InstanceLimitsEvent::Notify(index)
                | InstanceLimitsEvent::Error(index, _) => *index,
            };
            let rule = &settings.instance_limits.rules[index];
            let count = entry.count;
            let maximum = rule.max_instances;
            let (outcome, reason) = match entry.event {
                InstanceLimitsEvent::Excess(_) => (
                    ActionLogResult::Skipped,
                    t!(
                        "instance_limits.excess_log",
                        count = count,
                        maximum = maximum
                    )
                    .to_string(),
                ),
                InstanceLimitsEvent::Recovered(_) => (
                    ActionLogResult::Skipped,
                    t!(
                        "instance_limits.recovered_log",
                        count = count,
                        maximum = maximum
                    )
                    .to_string(),
                ),
                InstanceLimitsEvent::Error(_, error) => (ActionLogResult::Failed, error),
                InstanceLimitsEvent::Notify(_) => {
                    let result = tray::show_notification(
                        &t!("instance_limits.notification_title"),
                        &t!(
                            "instance_limits.notification_body",
                            path = entry.path,
                            count = count,
                            maximum = maximum
                        ),
                        false,
                    )
                    .map_err(tray::NotificationError::localized);
                    match result {
                        Ok(()) => (
                            ActionLogResult::Applied,
                            t!("instance_limits.notification_accepted").to_string(),
                        ),
                        Err(error) => (
                            ActionLogResult::Failed,
                            t!("instance_limits.notification_failed", error = error).to_string(),
                        ),
                    }
                }
            };
            self.action_log.record(
                ActionLogFeature::InstanceLimits,
                None,
                &entry.path,
                outcome,
                reason,
            );
        }
    }
}

fn sample_is_current(
    state: &AutomationWorkerState,
    settings: &Arc<Settings>,
    watcher_active: bool,
) -> bool {
    !state.stop_requested
        && Arc::ptr_eq(&state.settings, settings)
        && state.windows_event_watcher_active == watcher_active
        && !state.pending_events.suspend_resume
        && !state.pending_events.session_changed
        && state.pending_events.windows_event_watcher_change.is_none()
        && !state.pending_instance_limits_resets.invalidates_sample()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::settings::RuntimeSettingsSnapshot;
    use crate::process_values::instance_limits::CountObservation;

    fn runtime() -> RuntimeHandle {
        RuntimeHandle::start(&RuntimeSettingsSnapshot {
            value: Arc::new(Settings::default()),
            runtime_revision: SettingsRevision::initial(),
            persisted_revision: SettingsRevision::initial(),
        })
    }

    fn alias_tick(
        policy: &mut InstanceLimitsPolicy,
        now: Instant,
        paths: &[&str],
        identity: &impl ExecutableIdentity,
    ) -> Vec<PathEvent> {
        let rule = crate::config::InstanceLimitsRule::with_selector(
            ExecutableSelector::from_name("app.exe").unwrap(),
        );
        let count = project_counts(
            &rule.selector,
            CountObservation::Complete(paths.len() as u32),
            paths.iter().map(|path| (*path).to_owned()),
            identity,
        );
        policy.sync(
            &crate::config::InstanceLimitsSettings {
                enabled: true,
                notify: true,
                rules: vec![rule],
            },
            true,
        );
        policy.observe_groups(&[count], now, true, identity)
    }

    #[test]
    fn two_failed_ascii_resolutions_cannot_create_an_excess_incident() {
        use crate::platform::windows::executable_identity::InstanceLimitsPaths;
        use std::{cell::Cell, path::Path};
        let calls = Cell::new(0);
        let identity = InstanceLimitsPaths(|_: &Path| {
            calls.set(calls.get() + 1);
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        let mut policy = InstanceLimitsPolicy::default();
        let start = Instant::now();
        let paths = [r"C:\Apps\app.exe", r"C:\APPS\app.exe"];
        for second in 0..=1 {
            let events = alias_tick(
                &mut policy,
                start + Duration::from_secs(second),
                &paths,
                &identity,
            );
            assert!(
                events.is_empty(),
                "unexpected incident at {second}: {:?}",
                events
                    .iter()
                    .map(|event| (&event.path, event.count, &event.event))
                    .collect::<Vec<_>>()
            );
        }
        assert!(calls.get() >= 4);
    }

    #[test]
    fn two_failed_ascii_resolutions_preserve_independent_attempts() {
        use crate::platform::windows::executable_identity::InstanceLimitsPaths;
        use std::path::Path;
        let distinct = InstanceLimitsPaths(|path: &Path| Ok(path.to_owned()));
        let missing = InstanceLimitsPaths(|_: &Path| Err(std::io::ErrorKind::NotFound.into()));
        let mut policy = InstanceLimitsPolicy::default();
        let start = Instant::now();
        let a = r"C:\Apps\app.exe";
        let b = r"C:\APPS\app.exe";
        assert!(alias_tick(&mut policy, start, &[a, a, b, b], &distinct).is_empty());
        let initial = alias_tick(
            &mut policy,
            start + Duration::from_secs(1),
            &[a, a, b, b],
            &distinct,
        );
        let notified: Vec<_> = initial
            .iter()
            .filter(|e| matches!(e.event, InstanceLimitsEvent::Notify(0)))
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(notified, [a, b]);
        for second in 2..=3 {
            assert!(alias_tick(
                &mut policy,
                start + Duration::from_secs(second),
                &[a, b],
                &missing
            )
            .is_empty());
        }
        for second in 4..=5 {
            let events = alias_tick(
                &mut policy,
                start + Duration::from_secs(second),
                &[b, b, a, a],
                &distinct,
            );
            assert!(
                events.is_empty(),
                "rearmed at {second}: {:?}",
                events
                    .iter()
                    .map(|event| (&event.path, event.count, &event.event))
                    .collect::<Vec<_>>()
            );
        }
        assert!(alias_tick(
            &mut policy,
            start + Duration::from_secs(6),
            &[a, b, b],
            &distinct
        )
        .is_empty());
        let recovery = alias_tick(
            &mut policy,
            start + Duration::from_secs(7),
            &[a, b, b],
            &distinct,
        );
        assert_eq!(recovery.len(), 1);
        assert_eq!(recovery[0].event, InstanceLimitsEvent::Recovered(0));
        assert_eq!(recovery[0].path, a);
    }

    #[test]
    fn native_instance_limits_identity_requires_evidence_for_ascii_aliases() {
        // An executable file cannot be a parent directory, so neither spelling resolves.
        let file = std::env::current_exe().unwrap();
        let a = file.join(r"Apps\app.exe");
        let b = file.join(r"APPS\app.exe");
        assert_eq!(instance_limits_paths().try_same_path(&a, &b), None);
        assert_eq!(ExecutableObservations.try_same_path(&a, &b), Some(true));
    }

    #[test]
    fn alias_resolution_releases_intake_and_rechecks_freshness_before_commit() {
        use crate::config::{ExecutableIdentity, InstanceLimitsRule, TestIdentity};
        use std::path::Path;

        struct ChangeIntake<'a>(&'a SharedAutomationState, bool);
        impl ExecutableIdentity for ChangeIntake<'_> {
            fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
                panic!("names were verified by the count collector")
            }

            fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
                assert_ne!(left, right);
                let mut intake = self.0.state.try_lock().expect("identity under intake lock");
                if self.1 {
                    let mut updated = (*intake.settings).clone();
                    updated.instance_limits.rules[0].max_instances = 2;
                    record_settings_changes(&mut intake, &updated);
                    intake.settings = Arc::new(updated);
                } else {
                    intake.pending_events.session_changed = true;
                }
                TestIdentity.try_same_path(left, right)
            }
        }

        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.instance_limits.enabled = true;
        settings
            .instance_limits
            .rules
            .push(InstanceLimitsRule::with_selector(
                ExecutableSelector::from_name("app.exe").unwrap(),
            ));
        for edit_rule in [false, true] {
            let shared = super::super::tests::shared_automation_state(settings.clone());
            let settings = Arc::clone(&shared.lock_state().settings);
            let mut runner = RuntimeCore::default();
            runner.instance_limits.sync(&settings.instance_limits, true);
            let sample = |path: &str| PathCounts {
                present: vec![(path.to_owned(), CountObservation::Complete(2))],
                absent: CountObservation::Complete(0),
            };
            let old = [sample(r"C:\Apps\app.exe")];
            let current = [sample(r"C:\Apps\APP.EXE")];
            let start = Instant::now() - Duration::from_secs(1);
            assert!(runner
                .instance_limits
                .observe_groups(&old, start, true, &TestIdentity)
                .is_empty());
            let events = runner.accept_instance_limits_sample(
                &shared,
                &settings,
                true,
                &current,
                &ChangeIntake(&shared, edit_rule),
            );
            assert!(!sample_is_current(&shared.lock_state(), &settings, true));
            assert!(events.is_empty());
            let fresh = Instant::now();
            assert!(runner
                .instance_limits
                .observe_groups(&old, fresh, true, &TestIdentity)
                .is_empty());
            let events = runner.instance_limits.observe_groups(
                &old,
                fresh + Duration::from_secs(1),
                true,
                &TestIdentity,
            );
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].event, InstanceLimitsEvent::Excess(0));
            assert_eq!(events[1].event, InstanceLimitsEvent::Notify(0));
        }
    }

    #[test]
    fn samples_cannot_cross_settings_session_watcher_or_shutdown_changes() {
        let runtime = runtime();
        let snapshot = automation_snapshot(&runtime.shared).unwrap();
        let mut state = lock_unpoisoned(&runtime.shared.state);
        let expected = snapshot.settings;
        let watcher = snapshot.windows_event_watcher_active;
        assert!(sample_is_current(&state, &expected, watcher));
        state.settings = Arc::new((*expected).clone());
        assert!(!sample_is_current(&state, &expected, watcher));
        state.settings = Arc::clone(&expected);
        state.pending_events.session_changed = true;
        assert!(!sample_is_current(&state, &expected, watcher));
        state.pending_events.session_changed = false;
        state.pending_events.suspend_resume = true;
        assert!(!sample_is_current(&state, &expected, watcher));
        state.pending_events.suspend_resume = false;
        assert!(!sample_is_current(&state, &expected, !watcher));
        state.windows_event_watcher_active = true;
        drop(state);
        set_windows_event_watcher_active(&runtime.shared, false);
        set_windows_event_watcher_active(&runtime.shared, true);
        let state = lock_unpoisoned(&runtime.shared.state);
        assert!(state.windows_event_watcher_active);
        assert!(!sample_is_current(&state, &expected, true));
        drop(state);
        let snapshot = automation_snapshot(&runtime.shared).unwrap();
        assert_eq!(
            snapshot.wake_events.windows_event_watcher_change,
            Some(WindowsEventWatcherChange::Lost)
        );
        let mut state = lock_unpoisoned(&runtime.shared.state);
        assert!(sample_is_current(&state, &expected, true));
        state.stop_requested = true;
        assert!(!sample_is_current(&state, &expected, true));
    }

    #[test]
    fn watcher_outage_restarts_excess_qualification() {
        let runtime = runtime();
        let settings = {
            let mut state = lock_unpoisoned(&runtime.shared.state);
            state.windows_event_watcher_active = false;
            state.pending_events = AutomationWakeEvents::default();
            let mut settings = (*state.settings).clone();
            settings.general.enabled = true;
            settings.instance_limits.enabled = true;
            settings.instance_limits.notify = false;
            settings
                .instance_limits
                .rules
                .push(crate::config::InstanceLimitsRule::new(
                    r"C:\Apps\app.exe".into(),
                ));
            state.settings = Arc::new(settings);
            Arc::clone(&state.settings)
        };
        let mut runner = RuntimeCore::default();
        runner.instance_limits.sync(&settings.instance_limits, true);
        let start = Instant::now();
        let excess = [CountObservation::Complete(2)];
        assert!(runner.instance_limits.observe(&excess, start).is_empty());
        runner.run_instance_limits_update(&runtime.shared, &settings, false);
        assert!(runner
            .instance_limits
            .observe(&excess, start + Duration::from_secs(1))
            .is_empty());
        assert_eq!(
            runner
                .instance_limits
                .observe(&excess, start + Duration::from_secs(2)),
            [InstanceLimitsEvent::Excess(0)]
        );
    }

    #[test]
    fn brief_toggles_and_reverted_rule_edits_remain_reset_intents() {
        let runtime = runtime();
        let mut state = lock_unpoisoned(&runtime.shared.state);
        let mut settings = (*state.settings).clone();
        settings
            .instance_limits
            .rules
            .push(crate::config::InstanceLimitsRule::new(
                r"C:\Apps\app.exe".into(),
            ));
        state.settings = Arc::new(settings.clone());
        settings.instance_limits.notify = !settings.instance_limits.notify;
        record_settings_changes(&mut state, &settings);
        assert!(!state.pending_instance_limits_resets.all);
        assert!(state.pending_instance_limits_resets.paths.is_empty());
        state.settings = Arc::new(settings.clone());
        settings.instance_limits.rules[0].max_instances = 2;
        record_settings_changes(&mut state, &settings);
        state.settings = Arc::new(settings.clone());
        settings.instance_limits.rules[0].max_instances = 1;
        record_settings_changes(&mut state, &settings);
        assert_eq!(
            state.pending_instance_limits_resets.paths,
            [r"C:\Apps\app.exe"]
        );
        settings.general.enabled = !settings.general.enabled;
        record_settings_changes(&mut state, &settings);
        state.settings = Arc::new(settings.clone());
        settings.general.enabled = !settings.general.enabled;
        record_settings_changes(&mut state, &settings);
        assert!(state.pending_instance_limits_resets.all);
    }

    #[test]
    fn notify_opt_in_between_worker_snapshots_restarts_qualification() {
        for toggle_master in [false, true] {
            let runtime = runtime();
            let mut state = lock_unpoisoned(&runtime.shared.state);
            let mut settings = (*state.settings).clone();
            settings.instance_limits.enabled = true;
            settings.instance_limits.notify = true;
            settings.instance_limits.rules = vec![crate::config::InstanceLimitsRule::new(
                r"C:\Apps\app.exe".into(),
            )];
            state.settings = Arc::new(settings.clone());
            let mut manager = InstanceLimitsPolicy::default();
            manager.sync(&settings.instance_limits, true);
            let now = Instant::now();
            let counts = [CountObservation::Complete(2)];
            assert!(manager.observe(&counts, now).is_empty());

            for notify in [false, true] {
                if toggle_master {
                    settings.general.windows_notifications = notify;
                } else {
                    settings.instance_limits.notify = notify;
                }
                record_settings_changes(&mut state, &settings);
                state.settings = Arc::new(settings.clone());
            }
            let pending = std::mem::take(&mut state.pending_instance_limits_resets);
            assert!(!pending.all && pending.paths.is_empty());
            assert!(pending.notification_opt_in);
            manager.apply_settings(&settings, &pending);
            assert!(manager
                .observe(&counts, now + Duration::from_secs(1))
                .is_empty());
            assert_eq!(
                manager.observe(&counts, now + Duration::from_secs(2)),
                [
                    InstanceLimitsEvent::Excess(0),
                    InstanceLimitsEvent::Notify(0)
                ]
            );
        }
    }

    #[test]
    fn rapid_rule_notify_toggle_restarts_only_that_rules_notification_qualification() {
        let runtime = runtime();
        let mut state = lock_unpoisoned(&runtime.shared.state);
        let mut settings = (*state.settings).clone();
        settings.instance_limits.enabled = true;
        settings.instance_limits.rules = [r"C:\Apps\app.exe", r"C:\Apps\other.exe"]
            .into_iter()
            .map(|path| crate::config::InstanceLimitsRule::new(path.into()))
            .collect();
        state.settings = Arc::new(settings.clone());

        let mut manager = InstanceLimitsPolicy::default();
        manager.sync(&settings.instance_limits, true);
        let start = Instant::now();
        let counts = [CountObservation::Complete(2), CountObservation::Complete(2)];
        assert!(manager.observe(&counts, start).is_empty());

        for notify in [false, true] {
            settings.instance_limits.rules[0].notify = notify;
            record_settings_changes(&mut state, &settings);
            state.settings = Arc::new(settings.clone());
        }
        let pending = std::mem::take(&mut state.pending_instance_limits_resets);
        assert!(pending.paths.is_empty());
        assert_eq!(pending.notification_paths, [r"C:\Apps\app.exe"]);
        manager.apply_settings(&settings, &pending);
        assert_eq!(
            manager.observe(&counts, start + Duration::from_secs(1)),
            [
                InstanceLimitsEvent::Excess(0),
                InstanceLimitsEvent::Excess(1),
                InstanceLimitsEvent::Notify(1),
            ],
        );
        assert_eq!(
            manager.observe(&counts, start + Duration::from_secs(2)),
            [InstanceLimitsEvent::Notify(0)],
        );
    }

    #[test]
    fn independent_monitor_keeps_one_second_deadline_in_tray_and_saver_modes() {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.instance_limits.enabled = true;
        settings
            .instance_limits
            .rules
            .push(crate::config::InstanceLimitsRule::new(
                r"C:\Apps\app.exe".into(),
            ));
        assert!(automation_worker_required(&settings));
        assert!(windows_event_watcher_required(&settings));
        for event in [
            WindowsAutomationEvent::SuspendResume,
            WindowsAutomationEvent::SessionChanged,
        ] {
            assert!(windows_event_wake_required(&settings, event));
        }
        assert!(!power_plan_checks_required(&settings));
        assert_eq!(input_hook_config(&settings), InputHookConfig::default());
        let now = Instant::now();
        let mut scheduler = RefreshScheduler::new(now);
        scheduler.schedule_after(
            RefreshDomain::InstanceLimits,
            now,
            INSTANCE_LIMITS_REFRESH_INTERVAL,
        );
        let mut plan = RefreshSchedule::default();
        plan.set(
            RefreshDomain::InstanceLimits,
            true,
            INSTANCE_LIMITS_REFRESH_INTERVAL,
        );
        for (tray, adaptive) in [(false, false), (true, false), (true, true)] {
            let automation_interval =
                automation_refresh_interval(tray, adaptive, HIDDEN_AUTOMATION_REFRESH_INTERVAL);
            assert_eq!(
                plan.minimum_wait(&scheduler, Some(automation_interval), now),
                Some(Duration::from_secs(1))
            );
        }
        settings.general.enabled = false;
        assert!(!automation_worker_required(&settings));
    }
}
