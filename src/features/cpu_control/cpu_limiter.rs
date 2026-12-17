use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

mod affinity;

pub(crate) use affinity::{AffinityLimiter, AffinityLimiterCycle, CpuLimiterAffinityStatus};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{
        CpuLimiterRule, CpuLimiterSettings, ExecutableIdentity, ExecutableSelector,
        PowerSourceProfile, ProcessGuardSettings, ProcessRuleMode,
    },
    control::{
        cpu_limiter::{
            CpuLimiterActivation, CpuLimiterController, CpuLimiterTarget, CpuLimiterTargetError,
            CpuLimiterTargetObservation,
        },
        process::ProcessTargetKey,
        suspension::SuspensionTarget,
    },
    foreground::{
        process_failure_key,
        process_list::{power_profile_executable_path_key, verified_process_executable_path},
        ProcessInfo,
    },
    process_values::SuspensionError,
    rules::{execution_failure_suppression_threshold, ExecutionFailureTracker},
    runtime::observations::CycleObservations,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuLimiterSnapshot {
    pub(crate) source: Option<PowerSourceProfile>,
    pub enabled: bool,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub(crate) release_pending: bool,
    pub scanned_processes: usize,
    pub limited_processes: usize,
    pub tracked_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub(crate) active_limits: Vec<(String, CpuLimiterActivation)>,
    pub(crate) active_affinity: Vec<(String, CpuLimiterAffinityStatus)>,
    pub(crate) restore_pending_apps: Vec<String>,
    pub failed_apps: Vec<String>,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct CpuLimiterManager {
    limited: BTreeMap<ProcessTargetKey, LimitedProcess>,
    failure_suppression: ExecutionFailureTracker,
    release_pending: bool,
}

struct LimitedProcess {
    process_id: u32,
    process_name: String,
    executable_path: String,
}

struct SelectedTarget {
    control: CpuLimiterTarget,
    process_name: String,
    executable_path: String,
}

pub(crate) struct DutyLimiterCycle<'a> {
    pub(crate) settings: &'a CpuLimiterSettings,
    pub(crate) process_guard: &'a ProcessGuardSettings,
    pub(crate) automation_enabled: bool,
    pub(crate) allow_cross_session_process_control: bool,
    pub(crate) affinity_targets: &'a BTreeSet<ProcessTargetKey>,
}

impl CpuLimiterManager {
    pub(crate) fn update(
        &mut self,
        controller: &mut CpuLimiterController,
        cycle: DutyLimiterCycle<'_>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> CpuLimiterSnapshot {
        let DutyLimiterCycle {
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            affinity_targets,
        } = cycle;
        if !automation_enabled || !settings.enabled {
            return self.clear(controller, action_log, false);
        }
        if !has_duty_cycle_limits(settings) {
            self.failure_suppression.clear();
            return self.clear(controller, action_log, true);
        }

        let needs_foreground = requires_foreground_observation(settings);
        let foreground_process_id = needs_foreground
            .then(|| observations.foreground_process_id())
            .flatten();
        if needs_foreground && foreground_process_id.is_none() {
            return self.paused(controller, action_log);
        }

        let needs_visible_windows = requires_visible_window_observation(settings);
        let visible_window_process_ids = if needs_visible_windows {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                return self.paused(controller, action_log);
            };
            Some(process_ids)
        } else {
            None
        };

