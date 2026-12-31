use std::{
    collections::{BTreeMap, BTreeSet},
    ptr::{null_mut, read_unaligned},
    slice,
};

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA},
    System::SystemInformation::{
        CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    },
};

use crate::{cpu_topology::ProcessorId, win_util::last_error};

use super::ProcessOperationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuSetRecord {
    Unallocated { processor: ProcessorId, id: u32 },
    Allocated { processor: ProcessorId, id: u32 },
}

impl CpuSetRecord {
    pub(crate) fn processor(&self) -> ProcessorId {
        match *self {
            Self::Unallocated { processor, .. } | Self::Allocated { processor, .. } => processor,
        }
    }

    pub(crate) fn id(&self) -> u32 {
        match *self {
            Self::Unallocated { id, .. } | Self::Allocated { id, .. } => id,
        }
    }
}

/// A missing mapping can be reported per selection. Ambiguous inventories are unusable.
pub(crate) fn index(entries: Vec<CpuSetRecord>) -> Option<BTreeMap<ProcessorId, CpuSetRecord>> {
    let mut processors = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for entry in entries {
        let processor = entry.processor();
        if processor.number >= 64
            || processors.insert(processor, entry).is_some()
            || !ids.insert(entry.id())
        {
            return None;
        }
    }
    Some(processors)
}

pub(crate) fn query() -> Result<Vec<CpuSetRecord>, ProcessOperationError> {
    const _: () = assert!(align_of::<u64>() >= align_of::<SYSTEM_CPU_SET_INFORMATION>());

    let mut returned_length = 0;
    // SAFETY: a null buffer with zero length requests the required byte count.
    let probe_ok =
        unsafe { GetSystemCpuSetInformation(null_mut(), 0, &mut returned_length, null_mut(), 0) };
    if probe_ok == 0 {
        let error = last_error();
        if error != ERROR_INSUFFICIENT_BUFFER {
            return Err(ProcessOperationError::Failed {
                operation: "GetSystemCpuSetInformation",
                code: error,
            });
        }
    }
    if returned_length == 0 {
        return Ok(Vec::new());
    }

    let capacity = returned_length;
    let mut buffer = vec![0_u64; (capacity as usize).div_ceil(size_of::<u64>())];
    // SAFETY: buffer is aligned and contains at least capacity writable bytes.
    // returned_length receives the count, and null process and zero flags are documented inputs.
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buffer.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>(),
            capacity,
            &mut returned_length,
            null_mut(),
            0,
        )
    };
    if ok == 0 {
        return Err(ProcessOperationError::Failed {
            operation: "GetSystemCpuSetInformation",
            code: last_error(),
        });
    }
    if returned_length > capacity {
        return Err(ProcessOperationError::Failed {
            operation: "GetSystemCpuSetInformation",
            code: ERROR_INVALID_DATA,
        });
    }
    // SAFETY: the returned bytes lie within the initialized backing allocation.
    let bytes =
        unsafe { slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), returned_length as usize) };
    cpu_set_inventory_from_bytes(bytes)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CpuSetInformationHeader {
    size: u32,
    cpu_set_type: i32,
}

