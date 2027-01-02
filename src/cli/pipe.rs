//! One local message at a time. No wake until a client connects or Host stops.
use crate::{platform::windows::cli_identity::CliIdentity, win_util::wide_null};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_IO_PENDING, ERROR_NOT_FOUND, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
        WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
        SYNCHRONIZE,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, SetNamedPipeHandleState, PIPE_READMODE_MESSAGE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        },
        Threading::{CreateEventW, WaitForSingleObject, INFINITE},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

pub(super) const DEADLINE: Duration = Duration::from_secs(2);
pub(super) const MAX_REPLY: usize = 16 * 1024;
// GENERIC_WRITE would also grant FILE_CREATE_PIPE_INSTANCE.
const ACCESS: u32 =
    FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: unnamed, manual-reset, initially unsignalled event with a noninheritable handle.
    let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateEventW returned a new handle that we own.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(super) struct Endpoint {
    identity: CliIdentity,
    name: Vec<u16>,
}

impl Endpoint {
    #[cfg(test)]
    pub(super) fn test(pid: u32) -> Self {
        Self {
            identity: CliIdentity::current().unwrap(),
            name: wide_null(&format!(r"\\.\pipe\Winderust.test.{pid}")),
        }
    }

    pub(super) fn local() -> io::Result<Self> {
        let identity = CliIdentity::current()?;
        let name = wide_null(&format!(
            r"\\.\pipe\Winderust.ReadOnly.v1.{}",
            identity.logon()
        ));
        Ok(Self { identity, name })
    }

    pub(super) fn bind(&self) -> io::Result<OwnedHandle> {
        let descriptor = wide_null(&format!(
            "D:P(A;;0x{ACCESS:08x};;;{})",
            self.identity.logon()
        ));
        let mut security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: descriptor is terminated, and the returned allocation stays live through creation.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor.as_ptr(),
                SDDL_REVISION_1,
                &mut security.lpSecurityDescriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the name and descriptor are live, with inheritance disabled.
        let raw = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                MAX_REPLY as u32,
                128,
                0,
                &security,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: the descriptor was allocated by the conversion above and is no longer used.
        unsafe { LocalFree(security.lpSecurityDescriptor) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        // SAFETY: ownership of the first server instance is transferred exactly once.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(super) fn open(&self) -> io::Result<OwnedHandle> {
        // SAFETY: this fixed local path is terminated. No handles are inherited or delegated.
        let raw = unsafe {
            CreateFileW(
                self.name.as_ptr(),
                ACCESS,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the new client handle has a single owner.
        let pipe = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut pid = 0;
        // SAFETY: pipe is a connected client endpoint and pid is writable.
        if unsafe { GetNamedPipeServerProcessId(raw, &mut pid) } == 0
            || !self.identity.permits_peer(pid)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // SAFETY: the connected handle allows changing its own read mode.
        if unsafe { SetNamedPipeHandleState(raw, &PIPE_READMODE_MESSAGE, ptr::null(), ptr::null()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(pipe)
    }

    pub(super) fn trusted_client(&self, pipe: &OwnedHandle) -> bool {
        let mut pid = 0;
        // SAFETY: pipe is a server endpoint and pid is writable.
        let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) };
        ok != 0 && self.identity.permits_peer(pid)
    }
}

pub(super) fn disconnect(pipe: &OwnedHandle) -> io::Result<()> {
    // SAFETY: only the listening thread disconnects its owned, bound instance.
    if unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error()
            != Some(windows_sys::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED as i32)
        {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) struct Server {
    pub(super) pipe: OwnedHandle,
    pub(super) stop: AtomicBool,
}

impl Server {
    pub(super) fn cancel(&self) -> io::Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        // SAFETY: this private server handle has at most one pending operation.
        // Its listener owns and drains the operation even if cancellation races completion.
        if unsafe { CancelIoEx(self.pipe.as_raw_handle(), ptr::null()) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                return Err(error);
            }
        }
        Ok(())
    }
}

pub(super) enum Operation<'a> {
    Connect,
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

/// Never return a borrowed buffer to its caller while the kernel can still access it.
pub(super) fn transfer(
    pipe: &OwnedHandle,
    stop: Option<&AtomicBool>,
    deadline: Option<Instant>,
    mut operation: Operation<'_>,
) -> io::Result<usize> {
    // Synchronous I/O can complete before the pending-operation check below.
    let cancelled = || stop.is_some_and(|flag| flag.load(Ordering::SeqCst));
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let ready = event()?;
    let mut overlapped = OVERLAPPED {
        hEvent: ready.as_raw_handle(),
        ..Default::default()
    };
    let raw = pipe.as_raw_handle();
    let mut bytes = 0;
    // SAFETY: each buffer, event and the unmoved OVERLAPPED remain live until completion below.
    let ok = unsafe {
        match operation {
            Operation::Connect => ConnectNamedPipe(raw, &mut overlapped),
            Operation::Read(ref mut buf) => ReadFile(
                raw,
                buf.as_mut_ptr(),
                buf.len() as u32,
                ptr::null_mut(),
                &mut overlapped,
            ),
            Operation::Write(buf) => WriteFile(
                raw,
                buf.as_ptr(),
                buf.len() as u32,
                ptr::null_mut(),
                &mut overlapped,
            ),
        }
    };
    if ok != 0 {
        // SAFETY: a successful synchronous completion has already updated this OVERLAPPED.
        if unsafe { GetOverlappedResult(raw, &overlapped, &mut bytes, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(bytes as usize);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_PIPE_CONNECTED) if matches!(operation, Operation::Connect) => return Ok(0),
        Some(ERROR_IO_PENDING) => {}
        _ => return Err(error),
    }
    let timeout = deadline.map_or(INFINITE, |limit| {
        limit.saturating_duration_since(Instant::now()).as_millis() as u32
    });
    // Check after issuing I/O in case shutdown cancelled just before the operation began.
    let failure = if cancelled() {
        Some(io::ErrorKind::Interrupted.into())
    } else {
        // SAFETY: the OVERLAPPED's event is live until the operation has been drained.
        match unsafe { WaitForSingleObject(ready.as_raw_handle(), timeout) } {
            WAIT_OBJECT_0 => None,
            WAIT_TIMEOUT => Some(io::ErrorKind::TimedOut.into()),
            WAIT_FAILED => Some(io::Error::last_os_error()),
            _ => Some(io::Error::other("unexpected pipe wait result")),
        }
    };
    if let Some(failure) = failure {
        // SAFETY: cancel precisely this pending operation, then drain even if completion raced cancellation.
        unsafe {
            CancelIoEx(raw, &overlapped);
            GetOverlappedResult(raw, &overlapped, &mut bytes, 1);
        }
        return Err(failure);
    }
    // SAFETY: the signalled event belongs to this completed operation only.
    if unsafe { GetOverlappedResult(raw, &overlapped, &mut bytes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes as usize)
}
