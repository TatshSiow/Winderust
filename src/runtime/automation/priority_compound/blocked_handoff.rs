use super::{
    efficiency_mode::{EfficiencyModeManager, EfficiencyModeSnapshot},
    process_priority::{ProcessPriorityHandoff, ProcessPriorityManager, ProcessPrioritySnapshot},
};
use crate::{
    action_log::ActionLog,
    config::{ProcessPrioritySetting, Settings},
    control::priority_efficiency::{BlockedHandoffFixture, HandoffFailure},
    process_values::{PriorityClassValue, ProcessInfo},
    runtime::{automation::PriorityPlan, observations::CycleObservations},
};
use std::time::Duration;

#[derive(Default)]
struct Managers {
    priority: ProcessPriorityManager,
    efficiency: EfficiencyModeManager,
}

impl Managers {
    fn settings() -> Settings {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.allow_cross_session_process_control = true;
        settings.process_priority.enabled = true;
        settings.process_priority.foreground_detection_enabled = false;
        settings.process_priority.visible_window_detection_enabled = false;
        settings.process_priority.preserve_background_priority = false;
        settings.process_priority.background_priority = ProcessPrioritySetting::BelowNormal;
        settings.efficiency_mode.enabled = true;
        settings.efficiency_mode.foreground_detection_enabled = false;
        settings.efficiency_mode.visible_window_detection_enabled = false;
        settings.efficiency_mode.background_efficiency_mode = true;
        settings
    }

    fn process(id: u32, generation: u64) -> ProcessInfo {
        ProcessInfo {
            creation_time: Some(generation),
            session_id: Some(1),
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            image_path: Some(r"C:\Apps\app7.exe".into()),
            ..ProcessInfo::from_entry(id, 0, "app7.exe".into())
        }
    }

    fn pass(
        &mut self,
        fixture: &mut BlockedHandoffFixture,
        withdraw: bool,
        blocked: bool,
    ) -> (EfficiencyModeSnapshot, ProcessPrioritySnapshot) {
        let mut settings = Self::settings();
        let mut rows = vec![Self::process(7, 1), Self::process(8, 2)];
        if withdraw {
            settings.process_priority.background_priority = ProcessPrioritySetting::AboveNormal;
            settings.efficiency_mode.background_efficiency_mode = false;
            rows[0].can_set_information = false;
        }
        let (efficiency, priority, replacements) = self.run_pass(fixture, &settings, rows, blocked);
        // An inactive schedule and a pending release must each prevent early replacement.
        assert_eq!(replacements, 0);
        (efficiency, priority)
    }

    fn run_pass(
        &mut self,
        fixture: &mut BlockedHandoffFixture,
        settings: &Settings,
        rows: Vec<ProcessInfo>,
        blocked: bool,
    ) -> (EfficiencyModeSnapshot, ProcessPrioritySnapshot, usize) {
        let schedule = PriorityPlan::new(settings, settings, Some(true), true, true, blocked);
        assert!(
            schedule.efficiency_mode.refresh_required && schedule.process_priority.refresh_required
        );
        assert_eq!(
            schedule.process_priority.active,
            settings.process_priority.enabled && !blocked
        );
        let mut observations = CycleObservations::with_processes(rows)
            .with_session_source(|| Some(1))
            .with_process_session_source(|_| Some(1))
            .with_audio_source(|| Ok(Default::default()));
        let guard = &settings.advanced.process_guard;
        let cross_session = settings.general.allow_cross_session_process_control;
        let plan = ProcessPriorityManager::plan(
            &settings.process_priority,
            guard,
            true,
            cross_session,
            None,
            &mut observations,
        )
        .scheduled(schedule.process_priority.active);
        let mut log = ActionLog::default();
        let mut results = Default::default();
        let controller = fixture.controller();
        let efficiency = self.efficiency.update_with_process_priority(
            controller,
            &settings.efficiency_mode,
            guard,
            true,
            cross_session,
            None,
            &mut observations,
            &mut log,
            Some(ProcessPriorityHandoff {
                manager: &self.priority,
                plan: &plan,
                results: &mut results,
            }),
        );
        let replacements = results.completed.len();
        let priority = self.priority.apply_plan(
            controller,
            plan,
            guard,
            cross_session,
            &mut log,
            &mut results,
        );
        let efficiency = self.efficiency.finish_deferred_releases(
            controller,
            efficiency,
            results.release,
            &mut log,
        );
        (efficiency, priority, replacements)
    }
}

