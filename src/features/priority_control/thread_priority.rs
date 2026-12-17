//! Qualify the complete Thread Priority pass before any release or thread discovery.
use super::{classification::PriorityClassifier, PriorityProcessTier, Selection};
use crate::{
    config::{
        normalize_path_slashes, ProcessGuardSettings, ProcessThreadPrioritySetting,
        ThreadPrioritySettings,
    },
    process_values::{ThreadPriorityApplyOutcome, ThreadPriorityPreservation},
    rules::ExecutionFailureTracker,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

pub(crate) struct ThreadPriorityTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) creation_time: u64,
    pub(crate) priority: ProcessThreadPrioritySetting,
    pub(crate) preservation: ThreadPriorityPreservation,
}

#[derive(Clone, Copy)]
pub(crate) struct CheckedPolicy {
    priority: ProcessThreadPrioritySetting,
    preservation: ThreadPriorityPreservation,
    pub(crate) only_preserved: bool,
}

impl CheckedPolicy {
    fn reusable(
        &self,
        priority: ProcessThreadPrioritySetting,
        preservation: ThreadPriorityPreservation,
        path: &str,
        failures: &ExecutionFailureTracker,
    ) -> bool {
        self.priority == priority
            && self.preservation == preservation
            && (failures.is_empty()
                || !failures.has_key_failure(normalize_path_slashes(path).as_ref()))
    }
}

impl ThreadPriorityTarget {
    pub(crate) fn reusable_check(
        &self,
        previous: Option<&CheckedPolicy>,
        failures: &ExecutionFailureTracker,
    ) -> Option<CheckedPolicy> {
        previous.copied().filter(|checked| {
            checked.reusable(
                self.priority,
                self.preservation,
                &self.executable_path,
                failures,
            )
        })
    }

    pub(crate) fn needs_discovery(
        &self,
        previous: Option<&CheckedPolicy>,
        failures: &ExecutionFailureTracker,
    ) -> bool {
        let suppressed = !failures.is_empty()
            && failures.is_key_suppressed(normalize_path_slashes(&self.executable_path).as_ref());
        !suppressed && self.reusable_check(previous, failures).is_none()
    }

    pub(crate) fn verified_check(
        &self,
        outcome: ThreadPriorityApplyOutcome,
    ) -> Option<CheckedPolicy> {
        (outcome != ThreadPriorityApplyOutcome::default()).then_some(CheckedPolicy {
            priority: self.priority,
            preservation: self.preservation,
            only_preserved: outcome.applied_threads == 0
                && outcome.unchanged_threads == 0
                && outcome.preserved_threads > 0,
        })
    }
}

pub(crate) fn select(
    settings: &ThreadPrioritySettings,
    process_guard: &ProcessGuardSettings,
    automation_enabled: bool,
    allow_cross_session_process_control: bool,
    foreground_process_id: Option<u32>,
    observations: &mut CycleObservations,
) -> Selection<ThreadPriorityTarget> {
    if !automation_enabled {
        return Selection::Disabled("automation disabled");
    }
    if !settings.enabled {
        return Selection::Disabled("Thread Priority disabled");
    }

    let requires_focus = settings.foreground_detection_enabled
        && (settings.child_protection.focused_app_children
            || settings.foreground_priority != settings.background_priority);
    if requires_focus && foreground_process_id.is_none() {
        return Selection::Paused("foreground app is unknown", None);
    }

    let current_process_id = observations.current_process_id();
    let current_session_id = if allow_cross_session_process_control {
        None
    } else {
        let Some(session_id) = observations.current_session_id() else {
            return Selection::Paused("current Windows session is unknown", None);
        };
        Some(session_id)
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
        current_session_id,
        process_guard,
        reads,
    );
    for (index, process) in processes.iter().enumerate() {
        if !target_filter.allows_thread_control(process, || classifier.builtin_name(index, process))
        {
            continue;
        }
        let (Some(executable_path), Some(creation_time)) =
            (process.image_path.as_deref(), process.creation_time)
        else {
            continue;
        };
        let Some(path) = executable_path.to_str() else {
            continue;
        };
        let Some((tier, allow_default)) = classifier.classify(index, process, executable_path)
        else {
            continue;
        };
        let policy = priority_policy(settings, path, tier, allow_default);
        if focus_unknown
            && policy
                != priority_policy(
                    settings,
                    path,
                    PriorityProcessTier::Foreground,
                    allow_default,
                )
        {
            return Selection::Paused("foreground app is unknown", None);
        }
        let Some((priority, preservation)) = policy else {
            continue;
        };
        targets.push(ThreadPriorityTarget {
            process_id: process.id,
            process_name: process.name.clone(),
            executable_path: path.to_owned(),
            creation_time,
            priority,
            preservation,
        });
    }
    Selection::Ready {
        targets,
        scanned_processes,
    }
}

