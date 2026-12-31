//! Owns only the smoke test's disposable target and identity-checked helper.
use std::{
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        GetExitCodeProcess, GetPriorityClass, GetProcessAffinityMask, GetProcessDefaultCpuSets,
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, SetProcessDefaultCpuSets,
        TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, NORMAL_PRIORITY_CLASS,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    },
};

pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Identity {
    pub(super) id: u32,
    creation_time: u64,
    executable_path: String,
}

pub(super) struct OwnedChild(pub(super) Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        match self.0.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(error) => eprintln!("Could not inspect owned fixture during cleanup: {error}"),
        }
        let kill_error = self.0.kill().err();
        if let Err(error) = wait_child(&mut self.0) {
            eprintln!("Owned fixture cleanup failed: {error}; termination error: {kill_error:?}");
        }
    }
}

struct NativeHandle(HANDLE);

impl Drop for NativeHandle {
    fn drop(&mut self) {
        // SAFETY: this guard owns the successfully opened handle and closes it once.
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct HelperGuard {
    handle: NativeHandle,
}

impl HelperGuard {
    pub(super) fn open(identity: &Identity) -> Result<Self, String> {
        // SAFETY: the fixture reported a PID; the returned handle is verified before termination is allowed.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                0,
                identity.id,
            )
        };
        if handle.is_null() {
            return Err(format!(
                "Could not open smoke helper: {}",
                std::io::Error::last_os_error()
            ));
        }
        let handle = NativeHandle(handle);
        let path = process_path(handle.0)?;
        if creation_time(handle.0)? != identity.creation_time
            || !same_path(&path, &identity.executable_path)
            || !same_path(&path, env!("CARGO_BIN_EXE_winderust"))
        {
            return Err(
                "Reported helper identity did not match the exact fixture executable.".to_owned(),
            );
        }
        Ok(Self { handle })
    }

