use std::{
    cell::RefCell,
    mem::{size_of, size_of_val},
    slice,
};

use windows_sys::{
    Wdk::System::SystemInformation::NtQuerySystemInformation,
    Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_INFO_CLASS, UNICODE_STRING},
};

use super::{process_name_from_utf16, ProcessInfo};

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

pub(super) fn list_process_entries() -> Option<Vec<ProcessInfo>> {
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
                    return parse_entries(bytes);
                }
                _ => return None,
            }
        }
        None
    })
}

fn parse_entries(bytes: &[u8]) -> Option<Vec<ProcessInfo>> {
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
        if entry.image_name.Length != 0 {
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
            let name = unsafe {
                slice::from_raw_parts(
                    name_bytes.as_ptr().cast::<u16>(),
                    name_bytes.len() / size_of::<u16>(),
                )
            };
            if let Some(name) = process_name_from_utf16(name) {
                entries.push(ProcessInfo::from_entry(
                    u32::try_from(entry.process_id).ok()?,
                    u32::try_from(entry.parent_id).ok()?,
                    name,
                ));
            }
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
        let mut record = [0u8; size_of::<BasicProcessEntry>()];
        assert!(parse_entries(&record[1..]).is_none());

        record[0] = 1;
        assert!(parse_entries(&record).is_none());

        record[0] = 0;
        let length = std::mem::offset_of!(BasicProcessEntry, image_name);
        record[length..length + 2].copy_from_slice(&2u16.to_ne_bytes());
        assert!(parse_entries(&record).is_none());
    }
}
