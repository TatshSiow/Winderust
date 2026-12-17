//! Select static CPU Sets and Processor Affinity targets before topology or controller work.
use super::{
    cpu_allocation_rule_is_active, enabled_rule_process_names, process_name_may_match,
    resolve_rule, rule_needs_foreground, CpuAllocationMode, CpuAllocationTarget,
};
use crate::{
    config::{
        CpuAllocationRule, CpuAllocationSettings, ExecutableIdentity, ExecutableSelector,
        ProcessGuardSettings,
    },
    cpu_topology::CpuSelection,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

pub(super) enum Selection {
    AutomationDisabled,
    FeatureDisabled,
    NoRules,
    Paused(&'static str, Option<String>),
    Ready {
        targets: Vec<CpuAllocationTarget>,
        scanned_processes: usize,
    },
}

pub(super) fn select(
    settings: &CpuAllocationSettings,
    soft_reservations: &[CpuAllocationRule],
    process_guard: &ProcessGuardSettings,
    mode: CpuAllocationMode,
    automation_enabled: bool,
    allow_cross_session_process_control: bool,
    observations: &mut CycleObservations,
) -> Selection {
    if !automation_enabled {
        return Selection::AutomationDisabled;
    }
    if !settings.enabled {
        return Selection::FeatureDisabled;
    }

    let enabled_process_names = enabled_rule_process_names(&settings.rules);
    let enabled_patterns = settings
        .rules
        .iter()
        .filter_map(|rule| match &rule.selector {
            ExecutableSelector::NamePattern {
                executable_name_pattern,
            } if cpu_allocation_rule_is_active(rule) => Some(executable_name_pattern),
            _ => None,
        })
        .collect::<Vec<_>>();
    let unicode_process_names = enabled_process_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_ascii())
        .collect::<Vec<_>>();
    if enabled_process_names.is_empty() && enabled_patterns.is_empty() {
        return Selection::NoRules;
    }

    let (needs_foreground, needs_visible_windows) =
        cpu_allocation_observation_requirements(&settings.rules);
    let foreground_process_id = needs_foreground
        .then(|| observations.foreground_process_id())
        .flatten();
    if needs_foreground && foreground_process_id.is_none() {
        return Selection::Paused("foreground app is unknown", None);
    }

    let visible_window_process_ids = if needs_visible_windows {
        let Ok(process_ids) = observations.visible_window_process_ids() else {
            return Selection::Paused("visible windows are unavailable", None);
        };
        Some(process_ids)
    } else {
        None
    };

    let current_process_id = observations.current_process_id();
    let Some(current_session_id) = observations.current_session_id() else {
        return Selection::Paused("current Windows session is unknown", None);
    };

    let processes = match observations.processes() {
        Ok(processes) => processes,
        Err(err) => {
            return Selection::Paused("process list unavailable", Some(err));
        }
    };

    let foreground_executable_path =
        foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
    if needs_foreground && foreground_executable_path.is_none() {
        return Selection::Paused("foreground app is unknown", None);
    }
    let scanned_processes = processes.len();
    let visible_processes = visible_window_process_ids
        .map(|owners| observations.visible_apps_for_owners(&processes, owners));
    let verified_path = observations.priority_target_reads().path;
    let mut targets = Vec::new();
    for (index, process) in processes.iter().enumerate() {
        let allow_guard_exception = !process_guard.is_enabled(&process.name);
        if process.id == 0
            || process.is_critical != Some(false)
            || process.id == current_process_id
            || process_guard.excludes(&process.name)
            || (!process.can_set_information && !allow_guard_exception)
            || (!process_name_may_match(
                &enabled_process_names,
                &unicode_process_names,
                &process.name,
            ) && !enabled_patterns
                .iter()
                .any(|pattern| pattern.matches(&process.name, &ExecutableObservations)))
        {
            continue;
        }

        if !allow_cross_session_process_control
            && observations.process_session_id(process.id) != Some(current_session_id)
        {
            continue;
        }

        let Some(executable_path) = verified_path(process) else {
            continue;
        };
        if allow_guard_exception && !process_guard.allows_listed_path(&executable_path) {
            continue;
        }
        let Some(creation_time) = process.creation_time else {
            continue;
        };

        if let Some(rule) = unreserved_rule(
            &settings.rules,
            soft_reservations,
            &executable_path,
            &ExecutableObservations,
        ) {
            let (foreground, visible_window) = observations.process_window_flags(
                index,
                process,
                &executable_path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
                visible_processes.as_deref(),
            );
            let selection = cpu_allocation_rule_selection(rule, foreground, visible_window);
            if selection.is_empty() {
                continue;
            }
            targets.push(CpuAllocationTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: executable_path.to_string_lossy().into_owned(),
                mode,
                selection: selection.clone(),
                creation_time,
            });
        }
    }

    Selection::Ready {
        targets,
        scanned_processes,
    }
}

