use windows_sys::Win32::System::Threading::GetProcessPriorityBoost;

use crate::win_util::WinHandle;

use super::ProcessOperationError;

pub(crate) fn query_disabled(process: &WinHandle) -> Result<bool, ProcessOperationError> {
    let mut disabled = 0_i32;
    // SAFETY: process is a verified live handle and disabled is writable for the call.
    if unsafe { GetProcessPriorityBoost(process.raw(), &mut disabled) } == 0 {
        Err(ProcessOperationError::capture("GetProcessPriorityBoost"))
    } else {
        Ok(disabled != 0)
    }
}
