use std::{cell::RefCell, slice};

use windows_sys::{
    Wdk::System::SystemInformation::NtQuerySystemInformation,
    Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_INFO_CLASS, UNICODE_STRING},
};

// Added in Windows 11 build 26100.4770 and absent from the current Windows bindings.
const SYSTEM_BASIC_PROCESS_INFORMATION: i32 = 252;
const MAX_SNAPSHOT_BYTES: u32 = 16 * 1024 * 1024;

#[repr(C)]
struct BasicProcessEntry {
    next_entry_offset: u32,
    process_id: usize,
    parent_id: usize,
    sequence_number: u64,
    image_name: UNICODE_STRING,
}

thread_local! {
    static BUFFER: RefCell<Option<Vec<u64>>> = const { RefCell::new(Some(Vec::new())) };
}

/// Project every record before applying caller-specific name or visibility rules.
pub(crate) fn list_process_entries<T>(
    project: impl Fn(u32, u32, &[u16]) -> Option<T>,
) -> Option<Vec<T>> {
    BUFFER.with_borrow_mut(|scratch| {
        let buffer = scratch.as_mut()?;
        let mut required = 0;
        for _ in 0..3 {
            let capacity = u32::try_from(size_of_val(buffer.as_slice())).ok()?;
            // SAFETY: the buffer is aligned and writable for capacity bytes. The zero-length
            // call only requests the required size. required is a writable ULONG.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_BASIC_PROCESS_INFORMATION,
                    if capacity == 0 {
                        std::ptr::null_mut()
                    } else {
                        buffer.as_mut_ptr().cast()
                    },
                    capacity,
                    &mut required,
                )
            };
            match status {
                STATUS_INVALID_INFO_CLASS => {
                    *scratch = None;
                    return None;
                }
                STATUS_INFO_LENGTH_MISMATCH
                    if required > capacity && required <= MAX_SNAPSHOT_BYTES =>
                {
                    let bytes = (required + required / 4).min(MAX_SNAPSHOT_BYTES);
                    let words = (bytes as usize).div_ceil(size_of::<u64>());
                    buffer.try_reserve_exact(words - buffer.len()).ok()?;
                    buffer.resize(words, 0);
                }
                0 if required <= capacity => {
                    // SAFETY: the initialized backing buffer contains required bytes and
                    // remains alive for the entire parse.
                    let bytes = unsafe {
                        slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), required as usize)
                    };
                    return parse_entries(bytes, project);
                }
                _ => return None,
            }
        }
        None
    })
}

fn parse_entries<T>(
    bytes: &[u8],
    project: impl Fn(u32, u32, &[u16]) -> Option<T>,
) -> Option<Vec<T>> {
    let mut entries = Vec::new();
    let mut remaining = bytes;
    loop {
        let header_size = size_of::<BasicProcessEntry>();
        let header = remaining.get(..header_size)?;
        // SAFETY: header has the full initialized C layout. Every field accepts any bit
        // pattern. The image pointer is validated separately before reading the name.
        let entry = unsafe { header.as_ptr().cast::<BasicProcessEntry>().read_unaligned() };
        let next = entry.next_entry_offset as usize;
        if next != 0 && next < header_size {
            return None;
        }
        let record = if next == 0 {
            remaining
        } else {
            remaining.get(..next)?
        };
        let name: &[u16] = if entry.image_name.Length == 0 {
            &[]
        } else {
            let start = (entry.image_name.Buffer as usize).checked_sub(record.as_ptr() as usize)?;
            if start < header_size || entry.image_name.Length > entry.image_name.MaximumLength {
                return None;
            }
            let end = start.checked_add(entry.image_name.Length as usize)?;
            let name_bytes = record.get(start..end)?;
            if !name_bytes.len().is_multiple_of(size_of::<u16>())
                || !name_bytes.as_ptr().cast::<u16>().is_aligned()
            {
                return None;
            }
            // SAFETY: name_bytes is in the backing buffer, aligned for u16, and has
            // even length. All initialized u16 values are valid.
            unsafe {
                slice::from_raw_parts(
                    name_bytes.as_ptr().cast::<u16>(),
                    name_bytes.len() / size_of::<u16>(),
                )
            }
        };
        if let Some(row) = project(
            u32::try_from(entry.process_id).ok()?,
            u32::try_from(entry.parent_id).ok()?,
            name,
        ) {
            entries.push(row);
        }
        if next == 0 {
            return Some(entries);
        }
        remaining = remaining.get(next..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_short_records_and_out_of_buffer_names() {
        let parse = |bytes: &[u8]| parse_entries(bytes, |id, _, _| Some(id));
        let mut record = [0u8; size_of::<BasicProcessEntry>()];
        assert!(parse(&record[1..]).is_none());

        record[0] = 1;
        assert!(parse(&record).is_none());

        record[0] = 0;
        let length = std::mem::offset_of!(BasicProcessEntry, image_name);
        record[length..length + 2].copy_from_slice(&2u16.to_ne_bytes());
        assert!(parse(&record).is_none());
    }

    #[test]
    fn unnamed_records_reach_the_caller_and_short_tails_discard_the_pass() {
        let mut record = [0u8; size_of::<BasicProcessEntry>()];
        let id = std::mem::offset_of!(BasicProcessEntry, process_id);
        record[id] = 42;
        let parse = |bytes: &[u8]| parse_entries(bytes, |id, _, name| Some((id, name.len())));
        assert_eq!(parse(&record), Some(vec![(42, 0)]));
        let next = record.len() as u32;
        record[..4].copy_from_slice(&next.to_ne_bytes());
        assert!(parse(&record).is_none());
    }
}