#[test]
fn scheduled_withdrawal_during_recovery_keeps_the_siblings_claim_and_retry_order() {
    for helper_exited in [true, false] {
        let mut fixture = BlockedHandoffFixture::new();
        let mut managers = Managers::default();
        let (efficiency, priority) = managers.pass(&mut fixture, false, false);
        assert_eq!(efficiency.throttled_processes, 2);
        assert_eq!(priority.efficiency_mode_shadowed_processes, 2);

        fixture.block();
        let (efficiency, priority) = managers.pass(&mut fixture, true, true);
        assert_eq!(efficiency.failed_processes, 4);
        assert_eq!(priority.failed_processes, 1);
        assert_eq!(priority.adjusted_processes, 0);
        assert!(priority.auto_excluded_processes.is_empty());
        let due = fixture.assert_pending();
        let early = due - Duration::from_millis(1);
        if helper_exited {
            fixture.confirm_helper_exit();
            fixture.controller().retry_priority_after_helper_exit(early);
            assert_eq!(fixture.assert_pending(), due);
            fixture.controller().retry_priority_after_helper_exit(due);
            fixture.assert_only_unclaimed_priority_restored();
            continue;
        }

        // Simulate a working journal on the next eligible pass. Real helper exit
        // never resumes automatic writes in the blocked worker.
        fixture.resume_journal();
        fixture.controller().retry_pending_releases(early);
        assert_eq!(fixture.assert_pending(), due);
        let (efficiency, priority) = managers.pass(&mut fixture, true, false);
        assert_eq!(priority.adjusted_processes, 1);
        assert_eq!(priority.failed_processes, 0);
        let controller = fixture.controller();
        let retry = controller
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert_eq!(retry.restored_processes, 2);
        assert!(retry.failures.is_empty());
        let status = managers
            .efficiency
            .with_release_status(controller, efficiency);
        assert_eq!(status.failed_processes, 0);
        assert_eq!(status.throttled_processes, 0);
        fixture.assert_resumed();
    }
}

#[test]
fn denied_first_handoff_cannot_revive_a_siblings_obsolete_priority() {
    for (first, sibling) in [(7, 8), (8, 7)] {
        same_path_handoff(first, sibling, true);
    }
}

#[test]
fn authorized_siblings_apply_the_new_priority_without_an_intermediate_write() {
    for (first, sibling) in [(7, 8), (8, 7)] {
        same_path_handoff(first, sibling, false);
    }
}

#[test]
fn an_unchanged_sibling_survives_denial_and_a_changed_sibling_survives_uncertainty() {
    for (failure, requested, expected) in [
        (
            HandoffFailure::OpenDenied,
            ProcessPrioritySetting::BelowNormal,
            PriorityClassValue::BelowNormal,
        ),
        (
            HandoffFailure::IdentityUnavailable,
            ProcessPrioritySetting::AboveNormal,
            PriorityClassValue::AboveNormal,
        ),
    ] {
        let mut fixture = BlockedHandoffFixture::new();
        let mut managers = Managers::default();
        let mut settings = Managers::settings();
        let rows = || vec![Managers::process(7, 1), Managers::process(8, 2)];
        managers.run_pass(&mut fixture, &settings, rows(), false);
        fixture.shadowed_siblings(None);
        fixture.fail_handoff(failure, false);
        settings.efficiency_mode.enabled = false;
        settings.process_priority.background_priority = requested;
        let (efficiency, priority, _) = managers.run_pass(&mut fixture, &settings, rows(), false);
        assert_eq!(efficiency.failed_processes, 1);
        assert_eq!(priority.adjusted_processes, 1);
        assert_eq!(
            priority.skipped_processes,
            if failure == HandoffFailure::OpenDenied {
                2
            } else {
                0
            }
        );
        assert!(priority.auto_excluded_processes.is_empty());
        fixture.assert_only_sibling_changed(expected);
    }
}

