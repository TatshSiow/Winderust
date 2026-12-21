//! One preview request owns its own observations, independent of automation.
use std::path::Path;

use crate::{
    config::{ByFocusSettings, ByRunningAppSettings, ProcessGuardSettings},
    features::power_plan_control::by_running_app::preview_rule_processes,
    power::decision::ByRunningAppPreview,
    rules::decision_engine::matching_by_focus_rules,
    runtime::observations::CycleObservations,
};

pub(crate) struct FocusMatch {
    pub(crate) index: usize,
    pub(crate) rule: String,
    pub(crate) plan: String,
}

pub(crate) fn focus_matches(
    settings: &ByFocusSettings,
    guard: &ProcessGuardSettings,
    candidate: &Path,
) -> Vec<FocusMatch> {
    matching_by_focus_rules(settings, guard, candidate)
        .map(|(index, rule, plan)| FocusMatch {
            index,
            rule: rule.selector.value().to_owned(),
            plan: plan.to_owned(),
        })
        .collect()
}

pub(crate) fn running_matches(
    settings: &ByRunningAppSettings,
    process_guard: &ProcessGuardSettings,
) -> Result<ByRunningAppPreview, String> {
    let mut observations = CycleObservations::default();
    let current_process_id = observations.current_process_id();
    let current_session_id = observations
        .process_session_id(current_process_id)
        .ok_or_else(|| "Could not determine the current Windows session.".to_owned())?;
    let processes = observations.processes()?;
    Ok(preview_rule_processes(
        settings,
        process_guard,
        &processes,
        current_process_id,
        current_session_id,
        |id| observations.process_session_id(id),
        |row| observations.observed_process_executable_path(row),
    ))
}
