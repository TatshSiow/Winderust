use crate::{
    config::{ByFocusRule, ByFocusSettings, ExecutableIdentity, ProcessGuardSettings, Settings},
    features::power_plan_control::{ByCpuLoadDecision, ByTimeDecision},
    power::decision::{
        ByCpuLoadMatch, DecisionOutcome, DecisionState, ObservationHold, QualifiedPowerPlan,
    },
    rules::power_plan_inputs::{
        activity_power_plan_required, by_cpu_load_rules_required, by_focus_required,
        by_time_rules_required, ordinary_power_plan_stop,
    },
    runtime::observations::{activity::ActivityState, ExecutableObservations},
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DecisionInput {
    pub activity_state: ActivityState,
    pub foreground_executable_path: Option<PathBuf>,
    pub foreground_process_id: Option<u32>,
    pub by_running_app_known: bool,
    pub cpu_load_known: bool,
    pub plugged_in: Option<bool>,
    pub by_running_app: Option<ByRunningAppDecision>,
    pub by_time: Option<ByTimeDecision>,
    pub by_cpu_load: Option<ByCpuLoadDecision>,
}

#[derive(Debug, Clone)]
pub struct ByRunningAppDecision {
    pub rule_index: usize,
    pub rule_name: String,
    pub process_name: String,
    pub power_plan_guid: String,
}

pub fn decide(settings: &Settings, input: DecisionInput) -> DecisionOutcome {
    // Resolve the first eligible path once, using the same identity checks as preview.
    // The ordering and hold logic below only needs the qualified result.
    let stop = ordinary_power_plan_stop(settings, input.plugged_in);
    let focus = input
        .foreground_executable_path
        .as_deref()
        .filter(|_| stop.is_none() && settings.by_focus.enabled)
        .and_then(|path| {
            let (index, rule, plan) =
                matching_by_focus_rules(&settings.by_focus, &settings.advanced.process_guard, path)
                    .next()?;
            Some(DecisionOutcome {
                rule_index: Some(index),
                power_plan_guid: Some(plan.to_owned()),
                ..DecisionOutcome::without_power_plan(
                    DecisionState::ByFocus,
                    format!("{} matched By Focus rule '{}'.", path.display(), rule.name),
                )
            })
        });
    let focus_process_id = input.foreground_process_id;
    let mut outcome = decide_plan(settings, input, stop, focus);
    outcome.focus_process_id = focus_process_id;
    outcome.restore_previous_plan = settings.general.restore_previous_power_plan;
    outcome.switch_failure_limit = settings.advanced.execution_failure_suppression_threshold();
    outcome
}

/// A missing clock only blocks fallthrough. Higher sources and explicit stops still take effect.
pub(crate) fn waits_for_by_time(
    settings: &Settings,
    clock_available: bool,
    decision: &DecisionOutcome,
) -> bool {
    !clock_available
        && by_time_rules_required(settings)
        && decision.power_plan_guid.is_none()
        && !matches!(
            decision.state,
            DecisionState::Disabled | DecisionState::PausedWhilePluggedIn
        )
}

pub(crate) fn matching_by_focus_rules<'a>(
    settings: &'a ByFocusSettings,
    guard: &'a ProcessGuardSettings,
    executable_path: &'a Path,
) -> impl Iterator<Item = (usize, &'a ByFocusRule, &'a str)> + 'a {
    matching_by_focus_rules_with_identity(settings, guard, executable_path, &ExecutableObservations)
}

pub(super) fn matching_by_focus_rules_with_identity<'a>(
    settings: &'a ByFocusSettings,
    guard: &'a ProcessGuardSettings,
    executable_path: &'a Path,
    identity: &'a impl ExecutableIdentity,
) -> impl Iterator<Item = (usize, &'a ByFocusRule, &'a str)> + 'a {
    let eligible = executable_path.is_absolute()
        && executable_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !guard.excludes(name));
    settings
        .rules
        .iter()
        .enumerate()
        .filter(move |_| eligible)
        .filter_map(move |(index, rule)| {
            let plan = rule.configured_plan()?;
            rule.selector
                .matches_path(executable_path, identity)
                .then_some((index, rule, plan))
        })
}

