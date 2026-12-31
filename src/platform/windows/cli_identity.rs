//! Verify both ends of a local read-only CLI connection using kernel evidence.
use super::{process, sid_bytes, token_user_sid, TokenUserStorage};
use crate::win_util::WinHandle;
use std::{ffi::OsString, io, ptr};
use windows_sys::Win32::{
    Foundation::{LocalFree, HANDLE},
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, TokenIntegrityLevel,
        TokenLogonSid, TokenSessionId, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

#[derive(PartialEq, Eq)]
pub(crate) struct CliIdentity {
    user: Vec<u8>,
    logon: String,
    session: u32,
    integrity: Vec<u8>,
    image: OsString,
}

impl CliIdentity {
    pub(crate) fn current() -> io::Result<Self> {
        // SAFETY: this pseudo-handle is borrowed within the current process.
        Self::read(unsafe { GetCurrentProcess() })
    }

    pub(crate) fn logon(&self) -> &str {
        &self.logon
    }

    pub(crate) fn permits_peer(&self, pid: u32) -> bool {
        let Ok(peer) = process::open(pid, process::ProcessAccess::Observation) else {
            return false;
        };
        Self::read(peer.raw()).is_ok_and(|peer| peer == *self)
            && matches!(process::poll_exit(&peer), Ok(false))
    }

    fn read(process: HANDLE) -> io::Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: the caller retains a live process handle. Only query access is requested.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = WinHandle::new(raw);
        let mut storage: TokenUserStorage = Default::default();
        let user = token_user_sid(&token, &mut storage)
            .map_err(io::Error::other)?
            .to_vec();
        let mut buffer = [0usize; 32];
        let session = info(&token, TokenSessionId, &mut buffer)?;
        let session =
            u32::from_ne_bytes(session.try_into().map_err(|_| io::ErrorKind::InvalidData)?);
        let label = info(&token, TokenIntegrityLevel, &mut buffer)?;
        let header = size_of::<TOKEN_MANDATORY_LABEL>();
        let tail = label.get(header..).ok_or(io::ErrorKind::InvalidData)?;
        // SAFETY: the token label header fits in the aligned query buffer.
        let sid = unsafe { (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
        let integrity = sid_bytes(sid, tail).map_err(io::Error::other)?.to_vec();

        let groups = info(&token, TokenLogonSid, &mut buffer)?;
        let tail = groups
            .get(size_of::<TOKEN_GROUPS>()..)
            .ok_or(io::ErrorKind::InvalidData)?;
        // SAFETY: the aligned buffer contains the complete single-group header.
        let group = unsafe { &*groups.as_ptr().cast::<TOKEN_GROUPS>() };
        if group.GroupCount != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let sid = group.Groups[0].Sid;
        sid_bytes(sid, tail).map_err(io::Error::other)?;
        let mut text = ptr::null_mut();
        // SAFETY: the logon SID was validated inside the live query buffer.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the conversion returned a terminated UTF-16 string.
        let logon = unsafe { windows::core::PWSTR(text).to_string() };
        // SAFETY: the string is now copied and the API requires LocalFree.
        unsafe { LocalFree(text.cast()) };
        Ok(Self {
            user,
            logon: logon.map_err(io::Error::other)?,
            session,
            integrity,
            image: process::image_path_from_handle(process)
                .map_err(|err| io::Error::from_raw_os_error(err.code() as i32))?,
        })
    }
}

fn info<'a>(
    token: &WinHandle,
    class: TOKEN_INFORMATION_CLASS,
    buffer: &'a mut [usize],
) -> io::Result<&'a [u8]> {
    let mut bytes = 0;
    // SAFETY: token has TOKEN_QUERY and buffer is aligned and writable for the stated size.
    if unsafe {
        GetTokenInformation(
            token.raw(),
            class,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer) as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if bytes as usize > size_of_val(buffer) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: this slice retains the initialized response and its original alignment.
    Ok(unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), bytes as usize) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_image_logon_user_session_and_integrity_can_query() {
        let pid = std::process::id();
        let mut identity = CliIdentity::current().unwrap();
        assert!(identity.permits_peer(pid));
        assert!(!identity.permits_peer(0));
        identity.session ^= 1;
        assert!(!identity.permits_peer(pid));
        identity.session ^= 1;
        identity.user[0] ^= 1;
        assert!(!identity.permits_peer(pid));
        identity.user[0] ^= 1;
        identity.integrity[0] ^= 1;
        assert!(!identity.permits_peer(pid));
        identity.integrity[0] ^= 1;
        identity.image.push(".other");
        assert!(!identity.permits_peer(pid));
        identity = CliIdentity::current().unwrap();
        identity.logon.push('0');
        assert!(!identity.permits_peer(pid));
    }
}
