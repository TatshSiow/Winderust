pub(crate) use super::process_properties::memory_priority::{
    query, BELOW_NORMAL, LOW, MEDIUM, NORMAL, VERY_LOW,
};
use super::ProcessOperationError;
use crate::win_util::WinHandle;
use windows_sys::Win32::System::Threading::{
    ProcessMemoryPriority as ProcessMemoryPriorityClass, SetProcessInformation,
    MEMORY_PRIORITY_INFORMATION,
};

pub(crate) fn set(process: &WinHandle, priority: u32) -> Result<(), ProcessOperationError> {
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: priority,
    };
    // SAFETY: process is a verified live handle and info is initialized for exactly the supplied
    // structure size.
    let ok = unsafe {
        SetProcessInformation(
            process.raw(),
            ProcessMemoryPriorityClass,
            (&info as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        Err(ProcessOperationError::capture("SetProcessInformation"))
    } else {
        Ok(())
    }
}
