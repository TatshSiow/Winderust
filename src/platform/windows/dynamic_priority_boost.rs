pub(crate) use super::process_properties::dynamic_priority_boost::query_disabled;
use super::ProcessOperationError;
use crate::win_util::WinHandle;
use windows_sys::Win32::System::Threading::SetProcessPriorityBoost;

pub(crate) fn set_disabled(
    process: &WinHandle,
    disabled: bool,
) -> Result<(), ProcessOperationError> {
    // SAFETY: process is a verified live handle and disabled is converted to the documented BOOL
    // representation expected by SetProcessPriorityBoost.
    if unsafe { SetProcessPriorityBoost(process.raw(), i32::from(disabled)) } == 0 {
        Err(ProcessOperationError::capture("SetProcessPriorityBoost"))
    } else {
        Ok(())
    }
}