fn priority_policy(
    settings: &ThreadPrioritySettings,
    executable_path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessThreadPrioritySetting, ThreadPriorityPreservation)> {
    let priority = settings
        .override_for(
            executable_path,
            tier == PriorityProcessTier::Foreground,
            tier == PriorityProcessTier::VisibleWindow,
            &ExecutableObservations,
        )
        .unwrap_or_else(|| {
            allow_default.then(|| {
                tier.select(
                    settings.foreground_priority,
                    settings.visible_window_priority,
                    settings.background_priority,
                )
            })
        })?;
    (priority != ProcessThreadPrioritySetting::Default)
        .then(|| (priority, preservation_for_tier(settings, tier)))
}

fn preservation_for_tier(
    settings: &ThreadPrioritySettings,
    tier: PriorityProcessTier,
) -> ThreadPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            ThreadPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            ThreadPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            ThreadPriorityPreservation::PreserveLower
        }
        _ => ThreadPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_values::ProcessInfo;

    #[test]
    fn selection_uses_catalog_session_and_thread_access_only() {
        let mut row = ProcessInfo::from_entry(u32::MAX, 0, "app.exe".into());
        row.image_path = Some(r"C:\Apps\app.exe".into());
        row.creation_time = Some(7);
        row.session_id = Some(3);
        row.is_service_account = Some(false);
        row.is_critical = Some(false);
        assert!(!row.can_set_information);
        let settings = ThreadPrioritySettings {
            enabled: true,
            foreground_detection_enabled: false,
            visible_window_detection_enabled: false,
            background_priority: ProcessThreadPrioritySetting::BelowNormal,
            ..Default::default()
        };
        for (cross_session, session, expected) in [
            (false, Some(3), 1),
            (false, None, 0),
            (false, Some(4), 0),
            (true, None, 0),
            (true, Some(4), 1),
        ] {
            row.session_id = session;
            let mut pass = CycleObservations::with_processes(vec![row.clone()]);
            pass = if cross_session {
                pass.with_session_source(|| {
                    panic!("cross-session selection needs no session lookup")
                })
            } else {
                pass.with_session_source(|| Some(3))
            };
            let Selection::Ready { targets, .. } = select(
                &settings,
                &Default::default(),
                true,
                cross_session,
                None,
                &mut pass,
            ) else {
                panic!("unexpected pause")
            };
            assert_eq!(targets.len(), expected);
        }
    }

    #[test]
    fn default_yields_and_concrete_thread_priorities_remain_actionable() {
        for priority in ProcessThreadPrioritySetting::ADVANCED_ALL {
            let settings = ThreadPrioritySettings {
                background_priority: priority,
                ..Default::default()
            };
            let selected = priority_policy(
                &settings,
                r"C:\Apps\app.exe",
                PriorityProcessTier::Background,
                true,
            );
            assert_eq!(
                selected.map(|(value, _)| value),
                (priority != ProcessThreadPrioritySetting::Default).then_some(priority)
            );
        }
    }

    #[test]
    fn focus_reuse_checks_the_policy_and_only_the_matching_failure_path() {
        let priority = ProcessThreadPrioritySetting::BelowNormal;
        let exact = ThreadPriorityPreservation::Exact;
        let checked = CheckedPolicy {
            priority,
            preservation: exact,
            only_preserved: false,
        };
        let mut failures = ExecutionFailureTracker::default();
        failures.suppress_process_failure(r"C:\denied.exe");
        let path = r"C:\active.exe";
        assert!(checked.reusable(priority, exact, path, &failures));
        assert!(!checked.reusable(ProcessThreadPrioritySetting::Idle, exact, path, &failures));
        assert!(!checked.reusable(
            priority,
            ThreadPriorityPreservation::PreserveHigher,
            path,
            &failures
        ));
        failures.record_process_failure("C:/active.exe");
        assert!(!checked.reusable(priority, exact, path, &failures));
    }

    #[test]
    fn preservation_direction_matches_the_visible_tier_contract() {
        let settings = ThreadPrioritySettings {
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            ..Default::default()
        };
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::Foreground),
            ThreadPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::VisibleWindow),
            ThreadPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::Background),
            ThreadPriorityPreservation::PreserveLower
        );
    }
}
