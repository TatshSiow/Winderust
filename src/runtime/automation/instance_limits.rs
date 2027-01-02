//! Acquire one fresh count catalog, reject stale results and dispatch accepted events.
use super::*;
use crate::{
    action_log::{ActionLogFeature, ActionLogResult},
    config::{ExecutableIdentity, ExecutableSelector, ProcessGuardSettings},
    control::instance_limits::collect_counts,
    features::watchdog::instance_limits::{
        enabled_selectors, ordered_counts, preview, project_counts, PathEvent,
    },
    platform::windows::executable_identity::verified_executable_paths,
    process_values::instance_limits::{
        CountObservation, InstanceLimitsStatus, Notification, PathCounts, Preview, PreviewRequest,
        MAX_PREVIEW_MEMBERS, MAX_SAMPLE_AGE,
    },
    runtime::observations::ExecutableObservations,
};
use rust_i18n::t;

pub(super) use crate::features::watchdog::instance_limits::PendingResets;

impl RuntimeHandle {
    /// Subscribe to normal accepted batches only. Opening the view neither
    /// schedules a refresh nor starts the worker.
    pub(crate) fn view_instance_limits(&self, visible: bool) {
        set_view(&self.shared, visible && !(self.is_hidden)());
    }

    pub(crate) fn preview_instance_limit(
        &self,
        shown: &InstanceLimitsStatus,
        request: PreviewRequest,
    ) -> bool {
        !(self.is_hidden)() && request_preview(&self.shared, shown, request)
    }
}

fn request_preview(
    shared: &SharedAutomationState,
    shown: &InstanceLimitsStatus,
    request: PreviewRequest,
) -> bool {
    let mut state = shared.lock_state();
    let Some(current) = state.status.instance_limits.as_deref() else {
        return false;
    };
    if !std::ptr::eq(current, shown)
        || !state.worker_accepting_work
        || !sample_is_current(&state, &state.settings, true)
        || shown.revisions != Some((state.runtime_revision, state.persisted_revision))
    {
        return false;
    }
    match request {
        PreviewRequest::Start { row, grace_seconds } => {
            if shown.preview.is_some() {
                return false;
            }
            let Some(selection) = preview::start(shown, row, grace_seconds, Instant::now()) else {
                return false;
            };
            let mut view = shown.clone();
            view.preview = Some(Arc::new(selection));
            state.status.instance_limits = Some(Arc::new(view));
            bump_status_generation(shared, &mut state);
        }
        PreviewRequest::Stop => cancel_preview(shared, &mut state),
    }
    true
}

pub(super) fn cancel_preview(shared: &SharedAutomationState, state: &mut AutomationWorkerState) {
    if let Some(view) = state
        .status
        .instance_limits
        .as_mut()
        .filter(|view| view.preview.is_some())
    {
        Arc::make_mut(view).preview = None;
        bump_status_generation(shared, state);
    }
}

fn set_view(shared: &SharedAutomationState, visible: bool) {
    let mut state = shared.lock_state();
    if visible != state.status.instance_limits.is_some() {
        state.status.instance_limits = visible.then(|| waiting(&state));
        bump_status_generation(shared, &mut state);
    }
}

fn waiting(state: &AutomationWorkerState) -> Arc<InstanceLimitsStatus> {
    Arc::new(InstanceLimitsStatus {
        monitoring: instance_limits_required(&state.settings),
        watcher_active: state.windows_event_watcher_active,
        ..Default::default()
    })
}

pub(super) fn invalidate_view(shared: &SharedAutomationState, state: &mut AutomationWorkerState) {
    if state.status.instance_limits.is_some() {
        state.status.instance_limits = Some(waiting(state));
        bump_status_generation(shared, state);
    }
}

struct PendingView {
    previous: Arc<InstanceLimitsStatus>,
    sample: InstanceLimitsStatus,
    preview_cycle: Option<Instant>,
}

