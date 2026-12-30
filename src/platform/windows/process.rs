use std::{ffi::OsString, os::windows::ffi::OsStringExt};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA,
        ERROR_INVALID_PARAMETER, HANDLE, STILL_ACTIVE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
        PROCESS_CREATE_PROCESS, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    },
};

use crate::win_util::{last_error, WinHandle};

use super::ProcessOperationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessAccess {
    SetInformation,
    SafetyOnly,
    Observation,
    ThreadSnapshot,
    MitigationPolicy,
    WorkingSetTrim,
    Termination,
    Restart,
    JobAssignment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessOpenError {
    AccessDenied,
    ProcessExited,
    Failed { code: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessImagePathError {
    Query(u32),
    InvalidLength,
}

impl ProcessImagePathError {
    pub(crate) fn code(self) -> u32 {
        match self {
            Self::Query(code) => code,
            Self::InvalidLength => ERROR_INVALID_DATA,
        }
    }
}

pub(crate) fn image_path(process: &WinHandle) -> Result<OsString, ProcessImagePathError> {
    image_path_from_handle(process.raw())
}

/// Reads the path from a borrowed process handle with query access.
pub(crate) fn image_path_from_handle(process: HANDLE) -> Result<OsString, ProcessImagePathError> {
    // Typical paths fit on the stack. The upper bound includes the terminating NUL.
    const INITIAL_UNITS: usize = 512;
    const MAX_UNITS: usize = 32_768;
    let mut initial = [0u16; INITIAL_UNITS];
    let mut extended = Vec::new();
    let mut buffer = &mut initial[..];
    loop {
        let mut length = buffer.len() as u32;
        // SAFETY: process is borrowed for this call. The buffer provides length writable units
        // and length is writable for the returned number of units excluding the NUL.
        let ok = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &mut length,
            )
        };
        if ok != 0 {
            return if length != 0 && (length as usize) < buffer.len() {
                Ok(OsString::from_wide(&buffer[..length as usize]))
            } else {
                Err(ProcessImagePathError::InvalidLength)
            };
        }

        let error = last_error();
        if error != ERROR_INSUFFICIENT_BUFFER || buffer.len() >= MAX_UNITS {
            return Err(ProcessImagePathError::Query(error));
        }
        let next_capacity = (buffer.len() * 2).min(MAX_UNITS);
        extended.resize(next_capacity, 0);
        buffer = &mut extended;
    }
}

pub(crate) fn exit_confirmed(process: &WinHandle) -> Result<bool, ProcessOperationError> {
    let mut exit_code = 0;
    // SAFETY: process is an owned process handle with query access, and exit_code is writable.
    if unsafe { GetExitCodeProcess(process.raw(), &mut exit_code) } == 0 {
        return Err(ProcessOperationError::capture("GetExitCodeProcess"));
    }
    // STILL_ACTIVE is also a possible explicit exit code, so it cannot confirm termination.
    Ok(exit_code != STILL_ACTIVE as u32)
}

pub(crate) fn poll_exit(process: &WinHandle) -> Result<bool, ProcessOperationError> {
    // SAFETY: The caller holds an owned process handle opened with PROCESS_SYNCHRONIZE.
    match unsafe { WaitForSingleObject(process.raw(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        WAIT_FAILED => Err(ProcessOperationError::capture("WaitForSingleObject")),
        status => Err(ProcessOperationError::Failed {
            operation: "WaitForSingleObject returned an unexpected status",
            code: status,
        }),
    }
}

#[cfg(any(test, feature = "runtime-benchmark"))]
pub(crate) fn open_safety_only(process_id: u32) -> Result<WinHandle, ProcessOpenError> {
    open(process_id, ProcessAccess::SafetyOnly)
}

pub(super) fn open(process_id: u32, access: ProcessAccess) -> Result<WinHandle, ProcessOpenError> {
    let mut last_open_error = ERROR_ACCESS_DENIED;
    for desired_access in desired_access_masks(access) {
        #[cfg(test)]
        super::native_demand::record(|counts| counts.open_attempts += 1);
        // SAFETY: process_id came from a captured process observation or typed command target and
        // the returned handle is not inheritable.
        let handle = unsafe { OpenProcess(*desired_access, 0, process_id) };
        if !handle.is_null() {
            #[cfg(test)]
            super::native_demand::record(|counts| counts.opens += 1);
            return Ok(WinHandle::new(handle));
        }
        last_open_error = last_error();
    }

    match last_open_error {
        ERROR_ACCESS_DENIED => Err(ProcessOpenError::AccessDenied),
        ERROR_INVALID_PARAMETER => Err(ProcessOpenError::ProcessExited),
        code => Err(ProcessOpenError::Failed { code }),
    }
}

fn desired_access_masks(access: ProcessAccess) -> &'static [u32] {
    const SET_INFORMATION: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION];
    const SAFETY_ONLY: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION];
    const OBSERVATION: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE];
    const QUERY_INFORMATION: &[u32] = &[PROCESS_QUERY_INFORMATION];
    const WORKING_SET_TRIM: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA];
    const TERMINATION: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE];
    const RESTART: &[u32] = &[PROCESS_QUERY_LIMITED_INFORMATION
        | PROCESS_TERMINATE
        | PROCESS_SYNCHRONIZE
        | PROCESS_CREATE_PROCESS];
    const JOB_ASSIGNMENT: &[u32] = &[
        PROCESS_QUERY_LIMITED_INFORMATION
            | PROCESS_SET_QUOTA
            | PROCESS_TERMINATE
            | PROCESS_SYNCHRONIZE,
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE,
    ];

    match access {
        ProcessAccess::SetInformation => SET_INFORMATION,
        ProcessAccess::SafetyOnly => SAFETY_ONLY,
        ProcessAccess::Observation => OBSERVATION,
        ProcessAccess::ThreadSnapshot | ProcessAccess::MitigationPolicy => QUERY_INFORMATION,
        ProcessAccess::WorkingSetTrim => WORKING_SET_TRIM,
        ProcessAccess::Termination => TERMINATION,
        ProcessAccess::Restart => RESTART,
        ProcessAccess::JobAssignment => JOB_ASSIGNMENT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_access_profiles_keep_the_existing_minimal_rights() {
        assert_eq!(
            desired_access_masks(ProcessAccess::SetInformation),
            &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::SafetyOnly),
            &[PROCESS_QUERY_LIMITED_INFORMATION]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::Observation),
            &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::ThreadSnapshot),
            &[PROCESS_QUERY_INFORMATION]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::MitigationPolicy),
            &[PROCESS_QUERY_INFORMATION]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::WorkingSetTrim),
            &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::Termination),
            &[PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE]
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::Restart),
            &[PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_TERMINATE
                | PROCESS_SYNCHRONIZE
                | PROCESS_CREATE_PROCESS]
        );
    }

    #[test]
    fn job_assignment_prefers_synchronize_but_retains_the_existing_fallback() {
        assert_eq!(desired_access_masks(ProcessAccess::JobAssignment).len(), 2);
        assert_ne!(
            desired_access_masks(ProcessAccess::JobAssignment)[0] & PROCESS_SYNCHRONIZE,
            0
        );
        assert_eq!(
            desired_access_masks(ProcessAccess::JobAssignment)[1] & PROCESS_SYNCHRONIZE,
            0
        );
    }
}
