use rust_i18n::t;

use crate::{
    config::Settings,
    cpu_topology::{
        CacheKind, CpuSelection, CpuTopology, LogicalProcessorInfo, LogicalProcessorKind,
        ProcessorGroup, ProcessorId, SavedSelectionError, SelectionError,
    },
    memory_units::capacity_label,
    platform::windows::cpu_set_inventory::{self, CpuSetRecord},
};

/// Read the active layout for the CPU Allocation and Process List editors.
pub(crate) fn processor_topology() -> Result<CpuTopology, String> {
    crate::platform::windows::cpu_allocation::topology::processor_topology()
}

/// Point-in-time facts only. Never expose native IDs or infer a target's access.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SoftMappingPreview {
    Checked {
        missing: MappingMembers,
        allocated: MappingMembers,
    },
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MappingMembers {
    members: Vec<ProcessorId>,
    pub(crate) processors: String,
}

impl MappingMembers {
    pub(crate) fn new(members: impl Into<Vec<ProcessorId>>) -> Self {
        let members = members.into();
        Self {
            processors: processor_list(&members),
            members,
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.members.len()
    }

    fn overlap(&self, selected: &[ProcessorId]) -> usize {
        // Both the verified topology and saved selections are ordered by (group, number).
        self.members
            .iter()
            .filter(|id| selected.binary_search(id).is_ok())
            .count()
    }
}

impl SoftMappingPreview {
    pub(crate) fn adaptive_background(
        &self,
        topology: &CpuTopology,
        draft: &Settings,
    ) -> [String; 2] {
        use crate::features::cpu_control::adaptive_engine_process::{
            preview_soft_background, SoftPreviewError,
        };
        let Self::Checked { missing, allocated } = self else {
            return Default::default();
        };
        [draft, draft.battery_profile()].map(|source| {
            let settings = &source.adaptive_engine_process;
            let detail = match preview_soft_background(settings, topology) {
                Ok(selected) => t!(
                    "processor_groups.adaptive_members",
                    members = processor_list(&selected),
                    missing = missing.overlap(&selected),
                    allocated = allocated.overlap(&selected)
                )
                .into_owned(),
                Err(SoftPreviewError::DifferentMethod) => {
                    return t!("processor_groups.adaptive_method").into_owned()
                }
                Err(SoftPreviewError::NeedsLoad) => {
                    t!("cpu_allocation.indexed_load_required").into_owned()
                }
                Err(SoftPreviewError::Empty) => t!("cpu_allocation.no_logical_cpus").into_owned(),
                Err(SoftPreviewError::EntireLayout) => {
                    t!("processor_groups.adaptive_all").into_owned()
                }
                Err(SoftPreviewError::Custom(error)) => {
                    saved_selection_error(error, &settings.specific_processors, topology, false)
                }
            };
            let label = super::adaptive_presets::background_processor_selection_label(
                settings.background_processor_selection,
            );
            format!("{label} · {detail}")
        })
    }

    pub(crate) fn read(selection: &CpuSelection, topology: &CpuTopology) -> Option<Self> {
        Self::read_with(Some(selection), topology, || {
            cpu_set_inventory::query().ok()
        })
    }

    pub(crate) fn read_layout(topology: &CpuTopology) -> Option<Self> {
        Self::read_with(None, topology, || cpu_set_inventory::query().ok())
    }