impl PendingView {
    fn simulate(
        &mut self,
        selection: &Arc<Preview>,
        start: Instant,
        observations: &mut CycleObservations,
        members: Vec<(u32, u64)>,
        busy: bool,
    ) {
        if !self
            .sample
            .preview
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, selection))
        {
            return;
        }
        // Reuse only this cycle's foreground result. A change or slow cycle
        // during delivery also prevents publishing the simulation.
        let foreground = if busy {
            None
        } else {
            observations.foreground_process_id()
        };
        self.preview_cycle = Some(start);
        self.sample.preview = Some(Arc::new(preview::advance(
            selection,
            &self.sample,
            members,
            foreground,
            busy,
            Instant::now(),
        )));
    }

    fn publish(mut self, shared: &SharedAutomationState, settings: &Arc<Settings>) {
        let mut state = shared.lock_state();
        // Notification delivery ran outside intake. A different view, watcher,
        // settings or session can supersede this sample during that time.
        if sample_is_current(&state, settings, true)
            && state
                .status
                .instance_limits
                .as_ref()
                .is_some_and(|previous| Arc::ptr_eq(previous, &self.previous))
        {
            if self.sample.revisions != Some((state.runtime_revision, state.persisted_revision)) {
                self.sample.preview = None;
            } else if !state.process_control_commands.is_empty()
                || state.pending_events.foreground_changed
                || state.pending_events.instance_preview_focus_changed
                || self
                    .preview_cycle
                    .is_none_or(|start| start.elapsed() > MAX_SAMPLE_AGE)
            {
                // Retain the selection, never carry a candidate across an interrupted pass.
                self.sample.preview = self
                    .sample
                    .preview
                    .map(|active| Arc::new(preview::waiting(Arc::clone(&active.target))));
            }
            state.status.instance_limits = Some(Arc::new(self.sample));
            bump_status_generation(shared, &mut state);
        }
    }
}

pub(super) fn record_settings_changes(state: &mut AutomationWorkerState, settings: &Settings) {
    state
        .pending_instance_limits_resets
        .record(&state.settings, settings, &ExecutableObservations);
}

fn collect_selectors(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
    selection: Option<&Preview>,
) -> (Vec<PathCounts>, Vec<(u32, u64)>) {
    let mut identities = Vec::new();
    let counts = collect_counts(selectors, guard)
        .zip(selectors)
        .map(|((total, members), selector)| {
            let Some(active) = selection.filter(|p| p.target.rule == selector.value()) else {
                return project_counts(
                    selector,
                    total,
                    members.map(|m| m.0),
                    &verified_executable_paths(),
                );
            };
            preview_counts(
                selector,
                total,
                members,
                &active.target.path,
                &mut identities,
                &verified_executable_paths(),
            )
        })
        .collect();
    (counts, identities)
}

fn preview_counts(
    selector: &ExecutableSelector,
    total: CountObservation,
    members: impl Iterator<Item = (String, u32, u64)>,
    path: &str,
    identities: &mut Vec<(u32, u64)>,
    identity: &impl ExecutableIdentity,
) -> PathCounts {
    // Keep an exact spelling only. If grouping included any other spelling the
    // verified count cannot match this list and Policy refuses the simulation.
    let mut paths = members.map(|(observed, id, created)| {
        if observed == path && identities.len() < MAX_PREVIEW_MEMBERS {
            identities.push((id, created));
        }
        observed
    });
    if selector.exact_path().is_some() {
        // Exact rules use the collector total and otherwise discard the iterator.
        paths.by_ref().for_each(drop);
    }
    project_counts(selector, total, paths, identity)
}

impl RuntimeCore {
    fn accept_instance_limits_sample(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Arc<Settings>,
        watcher_active: bool,
        sampled_at: Instant,
        counts: &[PathCounts],
        identity: &impl ExecutableIdentity,
    ) -> (Vec<PathEvent>, Option<PendingView>) {
        let resolved = self.instance_limits.resolve_counts(counts, identity);
        let state = shared.lock_state();
        if sample_is_current(&state, settings, watcher_active) {
            let now = Instant::now();
            let mut view = state
                .status
                .instance_limits
                .as_ref()
                .map(|previous| PendingView {
                    previous: Arc::clone(previous),
                    preview_cycle: None,
                    sample: InstanceLimitsStatus {
                        monitoring: true,
                        watcher_active,
                        sampled_at: Some(sampled_at),
                        revisions: Some((state.runtime_revision, state.persisted_revision)),
                        preview: previous.preview.clone(),
                        ..Default::default()
                    },
                });
            let events = self.instance_limits.commit_counts(
                resolved,
                now,
                state.settings.general.windows_notifications,
                view.as_mut().map(|view| &mut view.sample),
            );
            (events, view)
        } else {
            self.instance_limits.invalidate();
            (Vec::new(), None)
        }
    }

