use super::process_properties::priority_efficiency::capture_power_error;
pub(crate) use super::process_properties::priority_efficiency::{
    query_power, query_priority, PowerThrottlingError, PowerThrottlingState, POWER_CURRENT_VERSION,
    POWER_EXECUTION_SPEED, POWER_IGNORE_TIMER_RESOLUTION, PRIORITY_ABOVE_NORMAL,
    PRIORITY_BELOW_NORMAL, PRIORITY_HIGH, PRIORITY_IDLE, PRIORITY_NORMAL, PRIORITY_REALTIME,
};
use super::ProcessOperationError;
use crate::win_util::WinHandle;
use std::ffi::c_void;
use windows_sys::Win32::System::Threading::{
    ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, PROCESS_POWER_THROTTLING_STATE,
};

pub(crate) fn set_priority(
    process: &WinHandle,
    priority: u32,
) -> Result<(), ProcessOperationError> {
    // SAFETY: process is a verified live handle and priority is a documented class or a raw value
    // previously returned by Windows.
    let ok = unsafe { SetPriorityClass(process.raw(), priority) };
    if ok == 0 {
        Err(ProcessOperationError::capture("SetPriorityClass"))
    } else {
        Ok(())
    }
}

pub(crate) fn set_power(
    process: &WinHandle,
    state: PowerThrottlingState,
) -> Result<(), PowerThrottlingError> {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: state.version,
        ControlMask: state.control_mask,
        StateMask: state.state_mask,
    };
    // SAFETY: process is a verified live handle and state is initialized for exactly the supplied
    // structure size.
    let ok = unsafe {
        SetProcessInformation(
            process.raw(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        Err(capture_power_error("SetProcessInformation"))
    } else {
        Ok(())
    }
}