        let current_process_id = std::process::id();
        let current_session_id = if allow_cross_session_process_control {
            None
        } else {
            let Some(session_id) = observations.current_session_id() else {
                return self.paused(controller, action_log);
            };
            Some(session_id)
        };
        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                let mut snapshot = self.paused(controller, action_log);
                snapshot.last_error.get_or_insert(error);
                return snapshot;
            }
        };
        let foreground_executable_path =
            foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
        if needs_foreground && foreground_executable_path.is_none() {
            return self.paused(controller, action_log);
        }
        self.release_pending = false;

        let scanned_processes = processes.len();
        let visible_processes = visible_window_process_ids
            .map(|owners| observations.visible_apps_for_owners(&processes, owners));
        let processes_by_id = processes
            .iter()
            .map(|process| (process.id, process))
            .collect::<BTreeMap<_, _>>();
        let mut skipped_processes = 0;
        let mut auto_excluded_processes = BTreeSet::new();
        let mut selected = BTreeMap::new();
        let mut active_failure_keys = BTreeSet::new();
        for (index, process) in processes.iter().enumerate() {
            let (Some(creation_time), Some(executable_path)) = (
                process.creation_time,
                verified_process_executable_path(process),
            ) else {
                continue;
            };
            let Some(rule) = matching_rule(settings, &executable_path)
                .filter(|rule| rule.affinity_limit.is_none())
            else {
                continue;
            };
            if affinity_targets.contains(&ProcessTargetKey::new(
                process.id,
                creation_time,
                &executable_path,
            )) {
                continue;
            }
            let (focus, visible_window) = observations.process_window_flags(
                index,
                process,
                &executable_path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
                visible_processes.as_deref(),
            );
            let executable_path = executable_path.to_string_lossy().into_owned();
            let failure_key = process_failure_key(&executable_path);
            active_failure_keys.insert(failure_key);
            if !eligible_process(
                process,
                current_process_id,
                current_session_id,
                process_guard,
            ) {
                skipped_processes += 1;
                continue;
            }
            let Some(allowed_cpu_time_percent) =
                resolved_allowed_cpu_time_percent(settings, rule, focus, visible_window)
            else {
                continue;
            };
            if self.is_suppressed(
                &process.name,
                &executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            let mut suspension_target = SuspensionTarget::automatic(
                process.id,
                process.name.clone(),
                Path::new(&executable_path).to_path_buf(),
                creation_time,
                process.is_service_account,
            );
            suspension_target.process = suspension_target.process.with_process_guard(process_guard);
            selected.insert(
                suspension_target.key(),
                SelectedTarget {
                    control: CpuLimiterTarget {
                        suspension_target,
                        allowed_cpu_time_percent,
                        allow_cross_session_process_control,
                        ancestor_process_ids: verified_ancestor_process_ids(
                            process,
                            &processes_by_id,
                        ),
                    },
                    process_name: process.name.clone(),
                    executable_path,
                },
            );
        }
        self.failure_suppression.retain_keys(&active_failure_keys);

        let controls = selected
            .values()
            .map(|target| target.control.clone())
            .collect();
        match controller.replace_targets_with_inventory(controls, Some(&processes_by_id)) {
            Ok(expired) => {
                // Exited children need no restore operation.
                for key in expired {
                    self.limited.remove(&key);
                }
            }
            Err(error) => {
                self.limited.clear();
                return CpuLimiterSnapshot {
                    enabled: true,
                    scanned_processes,
                    tracked_processes: selected.len(),
                    failed_apps: selected
                        .values()
                        .map(|target| target.executable_path.clone())
                        .collect(),
                    skipped_processes,
                    last_error: Some(error),
                    ..Default::default()
                };
            }
        }

        let mut failed_apps = BTreeSet::new();
        let mut failed_keys = BTreeSet::new();
        let mut last_error = None;
        let mut failed_processes = 0;
        match controller.drain_failures() {
            Ok(failures) => {
                for failure in failures {
                    let key = failure.suspension_target.key();
                    let executable_path = failure
                        .suspension_target
                        .process
                        .executable_path
                        .to_string_lossy()
                        .into_owned();
                    let process_name = failure.suspension_target.process.name.clone();
                    self.track_target_failure(&executable_path, &failure.error);
                    if failure.error.should_report() {
                        failed_apps.insert(executable_path.clone());
                        failed_processes += 1;
                        last_error = Some(failure.error.to_string());
                        action_log.record(
                            ActionLogFeature::CpuLimiter,
                            Some(failure.suspension_target.process.id),
                            process_name,
                            ActionLogResult::Failed,
                            failure.error.to_string(),
                        );
                    } else {
                        skipped_processes += 1;
                    }
                    failed_keys.insert(key);
                }
            }
            Err(error) => {
                self.limited.clear();
                return CpuLimiterSnapshot {
                    enabled: true,
                    scanned_processes,
                    tracked_processes: selected.len(),
                    failed_apps: selected
                        .values()
                        .map(|target| target.executable_path.clone())
                        .collect(),
                    skipped_processes,
                    last_error: Some(error),
                    ..Default::default()
                };
            }
        }

        let tracked_processes = selected.len();
        selected.retain(|key, _| !failed_keys.contains(key));
        let mut by_key = match controller.target_observations() {
            Ok(by_key) => {
                retain_owned_limits(
                    &mut self.limited,
                    &selected,
                    |key| by_key.contains_key(key),
                    action_log,
                );
                by_key
            }
            Err(error) => {
                last_error.get_or_insert(error);
                BTreeMap::new()
            }
        };
        let mut active_limits = Vec::new();
        let mut restore_pending_apps = BTreeSet::new();
        for (key, target) in selected {
            let activation = match by_key.remove(&key) {
                Some(CpuLimiterTargetObservation::Active(activation)) => activation,
                Some(CpuLimiterTargetObservation::ReleasePending) => {
                    restore_pending_apps.insert(target.executable_path);
                    continue;
                }
                None => continue,
            };
            active_limits.push((target.executable_path.clone(), activation));
            if !self.limited.contains_key(&key) {
                action_log.record(
                    ActionLogFeature::CpuLimiter,
                    Some(target.control.suspension_target.process.id),
                    target.process_name.clone(),
                    ActionLogResult::Applied,
                    limiter_activation_detail(activation),
                );
            }
            self.limited.insert(
                key,
                LimitedProcess {
                    process_id: target.control.suspension_target.process.id,
                    process_name: target.process_name,
                    executable_path: target.executable_path,
                },
            );
        }

        for executable_path in settings
            .rules
            .iter()
            .filter_map(|rule| rule.selector.exact_path().map(str::trim_start))
        {
            if self
                .failure_suppression
                .has_key_failure(&process_failure_key(executable_path))
                && !self.limited.values().any(|process| {
                    crate::foreground::same_executable_path(
                        Path::new(&process.executable_path),
                        Path::new(executable_path),
                    )
                })
            {
                failed_apps.insert(executable_path.to_owned());
            }
        }
        CpuLimiterSnapshot {
            source: None,
            enabled: true,
            observation_paused: false,
            waiting_for_power_source: false,
            release_pending: false,
            scanned_processes,
            limited_processes: active_limits.len(),
            failed_apps: failed_apps.into_iter().collect(),
            tracked_processes,
            skipped_processes,
            failed_processes,
            active_limits,
            active_affinity: Vec::new(),
            restore_pending_apps: restore_pending_apps.into_iter().collect(),
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
            last_error,
        }
    }

    pub(crate) fn paused(
        &mut self,
        controller: &mut CpuLimiterController,
        action_log: &mut ActionLog,
    ) -> CpuLimiterSnapshot {
        let mut snapshot = self.clear(controller, action_log, true);
        snapshot.observation_paused = true;
        snapshot
    }

    fn clear(
        &mut self,
        controller: &mut CpuLimiterController,
        action_log: &mut ActionLog,
        enabled: bool,
    ) -> CpuLimiterSnapshot {
        let mut last_error = controller.replace_targets(Vec::new()).err();
        let mut release_error = None;
        if let Ok(failures) = controller.drain_failures() {
            for failure in failures {
                let error = failure.error.to_string();
                action_log.record(
                    ActionLogFeature::CpuLimiter,
                    Some(failure.suspension_target.process.id),
                    failure.suspension_target.process.name,
                    ActionLogResult::Failed,
                    format!("Release retry pending: {error}"),
                );
                release_error = Some(error);
            }
        }
        match controller.managed_target_keys() {
            Ok(keys) => {
                self.release_pending = !keys.is_empty();
                retain_owned_limits(
                    &mut self.limited,
                    &BTreeMap::new(),
                    |key| keys.contains(key),
                    action_log,
                );
            }
            Err(error) => {
                last_error.get_or_insert(error);
                self.release_pending = true;
            }
        }
        CpuLimiterSnapshot {
            enabled,
            release_pending: self.release_pending,
            last_error: release_error
                .filter(|_| self.release_pending)
                .or(last_error),
            ..Default::default()
        }
    }

    pub(crate) fn release_pending(&self) -> bool {
        self.release_pending
    }

    fn track_target_failure(&mut self, executable_path: &str, error: &CpuLimiterTargetError) {
        fn attributable_to_target(error: &CpuLimiterTargetError) -> bool {
            match error {
                CpuLimiterTargetError::Job(
                    SuspensionError::Recovery(_) | SuspensionError::IdentityUnavailable(_),
                )
                | CpuLimiterTargetError::Recovery(_) => false,
                CpuLimiterTargetError::Process(cause) if !cause.is_target_failure() => false,
                CpuLimiterTargetError::Rollback { cause, rollback } => {
                    attributable_to_target(cause) || attributable_to_target(rollback)
                }
                _ => error.should_report(),
            }
        }

        if error.is_access_denied() {
            self.failure_suppression
                .suppress_process_failure(executable_path);
        } else if attributable_to_target(error) {
            self.failure_suppression
                .record_process_failure(executable_path);
        }
    }

    fn is_suppressed(
        &mut self,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = self
            .failure_suppression
            .process_suppression(executable_path);
        if !suppression.suppressed {
            return false;
        }
        auto_excluded_processes.insert(executable_path.to_owned());
        if suppression.newly_suppressed {
            action_log.record(
                ActionLogFeature::CpuLimiter,
                None,
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying CPU Limiter after {} failed attempts.",
                    execution_failure_suppression_threshold()
                ),
            );
        }
        true
    }
}

