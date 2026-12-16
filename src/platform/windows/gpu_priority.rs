use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS,
};
use windows_sys::Win32::System::{
    SystemServices::PROCESS_MITIGATION_SYSTEM_CALL_DISABLE_POLICY,
    Threading::{GetProcessMitigationPolicy, ProcessSystemCallDisablePolicy},
};

use super::process::{self, ProcessAccess};
use crate::win_util::WinHandle;

use super::process_properties::gpu_priority::status_result;
pub(crate) use super::process_properties::gpu_priority::{query, GpuPriorityError};
#[cfg(test)]
use super::process_properties::gpu_priority::{
    STATUS_INVALID_PARAMETER, STATUS_PROCESS_IS_TERMINATING,
};
const DISALLOW_WIN32K_SYSTEM_CALLS: u32 = 1;

/// Only called after an invalid-parameter response on a verified target.
/// The normal set-information handle lacks PROCESS_QUERY_INFORMATION.
pub(crate) fn win32k_restricted(process_id: u32, creation_time: u64) -> Option<bool> {
    let probe = process::open(process_id, ProcessAccess::MitigationPolicy).ok()?;
    if probe.process_creation_time()? != creation_time {
        return None;
    }
    let mut policy = PROCESS_MITIGATION_SYSTEM_CALL_DISABLE_POLICY::default();
    // SAFETY: probe owns the matching process handle with query access. The
    // policy selector, writable structure and size describe the same layout.
    let ok = unsafe {
        GetProcessMitigationPolicy(
            probe.raw(),
            ProcessSystemCallDisablePolicy,
            std::ptr::from_mut(&mut policy).cast(),
            std::mem::size_of_val(&policy),
        )
    };
    if ok == 0 || process::exit_confirmed(&probe).ok()? {
        return None;
    }
    // SAFETY: the successful call initialized the policy union's DWORD view.
    let flags = unsafe { policy.Anonymous.Flags };
    Some(flags & DISALLOW_WIN32K_SYSTEM_CALLS != 0)
}

pub(crate) fn set(process: &WinHandle, priority: u32) -> Result<(), GpuPriorityError> {
    let priority = D3DKMT_SCHEDULINGPRIORITYCLASS::try_from(priority)
        .map_err(|_| GpuPriorityError::PriorityOutOfRange(priority))?;
    // SAFETY: process is a verified live handle and priority fits the WDK enum representation.
    let status = unsafe { D3DKMTSetProcessSchedulingPriorityClass(process.raw(), priority) };
    status_result(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32k_probe_requires_the_observed_process_generation() {
        let pid = std::process::id();
        let handle = process::open(pid, ProcessAccess::MitigationPolicy).unwrap();
        let creation = handle.process_creation_time().unwrap();
        assert_eq!(win32k_restricted(pid, creation.wrapping_add(1)), None);
        assert!(win32k_restricted(pid, creation).is_some());
    }

    #[test]
    fn status_classifies_exit_context_unavailable_and_other_failures() {
        assert_eq!(status_result(0), Ok(()));
        assert_eq!(
            status_result(STATUS_PROCESS_IS_TERMINATING as i32),
            Err(GpuPriorityError::ProcessExited)
        );
        assert_eq!(
            status_result(STATUS_INVALID_PARAMETER as i32),
            Err(GpuPriorityError::ContextUnavailable(
                STATUS_INVALID_PARAMETER
            ))
        );
        assert_eq!(
            status_result(0xC000_0001u32 as i32),
            Err(GpuPriorityError::NtStatus(0xC000_0001))
        );
    }
}
