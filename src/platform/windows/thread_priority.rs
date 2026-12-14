use std::collections::BTreeMap;

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        GetProcessIdOfThread, GetThreadPriority, GetThreadTimes, OpenThread, SetThreadPriority,
        WaitForSingleObject, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL,
        THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST,
        THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_INFORMATION,
        THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION, THREAD_SYNCHRONIZE,
    },
};

use super::thread_inventory::visit_threads;
use crate::win_util::{filetime_to_u64, last_error, WinHandle};

mod inventory;

pub(crate) const PRIORITY_TIME_CRITICAL: i32 = THREAD_PRIORITY_TIME_CRITICAL;
pub(crate) const PRIORITY_HIGHEST: i32 = THREAD_PRIORITY_HIGHEST;
pub(crate) const PRIORITY_ABOVE_NORMAL: i32 = THREAD_PRIORITY_ABOVE_NORMAL;
pub(crate) const PRIORITY_NORMAL: i32 = THREAD_PRIORITY_NORMAL;
pub(crate) const PRIORITY_BELOW_NORMAL: i32 = THREAD_PRIORITY_BELOW_NORMAL;
pub(crate) const PRIORITY_LOWEST: i32 = THREAD_PRIORITY_LOWEST;
pub(crate) const PRIORITY_IDLE: i32 = THREAD_PRIORITY_IDLE;

const PRIORITY_ERROR_RETURN: i32 = i32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadPriorityError {
    AccessDenied,
    ThreadExited,
    Failed {
        operation: &'static str,
        thread_id: Option<u32>,
        code: u32,
    },
}

pub(crate) struct ThreadHandle {
    id: u32,
    handle: WinHandle,
}

impl ThreadHandle {
    pub(crate) fn raw(&self) -> HANDLE {
        self.handle.raw()
    }
}

pub(crate) fn thread_inventory() -> Result<BTreeMap<u32, Vec<u32>>, ThreadPriorityError> {
    if let Some(inventory) = inventory::snapshot() {
        return Ok(inventory);
    }
    toolhelp_inventory()
}

fn toolhelp_inventory() -> Result<BTreeMap<u32, Vec<u32>>, ThreadPriorityError> {
    let mut inventory = BTreeMap::<u32, Vec<u32>>::new();
    visit_threads(|ids| {
        inventory
            .entry(ids.process_id)
            .or_default()
            .push(ids.thread_id);
    })
    .map_err(|error| ThreadPriorityError::Failed {
        operation: error.operation,
        thread_id: None,
        code: error.code,
    })?;
    Ok(inventory)
}

pub(crate) fn open_thread(thread_id: u32) -> Result<ThreadHandle, ThreadPriorityError> {
    open_thread_with_access(
        thread_id,
        THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION | THREAD_SYNCHRONIZE,
    )
}

/// Only for a denied reopen of an already tracked thread. Never grant a mutation
/// handle or infer that the original thread exited from the denial itself.
pub(crate) fn denied_thread_is_stale(
    process_id: u32,
    thread_id: u32,
    expected_creation_time: u64,
) -> bool {
    let observed = open_thread_with_access(
        thread_id,
        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
    )
    .and_then(|thread| {
        ensure_active(&thread)?;
        Ok(owner_process_id(&thread)? != process_id
            || creation_time(&thread)? != expected_creation_time)
    });
    match observed {
        Ok(stale) => stale,
        Err(ThreadPriorityError::ThreadExited) => true,
        // A replacement may deny even query access. Only a positive owner
        // mismatch in a complete, fresh snapshot can settle that case.
        Err(_) => snapshot_shows_other_owner(process_id, thread_id),
    }
}

fn snapshot_shows_other_owner(process_id: u32, thread_id: u32) -> bool {
    let mut other_owner = false;
    let complete = visit_threads(|ids| {
        if ids.thread_id == thread_id {
            other_owner = ids.process_id != 0 && ids.process_id != process_id;
        }
    });
    complete.is_ok() && other_owner
}

