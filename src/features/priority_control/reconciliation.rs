//! Shared policy pass for I/O Priority, GPU Priority and Dynamic Priority Boost.
//! Finish selection and suppression before a controller releases or applies claims.

use std::{
    borrow::Cow,
    collections::{btree_map::Entry, BTreeMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    config::{normalize_path_slashes, PriorityChildProtectionSettings, ProcessGuardSettings},
    process_values::{ProcessControlError, ProcessInfo},
    rules::ExecutionFailureTracker,
    runtime::observations::{CycleObservations, ProtectedProcesses},
};

use super::{classification::PriorityClassifier, PriorityProcessTier, PriorityTargetFilter};

pub(super) struct PriorityDetection {
    pub custom_rules: bool,
    pub foreground: bool,
    pub visible_window: bool,
    pub foreground_differs: bool,
    pub child_protection: PriorityChildProtectionSettings,
}

pub(crate) struct PriorityPause {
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

pub(crate) struct PriorityScan<'a> {
    processes: Arc<[ProcessInfo]>,
    filter: PriorityTargetFilter<'a>,
    detection: PriorityDetection,
    foreground_process_id: Option<u32>,
    foreground_path: Option<PathBuf>,
    visible: Arc<ProtectedProcesses>,
}

impl<'a> PriorityScan<'a> {
    pub(super) fn capture(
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

        let current_id = observations.current_process_id();
        let session = observations
            .current_session_id()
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
            .and_then(|id| observations.foreground_path_in(&processes, id))
            .map(Cow::into_owned);
        if requires_focus && foreground_path.is_none() {
            return Err(PriorityPause::new("foreground app is unknown"));
        }
        Ok(Self {
            processes,
            filter: PriorityTargetFilter::with_reads(
                current_id,
                (!allow_cross_session).then_some(session),
                process_guard,
                observations.priority_target_reads(),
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
            let (Some(creation_time), Some(path)) = (
                process.creation_time,
                (self.filter.reads.path)(process).and_then(utf8_path),
            ) else {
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
            // A verified controller result does not prove a selector still matches.
            // Resolve configured rules before considering reuse of a live check.
            let previous_policy =
                (observations_complete && !restricted && !self.detection.custom_rules)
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

pub(crate) struct PriorityCheckCache<P>(BTreeMap<u32, CheckedPriorityPolicy<P>>);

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

    /// An incomplete pass can neither reuse nor establish verified results.
    /// Check ownership last because it can require walking every managed process.
    pub fn after_release(
        &mut self,
        complete_inputs: bool,
        release_failures: usize,
        verification_pending: impl FnOnce() -> bool,
    ) -> bool {
        let verified = complete_inputs && release_failures == 0 && !verification_pending();
        if !verified {
            self.clear();
        }
        verified
    }

    /// A journal failure revokes prior evidence even before ownership changes.
    pub fn after_apply_error(
        &mut self,
        error: &ProcessControlError,
        unconfirmed: impl FnOnce() -> bool,
    ) {
        if !self.0.is_empty()
            && (matches!(error, ProcessControlError::Recovery(_)) || unconfirmed())
        {
            self.clear();
        }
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

fn utf8_path(path: Cow<'_, Path>) -> Option<Cow<'_, str>> {
    match path {
        Cow::Borrowed(path) => path.to_str().map(Cow::Borrowed),
        Cow::Owned(path) => path.into_os_string().into_string().ok().map(Cow::Owned),
    }
}

pub(crate) struct PriorityTarget<'a, P> {
    pub process: &'a ProcessInfo,
    pub creation_time: u64,
    pub path: Cow<'a, str>,
    pub policy: P,
    inputs: PolicyInputs,
}

pub(crate) struct PriorityTargets<'a, P> {
    pub(crate) scanned_processes: usize,
    pub(crate) by_pid: BTreeMap<u32, PriorityTarget<'a, P>>,
    pub(crate) skipped_processes: usize,
    pub(crate) observations_complete: bool,
}

impl<P> PriorityTargets<'_, P> {
    pub fn contains_instance(&self, id: u32, created: u64) -> bool {
        self.by_pid
            .get(&id)
            .is_some_and(|target| target.creation_time == created)
    }
}

#[cfg(test)]
pub(super) mod tests;
