//! Efficiency Mode decisions. The audio check is deferred until a claim survives suppression.
use super::{classification::PriorityClassifier, PriorityProcessTier, Selection};
use crate::{
    config::{EfficiencyModeSettings, ProcessGuardSettings},
    runtime::observations::{CycleObservations, ExecutableObservations},
};
use std::collections::BTreeSet;

pub(crate) struct EfficiencyModeTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) creation_time: u64,
}

pub(crate) fn select(
    settings: &EfficiencyModeSettings,
    process_guard: &ProcessGuardSettings,
    automation_enabled: bool,
    allow_cross_session_process_control: bool,
    foreground_process_id: Option<u32>,
    observations: &mut CycleObservations,
) -> Selection<EfficiencyModeTarget> {
    if !automation_enabled {
        return Selection::Disabled("efficiency_mode.release_reason_automation_disabled");
    }
    if !settings.enabled {
        return Selection::Disabled("efficiency_mode.release_reason_feature_disabled");
    }
    let needs_foreground = settings.foreground_detection_enabled;
    let needs_visible_windows = settings.visible_window_detection_enabled;
    if needs_foreground && foreground_process_id.is_none() {
        return Selection::Paused("efficiency_mode.release_reason_unknown_foreground", None);
    }

    if needs_visible_windows && observations.visible_window_process_ids().is_err() {
        return Selection::Paused("efficiency_mode.release_reason_unavailable_windows", None);
    }

    let current_process_id = observations.current_process_id();
    let Some(current_session_id) = observations.current_session_id() else {
        return Selection::Paused("efficiency_mode.release_reason_unknown_session", None);
    };
    let processes = match observations.processes_with_paths() {
        Ok(processes) => processes,
        Err(error) => {
            return Selection::Paused(
                "efficiency_mode.release_reason_unavailable_processes",
                Some(error),
            );
        }
    };

    let scanned_processes = processes.len();
    let foreground_process_id = foreground_process_id.filter(|_| needs_foreground);
    let foreground_executable_path =
        foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
    if needs_foreground && foreground_executable_path.is_none() {
        return Selection::Paused("efficiency_mode.release_reason_unknown_foreground", None);
    }
    let Ok(visible_processes) =
        observations.priority_visible_processes(&processes, needs_visible_windows)
    else {
        return Selection::Paused("efficiency_mode.release_reason_unavailable_windows", None);
    };
    let reads = observations.priority_target_reads();
    let mut classifier = PriorityClassifier::new(
        observations,
        &processes,
        foreground_process_id,
        foreground_executable_path.as_deref(),
        &visible_processes,
        needs_visible_windows,
        settings.child_protection,
    );
    let target_filter = super::PriorityTargetFilter::with_reads(
        current_process_id,
        (!allow_cross_session_process_control).then_some(current_session_id),
        process_guard,
        reads,
    );
    let targets = processes
        .iter()
        .enumerate()
        .filter_map(|(index, process)| {
            if !target_filter
                .allows_set_information(process, || classifier.builtin_name(index, process))
            {
                return None;
            }
            let executable_path = (reads.path)(process)?;
            let path = executable_path.to_str()?;
            let creation_time = process.creation_time?;
            let (tier, allow_default) = classifier.classify(index, process, &executable_path)?;
            if !efficiency_mode_enabled_for(
                settings,
                path,
                tier == PriorityProcessTier::Foreground,
                !allow_default,
                || tier == PriorityProcessTier::VisibleWindow,
            ) {
                return None;
            }
            Some(EfficiencyModeTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: path.to_owned(),
                creation_time,
            })
        })
        .collect::<Vec<_>>();

    Selection::Ready {
        targets,
        scanned_processes,
    }
}
pub(crate) fn ignore_timer_resolution_allowed(
    process_id: u32,
    active_audio_process_ids: Option<&BTreeSet<u32>>,
) -> bool {
    active_audio_process_ids.is_some_and(|ids| !ids.contains(&process_id))
}

