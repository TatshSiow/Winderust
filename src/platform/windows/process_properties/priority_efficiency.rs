use crate::config::ProcessPrioritySetting;
use std::ffi::c_void;

use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED},
    System::Threading::{
        GetPriorityClass, GetProcessInformation, ProcessPowerThrottling,
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
        IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, REALTIME_PRIORITY_CLASS,
    },
};

use crate::win_util::{last_error, WinHandle};

use super::{ProcessOperationError, VerificationError};

pub(crate) const PRIORITY_IDLE: u32 = IDLE_PRIORITY_CLASS;
pub(crate) const PRIORITY_BELOW_NORMAL: u32 = BELOW_NORMAL_PRIORITY_CLASS;
pub(crate) const PRIORITY_NORMAL: u32 = NORMAL_PRIORITY_CLASS;
pub(crate) const PRIORITY_ABOVE_NORMAL: u32 = ABOVE_NORMAL_PRIORITY_CLASS;
pub(crate) const PRIORITY_HIGH: u32 = HIGH_PRIORITY_CLASS;
pub(crate) const PRIORITY_REALTIME: u32 = REALTIME_PRIORITY_CLASS;

pub(crate) const POWER_CURRENT_VERSION: u32 = PROCESS_POWER_THROTTLING_CURRENT_VERSION;
pub(crate) const POWER_EXECUTION_SPEED: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
pub(crate) const POWER_IGNORE_TIMER_RESOLUTION: u32 =
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PowerThrottlingState {
    pub(crate) version: u32,
    pub(crate) control_mask: u32,
    pub(crate) state_mask: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerThrottlingError {
    AccessDenied,
    Unavailable,
    Failed { operation: &'static str, code: u32 },
}

pub(crate) fn query_priority(process: &WinHandle) -> Result<u32, ProcessOperationError> {
    // SAFETY: process is a verified live handle and GetPriorityClass only reads its state.
    let priority = unsafe { GetPriorityClass(process.raw()) };
    if priority == 0 {
        Err(ProcessOperationError::capture("GetPriorityClass"))
    } else {
        Ok(priority)
    }
}

pub(crate) fn query_power(
    process: &WinHandle,
) -> Result<PowerThrottlingState, PowerThrottlingError> {
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    // SAFETY: process is a verified live handle and state is writable for exactly the supplied
    // structure size.
    let ok = unsafe {
        GetProcessInformation(
            process.raw(),
            ProcessPowerThrottling,
            (&mut state as *mut PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        Err(capture_power_error("GetProcessInformation"))
    } else {
        Ok(PowerThrottlingState {
            version: state.Version,
            control_mask: state.ControlMask,
            state_mask: state.StateMask,
        })
    }
}

pub(in crate::platform::windows) fn capture_power_error(
    operation: &'static str,
) -> PowerThrottlingError {
    match last_error() {
        ERROR_ACCESS_DENIED => PowerThrottlingError::AccessDenied,
        ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED => PowerThrottlingError::Unavailable,
        code => PowerThrottlingError::Failed { operation, code },
    }
}

impl PowerThrottlingState {
    pub(crate) fn execution_speed_enabled(self) -> bool {
        self.control_mask & POWER_EXECUTION_SPEED != 0
            && self.state_mask & POWER_EXECUTION_SPEED != 0
    }
}

pub(crate) fn efficiency_mode_enabled(priority: u32, power: PowerThrottlingState) -> bool {
    power.execution_speed_enabled() && priority == PRIORITY_IDLE
}

pub(crate) fn power_throttling_error(error: PowerThrottlingError) -> VerificationError {
    match error {
        PowerThrottlingError::AccessDenied => {
            VerificationError::AccessDenied("Access denied.".to_owned())
        }
        PowerThrottlingError::Unavailable => VerificationError::Unavailable(
            "Windows process power throttling is unavailable for this process.".to_owned(),
        ),
        PowerThrottlingError::Failed { operation, code } => {
            VerificationError::Failed(format!("{operation} failed with error {code}."))
        }
    }
}

pub(crate) const fn priority_setting(raw: u32) -> Option<ProcessPrioritySetting> {
    match raw {
        PRIORITY_IDLE => Some(ProcessPrioritySetting::Idle),
        PRIORITY_BELOW_NORMAL => Some(ProcessPrioritySetting::BelowNormal),
        PRIORITY_NORMAL => Some(ProcessPrioritySetting::Normal),
        PRIORITY_ABOVE_NORMAL => Some(ProcessPrioritySetting::AboveNormal),
        PRIORITY_HIGH => Some(ProcessPrioritySetting::High),
        PRIORITY_REALTIME => Some(ProcessPrioritySetting::Realtime),
        _ => None,
    }
}
