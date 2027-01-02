use super::*;
use crate::{
    platform::windows::cli_identity::CliIdentity,
    win_util::{wide_null, WinHandle},
};
use std::{os::windows::fs::OpenOptionsExt, ptr};
use windows_sys::Win32::{
    Foundation::{GetHandleInformation, LocalFree, ERROR_PIPE_NOT_CONNECTED, HANDLE_FLAG_INHERIT},
    Security::{
        Authorization::ConvertStringSidToSidW, CreateWellKnownSid, EqualSid, GetAce,
        GetKernelObjectSecurity, GetSecurityDescriptorDacl, GetTokenInformation,
        SetTokenInformation, TokenElevation, TokenIntegrityLevel, WinLowLabelSid,
        ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, TOKEN_ADJUST_DEFAULT, TOKEN_ELEVATION,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    },
    Storage::FileSystem::{
        FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES,
        FILE_WRITE_DATA, SECURITY_IDENTIFICATION, SYNCHRONIZE,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, SE_GROUP_INTEGRITY},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const CLIENT_RIGHTS: u32 =
    FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;

pub(super) fn verify_descriptor(pipe: &OwnedHandle) {
    let mut flags = 0;
    let mut descriptor = [0usize; 128];
    let mut used = 0;
    let mut acl = ptr::null_mut();
    let mut present = 0;
    let mut defaulted = 0;
    let mut ace = ptr::null_mut();
    let mut sid = ptr::null_mut();
    let logon = wide_null(CliIdentity::current().unwrap().logon());
    // SAFETY: the bound pipe and aligned descriptor stay alive through the ACL and ACE reads.
    unsafe {
        assert_ne!(GetHandleInformation(pipe.as_raw_handle(), &mut flags), 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
        assert_ne!(
            GetKernelObjectSecurity(
                pipe.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                size_of_val(&descriptor) as u32,
                &mut used
            ),
            0
        );
        assert_ne!(
            GetSecurityDescriptorDacl(
                descriptor.as_mut_ptr().cast(),
                &mut present,
                &mut acl,
                &mut defaulted
            ),
            0
        );
        assert!(present != 0 && !acl.is_null());
        assert_eq!((*acl).AceCount, 1);
        assert_ne!(GetAce(acl, 0, &mut ace), 0);
        // The trustee SID extends past the fixed-size ACE header.
        let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
        assert_eq!(u32::from((*allow).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
        assert_eq!((*allow).Mask, CLIENT_RIGHTS);
        assert_ne!(ConvertStringSidToSidW(logon.as_ptr(), &mut sid), 0);
        let matches = EqualSid(sid, (&raw mut (*allow).SidStart).cast());
        LocalFree(sid);
        assert_ne!(matches, 0);
    }
}

fn token(access: u32) -> WinHandle {
    let mut raw = ptr::null_mut();
    // SAFETY: only this process's token is opened and the handle is adopted once.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), access, &mut raw), 0);
    }
    WinHandle::new(raw)
}

pub(super) fn elevated() -> bool {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut used = 0;
    // SAFETY: the output structure matches TokenElevation and the token stays live for the call.
    unsafe {
        assert_ne!(
            GetTokenInformation(
                token(TOKEN_QUERY).raw(),
                TokenElevation,
                (&raw mut elevation).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut used
            ),
            0
        );
    }
    elevation.TokenIsElevated != 0
}

pub(super) fn lower_child_integrity() {
    assert!(std::env::args().any(|arg| arg == "--exact"));
    let before = CliIdentity::current().unwrap();
    #[repr(C)]
    #[derive(Default)]
    struct Label {
        label: TOKEN_MANDATORY_LABEL,
        sid: [u32; 17],
    }
    let mut data = Label::default();
    let mut bytes = size_of_val(&data.sid) as u32;
    data.label.Label.Sid = data.sid.as_mut_ptr().cast();
    data.label.Label.Attributes = SE_GROUP_INTEGRITY as u32;
    // SAFETY: only this disposable child lowers its own label. The SID follows the header in data.
    unsafe {
        assert_ne!(
            CreateWellKnownSid(
                WinLowLabelSid,
                ptr::null_mut(),
                data.label.Label.Sid,
                &mut bytes
            ),
            0
        );
        assert_ne!(
            SetTokenInformation(
                token(TOKEN_ADJUST_DEFAULT).raw(),
                TokenIntegrityLevel,
                (&raw const data).cast(),
                size_of::<TOKEN_MANDATORY_LABEL>() as u32 + bytes
            ),
            0
        );
    }
    assert!(before != CliIdentity::current().unwrap());
}

pub(super) fn verify_server_refusal(pid: u32) {
    // A different executable in the same logon can connect. The server must withhold even status.
    let pipe = std::fs::OpenOptions::new()
        .access_mode(CLIENT_RIGHTS)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(format!(r"\\.\pipe\Winderust.test.{pid}"))
        .unwrap()
        .into();
    assert_status_refused(&pipe);
}

pub(super) fn assert_status_refused(pipe: &OwnedHandle) {
    let deadline = Some(Instant::now() + DEADLINE);
    let request = Query::Status.encode().unwrap();
    assert_eq!(
        pipe::transfer(pipe, None, deadline, Operation::Write(&request)).unwrap(),
        request.len()
    );
    let mut buffer = [0; MAX_REPLY];
    let error = pipe::transfer(pipe, None, deadline, Operation::Read(&mut buffer)).unwrap_err();
    assert!(
        error.kind() == io::ErrorKind::BrokenPipe
            || error.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED as i32),
        "{error}"
    );
}
