use std::ptr::null_mut;

use windows_sys::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    System::Threading::{
        GetProcessDefaultCpuSets, SetProcessAffinityMask, SetProcessDefaultCpuSets,
    },
};

use crate::win_util::{last_error, WinHandle};

use super::ProcessOperationError;

pub(crate) mod topology;

pub(crate) use super::process_properties::affinity::validate_group_zero_affinity;
pub(crate) fn query_affinity(process: &WinHandle) -> Result<(usize, usize), ProcessOperationError> {
    super::process_properties::affinity::query_affinity(process)
}

pub(crate) fn query_cpu_sets(process: &WinHandle) -> Result<Vec<u32>, ProcessOperationError> {
    let mut required_id_count = 0;
    // SAFETY: a null buffer with zero capacity requests the required element count.
    let probe_ok =
        unsafe { GetProcessDefaultCpuSets(process.raw(), null_mut(), 0, &mut required_id_count) };
    if probe_ok == 0 {
        let error = last_error();
        if error != ERROR_INSUFFICIENT_BUFFER {
            return Err(ProcessOperationError::from_code(
                "GetProcessDefaultCpuSets",
                error,
            ));
        }
    }
    if required_id_count == 0 {
        return Ok(Vec::new());
    }

    let mut ids = vec![0_u32; required_id_count as usize];
    // SAFETY: ids contains required_id_count writable entries and the count output is valid.
    let ok = unsafe {
        GetProcessDefaultCpuSets(
            process.raw(),
            ids.as_mut_ptr(),
            ids.len() as u32,
            &mut required_id_count,
        )
    };
    if ok == 0 {
        Err(ProcessOperationError::capture("GetProcessDefaultCpuSets"))
    } else {
        ids.truncate(required_id_count as usize);
        normalize_cpu_set_ids(&mut ids);
        Ok(ids)
    }
}

pub(crate) fn set_affinity(
    process: &WinHandle,
    affinity: usize,
) -> Result<(), ProcessOperationError> {
    // SAFETY: process is a verified live handle and affinity was intersected with the process's
    // current system-affinity mask.
    let ok = unsafe { SetProcessAffinityMask(process.raw(), affinity) };
    if ok == 0 {
        Err(ProcessOperationError::capture("SetProcessAffinityMask"))
    } else {
        Ok(())
    }
}

pub(crate) fn set_cpu_sets(process: &WinHandle, ids: &[u32]) -> Result<(), ProcessOperationError> {
    let (ids_ptr, count) = if ids.is_empty() {
        (null_mut(), 0)
    } else {
        (ids.as_ptr() as *mut u32, ids.len() as u32)
    };
    // SAFETY: process is a verified live handle; ids_ptr is null for a zero count or points to
    // count initialized IDs for the duration of the call.
    let ok = unsafe { SetProcessDefaultCpuSets(process.raw(), ids_ptr, count) };
    if ok == 0 {
        Err(ProcessOperationError::capture("SetProcessDefaultCpuSets"))
    } else {
        Ok(())
    }
}

fn normalize_cpu_set_ids(ids: &mut Vec<u32>) {
    ids.sort_unstable();
    ids.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_affinity_mask_is_a_failure_for_a_live_process() {
        use super::super::process::{self, ProcessAccess};
        use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

        let process = process::open(std::process::id(), ProcessAccess::SetInformation)
            .expect("current process should open for an invalid-argument probe");
        assert!(matches!(
            set_affinity(&process, 0),
            Err(ProcessOperationError::Failed {
                code: ERROR_INVALID_PARAMETER,
                ..
            })
        ));
    }
}
