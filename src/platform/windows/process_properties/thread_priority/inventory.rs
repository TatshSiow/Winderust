use std::{cell::RefCell, collections::BTreeMap, mem::offset_of};

use windows_sys::Win32::System::{
    Threading::GetCurrentThreadId,
    WindowsProgramming::{
        CLIENT_ID, SYSTEM_PROCESS_INFORMATION as Process, SYSTEM_THREAD_INFORMATION as Thread,
    },
};

use crate::platform::windows::process_snapshot::ProcessSnapshot;

thread_local! {
    static BUFFER: RefCell<ProcessSnapshot> = const { RefCell::new(ProcessSnapshot::WITH_THREADS) };
}

pub(super) fn snapshot() -> Option<BTreeMap<u32, Vec<u32>>> {
    BUFFER.with_borrow_mut(|scratch| {
        let inventory = parse(scratch.read()?)?;
        // SAFETY: GetCurrentThreadId takes no arguments and returns the calling thread ID.
        let tid = unsafe { GetCurrentThreadId() };
        inventory
            .get(&std::process::id())?
            .contains(&tid)
            .then_some(inventory)
    })
}

fn field<const N: usize>(row: &[u8], offset: usize) -> Option<[u8; N]> {
    row.get(offset..)?.get(..N)?.try_into().ok()
}

fn id(row: &[u8], offset: usize) -> Option<u32> {
    usize::from_ne_bytes(field(row, offset)?).try_into().ok()
}

fn parse(mut bytes: &[u8]) -> Option<BTreeMap<u32, Vec<u32>>> {
    let mut inventory = BTreeMap::new();
    loop {
        let next = u32::from_ne_bytes(field(bytes, offset_of!(Process, NextEntryOffset))?) as usize;
        let record = if next == 0 { bytes } else { bytes.get(..next)? };
        let pid = id(record, offset_of!(Process, UniqueProcessId))?;
        let count =
            u32::from_ne_bytes(field(record, offset_of!(Process, NumberOfThreads))?) as usize;
        let threads = record
            .get(size_of::<Process>()..)?
            .get(..count.checked_mul(size_of::<Thread>())?)?;
        let mut ids = Vec::with_capacity(count);
        for thread in threads.as_chunks::<{ size_of::<Thread>() }>().0 {
            let client = &thread[offset_of!(Thread, ClientId)..];
            if id(client, offset_of!(CLIENT_ID, UniqueProcess))? != pid {
                return None;
            }
            let tid = id(client, offset_of!(CLIENT_ID, UniqueThread))?;
            if tid == 0 && pid != 0 {
                return None;
            }
            ids.push(tid);
        }
        if !ids.is_empty() && inventory.insert(pid, ids).is_some() {
            return None;
        }
        if next == 0 {
            return Some(inventory);
        }
        bytes = bytes.get(next..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_truncated_inconsistent_or_partial_inventories() {
        let mut bytes = vec![0u8; size_of::<Process>() + size_of::<Thread>()];
        let client = size_of::<Process>() + offset_of!(Thread, ClientId);
        bytes[offset_of!(Process, NumberOfThreads)] = 1;
        bytes[offset_of!(Process, UniqueProcessId)] = 2;
        bytes[client + offset_of!(CLIENT_ID, UniqueThread)] = 3;
        assert!(parse(&bytes).is_none());
        bytes[client + offset_of!(CLIENT_ID, UniqueProcess)] = 2;
        assert_eq!(parse(&bytes), Some(BTreeMap::from([(2, vec![3])])));
        assert!(parse(&bytes[..bytes.len() - 1]).is_none());
        let count = offset_of!(Process, NumberOfThreads);
        bytes[count..count + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse(&bytes).is_none());
        bytes[count..count + 4].copy_from_slice(&1u32.to_ne_bytes());
        let length = bytes.len() as u32;
        bytes[..4].copy_from_slice(&length.to_ne_bytes());
        assert!(parse(&bytes).is_none());
        let mut second = bytes.clone();
        second[..4].fill(0);
        bytes.extend(second);
        assert!(parse(&bytes).is_none());
    }

    #[test]
    #[ignore = "requires the native Windows process and thread snapshot"]
    fn live_snapshot_matches_toolhelp_for_the_calling_thread() {
        let threads = snapshot().expect("native thread discovery must succeed without fallback");
        let toolhelp = super::super::toolhelp_inventory().unwrap();
        let pid = std::process::id();
        // SAFETY: GetCurrentThreadId reads the ID of this running test thread.
        let tid = unsafe { GetCurrentThreadId() };
        assert!(threads[&pid].contains(&tid));
        assert!(toolhelp[&pid].contains(&tid));
    }
}