    pub(super) fn run_instance_limits_update(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Arc<Settings>,
        watcher_active: bool,
        cycle: Option<(&Arc<Preview>, Instant, &mut CycleObservations)>,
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
        // Display age includes acquisition and alias resolution. Qualification still uses commit time.
        let sampled_at = Instant::now();
        let (observed, members) = collect_selectors(
            &selectors,
            &settings.advanced.process_guard,
            cycle.as_ref().map(|(preview, ..)| preview.as_ref()),
        );
        #[cfg(test)]
        super::tests::idle_profile::record_scan(&observed);
        let counts = ordered_counts(&settings.instance_limits, selectors.len(), observed);
        let (events, mut view) = self.accept_instance_limits_sample(
            shared,
            settings,
            watcher_active,
            sampled_at,
            &counts,
            &verified_executable_paths(),
        );
        if let (Some(view), Some((selection, start, observations))) = (&mut view, cycle) {
            let busy = preview::competing_automation(settings) || self.preview_owner_busy();
            view.simulate(selection, start, observations, members, busy);
        }
        self.dispatch_instance_limits(shared, settings, events, view);
    }

    fn dispatch_instance_limits(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Arc<Settings>,
        events: Vec<PathEvent>,
        mut view: Option<PendingView>,
    ) {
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
                    let result = (shared.notify)(
                        &t!("instance_limits.notification_title"),
                        &t!(
                            "instance_limits.notification_body",
                            path = entry.path,
                            count = count,
                            maximum = maximum
                        ),
                        false,
                    );
                    self.instance_limits
                        .record_delivery(index, &entry.path, result.is_ok());
                    if let (Some(view), Some(row)) = (&mut view, entry.status_row) {
                        view.sample.rows[row].notification = if result.is_ok() {
                            Notification::Accepted
                        } else {
                            Notification::Failed
                        };
                    }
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
        if let Some(view) = view {
            view.publish(shared, settings);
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

    #[test]
    fn instance_limits_preview_keeps_the_incident_and_rejects_stale_selection_and_delivery() {
        use crate::{
            config::{InstanceLimitsRule, TestIdentity},
            process_values::instance_limits::{Incident, PreviewOutcome},
        };
        let path = r"C:\Games\app.exe";
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.instance_limits.enabled = true;
        let mut rule = InstanceLimitsRule::new(path.into());
        rule.preview_grace_seconds = 37;
        settings.instance_limits.rules.push(rule);
        let mut shared = super::super::tests::shared_automation_state(settings);
        shared.lock_state().worker_accepting_work = true;
        shared.notify = |_, _, _| Ok(());
        let settings = Arc::clone(&shared.lock_state().settings);
        let mut runner = RuntimeCore::default();
        runner.instance_limits.sync(&settings.instance_limits, true);
        let mut ids = Vec::new();
        let counts = [preview_counts(
            &settings.instance_limits.rules[0].selector,
            CountObservation::Complete(2),
            [(path.into(), 3, 10), (path.into(), 4, 20)].into_iter(),
            path,
            &mut ids,
            &TestIdentity,
        )];
        assert_eq!(ids, [(3, 10), (4, 20)]);
        runner.instance_limits.observe_groups(
            &counts,
            Instant::now() - Duration::from_secs(1),
            true,
            &TestIdentity,
        );
        let accept = |runner: &mut RuntimeCore| {
            runner.accept_instance_limits_sample(
                &shared,
                &settings,
                true,
                Instant::now(),
                &counts,
                &TestIdentity,
            )
        };
        let snapshot = || shared.lock_state().status.instance_limits.clone().unwrap();
        set_view(&shared, true);
        let (events, view) = accept(&mut runner);
        runner.dispatch_instance_limits(&shared, &settings, events, view);
        let shown = snapshot();
        assert_eq!(shown.rows[0].incident, Incident::Excess);
        assert_eq!(shown.rows[0].preview_grace_seconds, 37);
        let start = PreviewRequest::Start {
            row: 0,
            grace_seconds: shown.rows[0].preview_grace_seconds,
        };
        assert!(request_preview(&shared, &shown, start));
        assert!(!request_preview(&shared, &shown, PreviewRequest::Stop));
        let active = snapshot();
        assert_eq!(active.preview.as_ref().unwrap().target.grace_seconds, 37);
        assert_eq!(shown.rows, active.rows);
        assert_eq!(shown.sampled_at, active.sampled_at);
        assert_eq!(shared.lock_state().change_generation, 0);
        let (events, view) = accept(&mut runner);
        assert!(events.is_empty());
        let mut view = view.unwrap();
        let mut cycle = CycleObservations::default().with_foreground_source(|| Some(4));
        view.simulate(
            active.preview.as_ref().unwrap(),
            Instant::now(),
            &mut cycle,
            ids.clone(),
            false,
        );
        view.publish(&shared, &settings);
        let latest = snapshot();
        assert_eq!(
            latest.preview.as_ref().unwrap().outcome,
            PreviewOutcome::Foreground
        );
        assert_eq!(latest.rows, shown.rows);
        let (_, pending) = accept(&mut runner);
        let mut pending = pending.unwrap();
        let mut cycle = CycleObservations::default().with_foreground_source(|| Some(5));
        let active = latest.preview.as_ref().unwrap();
        pending.simulate(active, Instant::now(), &mut cycle, ids.clone(), false);
        assert!(pending.sample.preview.as_ref().unwrap().history.is_some());
        let generation = shared.lock_state().change_generation;
        notify_windows_event(&shared, WindowsAutomationEvent::ForegroundChanged);
        pending.publish(&shared, &settings);
        let interrupted = snapshot();
        let waiting = interrupted.preview.as_ref().unwrap();
        assert_eq!(waiting.outcome, PreviewOutcome::Waiting);
        assert!(waiting.history.is_none());
        assert!(Arc::ptr_eq(&active.target, &waiting.target));
        assert_eq!(interrupted.rows, shown.rows);

        // Instance Limits alone must wait for the next scheduled pass.
        let next = automation_snapshot(&shared).unwrap();
        assert_eq!(next.change_generation, generation);
        assert!(!next.wake_events.foreground_changed);
        let (_, pending) = accept(&mut runner);
        let mut pending = pending.unwrap();
        let mut cycle = CycleObservations::default().with_foreground_source(|| Some(5));
        pending.simulate(
            next.instance_limits_preview.as_ref().unwrap(),
            Instant::now(),
            &mut cycle,
            ids,
            false,
        );
        pending.publish(&shared, &settings);
        let resumed = snapshot();
        assert_eq!(
            resumed.preview.as_ref().unwrap().outcome,
            PreviewOutcome::Grace { elapsed_seconds: 0 }
        );
        assert!(request_preview(&shared, &resumed, PreviewRequest::Stop));
        let stopped = snapshot();
        assert!(stopped.preview.is_none());
        assert_eq!(stopped.rows, shown.rows);
        shared.lock_state().persisted_revision = SettingsRevision::initial().next();
        assert!(!request_preview(&shared, &stopped, start));
        let (events, view) = accept(&mut runner);
        assert!(events.is_empty());
        runner.dispatch_instance_limits(&shared, &settings, events, view);
        assert!(request_preview(&shared, &snapshot(), start));
        let (_, late) = accept(&mut runner);
        notify_windows_event(&shared, WindowsAutomationEvent::SuspendResume);
        late.unwrap().publish(&shared, &settings);
        assert!(snapshot().preview.is_none());
        assert!(snapshot().sampled_at.is_none());
    }

    #[test]
    fn instance_limits_status_uses_accepted_batches_and_keeps_delivery_during_uncertainty() {
        use crate::{
            config::{InstanceLimitsRule, TestIdentity},
            process_values::instance_limits::{Incident, SampleCount},
        };

        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.windows_notifications = true;
        settings.instance_limits.enabled = true;
        let mut rule =
            InstanceLimitsRule::with_selector(ExecutableSelector::from_name("app.exe").unwrap());
        rule.max_instances = 2;
        settings.instance_limits.rules.push(rule);
        let path = r"C:\Games\app.exe";
        let partial = |known_lower_bound| PathCounts {
            present: vec![(
                path.into(),
                CountObservation::Incomplete {
                    known_lower_bound,
                    reason: "missing process".into(),
                },
            )],
            absent: CountObservation::Complete(0),
        };
        for accepted in [false, true] {
            let mut shared = super::super::tests::shared_automation_state(settings.clone());
            if accepted {
                shared.notify = |_, _, _| Ok(());
            } else {
                shared.notify = |_, _, _| Err("denied".into());
            }
            let settings = Arc::clone(&shared.lock_state().settings);
            let mut runner = RuntimeCore::default();
            runner.instance_limits.sync(&settings.instance_limits, true);
            let snapshot = || shared.lock_state().status.instance_limits.clone().unwrap();
            let sampled_at = Instant::now() - Duration::from_secs(4);
            let accept = |runner: &mut RuntimeCore, count| {
                runner.accept_instance_limits_sample(
                    &shared,
                    &settings,
                    true,
                    sampled_at,
                    &[partial(count)],
                    &TestIdentity,
                )
            };
            // The worker keeps qualifying when the dialog is closed, without creating a report.
            assert!(accept(&mut runner, 3).1.is_none());
            runner.instance_limits.invalidate();
            runner.instance_limits.observe_groups(
                &[partial(3)],
                Instant::now() - Duration::from_secs(1),
                true,
                &TestIdentity,
            );
            set_view(&shared, true);
            assert_eq!(shared.lock_state().change_generation, 0);
            let (events, view) = accept(&mut runner, 3);
            assert!(events
                .iter()
                .any(|e| e.event == InstanceLimitsEvent::Notify(0)));
            runner.dispatch_instance_limits(&shared, &settings, events, view);
            let report = snapshot();
            assert_eq!(report.sampled_at, Some(sampled_at));
            let row = &report.rows[0];
            assert_eq!(row.path.as_deref(), Some(path));
            assert_eq!(row.maximum, 2);
            assert_eq!(row.count, SampleCount::AtLeast(3));
            assert_eq!(row.incident, Incident::Excess);
            assert_eq!(
                row.notification,
                if accepted {
                    Notification::Accepted
                } else {
                    Notification::Failed
                }
            );

            let (events, view) = accept(&mut runner, 2);
            assert!(events.is_empty());
            runner.dispatch_instance_limits(&shared, &settings, events, view);
            assert_eq!(snapshot().rows[0].incident, Incident::Unresolved);
            assert_eq!(snapshot().rows[0].notification, row.notification);
            let (_, old_view) = accept(&mut runner, 2);
            set_view(&shared, false);
            set_view(&shared, true);
            old_view.unwrap().publish(&shared, &settings);
            assert!(snapshot().sampled_at.is_none());
            set_windows_event_watcher_active(&shared, false);
            assert!(!snapshot().watcher_active && snapshot().rows.is_empty());
            notify_tray_visibility_changed(&shared, true);
            assert!(shared.lock_state().status.instance_limits.is_none());
        }
    }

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
        use crate::platform::windows::executable_identity::VerifiedExecutablePaths;
        use std::{cell::Cell, path::Path};
        let calls = Cell::new(0);
        let identity = VerifiedExecutablePaths(|_: &Path| {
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
        use crate::platform::windows::executable_identity::VerifiedExecutablePaths;
        use std::path::Path;
        let distinct = VerifiedExecutablePaths(|path: &Path| Ok(path.to_owned()));
        let missing = VerifiedExecutablePaths(|_: &Path| Err(std::io::ErrorKind::NotFound.into()));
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
        assert_eq!(verified_executable_paths().try_same_path(&a, &b), None);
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
            let (events, view) = runner.accept_instance_limits_sample(
                &shared,
                &settings,
                true,
                Instant::now(),
                &current,
                &ChangeIntake(&shared, edit_rule),
            );
            assert!(!sample_is_current(&shared.lock_state(), &settings, true));
            assert!(view.is_none());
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
        runner.run_instance_limits_update(&runtime.shared, &settings, false, None);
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
        settings.instance_limits.rules[0].preview_grace_seconds = 37;
        record_settings_changes(&mut state, &settings);
        assert!(!state.pending_instance_limits_resets.all);
        assert!(state.pending_instance_limits_resets.paths.is_empty());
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
