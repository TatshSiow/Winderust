use super::process_properties::thread_priority::{
    capture_retained_thread_error, open_thread_with_access,
};
pub(crate) use super::process_properties::thread_priority::{
    creation_time, denied_thread_is_stale, ensure_active, owner_process_id, query_priority,
    thread_inventory, ThreadHandle, ThreadPriorityError, PRIORITY_ABOVE_NORMAL,
    PRIORITY_BELOW_NORMAL, PRIORITY_HIGHEST, PRIORITY_IDLE, PRIORITY_LOWEST, PRIORITY_NORMAL,
    PRIORITY_TIME_CRITICAL,
};
use windows_sys::Win32::System::Threading::{
    SetThreadPriority, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION, THREAD_SYNCHRONIZE,
};

pub(crate) fn open_thread(thread_id: u32) -> Result<ThreadHandle, ThreadPriorityError> {
    open_thread_with_access(
        thread_id,
        THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION | THREAD_SYNCHRONIZE,
    )
}

pub(crate) fn set_priority(
    thread: &ThreadHandle,
    priority: i32,
) -> Result<(), ThreadPriorityError> {
    // SAFETY: thread owns a live handle opened with set access and priority is a documented class
    // or the raw value previously returned by Windows for this exact thread.
    let ok = unsafe { SetThreadPriority(thread.raw(), priority) };
    if ok == 0 {
        Err(capture_retained_thread_error("SetThreadPriority", thread))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::process_properties::thread_priority::{
        classify_thread_error, snapshot_shows_other_owner,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER},
        System::Threading::THREAD_QUERY_LIMITED_INFORMATION,
    };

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
