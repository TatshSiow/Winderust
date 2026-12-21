//! Feed ordinary policy outcomes directly to the controller on an isolated platform.
use std::time::{Duration, Instant};

use crate::{
    config::{
        ByCpuLoadRule, ByCpuLoadSettings, ByCpuLoadStability, ByFocusRule, ByRunningAppRule,
        CpuLoadPercent, CpuUsageComparison, ExecutableSelector, Settings,
    },
    control::power_plan::PowerPlanFixture,
    features::power_plan_control::{ByCpuLoadDecision, ByCpuLoadScheduler},
    power::decision::{ByCpuLoadMatch, DecisionOutcome, DecisionState},
    rules::{decide, ByRunningAppDecision, DecisionInput},
    runtime::observations::activity::ActivityState,
};

fn configured() -> Settings {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.restore_previous_power_plan = false;
    settings.by_focus.enabled = true;
    settings.by_focus.rules = vec![ByFocusRule {
        enabled: true,
        name: "Focus".into(),
        selector: ExecutableSelector::ExactName {
            executable_name: "focused.exe".into(),
        },
        power_plan_guid: Some("managed".into()),
    }];
    settings.by_running_app.enabled = true;
    settings.by_running_app.rules = vec![ByRunningAppRule {
        enabled: true,
        name: "Running".into(),
        selector: ExecutableSelector::ExactName {
            executable_name: "worker.exe".into(),
        },
        power_plan_guid: Some("managed".into()),
    }];
    settings.by_cpu_load = cpu_load_settings();
    settings
}

fn known() -> DecisionInput {
    DecisionInput {
        activity_state: ActivityState::Active,
        foreground_executable_path: Some(r"C:\Apps\other.exe".into()),
        foreground_process_id: Some(20),
        by_running_app_known: true,
        cpu_load_known: true,
        plugged_in: Some(false),
        by_running_app: None,
        by_time: None,
        by_cpu_load: None,
    }
}

fn focused() -> DecisionInput {
    DecisionInput {
        foreground_executable_path: Some(r"C:\Apps\focused.exe".into()),
        foreground_process_id: Some(10),
        ..known()
    }
}

fn running() -> DecisionInput {
    DecisionInput {
        by_running_app: Some(ByRunningAppDecision {
            rule_index: 0,
            rule_name: "Running".into(),
            process_name: "worker.exe".into(),
            power_plan_guid: "managed".into(),
        }),
        ..known()
    }
}

fn cpu_load_decision(settings: &Settings, candidate: &ByCpuLoadDecision) -> DecisionOutcome {
    decide(
        settings,
        DecisionInput {
            by_cpu_load: Some(candidate.clone()),
            ..known()
        },
    )
}

fn writes(fixture: &PowerPlanFixture) -> Vec<String> {
    fixture
        .take_events()
        .into_iter()
        .filter_map(|event| event.strip_prefix("apply:").map(str::to_owned))
        .collect()
}

#[test]
fn failed_restoration_retries_even_at_the_forward_switch_failure_limit() {
    let mut settings = configured();
    settings.general.restore_previous_power_plan = true;
    settings.advanced.execution_failure_suppression_threshold = 1;
    let mut fixture = PowerPlanFixture::new("original");
    let now = Instant::now();
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), now)
        .unwrap());
    fixture.fail_begin(true);
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, known()), now)
        .is_err());
    assert!(fixture.controller().status().apply_failed);
    assert!(fixture.controller().has_temporary_plan());
    fixture.fail_begin(false);
    let due = now + PowerPlanFixture::RETRY_INTERVAL;
    assert!(!fixture
        .controller()
        .reconcile_ordinary(decide(&settings, known()), due - Duration::from_millis(1))
        .unwrap());
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, known()), due)
        .unwrap());
    assert!(!fixture.controller().has_temporary_plan());
    assert!(!fixture.controller().status().apply_failed);
    assert_eq!(fixture.active(), "original");
    assert_eq!(writes(&fixture), ["managed", "original"]);
}

#[test]
fn ordinary_switch_suppression_uses_the_effective_limit_and_preserves_retry_timing() {
    let mut settings = configured();
    settings.advanced.execution_failure_suppression_threshold = 0;
    let mut fixture = PowerPlanFixture::new("original");
    let now = Instant::now();
    fixture.fail_begin(true);
    let first = decide(&settings, running());
    assert_eq!(first.switch_failure_limit, 1);
    assert!(fixture.controller().reconcile_ordinary(first, now).is_err());
    fixture.fail_begin(false);
    let due = now + PowerPlanFixture::RETRY_INTERVAL;
    assert!(fixture.controller().status().apply_failed);
    settings.advanced.execution_failure_suppression_threshold = 2;
    assert!(!fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), due - Duration::from_millis(1))
        .unwrap());
    settings.advanced.execution_failure_suppression_threshold = 1;
    assert!(!fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), due)
        .unwrap());
    fixture.controller().clear_failures();
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), due)
        .unwrap());
    assert!(!fixture.controller().status().apply_failed);
    assert_eq!(writes(&fixture), ["managed"]);
}

