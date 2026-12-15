use crate::runtime::observations::ExecutableObservations;
use crate::{
    activity::ActivityState,
    config::{ByFocusRule, ByFocusSettings, ProcessGuardSettings, Settings},
    features::power_plan_control::{ByCpuLoadDecision, ByCpuLoadMatch, ByTimeDecision},
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionState {
    Disabled,
    PausedWhilePluggedIn,
    WaitingForObservation,
    ByFocus,
    ByRunningApp,
    ByTime,
    ByCpuLoad,
    ByActivityIdle,
    ByActivityActive,
    NoPowerPlanSelected,
}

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

#[derive(Debug, Clone)]
pub struct DecisionOutcome {
    pub rule_index: Option<usize>,
    pub power_plan_guid: Option<String>,
    pub state: DecisionState,
    pub reason: String,
    pub focus: FocusDecision,
    pub restore_previous_plan: bool,
    pub running_app_known: bool,
    pub cpu_load_known: bool,
    pub activity_known: bool,
    pub cpu_load_match: Option<ByCpuLoadMatch>,
    pub competing_modes: Vec<QualifiedPowerPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedPowerPlan {
    pub state: DecisionState,
    pub rule_index: Option<usize>,
    pub target_guid: String,
    pub cpu_load_match: Option<ByCpuLoadMatch>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FocusDecision {
    pub enabled: bool,
    pub known: bool,
    pub process_id: Option<u32>,
}

pub fn decide(settings: &Settings, input: DecisionInput) -> DecisionOutcome {
    let focus = FocusDecision {
        enabled: settings.by_focus.enabled
            && settings
                .by_focus
                .rules
                .iter()
                .any(|rule| rule.configured_plan().is_some()),
        known: input.foreground_executable_path.is_some(),
        process_id: input.foreground_process_id,
    };
    let running_app_known = input.by_running_app_known
        || !settings.by_running_app.enabled
        || !settings
            .by_running_app
            .rules
            .iter()
            .any(|rule| rule.configured_plan().is_some());
    let cpu_load_known = input.cpu_load_known
        || !settings.by_cpu_load.enabled
        || !settings.by_cpu_load.rules.iter().any(|rule| {
            rule.enabled
                && (rule.power_plan_guid.is_some()
                    || (rule.else_enabled && rule.else_power_plan_guid.is_some()))
        });
    let activity_known = input.activity_state != ActivityState::Unknown
        || !settings.by_activity.enabled
        || (settings.by_activity.power_plans.power_save_guid.is_none()
            && (!settings.by_activity.switch_to_performance_on_resume
                || !settings.by_activity.input_detection.any_enabled()
                || settings.by_activity.power_plans.performance_guid.is_none()));
    let mut outcome = decide_plan(settings, input);
    outcome.focus = focus;
    outcome.running_app_known = running_app_known;
    outcome.cpu_load_known = cpu_load_known;
    outcome.activity_known = activity_known;
    outcome.restore_previous_plan = settings.general.restore_previous_power_plan;
    outcome
}

pub(crate) fn matching_by_focus_rules<'a>(
    settings: &'a ByFocusSettings,
    guard: &'a ProcessGuardSettings,
    executable_path: &'a Path,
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
                .matches_path(executable_path, &ExecutableObservations)
                .then_some((index, rule, plan))
        })
}

pub(crate) fn ordinary_power_plan_stop(
    settings: &Settings,
    plugged_in: Option<bool>,
) -> Option<(DecisionState, &'static str)> {
    if !settings.general.enabled {
        Some((DecisionState::Disabled, "Automation is disabled."))
    } else if settings.general.pause_power_plan_switching_while_plugged_in
        && plugged_in == Some(true)
    {
        Some((
            DecisionState::PausedWhilePluggedIn,
            "Power-plan switching is paused while plugged in.",
        ))
    } else {
        None
    }
}

