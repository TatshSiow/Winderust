//! Match verified process observations against saved App Suspension rules.

use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    config::{
        normalize_path_slashes, AppSuspensionRule, AppSuspensionSettings, ProcessGuardSettings,
    },
    features::priority_control::PriorityProcessTier,
    foreground::{
        process_list::{catalog_process_executable_path, verified_process_executable_path},
        process_session_id, same_executable_path,
    },
    runtime::observations::CycleObservations,
};

use super::{matching_process_path, AppSuspensionManager, TargetProcess, WakePolicy};

pub(super) struct TargetContext {
    pub(super) foreground_process_id: u32,
    pub(super) current_process_id: u32,
    pub(super) current_session_id: u32,
    pub(super) allow_cross_session_process_control: bool,
}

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
        let TargetContext {
            foreground_process_id,
            current_process_id,
            current_session_id,
            allow_cross_session_process_control,
        } = context;
        let rules = enabled_rules(settings, guard);
        let matches_enabled_name = |name: &str| {
            rules.clone().any(|rule| {
                rule.selector
                    .try_basename_match(name, &ExecutableObservations)
                    != Some(false)
            })
        };
        let setup_policy = settings.window_policy();
        let window_owners = rules
            .clone()
            .any(|rule| {
                let policy = rule.window_policy.unwrap_or(setup_policy);
                policy.suspend_visible_window_apps != policy.suspend_background_apps
            })
            .then(|| observations.visible_window_process_ids());
        let read_owners = observations.window_owner_reader();
        let processes = observations
            .processes_for_path_matching(|process| {
                process.id == foreground_process_id || matches_enabled_name(&process.name)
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
            if process.id == 0
                || process.id == current_process_id
                || guard.excludes(&process.name)
                || process.is_critical == Some(true)
                || process.session_id == Some(0)
                || process.is_service_account == Some(true)
            {
                continue;
            }

            let name = process.name.as_str();
            if !matches_enabled_name(name) {
                continue;
            }
            if process.is_critical.is_none()
                || process.creation_time.is_none()
                || process.session_id.is_none()
                || process.is_service_account.is_none()
            {
                if allow_cross_session_process_control
                    || process.session_id.is_none_or(|id| id == current_session_id)
                {
                    unresolved.push((name, process.image_path.as_deref()));
                }
                continue;
            }

            if !allow_cross_session_process_control {
                match process_session_id(process.id) {
                    Some(id) if id == current_session_id => {}
                    Some(_) => continue,
                    None => {
                        unresolved.push((name, process.image_path.as_deref()));
                        continue;
                    }
                }
            }
            let Some(executable_path) = verified_process_executable_path(process) else {
                unresolved.push((name, None));
                continue;
            };
            let Some(executable_path) = executable_path.to_str() else {
                continue;
            };
            let rule =
                match settings.matching_suspendable_app(executable_path, &ExecutableObservations) {
                    Ok(Some(rule)) => rule,
                    Ok(None) => continue,
                    Err(_) => {
                        // No permission to suspend and no evidence that this application is absent.
                        unresolved.push((name, None));
                        continue;
                    }
                };
            let policy = rule.window_policy.unwrap_or(setup_policy);

            let focused = is_focused(process.id, executable_path);
            let visible = !focused
                && policy.suspend_visible_window_apps != policy.suspend_background_apps
                && visible_processes.as_ref().is_some_and(|visible| {
                    visible.contains(process.id, Path::new(executable_path))
                });
            let tier = PriorityProcessTier::from_flags(focused, visible);
            let eligible = tier.select(
                false,
                policy.suspend_visible_window_apps,
                policy.suspend_background_apps,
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
                    creation_time: process.creation_time.unwrap_or_default(),
                    is_service_account: process.is_service_account,
                    wake: WakePolicy::from_rule(settings, rule),
                },
            );
        }
        self.running_apps = running_apps;
        let observed_targets = rules
            .filter(|rule| {
                !unresolved.iter().any(|(candidate, observed_path)| {
                    rule.selector
                        .try_basename_match(candidate, &ExecutableObservations)
                        != Some(false)
                        && observed_path.is_none_or(|path| {
                            rule.selector
                                .try_matches_path(path, &ExecutableObservations)
                                != Some(false)
                        })
                })
            })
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
                if process.manual {
                    return None;
                }
                if should_skip_foreground_process(
                    id,
                    &process.executable_path,
                    foreground_process_id,
                    foreground_executable_path,
                ) {
                    return Some(id);
                }
                let policy = settings
                    .window_policy_for(process.executable_path.to_str()?, &ExecutableObservations);
                (!policy.is_ok_and(|policy| {
                    policy.suspend_visible_window_apps || policy.suspend_background_apps
                }))
                .then_some(id)
            })
            .collect()
    }
}

fn enabled_rules<'a>(
    settings: &'a AppSuspensionSettings,
    guard: &'a crate::config::ProcessGuardSettings,
) -> impl Iterator<Item = &'a AppSuspensionRule> + Clone {
    settings.suspendable_apps.iter().filter(move |rule| {
        rule.enabled
            && rule.selector.is_configured()
            && rule.selector.exact_path().is_none_or(|path| {
                let path = path.trim_start();
                Path::new(path).file_name().is_some() && !guard.excludes(path)
            })
    })
}

pub(crate) fn has_enabled_rules(
    settings: &AppSuspensionSettings,
    guard: &crate::config::ProcessGuardSettings,
) -> bool {
    enabled_rules(settings, guard).next().is_some()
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