fn same_path_handoff(first: u32, sibling: u32, deny_first: bool) {
    let mut fixture = BlockedHandoffFixture::new();
    let mut managers = Managers::default();
    let mut settings = Managers::settings();
    let mut pass = |fixture: &mut BlockedHandoffFixture, settings: &Settings| {
        let rows = [first, sibling].map(|id| Managers::process(id, u64::from(id - 6)));
        managers.run_pass(fixture, settings, rows.into(), false)
    };
    let (efficiency, priority, _) = pass(&mut fixture, &settings);
    assert_eq!(efficiency.throttled_processes, 2);
    assert_eq!(priority.efficiency_mode_shadowed_processes, 2);
    fixture.shadowed_siblings(deny_first.then_some(first));
    settings.efficiency_mode.enabled = false;
    settings.general.allow_cross_session_process_control = false;
    settings.process_priority.background_priority = ProcessPrioritySetting::AboveNormal;
    let (efficiency, mut priority, _) = pass(&mut fixture, &settings);
    if deny_first {
        let due = fixture.sibling_pending(first, sibling);
        assert_eq!(efficiency.failed_processes, 1);
        assert_eq!(efficiency.throttled_processes, 1);
        assert_eq!(priority.adjusted_processes, 0);
        assert_eq!(priority.skipped_processes, 2);
        assert_eq!(priority.failed_processes, 0);
        assert!(priority.auto_excluded_processes.is_empty());
        fixture
            .controller()
            .retry_pending_releases(due - Duration::from_millis(1));
        assert_eq!(fixture.sibling_pending(first, sibling), due);
        let retry = fixture
            .controller()
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert_eq!(retry.restored_processes, 1);
        assert!(retry.failures.is_empty());
        fixture.siblings_restored(first, sibling);

        // A release retry does not clear ordinary path suppression.
        let (_, suppressed, _) = pass(&mut fixture, &settings);
        assert_eq!(suppressed.skipped_processes, 2);
        assert_eq!(suppressed.adjusted_processes, 0);
        assert!(suppressed.auto_excluded_processes.is_empty());
        fixture.assert_siblings_at_baseline();
        settings.process_priority.enabled = false;
        pass(&mut fixture, &settings);
        settings.process_priority.enabled = true;
        priority = pass(&mut fixture, &settings).1;
    }
    assert_eq!(priority.failed_processes, 0);
    assert_eq!(priority.adjusted_processes, 2);
    fixture.assert_authorized_siblings(first, sibling);

    settings.process_priority.enabled = false;
    let (efficiency, priority, _) = pass(&mut fixture, &settings);
    assert!(!efficiency.enabled && !priority.enabled);
    assert_eq!(efficiency.failed_processes + priority.failed_processes, 0);
    fixture.assert_siblings_at_baseline();
}

#[test]
fn disabling_efficiency_mode_hands_off_directly_to_the_changed_priority() {
    disable_with_changed_priority(None, false);
}

#[test]
fn unverified_handoff_retry_never_replays_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::IdentityUnavailable), false);
}

#[test]
fn denied_handoff_retry_never_replays_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::OpenDenied), false);
}

#[test]
fn failed_initial_priority_read_never_replays_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::PriorityRead), false);
}

#[test]
fn failed_priority_recheck_after_begin_never_replays_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::PriorityRecheck), false);
}

#[test]
fn rejected_setter_retries_restoration_without_replaying_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::SetterRejected), false);
}

#[test]
fn priority_drift_after_begin_survives_the_release_deadline() {
    disable_with_changed_priority(Some(HandoffFailure::ExternalDrift), false);
}

#[test]
fn compensated_handoff_retries_restoration_without_replaying_the_shadowed_priority() {
    disable_with_changed_priority(Some(HandoffFailure::Compensated), false);
}

#[test]
fn failed_preservation_release_never_replays_the_shadowed_priority() {
    for failure in [
        HandoffFailure::IdentityUnavailable,
        HandoffFailure::OpenDenied,
        HandoffFailure::PriorityRead,
        HandoffFailure::PriorityRecheck,
    ] {
        disable_with_changed_priority(Some(failure), true);
    }
}

