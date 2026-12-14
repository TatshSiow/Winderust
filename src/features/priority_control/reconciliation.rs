//! Shared policy pass for I/O Priority, GPU Priority and Dynamic Priority Boost.
//! Finish selection and suppression before a controller releases or applies claims.

use std::{
    borrow::Cow,
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    action_log::{ActionLog, ActionLogFeature},
    config::{PriorityChildProtectionSettings, ProcessGuardSettings},
    control::process::{ProcessControlTarget, ProcessTargetKey},
    foreground::{
        process_list::{
            catalog_process_executable_path, normalize_path_slashes,
            verified_process_executable_path,
        },
        process_session_id, ProcessInfo, ProtectedProcesses,
    },
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::{
    classification::PriorityClassifier,
    failures::{check_process_suppression, retain_active_paths},
    PriorityProcessTier, PriorityTargetFilter,
};

pub(super) struct PriorityDetection {
    pub foreground: bool,
    pub visible_window: bool,
    pub foreground_differs: bool,
    pub child_protection: PriorityChildProtectionSettings,
}

pub(super) struct PriorityPause {
    pub reason: &'static str,
    pub error: Option<String>,
}

impl PriorityPause {
    fn new(reason: &'static str) -> Self {
        Self {
            reason,
            error: None,
        }
    }
}

pub(super) struct PriorityScan<'a> {
    processes: Arc<[ProcessInfo]>,
    filter: PriorityTargetFilter<'a>,
    detection: PriorityDetection,
    foreground_process_id: Option<u32>,
    foreground_path: Option<PathBuf>,
    visible: Arc<ProtectedProcesses>,
}

impl<'a> PriorityScan<'a> {
    pub fn capture(
        observations: &mut CycleObservations,
        process_guard: &'a ProcessGuardSettings,
        allow_cross_session: bool,
        foreground_process_id: Option<u32>,
        detection: PriorityDetection,
    ) -> Result<Self, PriorityPause> {
        let requires_focus = detection.foreground
            && (detection.child_protection.focused_app_children || detection.foreground_differs);
        if requires_focus && foreground_process_id.is_none() {
            return Err(PriorityPause::new("foreground app is unknown"));
        }

        let current_id = std::process::id();
        let session = process_session_id(current_id)
            .ok_or_else(|| PriorityPause::new("current Windows session is unknown"))?;
        let processes = observations
            .processes_with_paths()
            .map_err(|error| PriorityPause {
                reason: "process list unavailable",
                error: Some(error),
            })?;
        let visible = observations
            .priority_visible_processes(&processes, detection.visible_window)
            .map_err(|_| PriorityPause::new("visible windows are unavailable"))?;
        let foreground_path = foreground_process_id
            .filter(|_| detection.foreground)
            .and_then(|id| catalog_process_executable_path(&processes, id))
            .map(Cow::into_owned);
        if requires_focus && foreground_path.is_none() {
            return Err(PriorityPause::new("foreground app is unknown"));
        }
        Ok(Self {
            processes,
            filter: PriorityTargetFilter::new(
                current_id,
                (!allow_cross_session).then_some(session),
                process_guard,
            ),
            detection,
            foreground_process_id: foreground_process_id.filter(|_| foreground_path.is_some()),
            foreground_path,
            visible,
        })
    }