fn cpu_set_inventory_from_bytes(buffer: &[u8]) -> Result<Vec<CpuSetRecord>, ProcessOperationError> {
    let mut ids = Vec::with_capacity(buffer.len() / size_of::<SYSTEM_CPU_SET_INFORMATION>());
    let mut offset = 0_usize;
    let header_size = size_of::<CpuSetInformationHeader>();
    while offset.saturating_add(header_size) <= buffer.len() {
        // SAFETY: the preceding bounds check guarantees a complete header; unaligned reads are
        // required because the API returns a packed variable-length byte buffer.
        let header = unsafe {
            read_unaligned(
                buffer
                    .as_ptr()
                    .add(offset)
                    .cast::<CpuSetInformationHeader>(),
            )
        };
        let record_size = header.size as usize;
        if record_size < header_size || offset.saturating_add(record_size) > buffer.len() {
            return Err(ProcessOperationError::Failed {
                operation: "CPU Set inventory record",
                code: ERROR_INVALID_DATA,
            });
        }
        if header.cpu_set_type == CpuSetInformation {
            if record_size < size_of::<SYSTEM_CPU_SET_INFORMATION>() {
                return Err(ProcessOperationError::Failed {
                    operation: "CPU Set inventory record",
                    code: ERROR_INVALID_DATA,
                });
            }
            // SAFETY: the record-size check guarantees a complete structure and the same packed
            // API buffer requires an unaligned read.
            let info = unsafe {
                read_unaligned(
                    buffer
                        .as_ptr()
                        .add(offset)
                        .cast::<SYSTEM_CPU_SET_INFORMATION>(),
                )
            };
            // SAFETY: CpuSetInformation selects the CpuSet union member.
            let cpu_set = unsafe { info.Anonymous.CpuSet };
            if cpu_set.LogicalProcessorIndex >= 64 {
                return Err(ProcessOperationError::Failed {
                    operation: "CPU Set inventory processor index",
                    code: ERROR_INVALID_DATA,
                });
            }
            let processor = ProcessorId {
                group: cpu_set.Group,
                number: cpu_set.LogicalProcessorIndex,
            };
            let id = cpu_set.Id;
            // SAFETY: AllFlags is the documented byte representation of the CPU Set flags union.
            let flags = unsafe { cpu_set.Anonymous1.AllFlags };
            // Allocated is the second bit in SYSTEM_CPU_SET_INFORMATION::AllFlags.
            ids.push(if flags & 0b10 != 0 {
                CpuSetRecord::Allocated { processor, id }
            } else {
                CpuSetRecord::Unallocated { processor, id }
            });
        }
        offset += record_size;
    }
    if offset != buffer.len() {
        return Err(ProcessOperationError::Failed {
            operation: "CPU Set inventory record",
            code: ERROR_INVALID_DATA,
        });
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_cpu_set_inventory_is_rejected() {
        assert!(cpu_set_inventory_from_bytes(&[0; 3]).is_err());
        assert!(cpu_set_inventory_from_bytes(&[0; 8]).is_err());
        let record = cpu_set_record(
            ProcessorId {
                group: 0,
                number: 0,
            },
            100,
            2,
        );
        for size in size_of::<CpuSetInformationHeader>()..record.len() {
            let mut partial = record[..size].to_vec();
            partial[..4].copy_from_slice(&(size as u32).to_le_bytes());
            assert!(cpu_set_inventory_from_bytes(&partial).is_err());
        }
    }

    fn cpu_set_record(processor: ProcessorId, id: u32, flags: u8) -> Vec<u8> {
        use std::mem::offset_of;
        use windows_sys::Win32::System::SystemInformation::SYSTEM_CPU_SET_INFORMATION_0_0;

        let size = size_of::<SYSTEM_CPU_SET_INFORMATION>();
        let mut buffer = vec![0; size];
        buffer[..4].copy_from_slice(&(size as u32).to_le_bytes());
        let payload = offset_of!(SYSTEM_CPU_SET_INFORMATION, Anonymous);
        let id_offset = payload + offset_of!(SYSTEM_CPU_SET_INFORMATION_0_0, Id);
        buffer[id_offset..id_offset + 4].copy_from_slice(&id.to_le_bytes());
        let group = payload + offset_of!(SYSTEM_CPU_SET_INFORMATION_0_0, Group);
        buffer[group..group + 2].copy_from_slice(&processor.group.to_le_bytes());
        let index = payload + offset_of!(SYSTEM_CPU_SET_INFORMATION_0_0, LogicalProcessorIndex);
        buffer[index] = processor.number;
        let flags_offset = payload + offset_of!(SYSTEM_CPU_SET_INFORMATION_0_0, Anonymous1);
        buffer[flags_offset] = flags;
        buffer
    }

    #[test]
    fn cpu_set_inventory_retains_group_qualified_processors() {
        let expected = vec![
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 0,
                    number: 63,
                },
                id: 100,
            },
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 2,
                    number: 63,
                },
                id: 200,
            },
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 2,
                    number: 0,
                },
                id: 300,
            },
        ];
        let buffer = expected
            .iter()
            .flat_map(|record| cpu_set_record(record.processor(), record.id(), 0))
            .collect::<Vec<_>>();
        assert_eq!(cpu_set_inventory_from_bytes(&buffer).unwrap(), expected);
    }

    #[test]
    fn cpu_set_inventory_rejects_out_of_range_processors_in_every_group() {
        for group in [0, 2] {
            let processor = ProcessorId { group, number: 63 };
            assert_eq!(
                cpu_set_inventory_from_bytes(&cpu_set_record(processor, 100, 0)).unwrap(),
                vec![CpuSetRecord::Unallocated { processor, id: 100 }]
            );
            let invalid = ProcessorId { group, number: 64 };
            assert!(cpu_set_inventory_from_bytes(&cpu_set_record(invalid, 100, 0)).is_err());
        }
    }

    #[test]
    fn cpu_set_inventory_retains_allocation_without_treating_other_flags_as_reserved() {
        for group in [0, 2] {
            for flags in [0, 1, 2, 4, 6, 8, 255] {
                let processor = ProcessorId { group, number: 1 };
                let expected = if flags & 2 != 0 {
                    CpuSetRecord::Allocated { processor, id: 100 }
                } else {
                    CpuSetRecord::Unallocated { processor, id: 100 }
                };
                assert_eq!(
                    cpu_set_inventory_from_bytes(&cpu_set_record(processor, 100, flags)).unwrap(),
                    vec![expected],
                    "group {group}, flags {flags:#x}"
                );
            }
        }
    }

    #[test]
    fn empty_cpu_set_buffer_yields_no_ids() {
        assert!(cpu_set_inventory_from_bytes(&[]).unwrap().is_empty());
    }

    #[cfg(not(miri))]
    #[test]
    fn native_cpu_set_inventory_records_real_processors() {
        let inventory = index(query().expect("read CPU Sets through the native adapter"))
            .expect("unique CPU Set IDs and group-qualified processors");
        let topology = super::super::cpu_allocation::topology::query()
            .expect("read Windows processor topology");
        eprintln!(
            "Native CPU Set coverage: {} processors in {} active groups, multi-group exercised: {}",
            inventory.len(),
            topology.groups().len(),
            topology.groups().len() > 1,
        );
        assert!(!inventory.is_empty());
        assert!(inventory
            .keys()
            .copied()
            .eq(topology.processors().iter().map(|cpu| cpu.id)));
    }
}
