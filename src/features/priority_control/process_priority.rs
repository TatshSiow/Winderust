//! Process Priority decisions. Only a fully qualified selection reaches the controller.
use super::{classification::PriorityClassifier, PriorityProcessTier, Selection};
use crate::{
    config::{
        is_process_guard_override_path, normalize_path_slashes, ProcessGuardSettings,
        ProcessPrioritySettings,
    },
    process_values::{PriorityClassPreservation, PriorityClassValue},
    rules::ExecutionFailureTracker,
    runtime::observations::{CycleObservations, ExecutableObservations},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) struct ProcessPriorityTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) creation_time: u64,
    pub(crate) priority: PriorityClassValue,
    pub(crate) preservation: PriorityClassPreservation,
    guarded: bool,
}

pub(crate) fn handoff_candidates(
    targets: &[ProcessPriorityTarget],
) -> BTreeMap<u32, (&ProcessPriorityTarget, bool)> {
    // A later sibling must still see the first target's path suppression outcome.
    // The controller verifies the full identity before using a PID match.
    let mut paths = BTreeSet::new();
    targets
        .iter()
        .map(|target| {
            let first = paths.insert(normalize_path_slashes(&target.executable_path));
            (target.process_id, (target, first))
        })
        .collect()
}

/// A denied Process Guard override must not suppress a later process at the same path.
pub(crate) fn count_release_failure(access_denied: bool, path: &Path) -> bool {
    !access_denied || !is_process_guard_override_path(path)
}

impl ProcessPriorityTarget {
    pub(crate) fn denial_is_instance_scoped(&self) -> bool {
        self.guarded
    }

    pub(crate) fn may_handoff(&self, denied: bool, failures: &ExecutionFailureTracker) -> bool {
        !denied
            && !failures.is_key_suppressed(normalize_path_slashes(&self.executable_path).as_ref())
    }
}

pub(crate) fn select(
    settings: &ProcessPrioritySettings,
    process_guard: &ProcessGuardSettings,
    automation_enabled: bool,
    allow_cross_session_process_control: bool,
    foreground_process_id: Option<u32>,
    observations: &mut CycleObservations,
) -> Selection<ProcessPriorityTarget> {
    if !automation_enabled {
        return Selection::Disabled("automation disabled");
    }
    if !settings.enabled {
        return Selection::Disabled("Process priority defaults disabled");
    }

    let requires_focus = settings.foreground_detection_enabled
        && (settings.child_protection.focused_app_children
            || settings.foreground_priority != settings.background_priority);
    if requires_focus && foreground_process_id.is_none() {
        return Selection::Paused("foreground app is unknown", None);
    }

    let current_process_id = observations.current_process_id();
    let Some(current_session_id) = observations.current_session_id() else {
        return Selection::Paused("current Windows session is unknown", None);
    };

    let processes = match observations.processes_with_paths() {
        Ok(processes) => processes,
        Err(error) => {
            return Selection::Paused("process list unavailable", Some(error));
        }
    };
    let foreground_executable_path = foreground_process_id
        .filter(|_| settings.foreground_detection_enabled)
        .and_then(|id| observations.foreground_path_in(&processes, id));
    let foreground_process_id =
        foreground_process_id.filter(|_| foreground_executable_path.is_some());
    let focus_unknown = settings.foreground_detection_enabled && foreground_process_id.is_none();
    if focus_unknown && requires_focus {
        return Selection::Paused("foreground app is unknown", None);
    }

    let scanned_processes = processes.len();
    let Ok(visible_processes) = observations
        .priority_visible_processes(&processes, settings.visible_window_detection_enabled)
    else {
        return Selection::Paused("visible windows are unavailable", None);
    };
    let reads = observations.priority_target_reads();
    let mut classifier = PriorityClassifier::new(
        observations,
        &processes,
        foreground_process_id,
        foreground_executable_path.as_deref(),
        &visible_processes,
        settings.visible_window_detection_enabled,
        settings.child_protection,
    );
    let mut targets = Vec::new();
    let target_filter = super::PriorityTargetFilter::with_reads(
        current_process_id,
        (!allow_cross_session_process_control).then_some(current_session_id),
        process_guard,
        reads,
    );
    for (index, process) in processes.iter().enumerate() {
        let builtin_name = classifier.builtin_name(index, process);
        let guarded = builtin_name.is_some();
        if !target_filter.allows_with_live_session(
            process,
            process.can_set_information || guarded,
            || builtin_name,
        ) {
            continue;
        }
        let (Some(executable_path), Some(creation_time)) =
            ((reads.path)(process), process.creation_time)
        else {
            continue;
        };
        if guarded && !process_guard.allows_listed_path(&executable_path) {
            continue;
        }
        let Some((tier, allow_default)) = classifier.classify(index, process, &executable_path)
        else {
            continue;
        };
        let Some(executable_path) = executable_path.to_str() else {
            continue;
        };
        let policy = priority_policy(settings, executable_path, tier, guarded, allow_default);
        if focus_unknown
            && policy
                != priority_policy(
                    settings,
                    executable_path,
                    PriorityProcessTier::Foreground,
                    guarded,
                    allow_default,
                )
        {
            return Selection::Paused("foreground app is unknown", None);
        }
        let Some((priority, preservation)) = policy else {
            continue;
        };
        targets.push(ProcessPriorityTarget {
            process_id: process.id,
            process_name: process.name.clone(),
            executable_path: executable_path.to_owned(),
            creation_time,
            priority,
            preservation,
            guarded,
        });
    }

    Selection::Ready {
        targets,
        scanned_processes,
    }
}