fn decide_plan(
    settings: &Settings,
    input: DecisionInput,
    stop: Option<(DecisionState, &'static str)>,
    mut winner: Option<DecisionOutcome>,
) -> DecisionOutcome {
    let mut hold = if input.foreground_executable_path.is_none() && by_focus_required(settings) {
        ObservationHold::FocusUnlessChanged
    } else {
        ObservationHold::None
    };
    // Hold for a configured By Running App rule even if its selector cannot be sampled.
    let missing_app = !input.by_running_app_known
        && settings.by_running_app.enabled
        && settings
            .by_running_app
            .rules
            .iter()
            .any(|rule| rule.configured_plan().is_some());
    let missing_cpu = !input.cpu_load_known && by_cpu_load_rules_required(settings);
    let missing_activity =
        input.activity_state == ActivityState::Unknown && activity_power_plan_required(settings);
    if let Some((state, reason)) = stop {
        // A stop bypasses the hold during release. Pending retries still need the evidence.
        let mut stopped = DecisionOutcome::without_power_plan(state, reason);
        stopped.observation_hold = if missing_app || missing_cpu || missing_activity {
            ObservationHold::AnyOwner
        } else {
            hold
        };
        return stopped;
    }

    // A missing input can block an existing owner only up to and including the winner.
    // Continue collecting qualified alternatives without changing its hold.
    if winner.is_none() && missing_app {
        hold = ObservationHold::AnyOwner;
    }
    if let Some(by_running_app) = input.by_running_app {
        consider_plan(
            &mut winner,
            DecisionState::ByRunningApp,
            Some(by_running_app.rule_index),
            by_running_app.power_plan_guid,
            None,
            || {
                format!(
                    "{} is running and matched By Running App rule '{}'.",
                    by_running_app.process_name, by_running_app.rule_name
                )
            },
        );
    }

    if winner.is_none() && missing_cpu {
        hold = ObservationHold::AnyOwner;
    }
    if let Some(by_cpu_load_decision) = input.by_cpu_load {
        consider_plan(
            &mut winner,
            DecisionState::ByCpuLoad,
            Some(by_cpu_load_decision.rule_index),
            by_cpu_load_decision.power_plan_guid,
            Some(by_cpu_load_decision.selection),
            || {
                format!(
                    "CPU load is {:.1}% and selected By CPU Load rule '{}'.",
                    by_cpu_load_decision.usage_percent, by_cpu_load_decision.rule_name
                )
            },
        );
    }

    if winner.is_none() && missing_activity {
        hold = ObservationHold::AnyOwner;
    }
    let deferred_activity_outcome = if settings.by_activity.enabled {
        let outcome = match input.activity_state {
            ActivityState::Idle => with_power_plan(
                settings.by_activity.power_plans.power_save_guid.clone(),
                DecisionState::ByActivityIdle,
                "User input has been idle past the configured timeout.",
            ),
            ActivityState::Active
                if settings.by_activity.switch_to_performance_on_resume
                    && settings.by_activity.input_detection.any_enabled() =>
            {
                with_power_plan(
                    settings.by_activity.power_plans.performance_guid.clone(),
                    DecisionState::ByActivityActive,
                    "Recent user input detected; using the Active plan.",
                )
            }
            ActivityState::Active if settings.by_activity.switch_to_performance_on_resume => {
                DecisionOutcome::without_power_plan(
                    DecisionState::ByActivityActive,
                    "Recent user input detected, but no input detection types are enabled.",
                )
            }
            ActivityState::Active => DecisionOutcome::without_power_plan(
                DecisionState::ByActivityActive,
                "Recent user input detected; Active plan switching is disabled.",
            ),
            ActivityState::Unknown => DecisionOutcome::without_power_plan(
                DecisionState::NoPowerPlanSelected,
                "Input activity could not be detected.",
            ),
        };
        if let Some(target_guid) = outcome.power_plan_guid {
            consider_plan(&mut winner, outcome.state, None, target_guid, None, || {
                outcome.reason
            });
            None
        } else {
            Some(outcome)
        }
    } else {
        None
    };

    if let Some(by_time_decision) = input.by_time {
        consider_plan(
            &mut winner,
            DecisionState::ByTime,
            Some(by_time_decision.rule_index),
            by_time_decision.power_plan_guid,
            None,
            || format!("By Time rule '{}' is active.", by_time_decision.rule_name),
        );
    }

    let mut outcome = winner.or(deferred_activity_outcome).unwrap_or_else(|| {
        DecisionOutcome::without_power_plan(
            DecisionState::NoPowerPlanSelected,
            "No enabled power-plan rule currently applies.",
        )
    });
    outcome.observation_hold = hold;
    outcome
}

fn consider_plan(
    winner: &mut Option<DecisionOutcome>,
    state: DecisionState,
    rule_index: Option<usize>,
    target_guid: String,
    cpu_load_match: Option<ByCpuLoadMatch>,
    reason: impl FnOnce() -> String,
) {
    if let Some(winner) = winner {
        winner.competing_modes.push(QualifiedPowerPlan {
            state,
            rule_index,
            target_guid,
            cpu_load_match,
        });
    } else {
        let mut outcome = with_power_plan(Some(target_guid), state, reason());
        outcome.rule_index = rule_index;
        outcome.cpu_load_match = cpu_load_match;
        *winner = Some(outcome);
    }
}

fn with_power_plan(
    power_plan_guid: Option<String>,
    mut state: DecisionState,
    reason: impl Into<String>,
) -> DecisionOutcome {
    let mut reason = reason.into();
    if power_plan_guid.is_none() {
        state = DecisionState::NoPowerPlanSelected;
        reason.push_str(" Select the required power plan first.");
    }
    DecisionOutcome {
        power_plan_guid,
        ..DecisionOutcome::without_power_plan(state, reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExecutableSelector, PowerPlanSettings};

    fn test_settings() -> Settings {
        let mut settings = Settings::default();
        settings.by_activity.enabled = true;
        settings.by_activity.power_plans.power_save_guid = Some("idle-guid".to_owned());
        settings.by_activity.power_plans.performance_guid = Some("active-guid".to_owned());
        settings.by_time.enabled = false;
        settings.by_time.rules.clear();
        settings.by_focus = ByFocusSettings {
            enabled: true,
            rules: Vec::new(),
        };
        settings
    }

    fn inactive_input() -> DecisionInput {
        DecisionInput {
            activity_state: ActivityState::Active,
            foreground_executable_path: None,
            foreground_process_id: None,
            by_running_app_known: true,
            cpu_load_known: true,
            plugged_in: None,
            by_running_app: None,
            by_time: None,
            by_cpu_load: None,
        }
    }

    #[test]
    fn global_restoration_policy_applies_to_every_selected_plan() {
        for restore in [false, true] {
            for (state, cpu_load_match, expected_plan) in [
                (DecisionState::ByFocus, None, "focused-plan"),
                (DecisionState::ByRunningApp, None, "app-plan"),
                (DecisionState::ByTime, None, "time-plan"),
                (
                    DecisionState::ByCpuLoad,
                    Some(ByCpuLoadMatch::MinimumHold),
                    "cpu-plan",
                ),
                (
                    DecisionState::ByCpuLoad,
                    Some(ByCpuLoadMatch::Else),
                    "else-plan",
                ),
                (DecisionState::ByActivityIdle, None, "idle-guid"),
                (DecisionState::ByActivityActive, None, "active-guid"),
            ] {
                let mut settings = test_settings();
                settings.general.restore_previous_power_plan = restore;
                settings.by_activity.enabled = matches!(
                    state,
                    DecisionState::ByActivityIdle | DecisionState::ByActivityActive
                );
                settings.by_focus.rules.push(ByFocusRule {
                    enabled: true,
                    name: String::new(),
                    selector: ExecutableSelector::ExactPath {
                        executable_path: r"C:\Apps\focused.exe".into(),
                    },
                    power_plan_guid: Some("focused-plan".into()),
                });
                let mut input = inactive_input();
                match state {
                    DecisionState::ByFocus => {
                        input.foreground_executable_path = Some(r"C:\Apps\focused.exe".into());
                    }
                    DecisionState::ByRunningApp => {
                        input.by_running_app = Some(ByRunningAppDecision {
                            rule_index: 0,
                            rule_name: "App".into(),
                            process_name: "app.exe".into(),
                            power_plan_guid: expected_plan.into(),
                        });
                    }
                    DecisionState::ByTime => {
                        input.by_time = Some(ByTimeDecision {
                            rule_index: 0,
                            rule_name: "Window".into(),
                            power_plan_guid: expected_plan.into(),
                        });
                    }
                    DecisionState::ByCpuLoad => {
                        input.by_cpu_load = Some(ByCpuLoadDecision {
                            rule_index: 0,
                            rule_name: "Load".into(),
                            power_plan_guid: expected_plan.into(),
                            usage_percent: 80.0,
                            selection: cpu_load_match.unwrap(),
                        });
                    }
                    DecisionState::ByActivityIdle => input.activity_state = ActivityState::Idle,
                    DecisionState::ByActivityActive => {}
                    _ => unreachable!(),
                }
                let outcome = decide(&settings, input);
                assert_eq!(outcome.state, state);
                assert_eq!(outcome.power_plan_guid.as_deref(), Some(expected_plan));
                assert_eq!(outcome.restore_previous_plan, restore);
                assert_eq!(outcome.cpu_load_match, cpu_load_match);
            }
        }
    }

    #[test]
    fn restoration_policy_is_retained_when_all_rules_yield_or_automation_stops() {
        let mut settings = test_settings();
        settings.by_activity.enabled = false;
        for restore in [false, true] {
            settings.general.restore_previous_power_plan = restore;
            for (enabled, pause, expected_state) in [
                (true, false, DecisionState::NoPowerPlanSelected),
                (false, false, DecisionState::Disabled),
                (true, true, DecisionState::PausedWhilePluggedIn),
            ] {
                settings.general.enabled = enabled;
                settings.general.pause_power_plan_switching_while_plugged_in = pause;
                let mut input = inactive_input();
                input.plugged_in = Some(true);
                let outcome = decide(&settings, input);
                assert_eq!(outcome.state, expected_state);
                assert!(outcome.power_plan_guid.is_none());
                assert_eq!(outcome.restore_previous_plan, restore);
            }
        }
    }

    #[test]
    fn active_and_else_only_plans_still_require_known_observations() {
        let mut settings = test_settings();
        settings.by_activity.power_plans.power_save_guid = None;
        settings.by_cpu_load.enabled = true;
        settings.by_cpu_load.rules = vec![crate::config::ByCpuLoadRule {
            power_plan_guid: None,
            else_enabled: true,
            else_power_plan_guid: Some("else-plan".into()),
            ..crate::config::ByCpuLoadRule::default()
        }];
        let mut input = inactive_input();
        input.activity_state = ActivityState::Unknown;
        input.cpu_load_known = false;
        for (active, otherwise, expected) in [
            (true, false, ObservationHold::AnyOwner),
            (false, true, ObservationHold::AnyOwner),
            (false, false, ObservationHold::None),
        ] {
            settings.by_activity.switch_to_performance_on_resume = active;
            settings.by_cpu_load.rules[0].else_enabled = otherwise;
            assert_eq!(decide(&settings, input.clone()).observation_hold, expected);
        }
    }

    #[test]
    fn focus_context_distinguishes_unreadable_windows_from_edited_or_disabled_rules() {
        let mut settings = test_settings();
        settings.by_activity.enabled = false;
        settings.general.restore_previous_power_plan = true;
        settings.by_focus.rules.push(ByFocusRule {
            enabled: true,
            name: String::new(),
            selector: ExecutableSelector::ExactName {
                executable_name: "focused.exe".into(),
            },
            power_plan_guid: Some("focused-plan".into()),
        });
        for (path, expected_state, known) in [
            (Some(r"C:\Apps\Focused.exe"), DecisionState::ByFocus, true),
            (Some(r"C:\Tools\focused.exe"), DecisionState::ByFocus, true),
            (
                Some(r"C:\Apps\focused.exe.old"),
                DecisionState::NoPowerPlanSelected,
                true,
            ),
            (
                Some("focused.exe"),
                DecisionState::NoPowerPlanSelected,
                true,
            ),
            (None, DecisionState::NoPowerPlanSelected, false),
        ] {
            let outcome = decide(
                &settings,
                DecisionInput {
                    foreground_executable_path: path.map(PathBuf::from),
                    foreground_process_id: Some(10),
                    ..inactive_input()
                },
            );
            assert_eq!(outcome.state, expected_state);
            let expected = if known {
                ObservationHold::None
            } else {
                ObservationHold::FocusUnlessChanged
            };
            assert_eq!(outcome.observation_hold, expected);
            assert_eq!(outcome.focus_process_id, Some(10));
            assert!(outcome.restore_previous_plan);
        }
        for (enabled, plan) in [(false, Some("focused-plan".into())), (true, None)] {
            settings.by_focus.enabled = enabled;
            settings.by_focus.rules[0].power_plan_guid = plan;
            let outcome = decide(&settings, inactive_input());
            assert_eq!(outcome.observation_hold, ObservationHold::None);
        }
    }

    #[test]
    fn by_focus_requires_the_listed_app_guard_to_be_off_for_a_pattern() {
        let mut settings = test_settings();
        settings.by_focus.rules.push(ByFocusRule {
            enabled: true,
            name: "Search".into(),
            selector: ExecutableSelector::from_name("search*.exe").unwrap(),
            power_plan_guid: Some("search-plan".into()),
        });
        let mut input = inactive_input();
        input.foreground_executable_path = Some(r"C:\Apps\searchhost.exe".into());
        for (guard_enabled, matches) in [(true, false), (false, true), (true, false)] {
            settings
                .advanced
                .process_guard
                .set_enabled("SearchHost.exe", guard_enabled);
            assert_eq!(
                decide(&settings, input.clone()).state == DecisionState::ByFocus,
                matches
            );
        }
    }

    #[test]
    fn overlapping_focus_selectors_use_first_enabled_match_with_a_plan() {
        let mut settings = test_settings();
        let path = r"C:\Apps\editor.exe";
        let rules = &mut settings.by_focus.rules;
        rules.push(ByFocusRule {
            enabled: true,
            name: "Name rule".into(),
            selector: ExecutableSelector::ExactName {
                executable_name: "Editor.exe".into(),
            },
            power_plan_guid: None,
        });
        rules.push(ByFocusRule {
            enabled: true,
            name: "Path rule".into(),
            selector: ExecutableSelector::ExactPath {
                executable_path: path.into(),
            },
            power_plan_guid: Some("path-plan".into()),
        });
        let mut input = inactive_input();
        input.foreground_executable_path = Some(path.into());
        assert_eq!(decide(&settings, input.clone()).rule_index, Some(1));

        settings.by_focus.rules[0].power_plan_guid = Some("name-plan".into());
        let decision = decide(&settings, input.clone());
        assert_eq!(decision.rule_index, Some(0));
        assert_eq!(decision.power_plan_guid.as_deref(), Some("name-plan"));
        assert_eq!(
            matching_by_focus_rules(
                &settings.by_focus,
                &settings.advanced.process_guard,
                Path::new(path)
            )
            .map(|(index, _, plan)| (index, plan))
            .collect::<Vec<_>>(),
            [(0, "name-plan"), (1, "path-plan")]
        );

        settings.by_focus.rules[0].enabled = false;
        assert_eq!(decide(&settings, input.clone()).rule_index, Some(1));

        settings.by_focus.enabled = false;
        let (rule_index, rule, plan) = matching_by_focus_rules(
            &settings.by_focus,
            &settings.advanced.process_guard,
            Path::new(path),
        )
        .next()
        .unwrap();
        assert_eq!(rule_index, 1);
        assert_eq!(rule.name, "Path rule");
        assert_eq!(plan, "path-plan");
        assert_ne!(decide(&settings, input).state, DecisionState::ByFocus);

        let name_rule = &mut settings.by_focus.rules[0];
        name_rule.enabled = true;
        name_rule.selector = ExecutableSelector::from_name("edi*or.EXE").unwrap();
        let candidate = Path::new(r"D:\Tools\Editor.exe");
        assert_eq!(
            matching_by_focus_rules(
                &settings.by_focus,
                &settings.advanced.process_guard,
                candidate
            )
            .map(|(index, _, plan)| (index, plan))
            .collect::<Vec<_>>(),
            [(0, "name-plan")]
        );
    }

    #[test]
    fn cpu_usage_overrides_activity_and_schedule() {
        let outcome = decide(
            &test_settings(),
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: Some(ByCpuLoadDecision {
                    selection: ByCpuLoadMatch::Condition,
                    rule_index: 0,
                    rule_name: "Low CPU".to_owned(),
                    power_plan_guid: "cpu-low-guid".to_owned(),
                    usage_percent: 10.0,
                }),
            },
        );

        assert_eq!(outcome.state, DecisionState::ByCpuLoad);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("cpu-low-guid"));
    }

    #[test]
    fn activity_overrides_schedule_when_cpu_does_not_match() {
        let outcome = decide(
            &test_settings(),
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByActivityIdle);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("idle-guid"));
    }

    #[test]
    fn schedule_applies_when_activity_and_cpu_do_not_match() {
        let mut settings = test_settings();
        settings.by_activity.enabled = false;

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Active,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByTime);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("schedule-custom"));
    }

    #[test]
    fn schedule_applies_when_activity_has_no_plan_for_current_state() {
        let mut settings = test_settings();
        settings.by_activity.power_plans.power_save_guid = None;

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByTime);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("schedule-custom"));
    }

    #[test]
    fn activity_applies_without_focus_or_schedule() {
        let mut settings = test_settings();
        let input = DecisionInput {
            activity_state: ActivityState::Idle,
            foreground_executable_path: None,
            foreground_process_id: None,
            by_running_app_known: true,
            cpu_load_known: true,
            plugged_in: None,
            by_running_app: None,
            by_time: None,
            by_cpu_load: None,
        };
        let outcome = decide(&settings, input.clone());

        assert_eq!(outcome.state, DecisionState::ByActivityIdle);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("idle-guid"));
        assert_eq!(
            outcome.reason,
            "User input has been idle past the configured timeout."
        );

        settings.by_activity.power_plans.power_save_guid = None;
        let outcome = decide(&settings, input);
        assert_eq!(outcome.state, DecisionState::NoPowerPlanSelected);
        assert_eq!(outcome.power_plan_guid, None);
        assert_eq!(outcome.rule_index, None);
        assert_eq!(
            outcome.reason,
            "User input has been idle past the configured timeout. Select the required power plan first."
        );
    }

    #[test]
    fn disabled_by_focus_are_ignored() {
        let mut settings = test_settings();
        settings.by_focus.enabled = false;
        settings.by_focus.rules.push(ByFocusRule {
            enabled: true,
            name: "Backup".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\backup.exe".to_owned(),
            },
            power_plan_guid: Some("backup-guid".to_owned()),
        });

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: Some(r"C:\Apps\backup.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByActivityIdle);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("idle-guid"));
    }

    #[test]
    fn plugged_in_pause_prevents_power_plan_target() {
        let mut settings = test_settings();
        settings.general.pause_power_plan_switching_while_plugged_in = true;

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: Some(true),
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::PausedWhilePluggedIn);
        assert_eq!(outcome.power_plan_guid, None);
    }

    #[test]
    fn decisions_use_their_own_power_plan_mappings() {
        let mut settings = test_settings();
        settings.by_activity.power_plans = PowerPlanSettings {
            power_save_guid: Some("activity-idle".to_owned()),
            performance_guid: Some("activity-active".to_owned()),
        };
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Game".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\game.exe".to_owned(),
            },
            power_plan_guid: Some("focus-custom".to_owned()),
        }];

        let focus = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Active,
                foreground_executable_path: Some(r"C:\Apps\game.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );
        assert_eq!(focus.power_plan_guid.as_deref(), Some("focus-custom"));

        settings.by_activity.enabled = false;
        let by_time_decision = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Active,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Quiet".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: None,
            },
        );
        assert_eq!(
            by_time_decision.power_plan_guid.as_deref(),
            Some("schedule-custom")
        );

        settings.by_activity.enabled = false;
        let cpu = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: Some(ByCpuLoadDecision {
                    selection: ByCpuLoadMatch::Condition,
                    rule_index: 0,
                    rule_name: "High CPU".to_owned(),
                    power_plan_guid: "cpu-custom".to_owned(),
                    usage_percent: 90.0,
                }),
            },
        );
        assert_eq!(cpu.power_plan_guid.as_deref(), Some("cpu-custom"));

        settings.by_activity.enabled = true;
        let activity = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );
        assert_eq!(activity.power_plan_guid.as_deref(), Some("activity-idle"));
    }

    #[test]
    fn focus_rule_can_target_any_power_plan() {
        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Editing".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\editor.exe".to_owned(),
            },
            power_plan_guid: Some("balanced-guid".to_owned()),
        }];

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: Some(r"C:\Apps\editor.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByFocus);
        assert_eq!(outcome.rule_index, Some(0));
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("balanced-guid"));
    }

    #[test]
    fn focus_rule_without_power_plan_combines_with_cpu_before_activity() {
        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Editing".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\editor.exe".to_owned(),
            },
            power_plan_guid: None,
        }];

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: Some(r"C:\Apps\editor.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: Some(ByCpuLoadDecision {
                    selection: ByCpuLoadMatch::Condition,
                    rule_index: 0,
                    rule_name: "High CPU".to_owned(),
                    power_plan_guid: "cpu-high-guid".to_owned(),
                    usage_percent: 90.0,
                }),
            },
        );

        assert_eq!(outcome.state, DecisionState::ByCpuLoad);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("cpu-high-guid"));
    }

    #[test]
    fn focus_rule_without_power_plan_combines_with_cpu_rule() {
        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Rendering".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\render.exe".to_owned(),
            },
            power_plan_guid: None,
        }];

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: Some(r"C:\Apps\render.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: Some(ByCpuLoadDecision {
                    selection: ByCpuLoadMatch::Condition,
                    rule_index: 0,
                    rule_name: "High CPU".to_owned(),
                    power_plan_guid: "cpu-high-guid".to_owned(),
                    usage_percent: 90.0,
                }),
            },
        );

        assert_eq!(outcome.state, DecisionState::ByCpuLoad);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("cpu-high-guid"));
    }

    #[test]
    fn by_running_app_overrides_cpu_activity_and_schedule() {
        let outcome = decide(
            &test_settings(),
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: None,
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: Some(ByRunningAppDecision {
                    rule_index: 0,
                    rule_name: "Game".to_owned(),
                    process_name: "game.exe".to_owned(),
                    power_plan_guid: "by-running-app-guid".to_owned(),
                }),
                by_time: Some(ByTimeDecision {
                    rule_index: 0,
                    rule_name: "Work hours".to_owned(),
                    power_plan_guid: "schedule-custom".to_owned(),
                }),
                by_cpu_load: Some(ByCpuLoadDecision {
                    selection: ByCpuLoadMatch::Condition,
                    rule_index: 0,
                    rule_name: "High CPU".to_owned(),
                    power_plan_guid: "cpu-high-guid".to_owned(),
                    usage_percent: 90.0,
                }),
            },
        );

        assert_eq!(outcome.state, DecisionState::ByRunningApp);
        assert_eq!(outcome.rule_index, Some(0));
        assert_eq!(
            outcome.power_plan_guid.as_deref(),
            Some("by-running-app-guid")
        );
    }

    fn all_sources() -> (Settings, DecisionInput) {
        use crate::config::{ByCpuLoadRule, ByRunningAppRule, ByTimeRule, WeekdaySetting};

        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Game focus".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\game.exe".to_owned(),
            },
            power_plan_guid: Some("foreground-guid".to_owned()),
        }];

        settings.by_running_app.enabled = true;
        settings.by_running_app.rules = vec![ByRunningAppRule {
            enabled: true,
            name: "Game running".into(),
            selector: ExecutableSelector::ExactName {
                executable_name: "game.exe".into(),
            },
            power_plan_guid: Some("running-guid".into()),
        }];
        settings.by_cpu_load.enabled = true;
        settings.by_cpu_load.rules = vec![ByCpuLoadRule {
            else_enabled: true,
            else_power_plan_guid: Some("cpu-else-guid".into()),
            ..Default::default()
        }];
        settings.by_time.enabled = true;
        settings.by_time.rules = vec![ByTimeRule {
            enabled: true,
            days: vec![WeekdaySetting::Mon],
            power_plan_guid: Some("schedule-guid".into()),
            ..Default::default()
        }];

        let input = DecisionInput {
            activity_state: ActivityState::Idle,
            foreground_executable_path: Some(r"C:\Apps\game.exe".into()),
            plugged_in: Some(true),
            by_running_app: Some(ByRunningAppDecision {
                rule_index: 3,
                rule_name: "Game running".into(),
                process_name: "game.exe".into(),
                power_plan_guid: "running-guid".into(),
            }),
            by_time: Some(ByTimeDecision {
                rule_index: 1,
                rule_name: "Work hours".into(),
                power_plan_guid: "schedule-guid".into(),
            }),
            by_cpu_load: Some(ByCpuLoadDecision {
                selection: ByCpuLoadMatch::Else,
                rule_index: 2,
                rule_name: "CPU load".into(),
                power_plan_guid: "cpu-else-guid".into(),
                usage_percent: 12.0,
            }),
            ..inactive_input()
        };

        (settings, input)
    }

    #[test]
    fn missing_inputs_hold_only_through_the_selected_source() {
        use DecisionState::{
            ByActivityIdle, ByCpuLoad, ByFocus, ByRunningApp, ByTime, NoPowerPlanSelected,
        };
        let (mut settings, qualified) = all_sources();
        // Active is an observed non-match. Unknown activity still matters for Idle.
        settings.by_activity.power_plans.performance_guid = None;
        let order = [
            ByFocus,
            ByRunningApp,
            ByCpuLoad,
            ByActivityIdle,
            ByTime,
            NoPowerPlanSelected,
        ];
        for (rank, selected) in order.iter().copied().enumerate() {
            for (missing_rank, missing) in order.iter().copied().enumerate() {
                if selected == missing
                    && !matches!(selected, ByRunningApp | ByCpuLoad | NoPowerPlanSelected)
                {
                    continue;
                }
                let mut input = qualified.clone();
                if selected != ByFocus {
                    input.foreground_executable_path =
                        (missing != ByFocus).then(|| PathBuf::from("unmatched.exe"));
                }
                input.by_running_app_known = missing != ByRunningApp;
                input.cpu_load_known = missing != ByCpuLoad;
                if selected != ByRunningApp {
                    input.by_running_app = None;
                }
                if selected != ByCpuLoad {
                    input.by_cpu_load = None;
                }
                if selected != ByTime {
                    input.by_time = None;
                }
                if selected != ByActivityIdle {
                    input.activity_state = if missing == ByActivityIdle {
                        ActivityState::Unknown
                    } else {
                        ActivityState::Active
                    };
                }
                let outcome = decide(&settings, input);
                let expected = match missing {
                    ByFocus => ObservationHold::FocusUnlessChanged,
                    ByRunningApp | ByCpuLoad | ByActivityIdle if missing_rank <= rank => {
                        ObservationHold::AnyOwner
                    }
                    _ => ObservationHold::None,
                };
                assert_eq!(outcome.state, selected);
                assert_eq!(
                    outcome.observation_hold, expected,
                    "{selected:?}, missing {missing:?}"
                );
                assert_eq!(
                    waits_for_by_time(&settings, missing != ByTime, &outcome),
                    selected == NoPowerPlanSelected && missing == ByTime
                );
            }
        }
    }

    #[test]
    fn relative_running_app_path_cannot_request_a_scan_but_unknown_still_defers_release() {
        let (mut settings, _) = all_sources();
        settings.by_running_app.rules[0].selector = ExecutableSelector::ExactPath {
            executable_path: "relative.exe".into(),
        };
        assert!(!crate::rules::power_plan_inputs::by_running_app_required(
            &settings
        ));
        let mut input = inactive_input();
        input.by_running_app_known = false;
        assert_eq!(
            decide(&settings, input).observation_hold,
            ObservationHold::AnyOwner
        );
    }

    #[test]
    fn stops_preserve_retry_evidence_but_never_wait_for_the_clock() {
        let (mut settings, _) = all_sources();
        settings.general.pause_power_plan_switching_while_plugged_in = true;
        let mut input = inactive_input();
        input.plugged_in = Some(true);
        input.foreground_process_id = Some(17);
        for enabled in [true, false] {
            settings.general.enabled = enabled;
            for (known, hold) in [
                (true, ObservationHold::FocusUnlessChanged),
                (false, ObservationHold::AnyOwner),
            ] {
                input.cpu_load_known = known;
                let outcome = decide(&settings, input.clone());
                assert_eq!(outcome.focus_process_id, Some(17));
                assert_eq!(outcome.observation_hold, hold);
                assert!(!waits_for_by_time(&settings, false, &outcome));
            }
        }
    }

    #[test]
    fn qualified_lower_priority_modes_follow_winner_order() {
        let (mut settings, input) = all_sources();
        let outcome = decide(&settings, input.clone());

        assert_eq!(outcome.state, DecisionState::ByFocus);
        assert_eq!(outcome.rule_index, Some(0));
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("foreground-guid"));
        assert_eq!(
            outcome.reason,
            r"C:\Apps\game.exe matched By Focus rule 'Game focus'."
        );
        let competing_modes: Vec<_> = outcome
            .competing_modes
            .iter()
            .map(|plan| {
                (
                    plan.state,
                    plan.rule_index,
                    plan.target_guid.as_str(),
                    plan.cpu_load_match,
                )
            })
            .collect();
        assert_eq!(
            competing_modes,
            [
                (DecisionState::ByRunningApp, Some(3), "running-guid", None),
                (
                    DecisionState::ByCpuLoad,
                    Some(2),
                    "cpu-else-guid",
                    Some(ByCpuLoadMatch::Else),
                ),
                (DecisionState::ByActivityIdle, None, "idle-guid", None),
                (DecisionState::ByTime, Some(1), "schedule-guid", None),
            ]
        );

        settings.general.pause_power_plan_switching_while_plugged_in = true;
        let paused = decide(&settings, input.clone());
        assert_eq!(paused.state, DecisionState::PausedWhilePluggedIn);
        assert!(paused.competing_modes.is_empty());
        settings.general.enabled = false;
        let disabled = decide(&settings, input);
        assert_eq!(disabled.state, DecisionState::Disabled);
        assert!(disabled.competing_modes.is_empty());

        settings.general.enabled = true;
        let unqualified = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Unknown,
                by_running_app_known: false,
                cpu_load_known: false,
                ..inactive_input()
            },
        );
        assert_eq!(unqualified.reason, "Input activity could not be detected.");
        assert!(unqualified.power_plan_guid.is_none());
        assert!(unqualified.competing_modes.is_empty());
        assert_eq!(unqualified.observation_hold, ObservationHold::AnyOwner);
    }

    #[test]
    fn disabled_focus_rule_is_ignored() {
        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: false,
            name: "Editing".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\editor.exe".to_owned(),
            },
            power_plan_guid: Some("balanced-guid".to_owned()),
        }];

        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Idle,
                foreground_executable_path: Some(r"C:\Apps\editor.exe".into()),
                foreground_process_id: None,
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );

        assert_eq!(outcome.state, DecisionState::ByActivityIdle);
        assert_eq!(outcome.power_plan_guid.as_deref(), Some("idle-guid"));
    }

    #[test]
    fn unmatched_rules_do_not_use_disabled_activity_plans() {
        let mut settings = test_settings();
        settings.by_activity.enabled = false;
        settings.by_focus.rules.push(ByFocusRule {
            enabled: true,
            name: "Editor".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\editor.exe".to_owned(),
            },
            power_plan_guid: Some("editor-guid".to_owned()),
        });

        for activity_state in [
            ActivityState::Active,
            ActivityState::Idle,
            ActivityState::Unknown,
        ] {
            let outcome = decide(
                &settings,
                DecisionInput {
                    activity_state,
                    foreground_executable_path: Some(r"C:\Apps\other.exe".into()),
                    foreground_process_id: None,
                    by_running_app_known: true,
                    cpu_load_known: true,
                    plugged_in: None,
                    by_running_app: None,
                    by_time: None,
                    by_cpu_load: None,
                },
            );

            assert_eq!(outcome.state, DecisionState::NoPowerPlanSelected);
            assert_eq!(outcome.power_plan_guid, None);
            assert_eq!(outcome.rule_index, None);
        }
    }
}