fn limiter_activation_detail(activation: CpuLimiterActivation) -> String {
    let (allowed_cpu_time_percent, detail) = match activation {
        CpuLimiterActivation::Job(percent) => (percent, ""),
        CpuLimiterActivation::AncestorJob(_) => {
            return "Managed under its ancestor app group's CPU Limiter target.".to_owned();
        }
        CpuLimiterActivation::ThreadFallback(percent) => (
            percent,
            " Automatic thread fallback was used because Windows kept the app in another Job Object.",
        ),
    };
    format!("Set the managed app group's Allowed CPU Time target to {allowed_cpu_time_percent}%.{detail}")
}

fn eligible_process(
    process: &ProcessInfo,
    self_id: u32,
    session: Option<u32>,
    process_guard: &ProcessGuardSettings,
) -> bool {
    process.id != 0
        && process.id != self_id
        && process.is_critical == Some(false)
        && process.can_set_information
        && process.is_service_account == Some(false)
        && process.session_id.is_some_and(|session| session != 0)
        && !process_guard.excludes(&process.name)
        && session.is_none_or(|session| process.session_id == Some(session))
}

fn valid_rule(rule: &CpuLimiterRule) -> bool {
    rule.enabled
        && rule.selector.is_configured()
        && (rule.affinity_limit.is_some() || rule.has_valid_allowed_cpu_time())
}