fn priority_policy(
    settings: &ProcessPrioritySettings,
    executable_path: &str,
    tier: PriorityProcessTier,
    guarded: bool,
    allow_default: bool,
) -> Option<(PriorityClassValue, PriorityClassPreservation)> {
    let foreground = tier == PriorityProcessTier::Foreground;
    let visible_window = tier == PriorityProcessTier::VisibleWindow;
    let selected = settings.override_for(
        executable_path,
        foreground,
        visible_window,
        &ExecutableObservations,
    );
    if let crate::config::PriorityOverride::Value(priority) = selected {
        if guarded {
            return Some((
                PriorityClassValue::from_setting(priority)?,
                PriorityClassPreservation::Exact,
            ));
        }
    }
    let priority = selected.resolve(|| {
        allow_default.then(|| {
            tier.select(
                settings.foreground_priority,
                settings.visible_window_priority,
                settings.background_priority,
            )
        })
    })?;
    let priority = PriorityClassValue::from_setting(priority)?;
    let preservation = priority_preservation(
        tier,
        settings.preserve_foreground_priority,
        settings.preserve_visible_window_priority,
        settings.preserve_background_priority,
    );
    Some((priority, preservation))
}

fn priority_preservation(
    tier: PriorityProcessTier,
    preserve_foreground: bool,
    preserve_visible_window: bool,
    preserve_background: bool,
) -> PriorityClassPreservation {
    match tier {
        PriorityProcessTier::Foreground if preserve_foreground => {
            PriorityClassPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if preserve_visible_window => {
            PriorityClassPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if preserve_background => {
            PriorityClassPreservation::PreserveLower
        }
        _ => PriorityClassPreservation::Exact,
    }
}

#[cfg(test)]
pub(crate) fn prepared_target(process_id: u32, path: &str) -> ProcessPriorityTarget {
    ProcessPriorityTarget {
        process_id,
        process_name: "test.exe".to_owned(),
        executable_path: path.to_owned(),
        creation_time: 10,
        priority: PriorityClassValue::AboveNormal,
        preservation: PriorityClassPreservation::Exact,
        guarded: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProcessExclusionRule, ProcessPrioritySetting};

    #[test]
    fn guard_access_denials_do_not_penalize_future_instances() {
        let guarded = Path::new(r"C:\Windows\System32\audiodg.exe");
        assert!(!count_release_failure(true, guarded));
        assert!(count_release_failure(false, guarded));
        assert!(count_release_failure(true, Path::new(r"C:\Apps\test.exe")));
    }

    #[test]
    fn handoff_only_precedes_apply_for_the_first_target_per_suppression_path() {
        let first = prepared_target(8, r"C:\Apps\test.exe");
        let sibling = prepared_target(3, "C:/Apps/test.exe");
        let other = prepared_target(5, r"C:\Other\test.exe");
        let targets = [first, sibling, other];
        let candidates = handoff_candidates(&targets);
        assert!(candidates[&8].1);
        assert!(candidates[&5].1);
        assert!(!candidates[&3].1);
    }

    #[test]
    fn listed_priority_requires_default_eligibility_or_an_explicit_rule() {
        let path = r"C:\Windows\System32\audiodg.exe";
        let mut settings = ProcessPrioritySettings {
            background_priority: ProcessPrioritySetting::AboveNormal,
            preserve_background_priority: true,
            ..Default::default()
        };
        let tier = PriorityProcessTier::Background;
        assert_eq!(
            priority_policy(&settings, path, tier, true, true),
            Some((
                PriorityClassValue::AboveNormal,
                PriorityClassPreservation::PreserveLower
            ))
        );
        assert_eq!(priority_policy(&settings, path, tier, true, false), None);
        assert_eq!(priority_policy(&settings, path, tier, false, false), None);
        for selector in [
            crate::config::ExecutableSelector::from(path),
            crate::config::ExecutableSelector::from_name("AUDIODG.EXE").unwrap(),
            crate::config::ExecutableSelector::from_name("audio*.exe").unwrap(),
        ] {
            settings.exclusions = vec![ProcessExclusionRule {
                selector,
                process_background_priority: Some(ProcessPrioritySetting::High),
                ..Default::default()
            }];
            assert_eq!(
                priority_policy(&settings, path, tier, true, false),
                Some((PriorityClassValue::High, PriorityClassPreservation::Exact))
            );
            assert_eq!(
                priority_policy(&settings, path, tier, false, false),
                Some((
                    PriorityClassValue::High,
                    PriorityClassPreservation::PreserveLower
                ))
            );
            settings.exclusions[0].enabled = false;
            assert_eq!(priority_policy(&settings, path, tier, true, false), None);
        }
    }
}
