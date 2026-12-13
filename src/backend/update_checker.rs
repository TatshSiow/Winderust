use std::{
    ffi::c_void,
    io, ptr,
    time::{Duration, Instant},
};

use semver::Version;
use serde::{Deserialize, Deserializer};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::{config::UpdateChannel, win_util::wide_null};

const RELEASE_URL: &str = "https://github.com/TatshSiow/Winderust/releases/tag/v";
const MAX_MANIFEST_BYTES: usize = 4096;
const BODY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct AvailableUpdate {
    pub url: String,
}

#[derive(Debug)]
pub(crate) struct ReleaseCheck {
    pub latest_version: String,
    pub available_update: Option<AvailableUpdate>,
}

#[derive(Debug)]
pub(crate) struct UpdateManifest {
    pub stable: Option<ReleaseCheck>,
    pub pre_release: Option<ReleaseCheck>,
}

impl UpdateManifest {
    pub(crate) fn for_channel(&self, channel: UpdateChannel) -> Option<&ReleaseCheck> {
        match channel {
            UpdateChannel::Stable => self.stable.as_ref(),
            UpdateChannel::PreRelease => self.pre_release.as_ref(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateCheckError {
    #[error("{operation} failed: {source}")]
    WinHttp {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("Update manifest request returned HTTP {0}")]
    HttpStatus(u32),
    #[error("Update manifest exceeds 4 KiB")]
    ResponseTooLarge,
    #[error("Update manifest read timed out")]
    ReadTimeout,
    #[error("Invalid update manifest: {0}")]
    InvalidResponse(#[from] serde_json::Error),
    #[error("Invalid update channels")]
    InvalidChannels,
    #[error("Invalid application version: {0}")]
    InvalidCurrentVersion(semver::Error),
}

impl UpdateCheckError {
    fn winhttp(operation: &'static str) -> Self {
        Self::WinHttp {
            operation,
            source: io::Error::last_os_error(),
        }
    }
}

pub(crate) fn check() -> Result<UpdateManifest, UpdateCheckError> {
    let agent = wide_null(concat!("Winderust/", env!("CARGO_PKG_VERSION")));
    let host = wide_null("tatshsiow.github.io");
    let path = wide_null("/Winderust/updates.json");
    let get = wide_null("GET");

    // SAFETY: agent is terminated UTF-16; optional proxy strings are null as documented.
    let session = InternetHandle::new(
        unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;
    // SAFETY: session is a live WinHTTP session handle.
    if unsafe { WinHttpSetTimeouts(session.0, 5_000, 5_000, 5_000, 5_000) } == 0 {
        return Err(UpdateCheckError::winhttp("WinHttpSetTimeouts"));
    }

    // SAFETY: session is live and host is terminated UTF-16.
    let connection = InternetHandle::new(
        unsafe { WinHttpConnect(session.0, host.as_ptr(), 443, 0) },
        "WinHttpConnect",
    )?;
    // SAFETY: connection is live; method and path are terminated UTF-16; optional strings and
    // accepted types are null as documented.
    let request = InternetHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                get.as_ptr(),
                path.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        },
        "WinHttpOpenRequest",
    )?;

    let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    // SAFETY: request is live and unsent. The policy is a readable DWORD of the given byte size.
    if unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            ptr::from_ref(&policy).cast(),
            std::mem::size_of_val(&policy) as u32,
        )
    } == 0
    {
        return Err(UpdateCheckError::winhttp("WinHttpSetOption"));
    }

    // SAFETY: request is live and no headers or request body are supplied.
    let sent = unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0) };
    if sent == 0 {
        return Err(UpdateCheckError::winhttp("WinHttpSendRequest"));
    }
    // SAFETY: request was sent successfully and no reserved response pointer is supplied.
    let received = unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) };
    if received == 0 {
        return Err(UpdateCheckError::winhttp("WinHttpReceiveResponse"));
    }

    let mut status = 0_u32;
    let mut status_bytes = std::mem::size_of_val(&status) as u32;
    // SAFETY: request has received a response; status is a writable DWORD and status_bytes
    // supplies its size in bytes. The standard numeric query requires no name or index.
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut status_bytes,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(UpdateCheckError::winhttp("WinHttpQueryHeaders"));
    }
    read_manifest(status, |buffer| read_chunk(&request, buffer))
}

