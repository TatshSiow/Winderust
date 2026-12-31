use rust_i18n::t;

use crate::{
    cpu_topology::{
        CacheKind, CpuSelection, CpuTopology, LogicalProcessorInfo, LogicalProcessorKind,
        ProcessorGroup, ProcessorId, SavedSelectionError, SelectionError,
    },
    memory_units::capacity_label,
};

/// Read the active layout for the CPU Allocation and Process List editors.
pub(crate) fn processor_topology() -> Result<CpuTopology, String> {
    crate::platform::windows::cpu_allocation::topology::processor_topology()
}

/// The grid caches even a failed sample for this group. Read only on a cache miss.
pub(crate) struct ProcessorClockQuery<'a> {
    topology: &'a CpuTopology,
    pub(crate) group: &'a ProcessorGroup,
}

impl<'a> ProcessorClockQuery<'a> {
    pub(crate) fn for_topology(topology: &'a CpuTopology) -> Option<Self> {
        let [group] = topology.groups() else {
            return None;
        };
        Some(Self { topology, group })
    }

    pub(crate) fn read(self) -> Option<[u32; 64]> {
        crate::cpu::processor_reported_clocks(self.topology)
    }
}

pub(crate) fn core_presets(
    topology: &CpuTopology,
    processors: &[(ProcessorId, LogicalProcessorInfo)],
) -> Result<Vec<(CpuSelection, String)>, crate::cpu_topology::SelectionError> {
    let all = processors.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let of_kind = |kind| {
        processors
            .iter()
            .filter(|(_, cpu)| cpu.kind == kind)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
    };
    let p = of_kind(LogicalProcessorKind::Performance);
    let e = of_kind(LogicalProcessorKind::Efficiency);
    let mut cores = std::collections::BTreeSet::new();
    let smt = processors
        .iter()
        .filter(|(_, cpu)| cores.insert(cpu.core_index))
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    let without_smt = |members: &[ProcessorId]| {
        members
            .iter()
            .filter(|id| smt.contains(id))
            .copied()
            .collect::<Vec<_>>()
    };
    let p_smt = without_smt(&p);
    let e_smt = without_smt(&e);
    let mut presets = [
        ("cpu_allocation.all", all.clone()),
        ("cpu_allocation.p_cores", p),
        ("cpu_allocation.e_cores", e),
        ("cpu_allocation.all_cores_no_smt", smt),
        ("cpu_allocation.p_cores_no_smt", p_smt),
        ("cpu_allocation.e_cores_no_smt", e_smt),
    ]
    .into_iter()
    .filter(|(_, members)| !members.is_empty())
    .map(|(key, members)| {
        CpuSelection::bind(topology, members).map(|selection| (selection, t!(key).to_string()))
    })
    .collect::<Result<Vec<_>, _>>()?;
    let groups = all
        .iter()
        .map(|id| id.group)
        .collect::<std::collections::BTreeSet<_>>();
    if groups.len() > 1 {
        for group in groups {
            let members = all.iter().copied().filter(|id| id.group == group).collect();
            presets.push((
                CpuSelection::bind(topology, members)?,
                t!("cpu_allocation.processor_group_preset", group = group).into_owned(),
            ));
        }
    }
    presets.extend(cache_presets(topology, &all)?);
    Ok(presets)
}

pub(crate) fn cache_presets(
    topology: &CpuTopology,
    available: &[ProcessorId],
) -> Result<Vec<(CpuSelection, String)>, crate::cpu_topology::SelectionError> {
    topology
        .caches()
        .iter()
        .filter(|domain| {
            domain.level == 3 && matches!(domain.kind, CacheKind::Unified | CacheKind::Data)
        })
        .enumerate()
        .filter(|(_, domain)| domain.processors.iter().all(|id| available.contains(id)))
        .map(|(index, domain)| {
            let size = capacity_label(u64::from(domain.size_bytes));
            let groups = domain
                .processors
                .iter()
                .map(|id| id.group)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|group| format!("G{group}"))
                .collect::<Vec<_>>()
                .join(" / ");
            Ok((
                CpuSelection::bind(topology, domain.processors.clone())?,
                t!(
                    "cpu_allocation.cache_domain",
                    index = index + 1,
                    groups = groups,
                    size = size
                )
                .to_string(),
            ))
        })
        .collect()
}

/// Explain a rejected selection without replacing its signature or projecting away members.
pub(crate) fn saved_selection_error(
    error: SavedSelectionError,
    selection: &CpuSelection,
    topology: &CpuTopology,
    group_zero_only: bool,
) -> String {
    let key = match error {
        SavedSelectionError::MissingTopology => "cpu_allocation.selection_missing_topology",
        SavedSelectionError::TopologyChanged => "cpu_allocation.selection_topology_changed",
        SavedSelectionError::Selection(SelectionError::Empty) => "cpu_allocation.no_logical_cpus",
        SavedSelectionError::Selection(SelectionError::Unknown) => {
            "cpu_allocation.selection_unavailable"
        }
        SavedSelectionError::Selection(SelectionError::UnsupportedGroup) => {
            "cpu_allocation.selection_group_unsupported"
        }
        SavedSelectionError::Selection(
            SelectionError::Duplicate | SelectionError::InvalidNumber,
        ) => "cpu_allocation.selection_invalid",
    };
    let mut message = t!("cpu_allocation.selection_needs_review", reason = t!(key)).into_owned();
    // Resolution stops at signature drift. Still identify each affected member for review.
    let mut missing = Vec::new();
    let mut unsupported = Vec::new();
    for id in selection.processors() {
        if topology
            .processors()
            .binary_search_by_key(id, |cpu| cpu.id)
            .is_err()
        {
            missing.push(*id);
        } else if group_zero_only && id.group != 0 {
            unsupported.push(*id);
        }
    }
    for (members, key) in [
        (missing, "cpu_allocation.missing_members"),
        (unsupported, "cpu_allocation.outside_group_zero"),
    ] {
        if !members.is_empty() {
            message.push('\n');
            message.push_str(&t!(key, processors = processor_list(&members)));
        }
    }
    message
}

pub(crate) fn selection_text(selection: &CpuSelection) -> String {
    if selection.is_empty() {
        return t!("cpu_allocation.no_logical_cpus").to_string();
    }
    processor_list(selection.processors())
}

fn processor_list(processors: &[ProcessorId]) -> String {
    processors
        .iter()
        .map(|id| format!("G{}:CPU {}", id.group, id.number))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn processor_kind_label(kind: LogicalProcessorKind) -> String {
    t!(match kind {
        LogicalProcessorKind::Performance => "cpu_allocation.p_core",
        LogicalProcessorKind::Efficiency => "cpu_allocation.e_core",
        LogicalProcessorKind::Standard => "cpu_allocation.core",
    })
    .into_owned()
}