#[test]
fn running_app_outage_holds_the_plan_until_shutdown_restores_once() {
    let mut settings = configured();
    settings.general.restore_previous_power_plan = true;
    let mut fixture = PowerPlanFixture::new("original");
    let start = Instant::now();
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), start)
        .unwrap());
    for seconds in [1, 3, 7, 15, 30, 45] {
        let missing = DecisionInput {
            by_running_app_known: false,
            ..known()
        };
        let controller = fixture.controller();
        assert!(!controller
            .reconcile_ordinary(
                decide(&settings, missing),
                start + Duration::from_secs(seconds)
            )
            .unwrap());
        assert_eq!(
            controller.status().decision_state,
            Some(DecisionState::WaitingForObservation)
        );
        assert!(controller.has_temporary_plan());
        assert_eq!(fixture.active(), "managed");
        assert!(!fixture.journal_empty());
    }
    for _ in 0..2 {
        fixture
            .controller()
            .shutdown(start + Duration::from_secs(46))
            .unwrap();
        assert!(!fixture.controller().has_temporary_plan());
        assert_eq!(fixture.active(), "original");
    }
    // The helper journals the verified return as a second transition.
    let mut transitions = fixture.take_events();
    transitions.retain(|event| event != "query");
    assert_eq!(
        transitions,
        [
            "begin:original->managed",
            "apply:managed",
            "commit",
            "begin:managed->original",
            "apply:original",
            "commit"
        ]
    );
}

#[test]
fn pending_focus_handoff_waits_for_a_confirmed_pid_change_then_restores_once() {
    let mut settings = configured();
    settings.general.restore_previous_power_plan = true;
    settings.by_focus.rules[0].power_plan_guid = Some("focus-plan".into());
    let now = Instant::now();
    let mut fixture = PowerPlanFixture::new("original");
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, running()), now)
        .unwrap());
    fixture.fail_commit(true);
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, focused()), now)
        .is_err());
    fixture.fail_commit(false);

    // Readback confirms the pending Focus ownership before the missing path is interpreted.
    for pid in [None, Some(10), Some(20)] {
        let input = DecisionInput {
            foreground_executable_path: None,
            foreground_process_id: pid,
            ..running()
        };
        let changed = pid == Some(20);
        let controller = fixture.controller();
        assert_eq!(
            controller
                .reconcile_ordinary(decide(&settings, input), now)
                .unwrap(),
            changed
        );
        assert_eq!(controller.has_focus_plan(), !changed);
        assert_eq!(
            controller.temporary_release_retry_delay().is_some(),
            !changed
        );
    }
    assert!(fixture
        .controller()
        .reconcile_ordinary(decide(&settings, known()), now)
        .unwrap());
    assert!(!fixture.controller().has_temporary_plan());
    assert_eq!(fixture.active(), "original");
    assert_eq!(
        writes(&fixture),
        ["managed", "focus-plan", "managed", "original"]
    );
}

#[test]
fn same_guid_transfer_holds_for_missing_sources_until_yield_disable_or_ac_pause() {
    for stop in [
        DecisionState::ByActivityActive,
        DecisionState::Disabled,
        DecisionState::PausedWhilePluggedIn,
    ] {
        let mut settings = configured();
        settings.general.restore_previous_power_plan = true;
        settings.by_activity.enabled = true;
        settings.by_activity.switch_to_performance_on_resume = false;
        settings.by_activity.power_plans.power_save_guid = Some("idle".into());
        let now = Instant::now();
        let mut fixture = PowerPlanFixture::new("original");
        let controller = fixture.controller();
        let focus = DecisionInput {
            by_running_app_known: false,
            cpu_load_known: false,
            activity_state: ActivityState::Unknown,
            ..focused()
        };
        assert!(controller
            .reconcile_ordinary(decide(&settings, focus), now)
            .unwrap());
        assert!(controller.has_focus_plan());
        let app = DecisionInput {
            cpu_load_known: false,
            activity_state: ActivityState::Unknown,
            ..running()
        };
        assert!(!controller
            .reconcile_ordinary(decide(&settings, app), now)
            .unwrap());
        assert!(controller.has_temporary_plan());
        assert!(!controller.has_focus_plan());
        assert_eq!(
            controller.status().decision_state,
            Some(DecisionState::ByRunningApp)
        );
        for (app_known, cpu_known, activity_state) in [
            (false, true, ActivityState::Idle),
            (true, false, ActivityState::Idle),
            (true, true, ActivityState::Unknown),
        ] {
            let missing = DecisionInput {
                by_running_app_known: app_known,
                cpu_load_known: cpu_known,
                activity_state,
                ..known()
            };
            assert!(!controller
                .reconcile_ordinary(decide(&settings, missing), now)
                .unwrap());
            assert_eq!(
                controller.status().decision_state,
                Some(DecisionState::WaitingForObservation)
            );
            assert_eq!(controller.current_guid(), Some("managed"));
        }
        let mut release = known();
        if stop != DecisionState::ByActivityActive {
            settings.general.enabled = stop != DecisionState::Disabled;
            settings.general.pause_power_plan_switching_while_plugged_in = true;
            release.plugged_in = Some(true);
            release.by_running_app_known = false;
            release.cpu_load_known = false;
            release.activity_state = ActivityState::Unknown;
        }
        let outcome = decide(&settings, release);
        assert_eq!(outcome.state, stop);
        assert!(controller.reconcile_ordinary(outcome, now).unwrap());
        assert!(!controller.has_temporary_plan());
        assert_eq!(fixture.active(), "original");
        assert_eq!(writes(&fixture), ["managed", "original"]);
    }
}

