use super::VerificationError;
use crate::config::ProcessThreadPrioritySetting;
use std::collections::BTreeMap;

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        GetProcessIdOfThread, GetThreadPriority, GetThreadTimes, OpenThread, WaitForSingleObject,
        THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST,
        THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL,
        THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
    },
};

use crate::platform::windows::thread_inventory::visit_threads;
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

pub(in crate::platform::windows) fn snapshot_shows_other_owner(
    process_id: u32,
    thread_id: u32,
) -> bool {
    let mut other_owner = false;
    let complete = visit_threads(|ids| {
        if ids.thread_id == thread_id {
            other_owner = ids.process_id != 0 && ids.process_id != process_id;
        }
    });
    complete.is_ok() && other_owner
}

pub(super) fn query_thread_for_process(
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

pub(in crate::platform::windows) fn open_thread_with_access(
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

fn capture_thread_error(operation: &'static str, thread_id: u32) -> ThreadPriorityError {
    classify_thread_error(operation, thread_id, last_error(), false)
}

pub(in crate::platform::windows) fn capture_retained_thread_error(
    operation: &'static str,
    thread: &ThreadHandle,
) -> ThreadPriorityError {
    let code = last_error();
    // SAFETY: this retained handle has SYNCHRONIZE access; the zero-timeout check cannot block.
    let terminated = unsafe { WaitForSingleObject(thread.raw(), 0) } == WAIT_OBJECT_0;
    classify_thread_error(operation, thread.id, code, terminated)
}

pub(in crate::platform::windows) fn classify_thread_error(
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

pub(crate) fn thread_priority_value(priority: ProcessThreadPrioritySetting) -> Option<i32> {
    match priority {
        ProcessThreadPrioritySetting::Default => None,
        ProcessThreadPrioritySetting::TimeCritical => Some(PRIORITY_TIME_CRITICAL),
        ProcessThreadPrioritySetting::Highest => Some(PRIORITY_HIGHEST),
        ProcessThreadPrioritySetting::AboveNormal => Some(PRIORITY_ABOVE_NORMAL),
        ProcessThreadPrioritySetting::Normal => Some(PRIORITY_NORMAL),
        ProcessThreadPrioritySetting::BelowNormal => Some(PRIORITY_BELOW_NORMAL),
        ProcessThreadPrioritySetting::Lowest => Some(PRIORITY_LOWEST),
        ProcessThreadPrioritySetting::Idle => Some(PRIORITY_IDLE),
    }
}

pub(crate) fn thread_priority_setting_from_value(
    priority: i32,
) -> Result<ProcessThreadPrioritySetting, String> {
    ProcessThreadPrioritySetting::ADVANCED_ALL
        .into_iter()
        .find(|&level| thread_priority_value(level) == Some(priority))
        .ok_or_else(|| format!("Windows returned unsupported Thread Priority value {priority}."))
}

pub(crate) fn map_thread_priority_error(error: ThreadPriorityError) -> VerificationError {
    match error {
        ThreadPriorityError::AccessDenied => {
            VerificationError::AccessDenied("Access denied.".to_owned())
        }
        ThreadPriorityError::ThreadExited => VerificationError::ProcessExited,
        ThreadPriorityError::Failed {
            operation,
            thread_id: Some(thread_id),
            code,
        } => VerificationError::Failed(format!(
            "{operation}({thread_id}) failed with error {code}."
        )),
        ThreadPriorityError::Failed {
            operation,
            thread_id: None,
            code,
        } => VerificationError::Failed(format!("{operation} failed with error {code}.")),
    }
}
