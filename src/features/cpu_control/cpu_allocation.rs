use crate::{
    config::{
        CpuAllocationRule, CpuAllocationSettings, ExecutableIdentity, ExecutableSelector, Settings,
        UnresolvedRule,
    },
    cpu_topology::{CpuSelection, ProcessorId},
    runtime::observations::ExecutableObservations,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

pub(crate) mod generation;
pub(crate) mod selection;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuAllocationSnapshot {
    pub enabled: bool,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}

pub(crate) struct CpuAllocationTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) mode: CpuAllocationMode,
    pub(crate) selection: CpuSelection,
    pub(crate) creation_time: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalProcessorKind {
    Performance,
    Efficiency,
    Standard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalProcessorInfo {
    pub index: usize,
    pub core_index: usize,
    pub kind: LogicalProcessorKind,
    pub efficiency_class: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ZoneAllocationFailure {
    #[default]
    Waiting,
    Overridden,
    Unavailable,
    Degraded,
}

pub(crate) struct CpuAllocationGeneration {
    pub snapshot: CpuAllocationSnapshot,
    pub zone_counts: Option<(usize, usize)>,
    pub fallback_count: usize,
    pub zone_failure: ZoneAllocationFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuAllocationMode {
    SoftCpuSets,
    HardAffinity,
    PreserveHardAffinity,
    ReduceAffinity {
        processors_to_remove: u8,
        preserve_custom_affinity: bool,
    },
}

pub(crate) fn processor_affinity_hard_settings(settings: &Settings) -> CpuAllocationSettings {
    let mut processor_affinity_hard = settings.processor_affinity_hard.clone();
    processor_affinity_hard.rules.retain(|rule| {
        !hard_target_reserved_by_soft(&settings.cpu_sets_soft.rules, &rule.selector)
    });
    processor_affinity_hard
}

pub(crate) fn explicit_cpu_allocation_rules<'a>(
    settings: &'a Settings,
    alternate: Option<&'a Settings>,
) -> Vec<&'a [CpuAllocationRule]> {
    std::iter::once(settings)
        .chain(alternate)
        .flat_map(|profile| [&profile.cpu_sets_soft, &profile.processor_affinity_hard])
        .filter(|feature| feature.enabled)
        .filter(|feature| feature.rules.iter().any(cpu_allocation_rule_is_active))
        .map(|feature| feature.rules.as_slice())
        .collect()
}

pub(crate) fn contains_process(list: &[&[CpuAllocationRule]], executable_path: &str) -> bool {
    let executable_path = Path::new(executable_path);
    // Instance Balancing and Adaptive Engine must yield to a possible explicit allocation.
    list.iter().any(|rules| {
        !matches!(
            resolve_rule(rules, executable_path, &ExecutableObservations),
            Ok(None)
        )
    })
}

pub(crate) fn hard_target_reserved_by_soft(
    rules: &[CpuAllocationRule],
    target: &ExecutableSelector,
) -> bool {
    rules.iter().any(|rule| match target.exact_path() {
        Some(path) => rule
            .selector
            .matches_path(Path::new(path.trim_start()), &ExecutableObservations),
        None => rule.selector.same_target(target, &ExecutableObservations),
    })
}

pub(crate) fn zone_domain_supported(groups: u16, processors: &[LogicalProcessorInfo]) -> bool {
    groups == 1
        && processors.len() >= 2
        && processors.len() <= 64
        && logical_processor_mask(processors).count_ones() as usize == processors.len()
}

pub fn logical_processor_mask(processors: &[LogicalProcessorInfo]) -> u64 {
    processors
        .iter()
        .filter(|processor| processor.index < u64::BITS as usize)
        .map(|processor| 1_u64 << processor.index)
        .fold(0, |mask, bit| mask | bit)
}

pub fn logical_processor_kind_mask(
    processors: &[LogicalProcessorInfo],
    kind: LogicalProcessorKind,
) -> u64 {
    processors
        .iter()
        .filter(|processor| processor.kind == kind)
        .filter(|processor| processor.index < u64::BITS as usize)
        .map(|processor| 1_u64 << processor.index)
        .fold(0, |mask, bit| mask | bit)
}

pub fn logical_processor_no_smt_mask(processors: &[LogicalProcessorInfo]) -> u64 {
    let mut seen_cores = Vec::new();
    let mut mask = 0;
    for processor in processors {
        if seen_cores.contains(&processor.core_index) {
            continue;
        }
        seen_cores.push(processor.core_index);
        if processor.index < u64::BITS as usize {
            mask |= 1_u64 << processor.index;
        }
    }
    mask
}

pub(crate) fn logical_processors_for_group_zero(
    topology: &crate::cpu_topology::CpuTopology,
) -> Vec<LogicalProcessorInfo> {
    logical_processors_for_topology(topology)
        .into_iter()
        .filter_map(|(id, processor)| (id.group == 0).then_some(processor))
        .collect()
}

pub(crate) fn logical_processors_for_topology(
    topology: &crate::cpu_topology::CpuTopology,
) -> Vec<(ProcessorId, LogicalProcessorInfo)> {
    let cores = topology
        .processors()
        .iter()
        .map(|processor| processor.core)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(index, core)| (core, index))
        .collect::<BTreeMap<_, _>>();
    let minimum = topology
        .processors()
        .iter()
        .map(|processor| processor.efficiency_class)
        .min()
        .unwrap_or(0);
    let maximum = topology
        .processors()
        .iter()
        .map(|processor| processor.efficiency_class)
        .max()
        .unwrap_or(minimum);
    topology
        .processors()
        .iter()
        .map(|processor| {
            (
                processor.id,
                LogicalProcessorInfo {
                    index: usize::from(processor.id.number),
                    core_index: cores[&processor.core],
                    kind: processor_kind(processor.efficiency_class, minimum, maximum),
                    efficiency_class: processor.efficiency_class,
                },
            )
        })
        .collect()
}

