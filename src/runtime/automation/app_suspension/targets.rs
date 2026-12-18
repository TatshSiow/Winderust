//! Acquire only the evidence needed for App Suspension and report rule coverage.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    config::{normalize_path_slashes, AppSuspensionSettings, ProcessGuardSettings},
    features::watchdog::app_suspension::targets::{self as policy, Candidate, ImageMatch},
    foreground::{
        process_list::{catalog_process_executable_path, verified_process_executable_path},
        process_session_id, same_executable_path,
    },
    runtime::observations::{CycleObservations, ExecutableObservations},
};

use super::{matching_process_path, AppSuspensionManager, TargetProcess, WakePolicy};
pub(super) use crate::features::watchdog::app_suspension::targets::TargetContext;

pub(super) enum TargetObservationFailure {
    ProcessList(String),
    ForegroundUnknown,
    VisibleWindowsUnknown(Vec<u32>),
}

impl AppSuspensionManager {
    pub(super) fn match_targets(
        &mut self,
        settings: &AppSuspensionSettings,
        guard: &ProcessGuardSettings,
        context: TargetContext,
        manual_freeze_processes: &[String],
        observations: &mut CycleObservations,
    ) -> Result<BTreeMap<u32, TargetProcess>, TargetObservationFailure> {
        let foreground_process_id = context.foreground_process_id;
        let rules = policy::enabled_rules(settings, guard);
        let setup_policy = settings.window_policy();
        let window_owners = rules
            .clone()
            .any(|rule| policy::needs_visibility(rule.window_policy.unwrap_or(setup_policy)))
            .then(|| observations.visible_window_process_ids());
        let read_owners = observations.window_owner_reader();
        let processes = observations
            .processes_for_path_matching(|process| {
                process.id == foreground_process_id
                    || policy::matches_enabled_name(
                        rules.clone(),
                        &process.name,
                        &ExecutableObservations,
                    )
            })
            .map_err(TargetObservationFailure::ProcessList)?;
        let foreground_executable_path =
            catalog_process_executable_path(&processes, foreground_process_id)
                .ok_or(TargetObservationFailure::ForegroundUnknown)?;
        let is_focused = |process_id, executable_path: &str| {
            should_skip_foreground_process(
                process_id,
                Path::new(executable_path),
                foreground_process_id,
                &foreground_executable_path,
            )
        };
        let visible_processes = match window_owners {
            Some(Ok(window_owners)) => Some(read_owners(&processes, window_owners)),
            Some(Err(_)) => {
                return Err(TargetObservationFailure::VisibleWindowsUnknown(
                    self.targets_to_release_without_visibility(
                        settings,
                        foreground_process_id,
                        &foreground_executable_path,
                    ),
                ));
            }
            None => None,
        };
        let mut target_processes = BTreeMap::new();
        let mut running_apps = BTreeSet::new();
        let mut unresolved = Vec::new();

        for process in processes.iter() {
            let name = process.name.as_str();
            let candidate =
                context.candidate(process, guard, rules.clone(), &ExecutableObservations);
            let candidate = match candidate {
                Candidate::VerifyImage(generation)
                    if !context.allow_cross_session_process_control =>
                {
                    context.in_session(generation, process_session_id(process.id))
                }
                other => other,
            };
            let creation_time = match candidate {
                Candidate::Skip => continue,
                Candidate::Unresolved => {
                    unresolved.push((name, process.image_path.as_deref()));
                    continue;
                }
                Candidate::VerifyImage(generation) => generation,
            };
            let image = verified_process_executable_path(process);
            let (executable_path, rule) =
                match policy::match_image(settings, image.as_deref(), &ExecutableObservations) {
                    ImageMatch::Skip => continue,
                    ImageMatch::Unresolved => {
                        unresolved.push((name, None));
                        continue;
                    }
                    ImageMatch::Matched(path, rule) => (path, rule),
                };
            let window = rule.window_policy.unwrap_or(setup_policy);
            let eligible = policy::window_allows_suspension(
                window,
                is_focused(process.id, executable_path),
                || {
                    visible_processes.as_ref().is_some_and(|visible| {
                        visible.contains(process.id, Path::new(executable_path))
                    })
                },
            );
            running_apps.insert(normalize_path_slashes(executable_path).into_owned());
            if !eligible {
                if let Some(requested_path) =
                    matching_process_path(manual_freeze_processes, executable_path)
                {
                    self.record_manual_freeze_result(
                        requested_path,
                        Err(rust_i18n::t!("app_suspension.window_state_blocks_suspend")
                            .into_owned()),
                    );
                }
                continue;
            }

            target_processes.insert(
                process.id,
                TargetProcess {
                    process_name: process.name.clone(),
                    executable_path: executable_path.to_owned(),
                    creation_time,
                    is_service_account: process.is_service_account,
                    wake: WakePolicy::from_rule(settings, rule),
                },
            );
        }
        self.running_apps = running_apps;
        let observed_targets = rules
            .filter(|rule| policy::fully_observed(rule, &unresolved, &ExecutableObservations))
            .map(|rule| rule.selector.value());
        if !self.observed_rule_paths.as_ref().is_some_and(|paths| {
            paths
                .iter()
                .map(String::as_str)
                .eq(observed_targets.clone())
        }) {
            self.observed_rule_paths = Some(observed_targets.map(str::to_owned).collect());
        }

        Ok(target_processes)
    }

    fn targets_to_release_without_visibility(
        &self,
        settings: &AppSuspensionSettings,
        foreground_process_id: u32,
        foreground_executable_path: &Path,
    ) -> Vec<u32> {
        self.suspended
            .iter()
            .filter_map(|(&id, process)| {
                policy::release_without_visibility(
                    settings,
                    process.manual,
                    &process.executable_path,
                    || {
                        should_skip_foreground_process(
                            id,
                            &process.executable_path,
                            foreground_process_id,
                            foreground_executable_path,
                        )
                    },
                    &ExecutableObservations,
                )
                .then_some(id)
            })
            .collect()
    }
}

pub(super) fn should_skip_foreground_process(
    process_id: u32,
    executable_path: &Path,
    foreground_process_id: u32,
    foreground_executable_path: &Path,
) -> bool {
    process_id == foreground_process_id
        || same_executable_path(executable_path, foreground_executable_path)
}
