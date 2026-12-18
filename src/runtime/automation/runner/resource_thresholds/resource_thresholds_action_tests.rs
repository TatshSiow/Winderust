use super::*;
use crate::{
    control::process_restart::{RestartOutcome, RestartResult},
    process_values::{ForegroundProcess, ProcessActionTarget},
};

#[test]
fn skipped_termination_reports_only_a_successful_restart_of_the_same_instances() {
    let target = |id| ProcessActionTarget {
        id,
        name: "app.exe".into(),
        executable_path: r"C:\Apps\app.exe".into(),
        creation_time: u64::from(id),
        session_id: Some(1),
        is_service_account: Some(false),
    };
    let targets = [target(1), target(2)];
    let now = Instant::now();
    for result in [
        Ok(RestartOutcome::Relaunched),
        Err("Replacement could not start.".to_owned()),
    ] {
        let mut cycle = ActionCycle::default();
        assert_eq!(cycle.skipped_termination_reason(&targets), None);
        let expected = if result.is_ok() {
            TerminationSkip::Restarted
        } else {
            TerminationSkip::Handled
        };
        let _ = restart_once(
            &mut cycle,
            &targets,
            &mut Vec::new(),
            now,
            || Ok(false),
            || RestartResult {
                termination_handled: vec![(1, 1), (2, 2)],
                result,
            },
        );
        assert_eq!(cycle.skipped_termination_reason(&targets), Some(expected));
        assert_eq!(
            cycle.skipped_termination_reason(&[target(2), target(1)]),
            Some(expected)
        );
        let mut replacement = target(1);
        replacement.creation_time += 1;
        assert_eq!(cycle.skipped_termination_reason(&[replacement]), None);
    }
    let mut cycle = ActionCycle::default();
    let _ = restart_once(
        &mut cycle,
        &[target(3)],
        &mut Vec::new(),
        now,
        || Ok(false),
        || RestartResult {
            termination_handled: vec![(3, 3)],
            result: Ok(RestartOutcome::Relaunched),
        },
    );
    cycle.note_termination(1, 1);
    assert_eq!(cycle.skipped_termination_reason(&targets), None);
    cycle.note_termination(2, 2);
    assert_eq!(
        cycle.skipped_termination_reason(&targets),
        Some(TerminationSkip::Handled)
    );
    assert_eq!(cycle.skipped_termination_reason(&[]), None);
}

#[test]
fn restarts_share_an_attempt_across_monitors_and_cool_down_across_replacements() {
    for result in [
        Ok(RestartOutcome::Relaunched),
        Err("Stopped one process; another was denied.".to_owned()),
    ] {
        let mut cycle = ActionCycle::default();
        let target = |id| ProcessActionTarget {
            id,
            name: "app.exe".into(),
            executable_path: r"C:\Apps\app.exe".into(),
            creation_time: u64::from(id),
            session_id: Some(1),
            is_service_account: Some(false),
        };
        let targets = [target(1), target(2)];
        let start = Instant::now();
        let mut cooldowns = Vec::new();
        let mut launches = 0;
        for (batch, success) in [
            (targets.to_vec(), ResourceThresholdsRestartOutcome::Applied),
            (
                targets.into_iter().rev().collect(),
                ResourceThresholdsRestartOutcome::AlreadyRestarted,
            ),
        ] {
            assert_eq!(
                restart_once(
                    &mut cycle,
                    &batch,
                    &mut cooldowns,
                    start,
                    || Ok(false),
                    || {
                        launches += 1;
                        RestartResult {
                            termination_handled: vec![(1, 1)],
                            result: result.clone(),
                        }
                    },
                ),
                result.clone().map(|_| success)
            );
        }
        assert_eq!(launches, 1);
        assert!(cycle
            .remaining(&[target(1), target(2)])
            .map(|t| t.id)
            .eq([2]));
        let mut replacement = target(3);
        replacement.executable_path = "c:/apps/APP.exe".into();
        let mut next_cycle = ActionCycle::default();
        let just_before_expiry = start + RESTART_COOLDOWN - Duration::from_millis(1);
        assert_eq!(
            restart_once(
                &mut next_cycle,
                std::slice::from_ref(&replacement),
                &mut cooldowns,
                just_before_expiry,
                || panic!("Cooldown must not query App Suspension"),
                || panic!("Cooldown must not attempt a restart"),
            ),
            Ok(ResourceThresholdsRestartOutcome::CoolingDown)
        );
        assert_eq!(
            next_cycle.skipped_termination_reason(std::slice::from_ref(&replacement)),
            None
        );

        let mut independent = target(4);
        independent.executable_path = r"C:\Other\app.exe".into();
        assert_eq!(
            restart_once(
                &mut next_cycle,
                &[independent],
                &mut cooldowns,
                just_before_expiry,
                || Ok(false),
                || RestartResult {
                    termination_handled: Vec::new(),
                    result: Ok(RestartOutcome::Relaunched),
                },
            ),
            Ok(ResourceThresholdsRestartOutcome::Applied)
        );
        assert_eq!(
            restart_once(
                &mut ActionCycle::default(),
                &[replacement],
                &mut cooldowns,
                start + RESTART_COOLDOWN,
                || Ok(false),
                || RestartResult {
                    termination_handled: vec![(3, 3)],
                    result: Ok(RestartOutcome::Relaunched)
                },
            ),
            Ok(ResourceThresholdsRestartOutcome::Applied)
        );
    }
}

