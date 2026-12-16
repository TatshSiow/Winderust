//! Offline probe included in disposable snapshots by compare_power_plan.ps1.
//! Its only controller is backed by the snapshots' existing fake platform.
use super::*;
use crate::{
    config::{
        ByCpuLoadRule, ByFocusRule, ByRunningAppRule, ByTimeRule, ExecutableSelector, Settings,
        WeekdaySetting,
    },
    features::power_plan_control::{ByCpuLoadDecision, ByTimeDecision},
    rules::{decide, ByRunningAppDecision, DecisionInput},
};
use std::io::{BufWriter, Write};

// The runner supplies ActivityState, clock_wait and owner_hold from each revision.
include!("revision.rs");

fn settings(same: bool) -> Settings {
    let target = |name: &str| Some(if same { "current" } else { name }.to_owned());
    let mut s = Settings::default();
    s.general.pause_power_plan_switching_while_plugged_in = true;
    s.by_focus.enabled = true;
    s.by_focus.rules = vec![ByFocusRule {
        enabled: true,
        name: "Focus".into(),
        selector: ExecutableSelector::ExactPath {
            executable_path: r"C:\Apps\editor.exe".into(),
        },
        power_plan_guid: target("focus"),
    }];
    s.by_running_app.enabled = true;
    s.by_running_app.rules = vec![ByRunningAppRule {
        enabled: true,
        name: "Running".into(),
        selector: ExecutableSelector::ExactName {
            executable_name: "worker.exe".into(),
        },
        power_plan_guid: target("running"),
    }];
    s.by_cpu_load.enabled = true;
    s.by_cpu_load.rules = vec![ByCpuLoadRule {
        enabled: true,
        power_plan_guid: target("load"),
        else_enabled: true,
        else_power_plan_guid: target("else"),
        ..Default::default()
    }];
    s.by_activity.enabled = true;
    s.by_activity.power_plans.power_save_guid = target("idle");
    s.by_activity.power_plans.performance_guid = target("active");
    s.by_time.enabled = true;
    s.by_time.rules = vec![ByTimeRule {
        enabled: true,
        days: vec![WeekdaySetting::Mon],
        power_plan_guid: target("time"),
        ..Default::default()
    }];
    s
}

#[test]
fn compare_power_decisions() {
    assert_eq!(
        std::env::current_dir().unwrap(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    );
    let mut out = BufWriter::new(std::fs::File::create_new("decisions.tsv").unwrap());
    let owners = [
        None,
        Some(TemporaryOwner::Focus(None)),
        Some(TemporaryOwner::Focus(Some(10))),
        Some(TemporaryOwner::RunningApp),
        Some(TemporaryOwner::CpuLoad),
        Some(TemporaryOwner::ActivityIdle),
        Some(TemporaryOwner::ActivityActive),
        Some(TemporaryOwner::Time),
    ];
    let cpu_choices = [
        None,
        Some(ByCpuLoadMatch::Condition),
        Some(ByCpuLoadMatch::Else),
        Some(ByCpuLoadMatch::ReleaseThreshold),
        Some(ByCpuLoadMatch::MinimumHold),
    ];
    let now = Instant::now();
    for same in [false, true] {
        let mut s = settings(same);
        // Synthetic inputs include independent known/selected flags for Running
        // and CPU. Distinct sentinel indices (3, 2, 1) check propagation of
        // prequalified choices, independently of the upstream schedulers.
        for case in 0usize..3 * 4 * 10 * 5 * 3 * 3 * 2 * 3 {
            let mut index = case;
            let mut digit = |radix: usize| {
                let value = index % radix;
                index /= radix;
                value
            };
            let focus = digit(3);
            let app = digit(4);
            let cpu = digit(10);
            let activity = digit(5);
            let time = digit(3);
            let mode = digit(3);
            s.general.enabled = mode != 1;
            s.general.restore_previous_power_plan = digit(2) != 0;
            s.by_activity.switch_to_performance_on_resume = activity != 3;
            s.by_activity.input_detection.keyboard = activity != 4;
            s.by_activity.input_detection.mouse = false;
            s.by_activity.input_detection.controller = false;
            let pid = [None, Some(10), Some(20)][digit(3)];
            let input = DecisionInput {
                activity_state: match activity {
                    0 => ActivityState::Unknown,
                    1 => ActivityState::Idle,
                    _ => ActivityState::Active,
                },
                foreground_executable_path: match focus {
                    0 => None,
                    1 => Some("unmatched.exe".into()),
                    _ => Some(r"C:\Apps\editor.exe".into()),
                },
                foreground_process_id: pid,
                plugged_in: Some(mode == 2),
                by_running_app_known: app < 2,
                cpu_load_known: cpu < 5,
                by_running_app: (app % 2 == 1).then(|| ByRunningAppDecision {
                    rule_index: 3,
                    rule_name: "Running".into(),
                    process_name: "worker.exe".into(),
                    power_plan_guid: s.by_running_app.rules[0].power_plan_guid.clone().unwrap(),
                }),
                by_cpu_load: cpu_choices[cpu % 5].map(|selection| {
                    let rule = &s.by_cpu_load.rules[0];
                    ByCpuLoadDecision {
                        rule_index: 2,
                        rule_name: "Load".into(),
                        usage_percent: 72.5,
                        selection,
                        power_plan_guid: if selection == ByCpuLoadMatch::Else {
                            rule.else_power_plan_guid.clone()
                        } else {
                            rule.power_plan_guid.clone()
                        }
                        .unwrap(),
                    }
                }),
                by_time: (time == 2).then(|| ByTimeDecision {
                    rule_index: 1,
                    rule_name: "Time".into(),
                    power_plan_guid: s.by_time.rules[0].power_plan_guid.clone().unwrap(),
                }),
            };
            let d = decide(&s, input);
            let wait = clock_wait(&s, time != 0, &d);
            for owner in owners {
                let mut c = PowerPlanController::with_platform(FakePlatform::new("original"));
                if let Some(previous) = owner {
                    let first = if previous == TemporaryOwner::Focus(Some(10)) {
                        focus_decision("current", 10)
                    } else {
                        temporary_decision("current", previous.state())
                    };
                    assert!(c.reconcile_ordinary(first, now).unwrap());
                    assert_eq!(c.temporary_plan.as_ref().unwrap().owner, previous);
                }
                let hold = owner.is_some_and(|o| owner_hold(o, &d));
                let applied = !wait && c.reconcile_ordinary(d.clone(), now).unwrap();
                let status = c.status();
                let episode = c
                    .temporary_plan
                    .as_ref()
                    .map(|p| (p.owner, &p.original_guid, &p.expected_guid));
                let events = c.platform.events.borrow();
                writeln!(out, "{same}\t{case}\t{owner:?}\t{pid:?}\t{:?}\t{:?}\t{:?}\t{:?}\t{:?}\t{:?}\t{:?}\t{wait}\t{hold}\t{applied}\t{:?}\t{:?}\t{:?}\t{:?}\t{episode:?}\t{events:?}",
                    d.state, d.rule_index, d.power_plan_guid, d.reason, d.cpu_load_match, d.competing_modes,
                    d.restore_previous_plan, status.decision_state, status.reason, status.restoring_previous,
                    status.current_guid).unwrap();
            }
        }
    }
    out.flush().unwrap();
}