fn cpu_load_settings() -> ByCpuLoadSettings {
    ByCpuLoadSettings {
        enabled: true,
        rules: vec![ByCpuLoadRule {
            comparison: CpuUsageComparison::AtOrAbove,
            threshold_percent: CpuLoadPercent::new(75).unwrap(),
            duration_seconds: 0,
            stability: Some(ByCpuLoadStability {
                exit_threshold_percent: CpuLoadPercent::new(65).unwrap(),
                exit_upper_threshold_percent: None,
                minimum_hold_seconds: 30,
            }),
            power_plan_guid: Some("managed".into()),
            ..ByCpuLoadRule::default()
        }],
    }
}

#[test]
fn already_effective_cpu_plan_begins_hold_after_confirmation() {
    let start = Instant::now();
    let settings = configured();
    let cpu = &settings.by_cpu_load;
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut fixture = PowerPlanFixture::new("MANAGED");
    let candidate = scheduler
        .current_decision_at(cpu, Some(80.0), start)
        .unwrap();
    let confirmed_at = start + Duration::from_secs(20);

    assert!(!fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &candidate), confirmed_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        fixture.controller().current_guid(),
        confirmed_at,
    );

    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(49))
        .is_some());
    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(50))
        .is_none());
    assert!(writes(&fixture).is_empty());
}

#[test]
fn late_external_plan_read_cancels_cpu_load_retention() {
    for (usage, selection) in [
        (20.0, ByCpuLoadMatch::MinimumHold),
        (70.0, ByCpuLoadMatch::ReleaseThreshold),
    ] {
        for restore_previous_plan in [true, false] {
            let start = Instant::now();
            let mut settings = configured();
            settings.general.restore_previous_power_plan = restore_previous_plan;
            let cpu = &settings.by_cpu_load;
            let mut scheduler = ByCpuLoadScheduler::default();
            let mut fixture = PowerPlanFixture::new("managed");
            let primary = scheduler
                .current_decision_at(cpu, Some(80.0), start)
                .unwrap();
            let request = cpu_load_decision(&settings, &primary);
            assert!(!fixture
                .controller()
                .reconcile_ordinary(request, start)
                .unwrap());
            scheduler.confirm_applied_rule(
                Some(primary.rule_index),
                fixture.controller().current_guid(),
                start,
            );

            fixture.external_selection("external");
            let (evaluated_at, applied_at) = if restore_previous_plan {
                let now = start + Duration::from_secs(1);
                (now, now)
            } else {
                let deadline = start + PowerPlanFixture::REFRESH_INTERVAL;
                (deadline - Duration::from_millis(1), deadline)
            };
            fixture
                .controller()
                .refresh_active_plan_for_status(evaluated_at, false)
                .unwrap();
            scheduler.observe_active_plan(fixture.controller().current_guid());
            let retained = scheduler
                .current_decision_at(cpu, Some(usage), evaluated_at)
                .unwrap();
            assert_eq!(retained.selection, selection);
            let request = cpu_load_decision(&settings, &retained);
            fixture.take_events();

            assert!(!fixture
                .controller()
                .reconcile_ordinary(request, applied_at)
                .unwrap());
            assert_eq!(fixture.controller().current_guid(), Some("external"));
            assert_eq!(fixture.controller().cpu_load_rule_index(), None);
            assert_eq!(fixture.controller().status().cpu_load_match, None);
            assert_eq!(fixture.take_events(), ["query"]);
        }
    }
}