    fn read_with(
        selection: Option<&CpuSelection>,
        topology: &CpuTopology,
        read: impl FnOnce() -> Option<Vec<CpuSetRecord>>,
    ) -> Option<Self> {
        if topology.groups().len() < 2 || selection.is_some_and(CpuSelection::is_empty) {
            return None;
        }
        let members = selection
            .map(|selection| selection.resolve_processors(topology))
            .transpose()
            .ok()?;
        let Some(inventory) = read().and_then(cpu_set_inventory::index) else {
            return Some(Self::Unavailable);
        };
        // Retain only the exceptions, never the native CPU Set IDs.
        let mut allocated = Vec::new();
        let mut missing = Vec::new();
        let mut check = |member| match inventory.get(&member) {
            Some(CpuSetRecord::Allocated { .. }) => allocated.push(member),
            Some(CpuSetRecord::Unallocated { .. }) => {}
            None => missing.push(member),
        };
        if let Some(members) = members {
            members.iter().copied().for_each(check);
        } else {
            for processor in topology.processors() {
                check(processor.id);
            }
            // An unexpected processor means the displayed layout may already be stale.
            if inventory.len() + missing.len() != topology.processors().len() {
                return Some(Self::Unavailable);
            }
        }
        Some(Self::Checked {
            missing: MappingMembers::new(missing),
            allocated: MappingMembers::new(allocated),
        })
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_topology::{test_multi_group_topology, test_selection, test_topology};

    #[test]
    fn soft_preview_requires_current_group_qualified_mappings() {
        let single = test_selection(1);
        let topology = test_multi_group_topology();
        assert_eq!(
            SoftMappingPreview::read_with(None, &test_topology(), || panic!("unexpected query")),
            None
        );
        assert_eq!(
            SoftMappingPreview::read_with(Some(&CpuSelection::default()), &topology, || panic!(
                "unexpected query"
            )),
            None
        );
        for layout in [&test_topology(), &topology] {
            assert_eq!(
                SoftMappingPreview::read_with(Some(&single), layout, || panic!("unexpected query")),
                None,
                "single-group or stale selections skip discovery",
            );
        }
        let first = ProcessorId {
            group: 0,
            number: 63,
        };
        let second = ProcessorId {
            group: 1,
            number: 63,
        };
        let selection = CpuSelection::bind(&topology, vec![first, second]).unwrap();
        let preview =
            |records| SoftMappingPreview::read_with(Some(&selection), &topology, || records);
        let a = CpuSetRecord::Unallocated {
            processor: first,
            id: 42,
        };
        let b = CpuSetRecord::Allocated {
            processor: second,
            id: 900,
        };
        let unselected = CpuSetRecord::Allocated {
            processor: ProcessorId {
                group: 0,
                number: 0,
            },
            id: 308,
        };
        let layout = |records| SoftMappingPreview::read_with(None, &topology, || records);
        let missing = topology
            .processors()
            .iter()
            .map(|cpu| cpu.id)
            .filter(|id| *id != first && *id != second)
            .collect::<Vec<_>>();
        assert_eq!(
            layout(Some(vec![b, a])),
            Some(SoftMappingPreview::Checked {
                missing: MappingMembers::new(missing),
                allocated: MappingMembers::new([second]),
            })
        );
        let unexpected = CpuSetRecord::Unallocated {
            processor: ProcessorId {
                group: 1,
                number: 1,
            },
            id: 310,
        };
        assert_eq!(
            layout(Some(vec![a, b, unexpected])),
            Some(SoftMappingPreview::Unavailable)
        );
        for (records, missing, allocated) in [
            (vec![b, unselected, a], vec![], vec![second]),
            (vec![a, unselected], vec![second], vec![]),
            (vec![unselected, b], vec![first], vec![second]),
            (vec![], vec![first, second], vec![]),
        ] {
            assert_eq!(
                preview(Some(records)),
                Some(SoftMappingPreview::Checked {
                    missing: MappingMembers::new(missing),
                    allocated: MappingMembers::new(allocated),
                })
            );
        }
        for conflict in [
            CpuSetRecord::Unallocated {
                processor: first,
                id: 901,
            },
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 0,
                    number: 0,
                },
                id: 42,
            },
        ] {
            assert_eq!(
                preview(Some(vec![a, b, conflict])),
                Some(SoftMappingPreview::Unavailable)
            );
            assert_eq!(
                layout(Some(vec![a, b, conflict])),
                Some(SoftMappingPreview::Unavailable)
            );
        }
        assert_eq!(preview(None), Some(SoftMappingPreview::Unavailable));
        assert_eq!(layout(None), Some(SoftMappingPreview::Unavailable));
    }
}