#[test]
fn blocked_or_cancelled_restarts_leave_cooldown_and_termination_untouched() {
    let targets = [ProcessActionTarget {
        id: 1,
        name: "app.exe".into(),
        executable_path: r"C:\Apps\app.exe".into(),
        creation_time: 1,
        session_id: Some(1),
        is_service_account: Some(false),
    }];
    let now = Instant::now();
    let mut cooldowns = Vec::new();
    for (blocked, expected) in [
        (
            Ok(true),
            Ok(ResourceThresholdsRestartOutcome::BlockedByAppSuspension),
        ),
        (
            Err("Job membership unavailable".to_owned()),
            Err("Job membership unavailable".to_owned()),
        ),
    ] {
        let mut cycle = ActionCycle::default();
        let outcome = restart_once(
            &mut cycle,
            &targets,
            &mut cooldowns,
            now,
            || blocked,
            || panic!("Blocked restart must not pause Keep Running or stop the app"),
        );
        assert_eq!(outcome, expected);
        assert!(cooldowns.is_empty());
        assert_eq!(cycle.skipped_termination_reason(&targets), None);
    }
    let mut cycle = ActionCycle::default();
    assert_eq!(
        restart_once(
            &mut cycle,
            &targets,
            &mut cooldowns,
            now,
            || Ok(false),
            || RestartResult {
                termination_handled: Vec::new(),
                result: Ok(RestartOutcome::Cancelled),
            }
        ),
        Ok(ResourceThresholdsRestartOutcome::Cancelled)
    );
    assert!(cooldowns.is_empty());
    assert_eq!(cycle.skipped_termination_reason(&targets), None);
}

#[test]
fn simultaneous_responses_keep_stable_order_with_trim_after_all_stops() {
    use crate::config::ResourceThresholdsAction::{Alert, Restart, Terminate, TrimMemory};
    let mut actions = [TrimMemory, Terminate, Restart, Alert, Terminate, Restart];
    actions.sort_by_key(|action| dispatch_order(*action));
    assert_eq!(
        actions,
        [Restart, Restart, Terminate, Alert, Terminate, TrimMemory]
    );
}

#[test]
fn trim_reservation_is_lazy_and_only_skips_stopped_generations() {
    use crate::config::{MemoryTrimSettings, ProcessExclusionRule};

    let target = |creation_time| ProcessActionTarget {
        id: 1,
        name: "app.exe".into(),
        executable_path: r"C:\Apps\app.exe".into(),
        creation_time,
        session_id: Some(1),
        is_service_account: Some(false),
    };
    let foreground = |path: &str| {
        Some(ForegroundProcess {
            id: 2,
            name: "app.exe".into(),
            executable_path: path.into(),
            is_critical: Some(false),
        })
    };
    let mut cycle = ActionCycle::default();
    cycle.note_termination(1, 10);
    let stopped = [target(10)];
    let replacement = [target(11)];
    let mut cooldowns = Vec::new();
    let mut settings = MemoryTrimSettings {
        exclusions: vec![ProcessExclusionRule {
            selector: r"C:\Apps\app.exe".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for (targets, skipped) in [
        (&stopped, TrimSkip::NoTargets),
        (&replacement, TrimSkip::Excluded),
    ] {
        assert_eq!(
            cycle
                .reserve_trim(
                    targets,
                    &settings,
                    &ExecutableObservations,
                    || panic!("Ineligible targets need no foreground lookup"),
                    &mut cooldowns,
                    || panic!("No cooldown before eligibility"),
                )
                .err(),
            Some(skipped)
        );
    }

    settings.exclusions.clear();
    for (focus, skipped) in [
        (None, TrimSkip::ForegroundUnknown),
        (foreground("app.exe"), TrimSkip::ForegroundUnknown),
        (foreground("c:/apps/APP.exe"), TrimSkip::Foreground),
    ] {
        assert_eq!(
            cycle
                .reserve_trim(
                    &replacement,
                    &settings,
                    &ExecutableObservations,
                    || focus,
                    &mut cooldowns,
                    || panic!("No cooldown before foreground verification"),
                )
                .err(),
            Some(skipped)
        );
    }
    assert!(cooldowns.is_empty());

    let start = Instant::now();
    let mut reserve = |now| {
        cycle
            .reserve_trim(
                &replacement,
                &settings,
                &ExecutableObservations,
                || foreground(r"C:\Other\app.exe"),
                &mut cooldowns,
                || now,
            )
            .map(|mut targets| targets.next().map(|target| target.creation_time))
    };
    assert_eq!(reserve(start), Ok(Some(11)));
    assert_eq!(
        reserve(start + TRIM_COOLDOWN - Duration::from_millis(1)),
        Err(TrimSkip::CoolingDown)
    );
    assert_eq!(reserve(start + TRIM_COOLDOWN), Ok(Some(11)));
    assert_eq!(cooldowns.len(), 1);
}
