use super::ProcessOperationError;
use crate::win_util::{last_error, WinHandle};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_SUPPORTED},
    System::Threading::{GetProcessAffinityMask, GetProcessGroupAffinity},
};

pub(crate) fn validate_group_zero_affinity(
    process: &WinHandle,
) -> Result<(), ProcessOperationError> {
    let mut group_count = 1;
    let mut group = 0;
    // SAFETY: process is a verified live handle; the array has capacity for one group,
    // and group_count communicates that capacity and receives the required count.
    let ok = unsafe { GetProcessGroupAffinity(process.raw(), &mut group_count, &mut group) };
    if ok == 0 {
        let error = last_error();
        if error != ERROR_INSUFFICIENT_BUFFER {
            return Err(ProcessOperationError::from_code(
                "GetProcessGroupAffinity",
                error,
            ));
        }
    }
    if ok == 0 || group_count != 1 || group != 0 {
        return Err(ProcessOperationError::Failed {
            operation: "Processor Affinity (Hard) requires a single processor group (group 0)",
            code: ERROR_NOT_SUPPORTED,
        });
    }
    Ok(())
}

pub(crate) fn query_affinity(process: &WinHandle) -> Result<(usize, usize), ProcessOperationError> {
    let mut process_affinity = 0;
    let mut system_affinity = 0;
    // SAFETY: process is a verified live handle and both outputs are writable.
    let ok = unsafe {
        GetProcessAffinityMask(process.raw(), &mut process_affinity, &mut system_affinity)
    };
    if ok == 0 {
        Err(ProcessOperationError::capture("GetProcessAffinityMask"))
    } else {
        Ok((process_affinity, system_affinity))
    }
}