    /// A focus-sensitive override can still require a pause after the defaults
    /// agreed. Discard the entire selection in that case, including earlier matches.
    pub fn select<P: Copy + PartialEq>(
        &self,
        observations: &mut CycleObservations,
        previous: &PriorityCheckCache<P>,
        failures: &ExecutionFailureTracker,
        policy: impl Fn(&str, PriorityProcessTier, bool) -> Option<P>,
        mut observe_restriction: impl FnMut(&ProcessInfo) -> bool,
    ) -> Option<PriorityTargets<'_, P>> {
        let focus_unknown = self.detection.foreground && self.foreground_process_id.is_none();
        let observations_complete = !focus_unknown && observations.service_process_ids().is_ok();
        let mut classifier = PriorityClassifier::new(
            observations,
            &self.processes,
            self.foreground_process_id,
            self.foreground_path.as_deref(),
            &self.visible,
            self.detection.visible_window,
            self.detection.child_protection,
        );
        let mut targets = PriorityTargets {
            scanned_processes: self.processes.len(),
            by_pid: BTreeMap::new(),
            skipped_processes: 0,
            observations_complete,
        };
        for (index, process) in self.processes.iter().enumerate() {
            // Restrictions follow live instances even while a rule excludes them.
            let restricted = observe_restriction(process);
            if !self
                .filter
                .allows_set_information(process, || classifier.builtin_name(index, process))
            {
                continue;
            }
            let (Some(creation_time), Some(path)) = (process.creation_time, verified_path(process))
            else {
                continue;
            };
            let executable_path = Path::new(path.as_ref());
            let Some((tier, allow_default)) = classifier.classify(index, process, executable_path)
            else {
                continue;
            };
            let inputs = PolicyInputs {
                tier,
                allow_default,
            };
            let previous_policy = (observations_complete && !restricted)
                .then(|| previous.0.get(&process.id))
                .flatten()
                .filter(|checked| {
                    checked.matches_identity(creation_time, &path)
                        && checked.inputs == inputs
                        && !path_has_failure(failures, &path)
                })
                .map(|checked| checked.policy);
            let selected = previous_policy.or_else(|| policy(&path, tier, allow_default));
            if focus_unknown
                && selected != policy(&path, PriorityProcessTier::Foreground, allow_default)
            {
                return None;
            }
            if let Some(policy) = selected {
                if restricted {
                    targets.skipped_processes += 1;
                    continue;
                }
                targets.by_pid.insert(
                    process.id,
                    PriorityTarget {
                        process,
                        creation_time,
                        path,
                        policy,
                        inputs,
                    },
                );
            }
        }
        Some(targets)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PolicyInputs {
    tier: PriorityProcessTier,
    allow_default: bool,
}

struct CheckedPriorityPolicy<P> {
    creation_time: u64,
    path: Box<str>,
    inputs: PolicyInputs,
    policy: P,
    preserved: bool,
}

impl<P> CheckedPriorityPolicy<P> {
    fn matches_identity(&self, creation_time: u64, path: &str) -> bool {
        self.creation_time == creation_time && self.path.as_ref() == path
    }
}

pub(super) struct PriorityCheckCache<P>(BTreeMap<u32, CheckedPriorityPolicy<P>>);

impl<P> Default for PriorityCheckCache<P> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<P: Copy + PartialEq> PriorityCheckCache<P> {
    pub fn take_previous(&mut self, reuse_allowed: bool) -> Self {
        let previous = std::mem::take(self);
        if reuse_allowed {
            previous
        } else {
            Self::default()
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn reuse(
        &mut self,
        previous: &mut Self,
        target: &PriorityTarget<'_, P>,
        failures: &ExecutionFailureTracker,
    ) -> Option<bool> {
        let Entry::Occupied(entry) = previous.0.entry(target.process.id) else {
            return None;
        };
        let checked = entry.get();
        if !checked.matches_identity(target.creation_time, &target.path)
            || checked.policy != target.policy
            || path_has_failure(failures, &target.path)
        {
            return None;
        }
        let mut checked = entry.remove();
        checked.inputs = target.inputs;
        let preserved = checked.preserved;
        self.0.insert(target.process.id, checked);
        Some(preserved)
    }

    pub fn record_verified(&mut self, target: &PriorityTarget<'_, P>, preserved: bool) {
        self.0.insert(
            target.process.id,
            CheckedPriorityPolicy {
                creation_time: target.creation_time,
                path: target.path.as_ref().into(),
                inputs: target.inputs,
                policy: target.policy,
                preserved,
            },
        );
    }
}

fn path_has_failure(failures: &ExecutionFailureTracker, path: &str) -> bool {
    !failures.is_empty() && failures.has_key_failure(normalize_path_slashes(path).as_ref())
}

fn verified_path(process: &ProcessInfo) -> Option<Cow<'_, str>> {
    match verified_process_executable_path(process)? {
        Cow::Borrowed(path) => path.to_str().map(Cow::Borrowed),
        Cow::Owned(path) => path.into_os_string().into_string().ok().map(Cow::Owned),
    }
}

pub(super) struct PriorityTarget<'a, P> {
    pub process: &'a ProcessInfo,
    pub creation_time: u64,
    pub path: Cow<'a, str>,
    pub policy: P,
    inputs: PolicyInputs,
}

impl<P> PriorityTarget<'_, P> {
    pub fn control_target(&self, guard: &ProcessGuardSettings) -> ProcessControlTarget {
        ProcessControlTarget::automatic(
            self.process.id,
            self.process.name.clone(),
            PathBuf::from(self.path.as_ref()),
            self.creation_time,
        )
        .with_process_guard(guard)
    }
}

pub(super) struct PriorityTargets<'a, P> {
    scanned_processes: usize,
    by_pid: BTreeMap<u32, PriorityTarget<'a, P>>,
    skipped_processes: usize,
    observations_complete: bool,
}

impl<'a, P> PriorityTargets<'a, P> {
    pub fn contains_instance(&self, id: u32, created: u64) -> bool {
        self.by_pid
            .get(&id)
            .is_some_and(|target| target.creation_time == created)
    }

    pub fn prepare(
        mut self,
        tracker: &mut ExecutionFailureTracker,
        feature: ActionLogFeature,
        feature_name: &str,
        action_log: &mut ActionLog,
    ) -> PriorityPlan<'a, P> {
        retain_active_paths(
            tracker,
            self.by_pid.values().map(|target| target.path.as_ref()),
        );
        let mut active = BTreeSet::new();
        let mut excluded = BTreeSet::new();
        self.by_pid.retain(|&id, target| {
            // Suppression defers another attempt. It must never relinquish an
            // existing policy claim or its recovery record.
            active.insert(ProcessTargetKey::new(
                id,
                target.creation_time,
                Path::new(target.path.as_ref()),
            ));
            let suppression = check_process_suppression(
                tracker,
                feature,
                feature_name,
                id,
                &target.process.name,
                &target.path,
                action_log,
            );
            if suppression.newly_suppressed {
                excluded.insert(target.path.to_string());
            }
            if suppression.suppressed {
                self.skipped_processes += 1;
            }
            !suppression.suppressed
        });
        PriorityPlan {
            scanned_processes: self.scanned_processes,
            active,
            pending: self.by_pid.into_values(),
            skipped_processes: self.skipped_processes,
            auto_excluded_processes: excluded.into_iter().collect(),
            observations_complete: self.observations_complete,
        }
    }
}

pub(super) struct PriorityPlan<'a, P> {
    pub scanned_processes: usize,
    pub active: BTreeSet<ProcessTargetKey>,
    pub pending: std::collections::btree_map::IntoValues<u32, PriorityTarget<'a, P>>,
    pub skipped_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub observations_complete: bool,
}

#[cfg(test)]
pub(super) mod tests;
