use windows_sys::Win32::System::Threading::{
    GetProcessInformation, ProcessMemoryPriority as ProcessMemoryPriorityClass,
    MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW,
    MEMORY_PRIORITY_MEDIUM, MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW,
};

use crate::win_util::WinHandle;

use super::{ProcessOperationError, VerificationError};
use crate::config::ProcessMemoryPriority;

pub(crate) const VERY_LOW: u32 = MEMORY_PRIORITY_VERY_LOW;
pub(crate) const LOW: u32 = MEMORY_PRIORITY_LOW;
pub(crate) const MEDIUM: u32 = MEMORY_PRIORITY_MEDIUM;
pub(crate) const BELOW_NORMAL: u32 = MEMORY_PRIORITY_BELOW_NORMAL;
pub(crate) const NORMAL: u32 = MEMORY_PRIORITY_NORMAL;

pub(crate) fn query(process: &WinHandle) -> Result<u32, ProcessOperationError> {
    let mut priority = MEMORY_PRIORITY_INFORMATION::default();
    // SAFETY: process is a verified live handle and priority is writable for exactly the supplied
    // structure size.
    let ok = unsafe {
        GetProcessInformation(
            process.raw(),
            ProcessMemoryPriorityClass,
            (&mut priority as *mut MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        Err(ProcessOperationError::capture("GetProcessInformation"))
    } else {
        Ok(priority.MemoryPriority)
    }
}

pub(crate) const fn memory_priority_from_raw(raw: u32) -> Option<ProcessMemoryPriority> {
    match raw {
        VERY_LOW => Some(ProcessMemoryPriority::VeryLow),
        LOW => Some(ProcessMemoryPriority::Low),
        MEDIUM => Some(ProcessMemoryPriority::Medium),
        BELOW_NORMAL => Some(ProcessMemoryPriority::BelowNormal),
        NORMAL => Some(ProcessMemoryPriority::Normal),
        _ => None,
    }
}

pub(crate) fn process_error(error: ProcessOperationError) -> VerificationError {
    match error {
        ProcessOperationError::AccessDenied { operation } => VerificationError::AccessDenied(
            format!("Windows denied Memory Priority access during {operation}."),
        ),
        ProcessOperationError::Failed { operation, code } => {
            VerificationError::Failed(format!("{operation} failed with Windows error {code}."))
        }
    }
}
