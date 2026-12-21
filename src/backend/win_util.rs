use std::io;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, FILETIME, HANDLE, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetProcessTimes, ReleaseMutex, WaitForSingleObject,
};

pub(crate) struct NamedMutexGuard(WinHandle);

impl NamedMutexGuard {
    pub(crate) fn acquire(name: &str, wait_ms: u32) -> io::Result<Option<Self>> {
        let name = wide_null(name);
        // SAFETY: name is terminated UTF-16 and the returned handle is owned here.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = WinHandle::new(handle);
        // SAFETY: handle owns a live mutex for the duration of the wait.
        match unsafe { WaitForSingleObject(handle.raw(), wait_ms) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(handle))),
            WAIT_TIMEOUT => Ok(None),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            status => Err(io::Error::other(format!(
                "Unexpected mutex wait status {status}."
            ))),
        }
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        // SAFETY: acquisition grants ownership to this thread, and the guard cannot move threads.
        unsafe { ReleaseMutex(self.0.raw()) };
    }
}

pub(crate) struct WinHandle(HANDLE);

impl WinHandle {
    pub(crate) fn new(handle: HANDLE) -> Self {
        debug_assert!(!handle.is_null());
        Self(handle)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }

    pub(crate) fn process_creation_time(&self) -> Option<u64> {
        self.process_times().ok().map(|(creation, _)| creation)
    }

    /// Creation time and accumulated kernel/user CPU time, in 100 ns units.
    pub(crate) fn process_times(&self) -> Result<(u64, u64), u32> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: self owns a live process handle and all FILETIME outputs are writable for the
        // duration of the call.
        let ok =
            unsafe { GetProcessTimes(self.0, &mut creation, &mut exit, &mut kernel, &mut user) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok((
                filetime_to_u64(creation),
                filetime_to_u64(kernel).saturating_add(filetime_to_u64(user)),
            ))
        }
    }
}

impl Drop for WinHandle {
    fn drop(&mut self) {
        // SAFETY: self.0 is an owned non-null Win32 handle and is closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub(crate) fn last_error() -> u32 {
    // SAFETY: GetLastError takes no arguments and reads thread-local state.
    unsafe { GetLastError() }
}

pub(crate) fn filetime_to_u64(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

pub(crate) fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