fn processor_kind(
    efficiency_class: u8,
    min_efficiency_class: u8,
    max_efficiency_class: u8,
) -> LogicalProcessorKind {
    if min_efficiency_class == max_efficiency_class {
        LogicalProcessorKind::Standard
    } else if efficiency_class == max_efficiency_class {
        LogicalProcessorKind::Performance
    } else if efficiency_class == min_efficiency_class {
        LogicalProcessorKind::Efficiency
    } else {
        LogicalProcessorKind::Standard
    }
}

fn enabled_rule_process_names(rules: &[CpuAllocationRule]) -> HashSet<String> {
    rules
        .iter()
        .filter(|rule| cpu_allocation_rule_is_active(rule))
        .filter_map(|rule| match &rule.selector {
            ExecutableSelector::ExactPath { executable_path } => {
                Path::new(executable_path.trim_start())
                    .file_name()
                    .and_then(|name| name.to_str())
            }
            ExecutableSelector::ExactName { executable_name } => Some(executable_name.as_str()),
            ExecutableSelector::NamePattern { .. } => None,
        })
        .map(str::to_ascii_lowercase)
        .collect()
}

fn process_name_may_match(
    names: &HashSet<String>,
    unicode_names: &[&str],
    process_name: &str,
) -> bool {
    // Catalog names already have lowercase ASCII characters.
    if names.contains(process_name) {
        return true;
    }
    if process_name.is_ascii() {
        unicode_names
            .iter()
            .any(|name| ExecutableObservations.same_name(name, process_name))
    } else {
        names
            .iter()
            .any(|name| ExecutableObservations.same_name(name, process_name))
    }
}

fn resolve_rule<'a>(
    rules: &'a [CpuAllocationRule],
    executable_path: &Path,
    identity: &impl ExecutableIdentity,
) -> Result<Option<&'a CpuAllocationRule>, UnresolvedRule> {
    // A disabled exact rule also preserves the per-path process guard exclusion.
    let selected = ExecutableSelector::select_rule(rules, executable_path, identity, |rule| {
        (rule.selector.exact_path().is_some() || cpu_allocation_rule_is_active(rule))
            .then_some(&rule.selector)
    })?;
    Ok(selected.filter(|rule| cpu_allocation_rule_is_active(rule)))
}

pub(crate) fn cpu_allocation_rule_is_active(rule: &CpuAllocationRule) -> bool {
    rule.enabled && rule.has_cpu_selection() && rule.selector.is_configured()
}

