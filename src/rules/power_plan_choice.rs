//! Evidence that can invalidate the cached ordinary choice when active-plan readback fails.
use super::{
    decision_engine::matching_by_focus_rules_with_identity,
    power_plan_inputs::by_time_rules_required,
};
use crate::{
    config::{ExecutableIdentity, Settings},
    features::power_plan_control::current_by_time_decision,
    power::decision::DecisionState,
    runtime::observations::activity::ActivityState,
};
use jiff::civil::DateTime;
use std::path::Path;

pub(crate) struct CachedPowerPlanChoice<'a> {
    pub(crate) state: Option<DecisionState>,
    pub(crate) rule_index: Option<usize>,
    pub(crate) target_guid: Option<&'a str>,
}

pub(crate) struct ChoiceEvidence<'a> {
    pub(crate) settings: &'a Settings,
    // Both profiles use the same observed power source.
    pub(crate) previous_if_changed: Option<&'a Settings>,
    pub(crate) activity: ActivityState,
    pub(crate) local_time: Option<DateTime>,
}

impl CachedPowerPlanChoice<'_> {
    pub(crate) fn invalidated_by<'a>(
        &self,
        evidence: &ChoiceEvidence<'_>,
        cached_foreground: impl FnOnce() -> Option<&'a Path>,
        running_app_rules_out: impl FnOnce(usize) -> bool,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        let settings = evidence.settings;
        let contradicted = match self.state {
            Some(DecisionState::ByActivityIdle) => evidence.activity == ActivityState::Active,
            Some(DecisionState::ByActivityActive) => evidence.activity == ActivityState::Idle,
            Some(DecisionState::ByTime) => match evidence.local_time {
                None => !by_time_rules_required(settings),
                Some(now) => {
                    !current_by_time_decision(&settings.by_time, now).is_some_and(|rule| {
                        self.matches_target(rule.rule_index, &rule.power_plan_guid)
                    })
                }
            },
            Some(DecisionState::ByFocus) => cached_foreground().is_some_and(|path| {
                !settings.by_focus.enabled
                    || !matching_by_focus_rules_with_identity(
                        &settings.by_focus,
                        &settings.advanced.process_guard,
                        path,
                        identity,
                    )
                    .next()
                    .is_some_and(|(index, _, plan)| self.matches_target(index, plan))
            }),
            Some(DecisionState::ByRunningApp) => self.rule_index.is_some_and(running_app_rules_out),
            _ => false,
        };
        // Unknown observations alone do not retire a choice. An edited rule still can.
        contradicted
            || evidence
                .previous_if_changed
                .is_some_and(|previous| !self.matches_settings(previous, settings, identity))
    }

    fn matches_target(&self, index: usize, guid: &str) -> bool {
        self.rule_index == Some(index)
            && self
                .target_guid
                .is_some_and(|target| target.eq_ignore_ascii_case(guid))
    }

    fn matches_settings(
        &self,
        previous: &Settings,
        current: &Settings,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        let previous_activity = &previous.by_activity;
        let activity = &current.by_activity;
        let same_target = match self.state {
            Some(DecisionState::ByActivityIdle) => {
                activity.power_plans.power_save_guid
                    == previous_activity.power_plans.power_save_guid
            }
            Some(DecisionState::ByActivityActive) => {
                activity.switch_to_performance_on_resume
                    && activity.power_plans.performance_guid
                        == previous_activity.power_plans.performance_guid
            }
            _ => return self.matches_indexed_rule(previous, current, identity),
        };
        same_target
            && activity.enabled
            && activity.idle_timeout_seconds == previous_activity.idle_timeout_seconds
            && activity.input_detection == previous_activity.input_detection
    }

    fn matches_indexed_rule(
        &self,
        previous: &Settings,
        current: &Settings,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        let Some(index) = self.rule_index else {
            return false;
        };
        macro_rules! same_rule {
            ($feature:ident) => {
                current.$feature.enabled
                    && current
                        .$feature
                        .rules
                        .get(index)
                        .is_some_and(|rule| previous.$feature.rules.get(index) == Some(rule))
            };
        }
        match self.state {
            Some(DecisionState::ByFocus) => {
                same_rule!(by_focus)
                    && !current.advanced.process_guard.changed_for_selector(
                        &previous.advanced.process_guard,
                        &current.by_focus.rules[index].selector,
                        identity,
                    )
            }
            Some(DecisionState::ByRunningApp) => {
                same_rule!(by_running_app)
                    && !current.advanced.process_guard.changed_for_selector(
                        &previous.advanced.process_guard,
                        &current.by_running_app.rules[index].selector,
                        identity,
                    )
            }
            Some(DecisionState::ByCpuLoad) => same_rule!(by_cpu_load),
            Some(DecisionState::ByTime) => same_rule!(by_time),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
