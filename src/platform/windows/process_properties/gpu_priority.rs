use super::VerificationError;
use crate::{config::ProcessGpuPriority, win_util::WinHandle};
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTGetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS,
};
pub(in crate::platform::windows) const STATUS_PROCESS_IS_TERMINATING: u32 = 0xC000010A;
pub(in crate::platform::windows) const STATUS_INVALID_PARAMETER: u32 = 0xC000000D;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GpuPriorityError {
    ProcessExited,
    ContextUnavailable(u32),
    InvalidReturnedPriority(i32),
    PriorityOutOfRange(u32),
    NtStatus(u32),
}

pub(crate) fn query(process: &WinHandle) -> Result<u32, GpuPriorityError> {
    let mut priority: D3DKMT_SCHEDULINGPRIORITYCLASS = 0;
    // SAFETY: process is a verified live handle and priority is writable for the call.
    let status = unsafe {
        D3DKMTGetProcessSchedulingPriorityClass(process.raw(), std::ptr::from_mut(&mut priority))
    };
    status_result(status)?;
    u32::try_from(priority).map_err(|_| GpuPriorityError::InvalidReturnedPriority(priority))
}

pub(in crate::platform::windows) fn status_result(status: i32) -> Result<(), GpuPriorityError> {
    if status >= 0 {
        Ok(())
    } else if status as u32 == STATUS_PROCESS_IS_TERMINATING {
        Err(GpuPriorityError::ProcessExited)
    } else if status as u32 == STATUS_INVALID_PARAMETER {
        Err(GpuPriorityError::ContextUnavailable(status as u32))
    } else {
        Err(GpuPriorityError::NtStatus(status as u32))
    }
}

pub(crate) fn gpu_priority_from_raw(priority: u32) -> Option<ProcessGpuPriority> {
    match priority {
        0 => Some(ProcessGpuPriority::Idle),
        1 => Some(ProcessGpuPriority::BelowNormal),
        2 => Some(ProcessGpuPriority::Normal),
        3 => Some(ProcessGpuPriority::AboveNormal),
        4 => Some(ProcessGpuPriority::High),
        5 => Some(ProcessGpuPriority::Realtime),
        _ => None,
    }
}

pub(crate) fn gpu_error(operation: &str, error: GpuPriorityError) -> VerificationError {
    match error {
        GpuPriorityError::ProcessExited => VerificationError::ProcessExited,
        GpuPriorityError::ContextUnavailable(status) => VerificationError::Unavailable(format!(
            "GPU priority {operation} returned NTSTATUS 0x{status:08X}."
        )),
        GpuPriorityError::InvalidReturnedPriority(priority) => {
            VerificationError::Failed(format!("Windows returned invalid GPU priority {priority}."))
        }
        GpuPriorityError::PriorityOutOfRange(priority) => {
            VerificationError::Failed(format!("GPU priority {priority} is out of range."))
        }
        GpuPriorityError::NtStatus(status) => {
            VerificationError::Failed(format!("NTSTATUS 0x{status:08X}."))
        }
    }
}
