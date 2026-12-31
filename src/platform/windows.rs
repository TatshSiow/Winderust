use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    Globalization::{CompareStringOrdinal, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN},
    Security::{GetLengthSid, GetTokenInformation, IsValidSid, TokenUser, PSID, SID, TOKEN_USER},
    System::SystemServices::SE_TOKEN_USER,
};

use crate::win_util::{last_error, WinHandle};

pub(crate) type TokenUserStorage = [usize; size_of::<SE_TOKEN_USER>().div_ceil(size_of::<usize>())];
const _: () = assert!(align_of::<TokenUserStorage>() >= align_of::<SE_TOKEN_USER>());

#[derive(Debug, thiserror::Error)]
pub(crate) enum TokenUserError {
    #[error("GetTokenInformation(TokenUser) failed (Windows error {0}).")]
    Query(u32),
    #[error("{0}")]
    InvalidData(&'static str),
}

pub(crate) fn token_user_sid<'a>(
    token: &WinHandle,
    storage: &'a mut TokenUserStorage,
) -> Result<&'a [u8], TokenUserError> {
    let mut returned = 0;
    // SAFETY: token is a live token handle and storage is aligned and sized for SE_TOKEN_USER.
    if unsafe {
        GetTokenInformation(
            token.raw(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            size_of_val(storage) as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(TokenUserError::Query(last_error()));
    }
    let returned = returned as usize;
    let header = size_of::<TOKEN_USER>();
    if !(header..=size_of_val(storage)).contains(&returned) {
        return Err(TokenUserError::InvalidData(
            "Windows returned an invalid TokenUser size.",
        ));
    }
    // SAFETY: the response begins with the complete aligned TOKEN_USER header.
    let sid = unsafe { (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: storage retains the initialized response and returned is within its capacity.
    let bytes = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), returned) };
    sid_bytes(sid, &bytes[header..]).map_err(TokenUserError::InvalidData)
}

pub(crate) fn sid_bytes(sid: PSID, storage: &[u8]) -> Result<&[u8], &'static str> {
    const HEADER: usize = std::mem::offset_of!(SID, SubAuthority);
    let address = sid.addr();
    if !address.is_multiple_of(align_of::<SID>()) {
        return Err("Windows returned an invalid token SID.");
    }
    let data = address
        .checked_sub(storage.as_ptr().addr())
        .and_then(|offset| storage.get(offset..))
        .filter(|data| data.len() >= HEADER)
        .ok_or("Windows returned an invalid token SID.")?;
    let count = usize::from(data[1]);
    let bytes = data
        .get(..HEADER + count * size_of::<u32>())
        .ok_or("Windows returned a truncated token SID.")?;
    let sid = bytes.as_ptr().cast_mut().cast();
    // SAFETY: the complete, aligned SID lies in the retained allocation. The call only reads it.
    if unsafe { IsValidSid(sid) } == 0 {
        return Err("Windows returned an invalid token SID.");
    }
    // SAFETY: the SID is valid and its complete storage remains alive.
    if unsafe { GetLengthSid(sid) } as usize != bytes.len() {
        return Err("Windows returned an invalid token SID.");
    }
    Ok(bytes)
}

pub(crate) fn ordinal_equal(left: &[u16], right: &[u16]) -> Result<bool, String> {
    let left_len = i32::try_from(left.len()).map_err(|_| "The path is too long.")?;
    let right_len = i32::try_from(right.len()).map_err(|_| "The path is too long.")?;
    // SAFETY: both UTF-16 slices remain readable for their explicit lengths during the call.
    match unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) } {
        CSTR_EQUAL => Ok(true),
        CSTR_LESS_THAN | CSTR_GREATER_THAN => Ok(false),
        _ => Err(format!(
            "CompareStringOrdinal failed (Windows error {}).",
            last_error()
        )),
    }
}

pub(crate) mod appearance;
pub(crate) mod basic_snapshot;
pub(crate) mod cli_identity;
pub(crate) mod cpu_allocation;
pub(crate) mod cpu_limiter;
pub(crate) mod cpu_set_inventory;
pub(crate) mod dynamic_priority_boost;
pub(crate) mod effective_power_mode;
pub(crate) mod executable_identity;
pub(crate) mod gpu_memory;
pub(crate) mod gpu_priority;
pub(crate) mod gpu_usage;
pub(crate) mod input_idle;
pub(crate) mod instance_limits;
pub(crate) mod interrupt_timing;
pub(crate) mod io_priority;
pub(crate) mod job;
pub(crate) mod keep_running;
pub(crate) mod local_clock;
pub(crate) mod memory_priority;
pub(crate) mod memory_trim;
pub(crate) mod menu_theme;
pub(crate) mod message_loop;
#[cfg(test)]
pub(crate) mod native_demand;
mod observation_sources;
mod pdh_counter_array;
pub(crate) mod power_plan;
pub(crate) mod power_plan_catalog;
pub(crate) mod priority_efficiency;
pub(crate) mod process;
pub(crate) mod process_command;
pub(crate) mod process_properties;
pub(crate) mod process_restart;
mod process_snapshot;
pub(crate) mod process_termination;
#[cfg(feature = "runtime-benchmark")]
pub(crate) mod runtime_benchmark;
pub(crate) mod self_power;
pub(crate) mod service_hosts;
pub(crate) mod sleep_prevention;
pub(crate) mod suspension;
pub(crate) mod system_memory;
pub(crate) mod tcp_activity;
pub(crate) mod tcp_statistics;
mod thread_inventory;
pub(crate) mod thread_priority;
pub(crate) mod thread_suspension;
pub(crate) mod timer_resolution;
pub(crate) mod verified_process;
pub(crate) mod window_dpi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessOperationError {
    AccessDenied { operation: &'static str },
    Failed { operation: &'static str, code: u32 },
}

impl ProcessOperationError {
    fn capture(operation: &'static str) -> Self {
        Self::from_code(operation, last_error())
    }

    fn from_code(operation: &'static str, code: u32) -> Self {
        match code {
            ERROR_ACCESS_DENIED => Self::AccessDenied { operation },
            code => Self::Failed { operation, code },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

    #[test]
    fn sid_bytes_require_complete_aligned_storage() {
        #[repr(align(4))]
        struct AlignedSid([u8; 12]);

        let mut storage = AlignedSid([1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]);
        let sid = storage.0.as_mut_ptr();
        assert_eq!(sid_bytes(sid.cast(), &storage.0), Ok(storage.0.as_slice()));
        assert_eq!(
            sid_bytes(sid.wrapping_add(1).cast(), &storage.0),
            Err("Windows returned an invalid token SID.")
        );
        assert_eq!(
            sid_bytes(sid.cast(), &storage.0[..11]),
            Err("Windows returned a truncated token SID.")
        );
        storage.0[1] = u8::MAX;
        assert_eq!(
            sid_bytes(sid.cast(), &storage.0),
            Err("Windows returned a truncated token SID.")
        );
    }

    #[test]
    fn invalid_retained_handle_operation_keeps_the_native_error() {
        assert_eq!(
            ProcessOperationError::from_code("retained operation", ERROR_INVALID_PARAMETER),
            ProcessOperationError::Failed {
                operation: "retained operation",
                code: ERROR_INVALID_PARAMETER,
            }
        );
        assert_eq!(
            ProcessOperationError::from_code("retained operation", ERROR_ACCESS_DENIED),
            ProcessOperationError::AccessDenied {
                operation: "retained operation",
            }
        );
    }
}
