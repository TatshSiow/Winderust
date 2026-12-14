use std::{cell::RefCell, slice};

use windows_sys::Win32::Foundation::UNICODE_STRING;

use super::process_snapshot::ProcessSnapshot;

#[repr(C)]
struct BasicProcessEntry {
    next_entry_offset: u32,
    process_id: usize,
    parent_id: usize,
    sequence_number: u64,
    image_name: UNICODE_STRING,
}

thread_local! {
    static BUFFER: RefCell<ProcessSnapshot> = const { RefCell::new(ProcessSnapshot::BASIC) };
}

/// Project every record before applying caller-specific name or visibility rules.
pub(crate) fn list_process_entries<T>(
    project: impl Fn(u32, u32, &[u16]) -> Option<T>,
) -> Option<Vec<T>> {
    BUFFER.with_borrow_mut(|scratch| parse_entries(scratch.read()?, project))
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