fn valid_duty_rule(rule: &CpuLimiterRule) -> bool {
    rule.affinity_limit.is_none() && valid_rule(rule)
}

pub(crate) fn matching_rule<'a>(
    settings: &'a CpuLimiterSettings,
    executable_path: &Path,
) -> Option<&'a CpuLimiterRule> {
    matching_rule_with(settings, executable_path, &ExecutableObservations)
}

fn matching_rule_with<'a>(
    settings: &'a CpuLimiterSettings,
    executable_path: &Path,
    identity: &impl ExecutableIdentity,
) -> Option<&'a CpuLimiterRule> {
    // An explicit path rule can pause the limit for one installation of a name match.
    ExecutableSelector::select_rule(&settings.rules, executable_path, identity, |rule| {
        (rule.selector.exact_path().is_some() || valid_rule(rule)).then_some(&rule.selector)
    })
    .ok()
    .flatten()
    .filter(|rule| valid_rule(rule))
}

fn resolved_allowed_cpu_time_percent(
    settings: &CpuLimiterSettings,
    rule: &CpuLimiterRule,
    focus: bool,
    visible_window: bool,
) -> Option<u8> {
    let (mode, custom, page_default) = if focus {
        (
            rule.focus_mode,
            rule.focus_allowed_cpu_time_percent,
            Some(settings.focus_allowed_cpu_time_percent),
        )
    } else if visible_window {
        (
            rule.visible_window_mode,
            rule.visible_window_allowed_cpu_time_percent,
            Some(settings.visible_window_allowed_cpu_time_percent),
        )
    } else {
        (
            rule.background_mode,
            rule.background_allowed_cpu_time_percent,
            Some(settings.background_allowed_cpu_time_percent),
        )
    };
    match mode {
        ProcessRuleMode::Default => page_default,
        ProcessRuleMode::Enabled => Some(custom),
        ProcessRuleMode::Disabled => None,
    }
    // A 100% target applies no CPU time cap and creates no limiter schedule.
    .filter(|percent| (1..=99).contains(percent))
}

pub(crate) fn requires_foreground_observation(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .filter(|rule| valid_duty_rule(rule))
        .any(|rule| {
            let focus = resolved_allowed_cpu_time_percent(settings, rule, true, false);
            focus != resolved_allowed_cpu_time_percent(settings, rule, false, true)
                || focus != resolved_allowed_cpu_time_percent(settings, rule, false, false)
        })
}

pub(crate) fn has_finite_limits(settings: &CpuLimiterSettings) -> bool {
    has_duty_cycle_limits(settings) || has_affinity_rules(settings)
}

pub(crate) fn has_affinity_rules(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .any(|rule| valid_rule(rule) && rule.affinity_limit.is_some())
}

pub(crate) fn has_duty_cycle_limits(settings: &CpuLimiterSettings) -> bool {
    settings.rules.iter().any(|rule| {
        valid_duty_rule(rule)
            && [(true, false), (false, true), (false, false)]
                .into_iter()
                .any(|(focus, visible_window)| {
                    resolved_allowed_cpu_time_percent(settings, rule, focus, visible_window)
                        .is_some()
                })
    })
}