pub(crate) fn query_thread_for_process(
    thread_id: u32,
    process_id: u32,
) -> Result<i32, ThreadPriorityError> {
    let handle = open_thread_with_access(
        thread_id,
        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
    )?;
    if owner_process_id(&handle)? != process_id {
        return Err(ThreadPriorityError::ThreadExited);
    }
    ensure_active(&handle)?;
    query_priority(&handle)
}

fn open_thread_with_access(
    thread_id: u32,
    access: u32,
) -> Result<ThreadHandle, ThreadPriorityError> {
    // SAFETY: thread_id is a candidate from discovery or recovery. The handle is not inheritable.
    let handle = unsafe { OpenThread(access, 0, thread_id) };
    if handle.is_null() {
        return Err(capture_thread_error("OpenThread", thread_id));
    }
    Ok(ThreadHandle {
        id: thread_id,
        handle: WinHandle::new(handle),
    })
}

pub(crate) fn ensure_active(thread: &ThreadHandle) -> Result<(), ThreadPriorityError> {
    // SAFETY: thread owns a handle with SYNCHRONIZE access; zero timeout never blocks.
    match unsafe { WaitForSingleObject(thread.raw(), 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(ThreadPriorityError::ThreadExited),
        _ => Err(capture_thread_error("WaitForSingleObject", thread.id)),
    }
}

pub(crate) fn owner_process_id(thread: &ThreadHandle) -> Result<u32, ThreadPriorityError> {
    // SAFETY: thread owns a live handle opened with query access.
    let process_id = unsafe { GetProcessIdOfThread(thread.handle.raw()) };
    if process_id == 0 {
        Err(capture_retained_thread_error(
            "GetProcessIdOfThread",
            thread,
        ))
    } else {
        Ok(process_id)
    }
}

pub(crate) fn creation_time(thread: &ThreadHandle) -> Result<u64, ThreadPriorityError> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: thread owns a live handle and every FILETIME output is writable for the call.
    let ok = unsafe {
        GetThreadTimes(
            thread.handle.raw(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        Err(capture_retained_thread_error("GetThreadTimes", thread))
    } else {
        Ok(filetime_to_u64(creation))
    }
}

pub(crate) fn query_priority(thread: &ThreadHandle) -> Result<i32, ThreadPriorityError> {
    // SAFETY: thread owns a live handle opened with query access.
    let priority = unsafe { GetThreadPriority(thread.handle.raw()) };
    if priority == PRIORITY_ERROR_RETURN {
        Err(capture_retained_thread_error("GetThreadPriority", thread))
    } else {
        Ok(priority)
    }
}

pub(crate) fn set_priority(
    thread: &ThreadHandle,
    priority: i32,
) -> Result<(), ThreadPriorityError> {
    // SAFETY: thread owns a live handle opened with set access and priority is a documented class
    // or the raw value previously returned by Windows for this exact thread.
    let ok = unsafe { SetThreadPriority(thread.handle.raw(), priority) };
    if ok == 0 {
        Err(capture_retained_thread_error("SetThreadPriority", thread))
    } else {
        Ok(())
    }
}

fn capture_thread_error(operation: &'static str, thread_id: u32) -> ThreadPriorityError {
    classify_thread_error(operation, thread_id, last_error(), false)
}

fn capture_retained_thread_error(
    operation: &'static str,
    thread: &ThreadHandle,
) -> ThreadPriorityError {
    let code = last_error();
    // SAFETY: this retained handle has SYNCHRONIZE access; the zero-timeout check cannot block.
    let terminated = unsafe { WaitForSingleObject(thread.raw(), 0) } == WAIT_OBJECT_0;
    classify_thread_error(operation, thread.id, code, terminated)
}

fn classify_thread_error(
    operation: &'static str,
    thread_id: u32,
    code: u32,
    terminated: bool,
) -> ThreadPriorityError {
    // OpenThread uses a fixed valid access mask: invalid parameter identifies a vanished TID.
    // Errors from operations on retained handles require an explicitly signaled object.
    if terminated || (operation == "OpenThread" && code == ERROR_INVALID_PARAMETER) {
        return ThreadPriorityError::ThreadExited;
    }
    match code {
        ERROR_ACCESS_DENIED => ThreadPriorityError::AccessDenied,
        code => ThreadPriorityError::Failed {
            operation,
            thread_id: Some(thread_id),
            code,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_reopen_only_retires_a_different_owner_or_generation() {
        // SAFETY: reads only the calling thread's identifier.
        let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let pid = std::process::id();
        let thread =
            open_thread_with_access(tid, THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE)
                .unwrap();
        let created = creation_time(&thread).unwrap();
        assert!(!denied_thread_is_stale(pid, tid, created));
        assert!(denied_thread_is_stale(pid, tid, created ^ 1));
        assert!(denied_thread_is_stale(pid ^ 1, tid, created));
        assert!(!snapshot_shows_other_owner(pid, tid));
        assert!(snapshot_shows_other_owner(pid ^ 1, tid));
        assert!(!snapshot_shows_other_owner(pid, 0));
    }

    #[test]
    fn retained_handle_errors_require_positive_exit_evidence() {
        // SAFETY: reads the calling thread ID only.
        let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let handle = open_thread(id).unwrap();
        for operation in [
            "GetThreadTimes",
            "SetThreadPriority",
            "GetThreadPriority",
            "GetProcessIdOfThread",
        ] {
            // SAFETY: modifies only the test thread's last-error slot to inject an API failure.
            unsafe { windows_sys::Win32::Foundation::SetLastError(ERROR_INVALID_PARAMETER) };
            assert_eq!(
                capture_retained_thread_error(operation, &handle),
                ThreadPriorityError::Failed {
                    operation,
                    thread_id: Some(id),
                    code: ERROR_INVALID_PARAMETER,
                }
            );
        }
        assert!(matches!(
            classify_thread_error("WaitForSingleObject", id, ERROR_INVALID_PARAMETER, false),
            ThreadPriorityError::Failed { .. }
        ));
        assert_eq!(
            classify_thread_error("GetThreadTimes", id, ERROR_ACCESS_DENIED, true),
            ThreadPriorityError::ThreadExited
        );
    }

    #[test]
    fn inventory_contains_the_calling_thread_under_its_process() {
        // SAFETY: GetCurrentThreadId reads the calling thread identifier without arguments.
        let thread_id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let inventory = thread_inventory().unwrap();
        assert!(inventory[&std::process::id()].contains(&thread_id));
    }

    #[test]
    fn retained_thread_handle_detects_exit_without_changing_priority() {
        let (id_tx, id_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            // SAFETY: GetCurrentThreadId takes no arguments and only reads the caller's ID.
            let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            id_tx.send(id).unwrap();
            let _ = stop_rx.recv();
        });
        let tid = id_rx.recv().unwrap();
        let handle = open_thread(tid).unwrap();
        let created = creation_time(&handle).unwrap();
        assert_eq!(ensure_active(&handle), Ok(()));
        assert!(!denied_thread_is_stale(std::process::id(), tid, created));
        drop(stop_tx);
        worker.join().unwrap();
        assert!(denied_thread_is_stale(std::process::id(), tid, created));
        assert_eq!(
            ensure_active(&handle),
            Err(ThreadPriorityError::ThreadExited)
        );
        // SAFETY: inject a failed query after the retained object has become signaled.
        unsafe { windows_sys::Win32::Foundation::SetLastError(ERROR_ACCESS_DENIED) };
        assert_eq!(
            capture_retained_thread_error("GetThreadTimes", &handle),
            ThreadPriorityError::ThreadExited
        );
    }
}