fn efficiency_mode_enabled_for(
    settings: &EfficiencyModeSettings,
    executable_path: &str,
    focus: bool,
    exclude_from_defaults: bool,
    visible_window: impl FnOnce() -> bool,
) -> bool {
    let focus = settings.foreground_detection_enabled && focus;
    let visible_window = !focus && settings.visible_window_detection_enabled && visible_window();
    let default_enabled = !exclude_from_defaults
        && if focus {
            settings.foreground_efficiency_mode
        } else if visible_window {
            settings.visible_window_efficiency_mode
        } else {
            settings.background_efficiency_mode
        };
    match settings.custom_rule_for(executable_path, &ExecutableObservations) {
        Ok(Some(rule)) => rule.efficiency_mode_for(focus, visible_window, default_enabled),
        Ok(None) => default_enabled,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{is_builtin_process_excluded, ProcessRuleMode};
    #[test]
    fn built_in_exclusions_protect_windows_shell_and_system_processes() {
        for name in [
            "EXPLORER.EXE",
            "SearchApp.exe",
            "SearchHost.exe",
            "SystemSettings.exe",
            "dwm.exe",
            "winlogon.exe",
        ] {
            assert!(is_builtin_process_excluded(name), "{name}");
        }
        assert!(!is_builtin_process_excluded("browser.exe"));
    }

    #[test]
    fn disabled_user_exclusions_do_not_exclude_processes() {
        let mut settings = EfficiencyModeSettings {
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: false,
                selector: "mouse.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Disabled,
                visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                background_efficiency_mode: ProcessRuleMode::Disabled,
            }],
            ..Default::default()
        };

        assert!(efficiency_mode_enabled_for(
            &settings,
            "mouse.exe",
            false,
            false,
            || false
        ));
        settings.custom_rules[0].enabled = true;
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "MOUSE.EXE",
            false,
            false,
            || false
        ));
    }

    #[test]
    fn custom_rule_prefers_focus_then_visible_window_then_background() {
        let mut settings = EfficiencyModeSettings {
            foreground_detection_enabled: true,
            visible_window_detection_enabled: true,
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: "app.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Enabled,
                visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                background_efficiency_mode: ProcessRuleMode::Enabled,
            }],
            ..Default::default()
        };

        assert!(efficiency_mode_enabled_for(
            &settings,
            "APP.EXE",
            true,
            false,
            || { panic!("Focus already decides which efficiency mode to use") }
        ));
        settings.foreground_detection_enabled = false;
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || true
        ));
        assert!(efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || false
        ));
    }

    #[test]
    fn custom_rule_default_inherits_global_layer() {
        let settings = EfficiencyModeSettings {
            foreground_detection_enabled: true,
            visible_window_detection_enabled: true,
            foreground_efficiency_mode: false,
            visible_window_efficiency_mode: true,
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: "app.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Default,
                visible_window_efficiency_mode: ProcessRuleMode::Default,
                background_efficiency_mode: ProcessRuleMode::Default,
            }],
            ..Default::default()
        };

        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || false
        ));
        assert!(efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            false,
            false,
            || true
        ));
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            false,
            true,
            || true
        ));
    }

    #[test]
    fn efficiency_mode_uses_the_saved_tier_for_an_eligible_listed_image() {
        let path = r"C:\Windows\System32\audiodg.exe";
        let mut settings = EfficiencyModeSettings {
            background_efficiency_mode: true,
            ..Default::default()
        };
        let policy = |settings: &EfficiencyModeSettings, exclude_from_defaults| {
            efficiency_mode_enabled_for(settings, path, false, exclude_from_defaults, || false)
        };
        assert!(policy(&settings, false));
        assert!(!policy(&settings, true));
        for value in ["AUDIODG.EXE", "audio*.exe"] {
            settings.custom_rules = vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: crate::config::ExecutableSelector::from_name(value).unwrap(),
                background_efficiency_mode: ProcessRuleMode::Disabled,
                focus_efficiency_mode: ProcessRuleMode::Default,
                visible_window_efficiency_mode: ProcessRuleMode::Default,
            }];
            assert!(!policy(&settings, false));
            settings.custom_rules[0].background_efficiency_mode = ProcessRuleMode::Enabled;
            assert!(policy(&settings, true));
        }
    }

    #[test]
    fn timer_ignore_guard_fails_closed_for_audio_detection() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let known = CycleObservations::default().with_audio_source(|| {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Ok(BTreeSet::from([42]))
        });
        let unavailable = CycleObservations::default().with_audio_source(|| {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Err("audio unavailable".to_owned())
        });

        assert_eq!(CALLS.load(Ordering::Relaxed), 0);
        assert!(!ignore_timer_resolution_allowed(
            42,
            known.active_audio_process_ids()
        ));
        assert!(ignore_timer_resolution_allowed(
            7,
            known.active_audio_process_ids()
        ));
        for _ in 0..2 {
            assert!(!ignore_timer_resolution_allowed(
                7,
                unavailable.active_audio_process_ids()
            ));
        }
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    }
}