pub(super) fn unreserved_rule<'a>(
    rules: &'a [CpuAllocationRule],
    soft_reservations: &[CpuAllocationRule],
    path: &std::path::Path,
    identity: &impl ExecutableIdentity,
) -> Option<&'a CpuAllocationRule> {
    // Hard Affinity requires a definite nonmatch for every Soft reservation.
    if soft_reservations
        .iter()
        .any(|rule| rule.selector.try_matches_path(path, identity) != Some(false))
    {
        return None;
    }
    resolve_rule(rules, path, identity).ok().flatten()
}

fn cpu_allocation_observation_requirements(rules: &[CpuAllocationRule]) -> (bool, bool) {
    let mut needs_foreground = false;
    for rule in rules.iter().filter(|rule| rule_needs_foreground(rule)) {
        needs_foreground = true;
        if rule.visible_window_selection != rule.background_selection {
            return (true, true);
        }
    }
    (needs_foreground, false)
}

fn cpu_allocation_rule_selection(
    rule: &CpuAllocationRule,
    foreground: bool,
    visible_window: bool,
) -> &CpuSelection {
    if foreground {
        &rule.focus_selection
    } else if visible_window {
        &rule.visible_window_selection
    } else {
        &rule.background_selection
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cpu_topology::test_selection, process_values::ProcessInfo,
        runtime::observations::ObservationSources,
    };
    use std::borrow::Cow;

    #[test]
    fn cpu_allocation_rule_prefers_focus_then_visible_window_then_background() {
        let rule = CpuAllocationRule {
            enabled: true,
            selector: r"C:\Apps\Worker\worker.exe".into(),
            focus_selection: test_selection(0b001),
            visible_window_selection: test_selection(0b010),
            background_selection: test_selection(0b100),
        };

        assert_eq!(
            cpu_allocation_rule_selection(&rule, true, true)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b001
        );
        assert_eq!(
            cpu_allocation_rule_selection(&rule, false, true)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b010
        );
        assert_eq!(
            cpu_allocation_rule_selection(&rule, false, false)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b100
        );
    }

    #[test]
    fn cpu_allocation_observations_are_required_only_when_tiers_differ() {
        for (focus, visible, background, expected) in [
            (1, 1, 1, (false, false)),
            (2, 1, 1, (true, false)),
            (1, 1, 2, (true, true)),
            (2, 1, 2, (true, true)),
        ] {
            let rule = CpuAllocationRule {
                enabled: true,
                selector: r"C:\Apps\Worker\worker.exe".into(),
                focus_selection: test_selection(focus),
                visible_window_selection: test_selection(visible),
                background_selection: test_selection(background),
            };
            assert_eq!(cpu_allocation_observation_requirements(&[rule]), expected);
        }
    }

    #[test]
    fn inactive_or_unconfigured_rules_need_no_catalog_or_session() {
        let mut observations = CycleObservations::with_sources(ObservationSources {
            current_process_id: || panic!("inactive selection read the process id"),
            current_session_id: || panic!("inactive selection read the session"),
            foreground_process_id: || panic!("inactive selection read focus"),
            visible_window_process_ids: || panic!("inactive selection read windows"),
            process_entries: || panic!("inactive selection read the catalog"),
            ..Default::default()
        });
        let mut choose = |automation, enabled| {
            select(
                &CpuAllocationSettings {
                    enabled,
                    rules: vec![],
                },
                &[],
                &ProcessGuardSettings::default(),
                CpuAllocationMode::SoftCpuSets,
                automation,
                false,
                &mut observations,
            )
        };
        assert!(matches!(choose(false, true), Selection::AutomationDisabled));
        assert!(matches!(choose(true, false), Selection::FeatureDisabled));
        assert!(matches!(choose(true, true), Selection::NoRules));
    }

    #[test]
    fn hard_name_rule_waits_for_a_verified_soft_path_mismatch_and_recovers() {
        use crate::config::executable_identity::ComparisonFixture;
        let path = std::path::Path::new(r"C:\Apps\worker.exe");
        let soft = [CpuAllocationRule {
            enabled: true,
            selector: r"C:\APPS\WORKER.EXE".into(),
            focus_selection: test_selection(1),
            visible_window_selection: test_selection(1),
            background_selection: test_selection(1),
        }];
        let hard = [CpuAllocationRule {
            selector: ExecutableSelector::from_name("worker.exe").unwrap(),
            ..soft[0].clone()
        }];
        for (evidence, expect_soft, expect_hard) in [
            (Some(true), true, false),
            (Some(false), false, true),
            (None, false, false),
            (Some(false), false, true),
            (Some(true), true, false),
        ] {
            let identity = ComparisonFixture {
                path: evidence,
                name: Some(true),
            };
            assert_eq!(
                unreserved_rule(&soft, &[], path, &identity),
                expect_soft.then_some(&soft[0])
            );
            assert_eq!(
                unreserved_rule(&hard, &soft, path, &identity),
                expect_hard.then_some(&hard[0])
            );
        }
    }

    #[test]
    fn static_selection_checks_access_and_session_before_paths_and_respects_soft_reservations() {
        let rule = CpuAllocationRule {
            enabled: true,
            selector: ExecutableSelector::from_name("worker.exe").unwrap(),
            focus_selection: test_selection(1),
            visible_window_selection: test_selection(1),
            background_selection: test_selection(1),
        };
        let soft = CpuAllocationRule {
            selector: r"C:\Verified\8\worker.exe".into(),
            ..rule.clone()
        };
        let settings = CpuAllocationSettings {
            enabled: true,
            rules: vec![rule],
        };
        let sources = ObservationSources {
            process_entries: || {
                Ok((0..=9)
                    .rev()
                    .map(|id| ProcessInfo {
                        creation_time: Some(100 + u64::from(id)),
                        is_critical: Some(id == 2),
                        can_set_information: id != 3,
                        ..ProcessInfo::from_entry(
                            id,
                            0,
                            if id == 4 { "other.exe" } else { "worker.exe" }.into(),
                        )
                    })
                    .collect())
            },
            process_metadata: |_, read_paths| assert!(!read_paths),
            current_process_id: || 1,
            current_session_id: || Some(3),
            foreground_process_id: || panic!("all tiers agree"),
            visible_window_process_ids: || panic!("visible and background agree"),
            cpu_topology: || panic!("topology belongs to reconciliation"),
            ..Default::default()
        };
        fn path(process: &ProcessInfo) -> Option<Cow<'_, std::path::Path>> {
            assert!((5..=9).contains(&process.id));
            (process.id != 9)
                .then(|| Cow::Owned(format!(r"C:\Verified\{}\worker.exe", process.id).into()))
        }
        for cross_session in [false, true] {
            let mut sources = sources;
            sources.process_session_id = if cross_session {
                |_| panic!("cross-session placement needs no target session")
            } else {
                |id| match id {
                    5 => None,
                    6 => Some(4),
                    7..=9 => Some(3),
                    _ => panic!("rejected PID {id}"),
                }
            };
            sources.verified_path = if cross_session {
                path
            } else {
                |p| {
                    assert!(p.id >= 7);
                    path(p)
                }
            };
            let mut observations = CycleObservations::with_sources(sources);
            for mode in [
                CpuAllocationMode::SoftCpuSets,
                CpuAllocationMode::HardAffinity,
            ] {
                let reservations: &[CpuAllocationRule] = if mode == CpuAllocationMode::HardAffinity
                {
                    std::slice::from_ref(&soft)
                } else {
                    &[]
                };
                let Selection::Ready {
                    targets,
                    scanned_processes,
                } = select(
                    &settings,
                    reservations,
                    &ProcessGuardSettings::default(),
                    mode,
                    true,
                    cross_session,
                    &mut observations,
                )
                else {
                    panic!("expected a complete selection")
                };
                assert_eq!(scanned_processes, 10);
                let expected: &[u32] = match (cross_session, reservations.is_empty()) {
                    (true, true) => &[8, 7, 6, 5],
                    (true, false) => &[7, 6, 5],
                    (false, true) => &[8, 7],
                    (false, false) => &[7],
                };
                assert_eq!(targets.len(), expected.len());
                for (target, &id) in targets.iter().zip(expected) {
                    assert_eq!(target.process_id, id);
                    assert_eq!(target.creation_time, 100 + u64::from(id));
                    assert_eq!(
                        target.executable_path,
                        format!(r"C:\Verified\{id}\worker.exe")
                    );
                    assert_eq!(target.mode, mode);
                    assert_eq!(target.selection, test_selection(1));
                }
            }
        }
    }
}