fn disable_with_changed_priority(failure: Option<HandoffFailure>, preserve: bool) {
    let mut fixture = BlockedHandoffFixture::new();
    let mut managers = Managers::default();
    let mut pass = |fixture: &mut BlockedHandoffFixture, settings: &Settings| {
        managers.run_pass(fixture, settings, vec![Managers::process(7, 1)], false)
    };
    let mut settings = Managers::settings();
    let (efficiency, priority, replacements) = pass(&mut fixture, &settings);
    assert_eq!(efficiency.throttled_processes, 1);
    assert_eq!(priority.efficiency_mode_shadowed_processes, 1);
    assert_eq!(replacements, 0);
    fixture.assert_shadowed();

    settings.efficiency_mode.enabled = false;
    settings.general.allow_cross_session_process_control = false;
    settings.process_priority.background_priority = ProcessPrioritySetting::AboveNormal;
    settings.process_priority.preserve_background_priority = preserve;
    if let Some(failure) = failure {
        fixture.fail_handoff(failure, preserve);
        let (efficiency, priority, replacements) = pass(&mut fixture, &settings);
        assert!(!efficiency.enabled);
        assert_eq!(efficiency.failed_processes, 1);
        let denied = failure == HandoffFailure::OpenDenied;
        assert_eq!(priority.failed_processes, usize::from(!denied));
        assert_eq!(priority.skipped_processes, usize::from(denied));
        assert_eq!(priority.adjusted_processes, 0);
        assert!(priority.auto_excluded_processes.is_empty());
        assert_eq!(replacements, 1);

        // The release timer can fire before another ordinary policy pass.
        let due = fixture.assert_handoff_pending(failure, preserve);
        fixture
            .controller()
            .retry_pending_releases(due - Duration::from_millis(1));
        assert_eq!(fixture.assert_handoff_pending(failure, preserve), due);
        let retry = fixture
            .controller()
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert!(retry.failures.is_empty());
        fixture.assert_handoff_released(failure, preserve);
        assert_eq!(
            retry.restored_processes,
            usize::from(failure != HandoffFailure::ExternalDrift)
        );

        if denied {
            // An ordinary access denial suppresses this path until the policy resets.
            // The release retry cannot grant permission to apply either priority.
            let (_, priority, replacements) = pass(&mut fixture, &settings);
            assert_eq!(priority.skipped_processes, 1);
            assert_eq!(priority.adjusted_processes, 0);
            assert!(priority.auto_excluded_processes.is_empty());
            assert_eq!(replacements, 0);
            settings.process_priority.enabled = false;
            pass(&mut fixture, &settings);
            settings.process_priority.enabled = true;
        }
    }
    if preserve {
        let (_, priority, replacements) = pass(&mut fixture, &settings);
        assert_eq!(priority.skipped_processes, 1);
        assert_eq!(priority.failed_processes, 0);
        assert_eq!(priority.adjusted_processes, 0);
        assert_eq!(replacements, 0);
        fixture.assert_baseline_preserved();
        settings.process_priority.preserve_background_priority = false;
    }
    let (efficiency, priority, replacements) = pass(&mut fixture, &settings);
    assert!(!efficiency.enabled);
    assert_eq!(efficiency.throttled_processes, 0);
    assert_eq!(efficiency.failed_processes, 0);
    assert_eq!(priority.adjusted_processes, 1);
    assert_eq!(priority.efficiency_mode_shadowed_processes, 0);
    assert_eq!(priority.failed_processes, 0);
    assert!(priority.auto_excluded_processes.is_empty());
    fixture.assert_handed_off(failure);
    assert_eq!(replacements, usize::from(failure.is_none()));

    settings.process_priority.enabled = false;
    let (efficiency, priority, replacements) = pass(&mut fixture, &settings);
    assert!(!efficiency.enabled && !priority.enabled);
    assert_eq!(priority.failed_processes, 0);
    assert_eq!(replacements, 0);
    fixture.assert_restored(failure);
}
