use super::VerificationError;
use crate::{config::ProcessIoPriority, win_util::WinHandle};
use windows_sys::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, HANDLE};

pub(in crate::platform::windows) const PROCESS_IO_PRIORITY: u32 = 33;
pub(in crate::platform::windows) const STATUS_PROCESS_IS_TERMINATING: u32 = 0xC000010A;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoPriorityError {
    ProcessExited,
    PrivilegeSetup(u32),
    NtStatus(u32),
}

impl std::fmt::Display for IoPriorityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessExited => f.write_str("Process exited."),
            Self::PrivilegeSetup(ERROR_NOT_ALL_ASSIGNED) | Self::NtStatus(0xC0000061) =>
                f.write_str("I/O Priority requires SeIncreaseBasePriorityPrivilege, which Windows did not grant."),
            Self::PrivilegeSetup(code) => write!(f, "Could not enable SeIncreaseBasePriorityPrivilege: Windows error {code}."),
            Self::NtStatus(0xC0000022) => f.write_str("Windows denied access to I/O Priority."),
            Self::NtStatus(status) => write!(f, "NTSTATUS 0x{status:08X}."),
        }
    }
}

pub(crate) fn query(process: &WinHandle) -> Result<u32, IoPriorityError> {
    let mut priority = 0_u32;
    // SAFETY: process is a verified live handle, priority is writable for exactly the supplied
    // size, and no return-length pointer is requested.
    let status = unsafe {
        NtQueryInformationProcess(
            process.raw(),
            PROCESS_IO_PRIORITY,
            (&mut priority as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
        )
    };
    status_result(status)?;
    Ok(priority)
}

pub(in crate::platform::windows) fn status_result(status: i32) -> Result<(), IoPriorityError> {
    if status >= 0 {
        Ok(())
    } else if status as u32 == STATUS_PROCESS_IS_TERMINATING {
        Err(IoPriorityError::ProcessExited)
    } else {
        Err(IoPriorityError::NtStatus(status as u32))
    }
}

unsafe extern "system" {
    fn NtQueryInformationProcess(
        ProcessHandle: HANDLE,
        ProcessInformationClass: u32,
        ProcessInformation: *mut std::ffi::c_void,
        ProcessInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;

}
pub(crate) fn io_priority_from_raw(priority: u32) -> Option<ProcessIoPriority> {
    match priority {
        0 => Some(ProcessIoPriority::VeryLow),
        1 => Some(ProcessIoPriority::Low),
        2 => Some(ProcessIoPriority::Normal),
        3 => Some(ProcessIoPriority::High),
        4 => Some(ProcessIoPriority::Critical),
        _ => None,
    }
}

pub(crate) fn io_priority_error(error: IoPriorityError) -> VerificationError {
    match error {
        IoPriorityError::ProcessExited => VerificationError::ProcessExited,
        IoPriorityError::PrivilegeSetup(5 | 1300)
        | IoPriorityError::NtStatus(0xC0000022 | 0xC0000061) => {
            VerificationError::AccessDenied(error.to_string())
        }
        _ => VerificationError::Failed(error.to_string()),
    }
}
