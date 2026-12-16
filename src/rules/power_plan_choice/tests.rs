use super::*;
use crate::config::{ByFocusRule, ByRunningAppRule, ByTimeRule, ExecutableSelector, TestIdentity};
use jiff::civil::date;
use std::cell::Cell;

fn choice(state: DecisionState, index: Option<usize>) -> CachedPowerPlanChoice<'static> {
    CachedPowerPlanChoice {
        state: Some(state),
        rule_index: index,
        target_guid: Some("PLAN"),
    }
}

fn evidence(settings: &Settings) -> ChoiceEvidence<'_> {
    ChoiceEvidence {
        settings,
        previous_if_changed: None,
        activity: ActivityState::Unknown,
        local_time: None,
    }
}

fn no_foreground() -> Option<&'static Path> {
    panic!("unrelated choice requested foreground evidence");
}

fn no_running_app(_: usize) -> bool {
    panic!("unrelated choice requested running app evidence");
}

#[test]
fn saved_power_plan_rules_preserve_only_the_matching_index() {
    let mut previous = Settings::default();
    previous.by_time.enabled = true;
    previous.by_time.rules.push(ByTimeRule {
        power_plan_guid: Some("original".to_owned()),
        ..Default::default()
    });
    let saved = choice(DecisionState::ByTime, Some(1));
    let mut current = previous.clone();
    current.by_time.rules[0].enabled = false;
    assert!(saved.matches_settings(&previous, &current, &TestIdentity));
    current.by_time.rules[1].power_plan_guid = Some("replacement".to_owned());
    assert!(!saved.matches_settings(&previous, &current, &TestIdentity));
    current.by_time.rules = previous.by_time.rules.clone();
    current.by_time.rules.swap(0, 1);
    assert!(!saved.matches_settings(&previous, &current, &TestIdentity));
}

#[test]
fn saved_activity_plan_depends_on_the_selected_slot_and_input_policy() {
    let mut previous = Settings::default();
    previous.by_activity.enabled = true;
    previous.by_activity.power_plans.performance_guid = Some("active".to_owned());
    let saved = choice(DecisionState::ByActivityActive, None);
    let mut current = previous.clone();
    current.by_activity.power_plans.power_save_guid = Some("idle".to_owned());
    assert!(saved.matches_settings(&previous, &current, &TestIdentity));
    current.by_activity.idle_timeout_seconds += 1;
    assert!(!saved.matches_settings(&previous, &current, &TestIdentity));
}

#[test]
fn unknown_activity_cannot_disprove_the_selection() {
    let settings = Settings::default();
    for (state, opposite) in [
        (DecisionState::ByActivityIdle, ActivityState::Active),
        (DecisionState::ByActivityActive, ActivityState::Idle),
    ] {
        let saved = choice(state, None);
        let mut observed = evidence(&settings);
        assert!(!saved.invalidated_by(&observed, no_foreground, no_running_app, &TestIdentity));
        observed.activity = opposite;
        assert!(saved.invalidated_by(&observed, no_foreground, no_running_app, &TestIdentity));
    }
}

#[test]
fn unavailable_clock_differs_from_an_expired_or_replaced_rule() {
    let mut settings = Settings::default();
    settings.by_time.enabled = true;
    settings.by_time.rules[0].power_plan_guid = Some("plan".into());
    let saved = choice(DecisionState::ByTime, Some(0));
    let invalid = |settings: &Settings, hour: Option<i8>| {
        let mut observed = evidence(settings);
        observed.local_time = hour.map(|h| date(2026, 12, 15).at(h, 0, 0, 0));
        saved.invalidated_by(&observed, no_foreground, no_running_app, &TestIdentity)
    };
    assert!(!invalid(&settings, None));
    assert!(!invalid(&settings, Some(23)));
    assert!(invalid(&settings, Some(12)));
    settings.by_time.rules[0].power_plan_guid = Some("replacement".into());
    assert!(invalid(&settings, Some(23)));
    settings.by_time.enabled = false;
    assert!(invalid(&settings, None));
}

#[derive(Default)]
struct Comparisons {
    paths: Cell<usize>,
    names: Cell<usize>,
}

impl ExecutableIdentity for Comparisons {
    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        self.paths.set(self.paths.get() + 1);
        TestIdentity.try_same_path(left, right)
    }

    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        self.names.set(self.names.get() + 1);
        TestIdentity.try_same_name(left, right)
    }
}

#[test]
fn focus_requires_the_first_matching_rule_and_skips_unnecessary_identity_checks() {
    let path = Path::new(r"C:\Apps\editor.exe");
    let mut previous = Settings::default();
    previous.by_focus.enabled = true;
    previous.by_focus.rules = vec![
        ByFocusRule {
            enabled: true,
            name: "editor".into(),
            selector: ExecutableSelector::ExactPath {
                executable_path: path.to_str().unwrap().into(),
            },
            power_plan_guid: Some("plan".into()),
        };
        2
    ];
    let identity = Comparisons::default();
    let first = choice(DecisionState::ByFocus, Some(0));
    let later = choice(DecisionState::ByFocus, Some(1));
    let observed = evidence(&previous);
    assert!(!first.invalidated_by(&observed, || None, no_running_app, &identity));
    assert_eq!(identity.paths.get(), 0);
    assert!(!first.invalidated_by(&observed, || Some(path), no_running_app, &identity));
    assert_eq!(identity.paths.get(), 1);

    let mut current = previous.clone();
    current
        .advanced
        .process_guard
        .set_enabled("explorer.exe", false);
    let mut edited = evidence(&current);
    edited.previous_if_changed = Some(&previous);
    assert!(later.invalidated_by(&edited, || Some(path), no_running_app, &identity));
    assert_eq!((identity.paths.get(), identity.names.get()), (2, 0));
    assert!(!first.invalidated_by(&edited, || None, no_running_app, &identity));
    assert_eq!((identity.paths.get(), identity.names.get()), (2, 1));
}

#[test]
fn unresolved_running_app_still_rechecks_changed_guard_for_the_saved_selector() {
    let mut previous = Settings::default();
    previous.by_running_app.enabled = true;
    previous.by_running_app.rules.push(ByRunningAppRule {
        enabled: true,
        name: "task manager".into(),
        selector: ExecutableSelector::from_name("taskmgr.exe").unwrap(),
        power_plan_guid: Some("plan".into()),
    });
    previous
        .advanced
        .process_guard
        .set_enabled("taskmgr.exe", false);
    let mut current = previous.clone();
    current
        .advanced
        .process_guard
        .set_enabled("taskmgr.exe", true);
    let saved = choice(DecisionState::ByRunningApp, Some(0));
    let identity = Comparisons::default();
    let mut observed = evidence(&current);
    assert!(!saved.invalidated_by(&observed, no_foreground, |_| false, &identity));
    observed.previous_if_changed = Some(&previous);
    assert!(saved.invalidated_by(&observed, no_foreground, |index| index == 0, &identity));
    assert_eq!(identity.names.get(), 0);
    assert!(saved.invalidated_by(&observed, no_foreground, |_| false, &identity));
    assert_eq!(identity.names.get(), 1);
    let missing = choice(DecisionState::ByRunningApp, None);
    assert!(missing.invalidated_by(&observed, no_foreground, no_running_app, &identity));
}
