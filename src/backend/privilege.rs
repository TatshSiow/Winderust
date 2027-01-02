use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt};

use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
    UI::{
        Shell::{
            IsUserAnAdmin, ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
            SHELLEXECUTEINFOW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

use crate::win_util::{wide_null, WinHandle};

const ELEVATED_RELAUNCH_ARGUMENT: &str = "--winderust-elevated-relaunch";
pub(crate) const ENABLE_CLI: &str = "--enable-read-only-cli";

pub fn is_running_as_admin() -> bool {
    // SAFETY: IsUserAnAdmin takes no arguments and has no caller requirements.
    unsafe { IsUserAnAdmin() != 0 }
}

#[derive(Debug)]
pub(crate) enum RelaunchOutcome {
    Started,
    Cancelled,
}

pub(crate) fn relaunch_as_admin(enable_cli: bool) -> io::Result<RelaunchOutcome> {
    let exe = std::env::current_exe()?;

    let operation = wide_null("runas");
    let file = wide_os_null(exe.as_os_str());
    let parameters = if enable_cli {
        wide_null(&format!("{ELEVATED_RELAUNCH_ARGUMENT} {ENABLE_CLI}"))
    } else {
        wide_null(ELEVATED_RELAUNCH_ARGUMENT)
    };
    let mut execute_info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: operation.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };

    // SAFETY: execute_info contains its documented size and live terminated UTF-16 strings for
    // the duration of the synchronous call. A returned process handle is closed below.
    if unsafe { ShellExecuteExW(&mut execute_info) } == 0 {
        return shell_launch_failure(io::Error::last_os_error());
    }
    if execute_info.hProcess.is_null() {
        return Err(io::Error::other(
            "Windows did not return an elevated process handle.",
        ));
    }
    let launched_process = WinHandle::new(execute_info.hProcess);
    // SAFETY: launched_process owns a live process handle and a zero timeout only samples its
    // state. The elevated replacement waits on the single-instance mutex until this process exits.
    match unsafe { WaitForSingleObject(launched_process.raw(), 0) } {
        WAIT_TIMEOUT => Ok(RelaunchOutcome::Started),
        WAIT_OBJECT_0 => Err(io::Error::other(
            "The elevated process exited before startup.",
        )),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        status => Err(io::Error::other(format!(
            "Unexpected elevated process wait status {status}."
        ))),
    }
}

fn shell_launch_failure(error: io::Error) -> io::Result<RelaunchOutcome> {
    if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        Ok(RelaunchOutcome::Cancelled)
    } else {
        Err(error)
    }
}

pub fn elevated_relaunch_requested() -> bool {
    is_elevated_relaunch_argument(std::env::args_os().nth(1).as_deref())
}

fn is_elevated_relaunch_argument(argument: Option<&OsStr>) -> bool {
    argument == Some(OsStr::new(ELEVATED_RELAUNCH_ARGUMENT))
}

fn wide_os_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn elevation_cancellation_is_distinct_from_a_launch_failure() {
        assert!(matches!(
            shell_launch_failure(io::Error::from_raw_os_error(ERROR_CANCELLED as i32)),
            Ok(RelaunchOutcome::Cancelled)
        ));
        assert!(matches!(
            shell_launch_failure(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
        ));
    }

    #[test]
    fn elevated_relaunch_argument_matching_is_exact() {
        assert!(is_elevated_relaunch_argument(Some(OsStr::new(
            ELEVATED_RELAUNCH_ARGUMENT
        ))));
        assert!(!is_elevated_relaunch_argument(Some(OsStr::new(
            "--crash-recovery-watchdog"
        ))));
        assert!(!is_elevated_relaunch_argument(None));
    }
}