pub(crate) fn same_limit_policy(ac: &CpuLimiterSettings, battery: &CpuLimiterSettings) -> bool {
    fn resolved_rules(
        settings: &CpuLimiterSettings,
    ) -> impl Iterator<
        Item = (
            &crate::config::ExecutableSelector,
            Option<&crate::config::CpuLimiterAffinityLimit>,
            [Option<u8>; 3],
        ),
    > {
        let has_name_targets = settings
            .rules
            .iter()
            .any(|rule| rule.selector.exact_path().is_none() && valid_rule(rule));
        settings
            .rules
            .iter()
            .filter(move |rule| {
                valid_rule(rule)
                    || (has_name_targets
                        && rule
                            .selector
                            .exact_path()
                            .is_some_and(|path| Path::new(path.trim_start()).is_absolute()))
            })
            .map(|rule| {
                let enabled = valid_rule(rule);
                (
                    &rule.selector,
                    rule.affinity_limit.as_ref().filter(|_| enabled),
                    [(true, false), (false, true), (false, false)].map(|(focused, visible)| {
                        if !enabled || rule.affinity_limit.is_some() {
                            None
                        } else {
                            resolved_allowed_cpu_time_percent(settings, rule, focused, visible)
                        }
                    }),
                )
            })
    }
    let mut battery_rules = resolved_rules(battery);
    resolved_rules(ac).all(|(target, affinity, limits)| {
        battery_rules
            .next()
            .is_some_and(|(other_target, other_affinity, other_limits)| {
                let same_target = match (target.exact_path(), other_target.exact_path()) {
                    (Some(path), Some(other)) => {
                        power_profile_executable_path_key(path.trim_start())
                            == power_profile_executable_path_key(other.trim_start())
                    }
                    (None, None) => target.same_target(other_target, &ExecutableObservations),
                    _ => false,
                };
                same_target && affinity == other_affinity && limits == other_limits
            })
    }) && battery_rules.next().is_none()
}

fn requires_visible_window_observation(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .filter(|rule| valid_duty_rule(rule))
        .any(|rule| {
            resolved_allowed_cpu_time_percent(settings, rule, false, true)
                != resolved_allowed_cpu_time_percent(settings, rule, false, false)
        })
}

fn retain_owned_limits(
    limited: &mut BTreeMap<ProcessTargetKey, LimitedProcess>,
    selected: &BTreeMap<ProcessTargetKey, SelectedTarget>,
    has_managed_key: impl Fn(&ProcessTargetKey) -> bool,
    action_log: &mut ActionLog,
) {
    limited.retain(|key, process| {
        if selected.contains_key(key) || has_managed_key(key) {
            return true;
        }
        action_log.record(
            ActionLogFeature::CpuLimiter,
            Some(process.process_id),
            std::mem::take(&mut process.process_name),
            ActionLogResult::Restored,
            "Released the CPU Limiter duty cycle.".to_owned(),
        );
        false
    });
}