    pub(super) fn exit_code(&self) -> Result<u32, String> {
        // SAFETY: the guard owns a verified helper handle opened with SYNCHRONIZE.
        let status = unsafe { WaitForSingleObject(self.handle.0, TIMEOUT.as_millis() as u32) };
        if status != WAIT_OBJECT_0 {
            return Err(format!(
                "Smoke helper did not exit within the deadline: wait status {status}."
            ));
        }
        let mut code = 0;
        // SAFETY: the live query handle remains owned and code is writable.
        if unsafe { GetExitCodeProcess(self.handle.0, &mut code) } == 0 {
            return Err(format!(
                "Could not query helper exit code: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(code)
    }

    pub(super) fn terminate(&self) -> Result<(), String> {
        // SAFETY: the guard holds PROCESS_TERMINATE on the exact owned fixture helper.
        if unsafe { TerminateProcess(self.handle.0, 2) } == 0 {
            return Err(format!(
                "Could not terminate fixture helper: {}",
                std::io::Error::last_os_error()
            ));
        }
        let code = self.exit_code()?;
        if code != 2 {
            return Err(format!("Terminated smoke helper exited with code {code}."));
        }
        Ok(())
    }
}

impl Drop for HelperGuard {
    fn drop(&mut self) {
        // SAFETY: the verified fixture helper handle remains live and has SYNCHRONIZE access.
        if unsafe { WaitForSingleObject(self.handle.0, 0) } == WAIT_TIMEOUT {
            // SAFETY: this is the exact helper started by the owned fixture, never a PID reopened after reuse.
            let terminated = unsafe { TerminateProcess(self.handle.0, 2) };
            // SAFETY: the same verified handle stays live throughout this bounded wait.
            let status = unsafe { WaitForSingleObject(self.handle.0, TIMEOUT.as_millis() as u32) };
            if terminated == 0 || status != WAIT_OBJECT_0 {
                eprintln!("Helper cleanup failed: termination {terminated}, wait status {status}.");
            }
        }
    }
}

pub(super) fn wait_child(child: &mut Child) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err("Owned fixture did not exit before the deadline.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) struct Target {
    child: OwnedChild,
}

impl Target {
    pub(super) fn spawn() -> Result<Self, String> {
        let system_root = std::env::var_os("SystemRoot")
            .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
        let path = Path::new(&system_root).join("System32").join("ping.exe");
        Ok(Self {
            child: OwnedChild(
                Command::new(&path)
                    .args(["-n", "45", "127.0.0.1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
                    .spawn()
                    .map_err(|error| format!("Could not start disposable target: {error}"))?,
            ),
        })
    }

    pub(super) fn identity(&self) -> Result<Identity, String> {
        Ok(Identity {
            id: self.child.0.id(),
            creation_time: creation_time(self.child.0.as_raw_handle().cast())?,
            executable_path: process_path(self.child.0.as_raw_handle().cast())?,
        })
    }

    pub(super) fn has_exited(&mut self) -> Result<bool, String> {
        self.child
            .0
            .try_wait()
            .map(|status| status.is_some())
            .map_err(|error| error.to_string())
    }

    pub(super) fn priority(&self) -> Result<u32, String> {
        // SAFETY: Child owns this exact live process handle with query access.
        let value = unsafe { GetPriorityClass(self.child.0.as_raw_handle().cast()) };
        if value == 0 {
            Err(format!(
                "Could not query target priority: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(value)
        }
    }

    pub(super) fn affinity(&self) -> Result<usize, String> {
        let mut process_mask = 0;
        let mut system_mask = 0;
        // SAFETY: Child owns the exact fixture process with query access. Both output masks are writable.
        let ok = unsafe {
            GetProcessAffinityMask(
                self.child.0.as_raw_handle().cast(),
                &mut process_mask,
                &mut system_mask,
            )
        };
        if ok == 0 {
            return Err(format!(
                "Could not query fixture affinity: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(process_mask)
    }

    pub(super) fn default_cpu_sets(&self) -> Result<Vec<u32>, String> {
        let process = self.child.0.as_raw_handle().cast();
        let mut count = 0;
        // SAFETY: Child owns this handle. A null buffer with zero capacity requests the ID count.
        if unsafe { GetProcessDefaultCpuSets(process, std::ptr::null_mut(), 0, &mut count) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || count == 0 {
                return Err(format!("Could not size fixture CPU Sets: {error}"));
            }
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut ids = vec![0; count as usize];
        // SAFETY: The owned target is unchanged and ids holds count writable entries.
        if unsafe { GetProcessDefaultCpuSets(process, ids.as_mut_ptr(), count, &mut count) } == 0 {
            return Err(format!(
                "Could not query fixture CPU Sets: {}",
                std::io::Error::last_os_error()
            ));
        }
        ids.sort_unstable();
        if count as usize != ids.len() || ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err("Fixture CPU Set count changed or returned duplicate IDs.".into());
        }
        Ok(ids)
    }

    pub(super) fn seed_default_cpu_set(&self, id: u32) -> Result<(), String> {
        // SAFETY: Child owns the exact fixture process handle with set access. The ID is initialized.
        if unsafe { SetProcessDefaultCpuSets(self.child.0.as_raw_handle().cast(), &id, 1) } == 0 {
            return Err(format!(
                "Could not set the fixture's default CPU Set {id}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if self.default_cpu_sets()? != [id] {
            return Err(format!("Windows did not report the fixture CPU Set {id}."));
        }
        Ok(())
    }
}

fn creation_time(handle: HANDLE) -> Result<u64, String> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the caller retains a live process query handle; every FILETIME output is writable.
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(format!(
            "Could not query process creation time: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

fn process_path(handle: HANDLE) -> Result<String, String> {
    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the caller retains a live query handle and buffer covers length writable UTF-16 units.
    if unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) } == 0 {
        return Err(format!(
            "Could not query process path: {}",
            std::io::Error::last_os_error()
        ));
    }
    buffer.truncate(length as usize);
    Ok(String::from_utf16_lossy(&buffer))
}

fn same_path(left: &str, right: &str) -> bool {
    left.replace('/', "\\")
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(right.replace('/', "\\").trim_start_matches(r"\\?\"))
}

#[test]
fn fixture_paths_match_cargo_target_directory_separators() {
    let native = r"C:\work\Winderust\target\dead-code-audit\debug\winderust.exe";
    assert!(same_path(
        native,
        r"C:\work\Winderust\target/dead-code-audit\debug\winderust.exe"
    ));
    assert!(same_path(
        native,
        r"\\?\c:\work\Winderust\target/dead-code-audit\debug\winderust.exe"
    ));
    assert!(!same_path(
        native,
        r"C:\work\Winderust\target\debug\winderust.exe"
    ));
}