#[test]
fn failed_and_delayed_cpu_plan_switches_do_not_begin_a_hold() {
    let start = Instant::now();
    let settings = configured();
    let cpu = &settings.by_cpu_load;
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut fixture = PowerPlanFixture::new("original");
    fixture.fail_begin(true);
    let candidate = scheduler
        .current_decision_at(cpu, Some(80.0), start)
        .unwrap();

    assert!(fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &candidate), start)
        .is_err());
    scheduler.confirm_applied_rule(None, None, start);
    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(1))
        .is_none());

    fixture.fail_begin(false);
    let retry_at = start + Duration::from_secs(2);
    let candidate = scheduler
        .current_decision_at(cpu, Some(80.0), retry_at)
        .unwrap();
    assert!(!fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &candidate), retry_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        fixture.controller().current_guid(),
        retry_at,
    );
    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(3))
        .is_none());

    let applied_at = start + PowerPlanFixture::RETRY_INTERVAL;
    let candidate = scheduler
        .current_decision_at(cpu, Some(80.0), applied_at)
        .unwrap();
    assert!(fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &candidate), applied_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        fixture.controller().current_guid(),
        applied_at,
    );
    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), applied_at + Duration::from_secs(1))
        .is_some());
}

#[test]
fn higher_priority_same_plan_handoff_restarts_cpu_rule_hold() {
    for state in [DecisionState::ByFocus, DecisionState::ByRunningApp] {
        let start = Instant::now();
        let settings = configured();
        let cpu = &settings.by_cpu_load;
        let mut scheduler = ByCpuLoadScheduler::default();
        let mut fixture = PowerPlanFixture::new("original");
        let candidate = scheduler
            .current_decision_at(cpu, Some(80.0), start)
            .unwrap();
        fixture
            .controller()
            .reconcile_ordinary(cpu_load_decision(&settings, &candidate), start)
            .unwrap();
        scheduler.confirm_applied_rule(Some(0), fixture.controller().current_guid(), start);

        let preempted_at = start + Duration::from_secs(1);
        let higher_priority = decide(
            &settings,
            if state == DecisionState::ByFocus {
                focused()
            } else {
                running()
            },
        );
        assert_eq!(higher_priority.state, state);
        assert!(!fixture
            .controller()
            .reconcile_ordinary(higher_priority, preempted_at)
            .unwrap());
        scheduler.confirm_applied_rule(None, fixture.controller().current_guid(), preempted_at);
        assert!(scheduler
            .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(2))
            .is_none());

        let resumed_at = start + Duration::from_secs(20);
        let candidate = scheduler
            .current_decision_at(cpu, Some(80.0), resumed_at)
            .unwrap();
        assert!(!fixture
            .controller()
            .reconcile_ordinary(cpu_load_decision(&settings, &candidate), resumed_at)
            .unwrap());
        scheduler.confirm_applied_rule(
            Some(candidate.rule_index),
            fixture.controller().current_guid(),
            resumed_at,
        );
        assert!(scheduler
            .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(49))
            .is_some());
        assert!(scheduler
            .current_decision_at(cpu, Some(20.0), start + Duration::from_secs(50))
            .is_none());
    }
}

#[test]
fn observing_external_plan_releases_cpu_hold_before_proposing_a_plan() {
    let start = Instant::now();
    let settings = configured();
    let cpu = &settings.by_cpu_load;
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut fixture = PowerPlanFixture::new("original");
    let candidate = scheduler
        .current_decision_at(cpu, Some(80.0), start)
        .unwrap();
    fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &candidate), start)
        .unwrap();
    assert_eq!(
        fixture.controller().status().cpu_load_match,
        Some(ByCpuLoadMatch::Condition)
    );
    scheduler.confirm_applied_rule(Some(0), fixture.controller().current_guid(), start);
    let retained_at = start + Duration::from_secs(1);
    let retained = scheduler
        .current_decision_at(cpu, Some(70.0), retained_at)
        .unwrap();
    fixture
        .controller()
        .reconcile_ordinary(cpu_load_decision(&settings, &retained), retained_at)
        .unwrap();
    assert_eq!(
        fixture.controller().status().cpu_load_match,
        Some(ByCpuLoadMatch::ReleaseThreshold)
    );
    fixture.external_selection("external");
    let observed_at = start + PowerPlanFixture::REFRESH_INTERVAL;

    fixture
        .controller()
        .refresh_active_plan_for_status(observed_at, false)
        .unwrap();
    assert_eq!(fixture.controller().status().cpu_load_match, None);
    scheduler.observe_active_plan(fixture.controller().current_guid());
    assert!(scheduler
        .current_decision_at(cpu, Some(20.0), observed_at)
        .is_none());
    assert!(!fixture
        .controller()
        .reconcile_ordinary(decide(&settings, known()), observed_at)
        .unwrap());
    assert_eq!(fixture.active(), "external");
    assert!(fixture.journal_empty());
}
