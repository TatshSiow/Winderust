use std::slice;

use windows_sys::{
    Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation},
    Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_INFO_CLASS},
};

// Added in Windows 11 build 26100.4770 and absent from the current Windows bindings.
const SYSTEM_BASIC_PROCESS_INFORMATION: i32 = 252;
const MAX_SNAPSHOT_BYTES: u32 = 16 * 1024 * 1024;

pub(super) struct ProcessSnapshot {
    class: i32,
    buffer: Option<Vec<u64>>,
}

impl ProcessSnapshot {
    pub(super) const BASIC: Self = Self {
        class: SYSTEM_BASIC_PROCESS_INFORMATION,
        buffer: Some(Vec::new()),
    };
    pub(super) const WITH_THREADS: Self = Self {
        class: SystemProcessInformation,
        buffer: Some(Vec::new()),
    };

    pub(super) fn read(&mut self) -> Option<&[u8]> {
        let buffer = self.buffer.as_mut()?;
        let mut required = 0;
        for _ in 0..3 {
            let capacity = u32::try_from(size_of_val(buffer.as_slice())).ok()?;
            #[cfg(test)]
            if self.class == SYSTEM_BASIC_PROCESS_INFORMATION {
                super::native_demand::record(|counts| counts.basic_queries += 1);
            }
            // SAFETY: the buffer is aligned and writable for capacity bytes. The zero-length
            // call only requests the required size. required is a writable ULONG.
            let status = unsafe {
                NtQuerySystemInformation(
                    self.class,
                    if capacity == 0 {
                        std::ptr::null_mut()
                    } else {
                        buffer.as_mut_ptr().cast()
                    },
                    capacity,
                    &mut required,
                )
            };
            match status {
                STATUS_INVALID_INFO_CLASS => {
                    self.buffer = None;
                    return None;
                }
                STATUS_INFO_LENGTH_MISMATCH
                    if required > capacity && required <= MAX_SNAPSHOT_BYTES =>
                {
                    let bytes = (required + required / 4).min(MAX_SNAPSHOT_BYTES);
                    let words = (bytes as usize).div_ceil(size_of::<u64>());
                    buffer.try_reserve_exact(words - buffer.len()).ok()?;
                    buffer.resize(words, 0);
                }
                0 if required <= capacity => {
                    // SAFETY: the initialized backing buffer contains required bytes and
                    // remains alive for the entire parse.
                    return Some(unsafe {
                        slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), required as usize)
                    });
                }
                _ => return None,
            }
        }
        None
    }
}
