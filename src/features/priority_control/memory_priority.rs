//! Memory Priority qualifies the full pass before any static claim changes.
use super::{classification::PriorityClassifier, PriorityProcessTier, Selection};
use crate::{
    config::{MemoryPrioritySettings, ProcessGuardSettings, ProcessMemoryPriority},
    process_values::MemoryPriorityPreservation,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

pub(crate) struct MemoryPriorityTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) creation_time: u64,
    pub(crate) priority: ProcessMemoryPriority,
    pub(crate) preservation: MemoryPriorityPreservation,
}

pub(crate) fn select(
    settings: &MemoryPrioritySettings,
    process_guard: &ProcessGuardSettings,
    automation_enabled: bool,
    allow_cross_session_process_control: bool,
    foreground_process_id: Option<u32>,
    observations: &mut CycleObservations,
) -> Selection<MemoryPriorityTarget> {
    if !automation_enabled {
        return Selection::Disabled("automation disabled");
    }
    if !settings.enabled {
        return Selection::Disabled("memory priority defaults disabled");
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

    let Ok(visible_processes) = observations
        .priority_visible_processes(&processes, settings.visible_window_detection_enabled)
    else {
        return Selection::Paused(
            "visible windows are unavailable",
            Some("Paused: visible windows are unavailable.".to_owned()),
        );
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
        if !target_filter
            .allows_set_information(process, || classifier.builtin_name(index, process))
        {
            continue;
        }

        let (Some(executable_path), Some(creation_time)) =
            ((reads.path)(process), process.creation_time)
        else {
            continue;
        };
        let Some((tier, allow_default)) = classifier.classify(index, process, &executable_path)
        else {
            continue;
        };
        let Some(path) = executable_path.to_str() else {
            continue;
        };
        let policy = rule_priority_policy(settings, path, tier, allow_default);
        if focus_unknown
            && policy
                != rule_priority_policy(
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
        targets.push(MemoryPriorityTarget {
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
        scanned_processes: processes.len(),
    }
}

fn rule_priority_policy(
    settings: &MemoryPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessMemoryPriority, MemoryPriorityPreservation)> {
    let priority = settings
        .override_for(
            path,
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
        })?
        .priority()?;
    let preservation = memory_priority_preservation(
        tier,
        settings.preserve_foreground_priority,
        settings.preserve_visible_window_priority,
        settings.preserve_background_priority,
    );
    Some((priority, preservation))
}

fn memory_priority_preservation(
    tier: PriorityProcessTier,
    preserve_foreground: bool,
    preserve_visible_window: bool,
    preserve_background: bool,
) -> MemoryPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if preserve_foreground => {
            MemoryPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if preserve_visible_window => {
            MemoryPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if preserve_background => {
            MemoryPriorityPreservation::PreserveLower
        }
        _ => MemoryPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProcessMemoryPrioritySetting;

    #[test]
    fn quick_actions_require_a_concrete_memory_priority() {
        assert_eq!(ProcessMemoryPrioritySetting::Default.priority(), None);
        assert_eq!(
            ProcessMemoryPrioritySetting::Low.priority(),
            Some(ProcessMemoryPriority::Low)
        );
    }

    #[test]
    fn tier_preservation_matches_focus_visible_and_background_contract() {
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::Foreground, true, true, true),
            MemoryPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::VisibleWindow, true, true, true),
            MemoryPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::Background, true, true, true),
            MemoryPriorityPreservation::PreserveLower
        );
    }

    #[test]
    fn unknown_focus_discards_earlier_targets_if_only_late_preservation_differs() {
        use crate::{
            config::PriorityChildProtectionSettings, process_values::ProcessInfo,
            runtime::observations::ObservationSources,
        };
        use std::borrow::Cow;

        let sources = ObservationSources {
            process_entries: || {
                Ok([7, 8]
                    .map(|id| ProcessInfo {
                        creation_time: Some(u64::from(id)),
                        image_path: Some(format!(r"C:\Apps\app{id}.exe").into()),
                        session_id: Some(1),
                        is_service_account: Some(false),
                        is_critical: Some(false),
                        can_set_information: true,
                        ..ProcessInfo::from_entry(id, 0, format!("app{id}.exe"))
                    })
                    .into())
            },
            process_metadata: |_, _| {},
            enrich_process_path: |_| {},
            current_process_id: || 1,
            is_helper_process: |_| false,
            current_session_id: || Some(1),
            verified_path: |p| p.image_path.as_deref().map(Cow::Borrowed),
            priority_path_match: |a, b| (a == b, true),
            visible_window_process_ids: || Some([7].into()),
            service_process_ids: || Ok(Default::default()),
            ..Default::default()
        };
        let mut settings = MemoryPrioritySettings {
            enabled: true,
            child_protection: PriorityChildProtectionSettings {
                focused_app_children: false,
                visible_window_app_children: false,
            },
            foreground_detection_enabled: true,
            visible_window_detection_enabled: true,
            foreground_priority: ProcessMemoryPrioritySetting::Low,
            visible_window_priority: ProcessMemoryPrioritySetting::Low,
            background_priority: ProcessMemoryPrioritySetting::Low,
            preserve_foreground_priority: false,
            preserve_visible_window_priority: false,
            preserve_background_priority: false,
            ..Default::default()
        };
        let choose = |settings: &MemoryPrioritySettings| {
            select(
                settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                None,
                &mut CycleObservations::with_sources(sources),
            )
        };
        let Selection::Ready { targets, .. } = choose(&settings) else {
            panic!("matching tiers can run without focus");
        };
        assert_eq!(targets.len(), 2);
        assert!(targets
            .iter()
            .all(|target| target.priority == ProcessMemoryPriority::Low
                && target.preservation == MemoryPriorityPreservation::Exact));

        // The visible process still qualifies. The later background process would
        // preserve a lower value only if it was not the unknown foreground app.
        settings.preserve_background_priority = true;
        assert!(matches!(
            choose(&settings),
            Selection::Paused("foreground app is unknown", None)
        ));
    }
}
