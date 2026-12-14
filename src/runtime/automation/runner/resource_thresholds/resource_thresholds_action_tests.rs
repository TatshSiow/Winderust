use super::*;
use crate::{
    control::process_restart::{RestartOutcome, RestartResult},
    foreground::ProcessActionTarget,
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
        let mut cycle = ResourceThresholdsActionCycle::default();
        assert_eq!(cycle.skipped_termination_reason(&targets), None);
        let expected = if result.is_ok() {
            "resource_thresholds.already_restarted"
        } else {
            "resource_thresholds.termination_already_handled"
        };
        let _ = cycle.restart_once(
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
    let mut cycle = ResourceThresholdsActionCycle::default();
    let _ = cycle.restart_once(
        &[target(3)],
        &mut Vec::new(),
        now,
        || Ok(false),
        || RestartResult {
            termination_handled: vec![(3, 3)],
            result: Ok(RestartOutcome::Relaunched),
        },
    );
    cycle.termination_handled.insert((1, 1));
    assert_eq!(cycle.skipped_termination_reason(&targets), None);
    cycle.termination_handled.insert((2, 2));
    assert_eq!(
        cycle.skipped_termination_reason(&targets),
        Some("resource_thresholds.termination_already_handled")
    );
    assert_eq!(cycle.skipped_termination_reason(&[]), None);
}

#[test]
fn restarts_share_an_attempt_across_monitors_and_cool_down_across_replacements() {
    for result in [
        Ok(RestartOutcome::Relaunched),
        Err("Stopped one process; another was denied.".to_owned()),
    ] {
        let mut cycle = ResourceThresholdsActionCycle::default();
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
                cycle.restart_once(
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
        assert_eq!(cycle.termination_handled, BTreeSet::from([(1, 1)]));
        let mut replacement = target(3);
        replacement.executable_path = "c:/apps/APP.exe".into();
        let mut next_cycle = ResourceThresholdsActionCycle::default();
        let just_before_expiry =
            start + RESOURCE_THRESHOLDS_RESTART_COOLDOWN - Duration::from_millis(1);
        assert_eq!(
            next_cycle.restart_once(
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
            next_cycle.restart_once(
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
            ResourceThresholdsActionCycle::default().restart_once(
                &[replacement],
                &mut cooldowns,
                start + RESOURCE_THRESHOLDS_RESTART_COOLDOWN,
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
        let mut cycle = ResourceThresholdsActionCycle::default();
        let outcome = cycle.restart_once(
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
    let mut cycle = ResourceThresholdsActionCycle::default();
    assert_eq!(
        cycle.restart_once(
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