fn read_manifest(
    status: u32,
    mut read_chunk: impl FnMut(&mut [u8]) -> Result<usize, UpdateCheckError>,
) -> Result<UpdateManifest, UpdateCheckError> {
    if status != 200 {
        return Err(UpdateCheckError::HttpStatus(status));
    }
    // Reserve one byte to distinguish an exact fit from a truncated body.
    let mut body = [0_u8; MAX_MANIFEST_BYTES + 1];
    let mut used = 0;
    let started = Instant::now();
    while used < body.len() {
        let read = read_chunk(&mut body[used..])?;
        if started.elapsed() >= BODY_TIMEOUT {
            return Err(UpdateCheckError::ReadTimeout);
        }
        if read == 0 {
            return parse_manifest(&body[..used], env!("CARGO_PKG_VERSION"));
        }
        used += read;
    }
    Err(UpdateCheckError::ResponseTooLarge)
}

fn read_chunk(request: &InternetHandle, buffer: &mut [u8]) -> Result<usize, UpdateCheckError> {
    let mut read = 0;
    // SAFETY: request is live; buffer and read remain writable for the supplied sizes.
    let read_ok = unsafe {
        WinHttpReadData(
            request.0,
            buffer.as_mut_ptr().cast::<c_void>(),
            buffer.len() as u32,
            &mut read,
        )
    };
    if read_ok == 0 {
        return Err(UpdateCheckError::winhttp("WinHttpReadData"));
    }
    Ok(read as usize)
}

// A channel must be present even when its value is explicitly null. Using
// deserialize_with prevents serde from treating a missing field as None.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channels {
    #[serde(deserialize_with = "channel_version")]
    stable: Option<Version>,
    #[serde(deserialize_with = "channel_version")]
    pre_release: Option<Version>,
}

fn channel_version<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Version>, D::Error> {
    Option::<String>::deserialize(input)?
        .as_deref()
        .map(Version::parse)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn parse_manifest(body: &[u8], current: &str) -> Result<UpdateManifest, UpdateCheckError> {
    // Serde also accepts positional arrays for structs. Channel names are required.
    if body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(UpdateCheckError::InvalidChannels);
    }
    let Channels {
        stable,
        pre_release,
    } = serde_json::from_slice(body)?;
    // Pre-release includes stable releases, so it cannot lag behind Stable.
    if stable.as_ref().is_some_and(|version| {
        !version.pre.is_empty()
            || pre_release
                .as_ref()
                .is_none_or(|latest| latest.cmp_precedence(version).is_lt())
    }) {
        return Err(UpdateCheckError::InvalidChannels);
    }
    let current = Version::parse(current).map_err(UpdateCheckError::InvalidCurrentVersion)?;
    let check = |version: Version| ReleaseCheck {
        latest_version: version.to_string(),
        available_update: version
            .cmp_precedence(&current)
            .is_gt()
            .then(|| AvailableUpdate {
                url: format!("{RELEASE_URL}{version}"),
            }),
    };
    Ok(UpdateManifest {
        stable: stable.map(check),
        pre_release: pre_release.map(check),
    })
}

struct InternetHandle(*mut c_void);

impl InternetHandle {
    fn new(handle: *mut c_void, operation: &'static str) -> Result<Self, UpdateCheckError> {
        if handle.is_null() {
            Err(UpdateCheckError::winhttp(operation))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        // SAFETY: self.0 is a non-null WinHTTP handle owned by this wrapper and closed once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests;