fn decide_plan(settings: &Settings, input: DecisionInput) -> DecisionOutcome {
    if let Some((state, reason)) = ordinary_power_plan_stop(settings, input.plugged_in) {
        return DecisionOutcome::without_power_plan(state, reason);
    }

    let mut winner = None;
    let focus_match = input
        .foreground_executable_path
        .as_deref()
        .filter(|_| settings.by_focus.enabled)
        .and_then(|path| {
            matching_by_focus_rules(&settings.by_focus, &settings.advanced.process_guard, path)
                .next()
                .map(|rule| (path, rule))
        });
    if let Some((path, (rule_index, rule, power_plan_guid))) = focus_match {
        consider_plan(
            &mut winner,
            DecisionState::ByFocus,
            Some(rule_index),
            power_plan_guid.to_owned(),
            None,
            || format!("{} matched By Focus rule '{}'.", path.display(), rule.name),
        );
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

    let deferred_activity_outcome = if settings.by_activity.enabled {
        let outcome = match input.activity_state {
            ActivityState::Idle => DecisionOutcome::with_power_plan(
                settings.by_activity.power_plans.power_save_guid.clone(),
                DecisionState::ByActivityIdle,
                "User input has been idle past the configured timeout.",
            ),
            ActivityState::Active
                if settings.by_activity.switch_to_performance_on_resume
                    && settings.by_activity.input_detection.any_enabled() =>
            {
                DecisionOutcome::with_power_plan(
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

    winner.or(deferred_activity_outcome).unwrap_or_else(|| {
        DecisionOutcome::without_power_plan(
            DecisionState::NoPowerPlanSelected,
            "No enabled power-plan rule currently applies.",
        )
    })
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
        let mut outcome = DecisionOutcome::with_power_plan(Some(target_guid), state, reason());
        outcome.rule_index = rule_index;
        outcome.cpu_load_match = cpu_load_match;
        *winner = Some(outcome);
    }
}

impl DecisionOutcome {
    fn with_power_plan(
        power_plan_guid: Option<String>,
        mut state: DecisionState,
        reason: impl Into<String>,
    ) -> Self {
        let mut reason = reason.into();
        if power_plan_guid.is_none() {
            state = DecisionState::NoPowerPlanSelected;
            reason.push_str(" Select the required power plan first.");
        }
        Self {
            rule_index: None,
            power_plan_guid,
            state,
            reason,
            focus: FocusDecision::default(),
            restore_previous_plan: false,
            running_app_known: true,
            cpu_load_known: true,
            activity_known: true,
            cpu_load_match: None,
            competing_modes: Vec::new(),
        }
    }

    pub(crate) fn without_power_plan(state: DecisionState, reason: impl Into<String>) -> Self {
        Self {
            rule_index: None,
            power_plan_guid: None,
            state,
            reason: reason.into(),
            focus: FocusDecision::default(),
            restore_previous_plan: false,
            running_app_known: true,
            cpu_load_known: true,
            activity_known: true,
            cpu_load_match: None,
            competing_modes: Vec::new(),
        }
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
        let outcome = decide(&settings, input.clone());
        assert!(!outcome.activity_known);
        assert!(!outcome.cpu_load_known);

        settings.by_activity.switch_to_performance_on_resume = false;
        settings.by_cpu_load.rules[0].else_enabled = false;
        let outcome = decide(&settings, input);
        assert!(outcome.activity_known);
        assert!(outcome.cpu_load_known);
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
                    activity_state: ActivityState::Active,
                    foreground_executable_path: path.map(PathBuf::from),
                    foreground_process_id: Some(10),
                    by_running_app_known: true,
                    cpu_load_known: true,
                    plugged_in: None,
                    by_running_app: None,
                    by_time: None,
                    by_cpu_load: None,
                },
            );
            assert_eq!(outcome.state, expected_state);
            assert!(outcome.focus.enabled);
            assert_eq!(outcome.focus.known, known);
            assert_eq!(outcome.focus.process_id, Some(10));
            assert!(outcome.restore_previous_plan);
        }
        settings.by_focus.rules[0].power_plan_guid = None;
        let outcome = decide(
            &settings,
            DecisionInput {
                activity_state: ActivityState::Active,
                foreground_executable_path: None,
                foreground_process_id: Some(10),
                by_running_app_known: true,
                cpu_load_known: true,
                plugged_in: None,
                by_running_app: None,
                by_time: None,
                by_cpu_load: None,
            },
        );
        assert!(!outcome.focus.enabled);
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

    #[test]
    fn qualified_lower_priority_modes_follow_winner_order() {
        let mut settings = test_settings();
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Game focus".to_owned(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\game.exe".to_owned(),
            },
            power_plan_guid: Some("foreground-guid".to_owned()),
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