pub(crate) fn rule_needs_foreground(rule: &CpuAllocationRule) -> bool {
    cpu_allocation_rule_is_active(rule)
        && (rule.focus_selection != rule.visible_window_selection
            || rule.focus_selection != rule.background_selection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::is_builtin_process_excluded;

    fn matching_rule<'a>(
        rules: &'a [CpuAllocationRule],
        path: &Path,
    ) -> Option<&'a CpuAllocationRule> {
        selection::unreserved_rule(rules, &[], path, &ExecutableObservations)
    }

    #[test]
    fn zoning_declines_unknown_multigroup_and_unrepresentable_domains() {
        let processors = (0..8)
            .map(|index| LogicalProcessorInfo {
                index,
                core_index: index,
                kind: LogicalProcessorKind::Standard,
                efficiency_class: 0,
            })
            .collect::<Vec<_>>();
        assert!(zone_domain_supported(1, &processors));
        for groups in [0, 2, 4] {
            assert!(!zone_domain_supported(groups, &processors));
        }
        assert!(!zone_domain_supported(1, &processors[..1]));
        let mut invalid = processors.clone();
        invalid[0].index = 64;
        assert!(!zone_domain_supported(1, &invalid));
        invalid[0].index = 1;
        assert!(!zone_domain_supported(1, &invalid));
    }

    #[test]
    fn rule_match_is_case_insensitive_and_ignores_disabled_or_empty_masks() {
        let rules = vec![
            CpuAllocationRule {
                enabled: false,
                selector: r"C:\Apps\Browser\browser.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(1),
                visible_window_selection: crate::cpu_topology::test_selection(1),
                background_selection: crate::cpu_topology::test_selection(1),
            },
            CpuAllocationRule {
                enabled: true,
                selector: r"C:\Apps\Backup\backup.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(0),
                visible_window_selection: crate::cpu_topology::test_selection(0),
                background_selection: crate::cpu_topology::test_selection(0),
            },
            CpuAllocationRule {
                enabled: true,
                selector: r" C:\Apps\Worker\Worker.EXE".into(),
                focus_selection: crate::cpu_topology::test_selection(0b001),
                visible_window_selection: crate::cpu_topology::test_selection(0b010),
                background_selection: crate::cpu_topology::test_selection(0b100),
            },
        ];

        assert!(matching_rule(&rules, Path::new(r"c:\apps\worker\worker.exe")).is_some());
        assert!(matching_rule(&rules, Path::new(r"C:\Apps\Browser\browser.exe")).is_none());
        assert!(matching_rule(&rules, Path::new(r"C:\Apps\Backup\backup.exe")).is_none());
        assert!(matching_rule(&rules, Path::new(r"D:\Other\worker.exe")).is_none());

        let literal_rules = [CpuAllocationRule {
            selector: r"C:\Apps\Worker\Worker.EXE ".into(),
            ..rules[2].clone()
        }];
        assert!(matching_rule(&literal_rules, Path::new(r"c:\apps\worker\worker.exe")).is_none());
        assert!(
            matching_rule(&literal_rules, Path::new(literal_rules[0].selector.value())).is_some()
        );
    }

    #[test]
    fn uncertain_path_neither_authorizes_a_name_rule_nor_yields_to_automatic_placement() {
        use crate::config::executable_identity::ComparisonFixture;

        let path = Path::new(r"C:\Apps\worker.exe");
        let name = CpuAllocationRule {
            enabled: true,
            selector: ExecutableSelector::from_name("worker.exe").unwrap(),
            focus_selection: crate::cpu_topology::test_selection(1),
            visible_window_selection: crate::cpu_topology::test_selection(1),
            background_selection: crate::cpu_topology::test_selection(1),
        };
        let blocked = CpuAllocationRule {
            enabled: false,
            selector: r"C:\Apps\WORKER.exe".into(),
            ..name.clone()
        };
        let rules = [name, blocked];
        let select = |matched| {
            resolve_rule(
                &rules,
                path,
                &ComparisonFixture {
                    name: Some(true),
                    path: matched,
                },
            )
        };
        assert!(select(None).is_err());
        assert!(matches!(select(Some(true)), Ok(None)));
        assert_eq!(select(Some(false)).unwrap(), Some(&rules[0]));
    }

    #[test]
    fn process_name_prefilter_allows_trimmed_and_unicode_rule_spellings() {
        let rule = |path: &str| CpuAllocationRule {
            enabled: true,
            selector: path.into(),
            focus_selection: crate::cpu_topology::test_selection(1),
            visible_window_selection: crate::cpu_topology::test_selection(1),
            background_selection: crate::cpu_topology::test_selection(1),
        };
        let rules = [
            rule(r" C:\Apps\Worker.EXE"),
            rule("C:\\Apps\\worker.exe\u{3000}"),
            rule(r"C:\Apps\éditeur.exe"),
            rule(r"C:\Apps\ leading.exe"),
        ];
        let names = enabled_rule_process_names(&rules);
        let unicode_names = names
            .iter()
            .map(String::as_str)
            .filter(|name| !name.is_ascii())
            .collect::<Vec<_>>();
        for name in [
            "worker.exe",
            "Éditeur.exe",
            " leading.exe",
            "worker.exe\u{3000}",
        ] {
            assert!(process_name_may_match(&names, &unicode_names, name));
        }
        assert!(!process_name_may_match(
            &names,
            &unicode_names,
            "different.exe"
        ));
        assert!(matching_rule(&rules, Path::new(r"D:\Other\éditeur.exe")).is_none());
    }

    #[test]
    fn builtin_exclusions_cover_sensitive_windows_shell_processes() {
        for process_name in [
            "explorer.exe",
            "RtkAudUService64.exe",
            "SearchApp.exe",
            "SearchHost.exe",
            "SystemSettings.exe",
            "TextInputHost.exe",
        ] {
            assert!(is_builtin_process_excluded(process_name), "{process_name}");
        }

        assert!(!is_builtin_process_excluded("chat.exe"));
    }

    #[test]
    fn built_in_exclusions_include_system_processes() {
        assert!(is_builtin_process_excluded("csrss.exe"));
        assert!(is_builtin_process_excluded("winlogon.exe"));
        assert!(!is_builtin_process_excluded("browser.exe"));
    }

    #[test]
    fn hybrid_topology_classifies_min_and_max_efficiency_classes() {
        assert_eq!(processor_kind(0, 0, 1), LogicalProcessorKind::Efficiency);
        assert_eq!(processor_kind(1, 0, 1), LogicalProcessorKind::Performance);
        assert_eq!(processor_kind(2, 0, 3), LogicalProcessorKind::Standard);
    }
}

#[cfg(test)]
mod topology_tests;