fn verified_ancestor_process_ids(
    process: &ProcessInfo,
    processes_by_id: &BTreeMap<u32, &ProcessInfo>,
) -> Vec<u32> {
    let mut ancestors = Vec::new();
    let mut seen = BTreeSet::from([process.id]);
    let mut child = process;
    while let Some(parent_id) = child.parent_id {
        if !seen.insert(parent_id) {
            break;
        }
        let Some(parent) = processes_by_id.get(&parent_id).copied() else {
            break;
        };
        let (Some(child_created), Some(parent_created)) =
            (child.creation_time, parent.creation_time)
        else {
            break;
        };
        if child_created < parent_created {
            break;
        }
        ancestors.push(parent_id);
        child = parent;
    }
    ancestors
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::config::ProcessRuleMode;
    use crate::control::suspension::SuspensionController;
    use crate::foreground::ProcessInfo;
    use crate::process_values::ProcessControlError;

    fn limited_process(process_id: u32) -> (ProcessTargetKey, LimitedProcess) {
        let executable_path = Path::new(r"C:\Apps\encoder.exe").to_path_buf();
        let target = SuspensionTarget::automatic(
            process_id,
            "encoder.exe".to_owned(),
            executable_path.clone(),
            u64::from(process_id),
            Some(false),
        );
        (
            target.key(),
            LimitedProcess {
                process_id,
                process_name: "encoder.exe".to_owned(),
                executable_path: executable_path.to_string_lossy().into_owned(),
            },
        )
    }

    fn rule() -> CpuLimiterRule {
        CpuLimiterRule {
            enabled: true,
            selector: r"C:\Apps\encoder.exe".into(),
            focus_mode: ProcessRuleMode::Default,
            visible_window_mode: ProcessRuleMode::Default,
            background_mode: ProcessRuleMode::Default,
            focus_allowed_cpu_time_percent: 50,
            visible_window_allowed_cpu_time_percent: 50,
            background_allowed_cpu_time_percent: 50,
            affinity_limit: None,
        }
    }

    #[test]
    fn recovery_failures_are_reportable_without_suppressing_cpu_limiter_targets() {
        use crate::action_log::MUTATION_RECOVERY_BLOCKED;

        let mut manager = CpuLimiterManager::default();
        let path = r"C:\Apps\encoder.exe";
        let job = SuspensionError::Recovery(MUTATION_RECOVERY_BLOCKED.into());
        let thread = CpuLimiterTargetError::Recovery(MUTATION_RECOVERY_BLOCKED.into());
        let verification = ProcessControlError::IdentityUnavailable("thread fallback".into());
        let unverified_job = SuspensionError::IdentityUnavailable("job membership".into());
        let cleanup = CpuLimiterTargetError::Rollback {
            cause: Box::new(job.clone().into()),
            rollback: Box::new(verification.clone().into()),
        };
        for error in [
            thread,
            job.into(),
            cleanup,
            verification.into(),
            unverified_job.clone().into(),
        ] {
            assert!(error.should_report());
            manager.track_target_failure(path, &error);
        }
        assert!(manager.failure_suppression.is_empty());

        let mixed = CpuLimiterTargetError::Rollback {
            cause: Box::new(CpuLimiterTargetError::Recovery("commit failed".into())),
            rollback: Box::new(SuspensionError::Failed("thaw failed".into()).into()),
        };
        manager.track_target_failure(path, &mixed);
        assert!(!manager.failure_suppression.is_empty());
        let history = manager.failure_suppression.clone();
        manager.track_target_failure(path, &unverified_job.into());
        assert_eq!(manager.failure_suppression, history);
        manager.track_target_failure(path, &SuspensionError::AccessDenied.into());
        assert!(
            manager
                .failure_suppression
                .process_suppression(path)
                .suppressed
        );
    }

    #[test]
    fn disabling_process_guard_keeps_cpu_limiter_session_and_service_safety() {
        let mut process = ProcessInfo {
            id: 7,
            creation_time: Some(7),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "audiodg.exe".into(),
            image_path: Some(Path::new(r"C:\Fixture\audiodg.exe").to_path_buf()),
        };
        let mut guard = ProcessGuardSettings::default();
        assert!(!eligible_process(&process, 99, Some(1), &guard));
        guard.set_enabled(&process.name, false);
        assert!(eligible_process(&process, 99, Some(1), &guard));
        process.is_service_account = Some(true);
        assert!(!eligible_process(&process, 99, None, &guard));
        process.is_service_account = Some(false);
        process.session_id = Some(0);
        assert!(!eligible_process(&process, 99, None, &guard));
    }

    #[test]
    fn matching_rule_preserves_literal_executable_path_suffix() {
        let ordinary = r"C:\Apps\encoder.exe";
        let distinct = concat!(r"C:\Apps\encoder.exe", "\u{3000}");
        let mut rule = rule();
        rule.selector = format!(" {distinct}").into();
        let mut settings = CpuLimiterSettings {
            rules: vec![rule],
            ..Default::default()
        };

        assert!(matching_rule(&settings, Path::new(ordinary)).is_none());
        assert!(matching_rule(&settings, Path::new(distinct)).is_some());
        settings.rules[0].selector = ordinary.into();
        assert!(matching_rule(&settings, Path::new(ordinary)).is_some());
        assert!(matching_rule(&settings, Path::new(distinct)).is_none());
    }

    #[test]
    fn a_disabled_path_overrides_name_limits_without_releasing_other_installations() {
        let exact = CpuLimiterRule {
            enabled: false,
            ..rule()
        };
        let name = |name| CpuLimiterRule {
            selector: crate::config::ExecutableSelector::from_name(name).unwrap(),
            ..rule()
        };
        let settings = CpuLimiterSettings {
            rules: vec![name("enc*.exe"), name("encoder.exe"), exact],
            ..Default::default()
        };
        let uncertain = crate::config::executable_identity::ComparisonFixture {
            name: Some(true),
            path: None,
        };
        assert!(
            matching_rule_with(&settings, Path::new(r"C:\Apps\ENCODER.exe"), &uncertain).is_none()
        );
        assert!(matching_rule(&settings, Path::new(r"C:\Apps\encoder.exe")).is_none());
        assert_eq!(
            matching_rule(&settings, Path::new(r"D:\Other\Encoder.EXE")),
            Some(&settings.rules[1])
        );
        assert_eq!(
            matching_rule(&settings, Path::new(r"D:\Other\enc64.exe")),
            Some(&settings.rules[0])
        );
        let mut without_override = settings.clone();
        without_override.rules.pop();
        assert!(!same_limit_policy(&settings, &without_override));
    }

    impl CpuLimiterManager {
        pub(crate) fn test_allowed_cpu_time(focus: bool, visible: bool) -> Option<u8> {
            let settings = CpuLimiterSettings {
                enabled: true,
                focus_allowed_cpu_time_percent: 100,
                visible_window_allowed_cpu_time_percent: 60,
                background_allowed_cpu_time_percent: 25,
                rules: Vec::new(),
            };
            let mut rule = rule();
            rule.focus_mode = ProcessRuleMode::Enabled;
            rule.visible_window_mode = ProcessRuleMode::Enabled;
            rule.background_mode = ProcessRuleMode::Enabled;
            rule.focus_allowed_cpu_time_percent = 75;
            rule.visible_window_allowed_cpu_time_percent = 50;
            rule.background_allowed_cpu_time_percent = 25;

            resolved_allowed_cpu_time_percent(&settings, &rule, focus, visible)
        }
    }

    #[test]
    fn detected_tier_selects_its_allowed_cpu_time() {
        assert_eq!(
            CpuLimiterManager::test_allowed_cpu_time(true, false),
            Some(75)
        );
        assert_eq!(
            CpuLimiterManager::test_allowed_cpu_time(false, true),
            Some(50)
        );
        assert_eq!(
            CpuLimiterManager::test_allowed_cpu_time(false, false),
            Some(25)
        );
    }

    #[test]
    fn detected_tier_groups_processes_from_the_same_app() {
        let app_path = Path::new(r"C:\Apps\Browser\browser.exe");
        let visible_process = ProcessInfo {
            id: 7,
            creation_time: Some(7),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "browser.exe".to_owned(),
            image_path: Some(Path::new("c:/apps/browser/browser.exe").to_path_buf()),
        };
        let sibling = ProcessInfo {
            id: 8,
            creation_time: Some(8),
            image_path: Some(app_path.to_path_buf()),
            ..visible_process.clone()
        };
        let mut pass = CycleObservations::with_processes(vec![visible_process, sibling])
            .with_visible_windows(BTreeSet::from([7]));
        let processes = pass.processes_with_paths().unwrap();
        let foreground_path = pass.foreground_path_in(&processes, 7);
        let owners = pass.visible_window_process_ids().unwrap();
        let visible = pass.visible_apps_for_owners(&processes, owners);

        assert_eq!(
            pass.process_window_flags(
                1,
                &processes[1],
                app_path,
                Some(7),
                foreground_path.as_deref(),
                Some(&visible),
            ),
            (true, false)
        );
        assert_eq!(
            pass.process_window_flags(1, &processes[1], app_path, Some(9), None, Some(&visible)),
            (false, true)
        );
    }

    #[test]
    fn tier_specific_percentages_require_tier_observations() {
        let mut rule = rule();
        rule.focus_mode = ProcessRuleMode::Enabled;
        rule.visible_window_mode = ProcessRuleMode::Enabled;
        rule.background_mode = ProcessRuleMode::Enabled;
        rule.focus_allowed_cpu_time_percent = 75;
        rule.visible_window_allowed_cpu_time_percent = 50;
        rule.background_allowed_cpu_time_percent = 25;
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 60,
            background_allowed_cpu_time_percent: 25,
            rules: vec![rule],
        };

        assert!(requires_foreground_observation(&settings));
        assert!(requires_visible_window_observation(&settings));
    }

    #[test]
    fn matching_focus_and_visible_tiers_still_require_foreground_when_background_differs() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 100,
            background_allowed_cpu_time_percent: 25,
            rules: vec![rule()],
        };

        assert!(requires_foreground_observation(&settings));
        assert!(requires_visible_window_observation(&settings));
    }

    #[test]
    fn unverified_foreground_executable_pauses_focus_dependent_limits() {
        let process_id = std::process::id();
        let process = ProcessInfo {
            id: process_id,
            creation_time: None,
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name: "test process".to_owned(),
            image_path: None,
        };
        let mut manager = CpuLimiterManager::default();
        let (key, limited) = limited_process(42);
        manager.limited.insert(key, limited);
        let mut controller =
            CpuLimiterController::new(Arc::new(Mutex::new(SuspensionController::default())))
                .unwrap();
        let mut action_log = ActionLog::default();
        let mut settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 25,
            background_allowed_cpu_time_percent: 25,
            rules: vec![rule()],
        };
        let mut update = |settings: &CpuLimiterSettings, foreground_source: fn() -> Option<u32>| {
            let mut observations = CycleObservations::with_processes(vec![process.clone()])
                .with_foreground_source(foreground_source);
            manager.update(
                &mut controller,
                DutyLimiterCycle {
                    process_guard: &Default::default(),
                    settings,
                    automation_enabled: true,
                    allow_cross_session_process_control: true,
                    affinity_targets: &BTreeSet::new(),
                },
                &mut observations,
                &mut action_log,
            )
        };

        let foreground = || Some(std::process::id());
        assert!(update(&settings, foreground).observation_paused);

        settings.visible_window_allowed_cpu_time_percent = 100;
        assert!(update(&settings, foreground).observation_paused);

        settings.focus_allowed_cpu_time_percent = 25;
        settings.visible_window_allowed_cpu_time_percent = 25;
        assert!(!requires_foreground_observation(&settings));
        assert!(!requires_visible_window_observation(&settings));
        let independent = update(&settings, || {
            panic!("uniform limits do not need foreground")
        });
        assert!(!independent.observation_paused);
        assert_eq!(independent.scanned_processes, 1);
        assert!(manager.limited.is_empty());
        let restored = action_log.entries();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].process_id, Some(42));
        assert_eq!(restored[0].result, ActionLogResult::Restored);
    }

    #[test]
    fn default_rule_uses_all_page_percentages_and_100_is_unlimited() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 75,
            visible_window_allowed_cpu_time_percent: 100,
            background_allowed_cpu_time_percent: 25,
            rules: Vec::new(),
        };
        let rule = rule();

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, true, false),
            Some(75)
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            Some(25)
        );
    }

    #[test]
    fn custom_and_unlimited_modes_override_page_percentages() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 60,
            background_allowed_cpu_time_percent: 25,
            rules: Vec::new(),
        };
        let mut rule = rule();

        rule.focus_mode = ProcessRuleMode::Enabled;
        rule.visible_window_mode = ProcessRuleMode::Disabled;
        rule.focus_allowed_cpu_time_percent = 100;

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, true, false),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            Some(25)
        );
    }

    #[test]
    fn invalid_page_percentages_do_not_reach_the_limiter() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 0,
            background_allowed_cpu_time_percent: 101,
            rules: Vec::new(),
        };
        let rule = rule();

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            None
        );
    }

    #[test]
    fn runnable_rule_percentages_are_limited_to_one_through_one_hundred() {
        let mut rule = rule();
        assert!(valid_rule(&rule));
        rule.focus_allowed_cpu_time_percent = 0;
        assert!(!valid_rule(&rule));
        rule.focus_allowed_cpu_time_percent = 1;
        rule.visible_window_allowed_cpu_time_percent = 100;
        assert!(valid_rule(&rule));
        rule.visible_window_allowed_cpu_time_percent = 101;
        assert!(!valid_rule(&rule));
        rule.visible_window_allowed_cpu_time_percent = 50;
        rule.background_allowed_cpu_time_percent = 0;
        assert!(!valid_rule(&rule));
    }

    #[test]
    fn only_confirmed_release_is_reported_as_restored() {
        let (key, process) = limited_process(42);
        let mut limited = BTreeMap::from([(key.clone(), process)]);
        let managed_keys = BTreeSet::from([key.clone()]);
        let mut action_log = ActionLog::default();

        retain_owned_limits(
            &mut limited,
            &BTreeMap::new(),
            |key| managed_keys.contains(key),
            &mut action_log,
        );

        assert!(limited.contains_key(&key));
        assert!(action_log.entries().is_empty());

        retain_owned_limits(&mut limited, &BTreeMap::new(), |_| false, &mut action_log);

        assert!(limited.is_empty());
        let entries = action_log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].process_id, Some(42));
        assert_eq!(entries[0].process_name, "encoder.exe");
        assert_eq!(entries[0].result, ActionLogResult::Restored);
    }

    #[test]
    fn child_target_records_its_verified_ancestor_chain() {
        let process = |id, parent_id| ProcessInfo {
            id,
            creation_time: Some(u64::from(id)),
            parent_id,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: format!("process-{id}.exe"),
            image_path: Some(format!(r"C:\Apps\process-{id}.exe").into()),
        };
        let processes = [process(1, None), process(2, Some(1)), process(3, Some(2))];
        let processes_by_id = processes
            .iter()
            .map(|process| (process.id, process))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(
            verified_ancestor_process_ids(&processes[2], &processes_by_id),
            vec![2, 1]
        );
    }

    #[test]
    fn activation_detail_identifies_automatic_thread_fallback_once() {
        assert_eq!(
            limiter_activation_detail(CpuLimiterActivation::Job(1)),
            "Set the managed app group's Allowed CPU Time target to 1%."
        );
        assert_eq!(
            limiter_activation_detail(CpuLimiterActivation::ThreadFallback(1)),
            "Set the managed app group's Allowed CPU Time target to 1%. Automatic thread fallback was used because Windows kept the app in another Job Object."
        );
        assert_eq!(
            limiter_activation_detail(CpuLimiterActivation::AncestorJob(1)),
            "Managed under its ancestor app group's CPU Limiter target."
        );
    }
}
