use std::mem::{offset_of, size_of};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_DATA, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    },
};

use crate::win_util::{last_error, WinHandle};

const ENTRY_BYTES: u32 = size_of::<THREADENTRY32>() as u32;
const ID_FIELDS_BYTES: u32 =
    (offset_of!(THREADENTRY32, th32OwnerProcessID) + size_of::<u32>()) as u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThreadIds {
    pub(super) process_id: u32,
    pub(super) thread_id: u32,
}

#[derive(Debug)]
pub(super) struct ThreadInventoryError {
    pub(super) operation: &'static str,
    pub(super) code: u32,
}

pub(super) fn visit_threads(mut visit: impl FnMut(ThreadIds)) -> Result<(), ThreadInventoryError> {
    // SAFETY: TH32CS_SNAPTHREAD ignores the process id and returns a caller-owned handle.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(ThreadInventoryError {
            operation: "CreateToolhelp32Snapshot",
            code: last_error(),
        });
    }
    let snapshot = WinHandle::new(snapshot);
    let mut entry = THREADENTRY32 {
        dwSize: ENTRY_BYTES,
        ..THREADENTRY32::default()
    };
    // SAFETY: the snapshot is owned and the writable entry declares its full capacity.
    let mut present = unsafe { Thread32First(snapshot.raw(), &mut entry) };
    while present != 0 {
        let ids = entry_ids(&entry).ok_or(ThreadInventoryError {
            operation: "Thread enumeration",
            code: ERROR_INVALID_DATA,
        })?;
        visit(ids);
        entry.dwSize = ENTRY_BYTES;
        // SAFETY: the snapshot remains owned and the writable entry declares its full capacity.
        present = unsafe { Thread32Next(snapshot.raw(), &mut entry) };
    }
    let code = last_error();
    if code == ERROR_NO_MORE_FILES {
        Ok(())
    } else {
        Err(ThreadInventoryError {
            operation: "Thread enumeration",
            code,
        })
    }
}

fn entry_ids(entry: &THREADENTRY32) -> Option<ThreadIds> {
    if !(ID_FIELDS_BYTES..=ENTRY_BYTES).contains(&entry.dwSize) {
        return None;
    }
    Some(ThreadIds {
        process_id: entry.th32OwnerProcessID,
        thread_id: entry.th32ThreadID,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_requires_both_complete_identity_fields() {
        let mut entry = THREADENTRY32 {
            dwSize: ID_FIELDS_BYTES - 1,
            th32ThreadID: 23,
            th32OwnerProcessID: 42,
            ..THREADENTRY32::default()
        };
        assert_eq!(entry_ids(&entry), None);
        entry.dwSize = ID_FIELDS_BYTES;
        assert_eq!(
            entry_ids(&entry),
            Some(ThreadIds {
                process_id: 42,
                thread_id: 23,
            })
        );
        entry.dwSize = ENTRY_BYTES + 1;
        assert_eq!(entry_ids(&entry), None);
    }
}
