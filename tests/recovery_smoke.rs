#![cfg(all(windows, feature = "recovery-smoke"))]
#![warn(clippy::undocumented_unsafe_blocks)]
#![warn(unsafe_op_in_unsafe_fn)]

use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    os::windows::{ffi::OsStringExt, io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetExitCodeProcess, GetPriorityClass, GetProcessAffinityMask, GetProcessDefaultCpuSets,
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, SetProcessDefaultCpuSets,
        TerminateProcess, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW,
        IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    },
};

const TIMEOUT: Duration = Duration::from_secs(5);
const CPU_SETS_PENDING_APPLIED: &str = "cpu-sets-pending-applied";
const CLEAN_RUNTIME_EXIT: &str = "clean-runtime-exit";
const CPU_SETS_RUNTIME_EXIT: &str = "cpu-sets-runtime-exit";
const AFFINITY_RUNTIME_EXIT: &str = "affinity-runtime-exit";

#[derive(Debug, Serialize, Deserialize)]
struct Identity {
    id: u32,
    creation_time: u64,
    executable_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum FixtureState {
    CpuSetSetup {
        id: u32,
    },
    Spawned {
        helper: Identity,
    },
    Ready {
        target: u32,
        priority: u32,
        rejected: usize,
    },
    AcquisitionBlocked,
    Unsupported,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixtureExit {
    Clean,
    KillParent,
    KillHelper,
    KillBoth,
}

struct OwnedChild(Child);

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

struct HelperGuard {
    handle: NativeHandle,
}

impl HelperGuard {
    fn open(identity: &Identity) -> Result<Self, String> {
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

    fn exit_code(&self) -> Result<u32, String> {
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

    fn terminate(&self) -> Result<(), String> {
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

#[test]
fn committed_chain_restores_after_pipe_eof() -> Result<(), String> {
    exercise("committed", FixtureExit::Clean)
}

#[test]
fn runtime_restores_priority_before_finishing_recovery() -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::Clean)
}

#[test]
fn runtime_blocks_new_priority_and_restores_owned_priority_after_helper_termination(
) -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn surviving_target_keeps_priority_after_both_recovery_owners_terminate() -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::KillBoth)
}

#[test]
fn committed_chain_restores_after_parent_death() -> Result<(), String> {
    exercise("committed", FixtureExit::KillParent)
}

#[test]
fn applied_pending_intent_restores_after_pipe_eof() -> Result<(), String> {
    exercise("pending-applied", FixtureExit::Clean)
}

#[test]
fn applied_pending_intent_restores_after_parent_death() -> Result<(), String> {
    exercise("pending-applied", FixtureExit::KillParent)
}

#[test]
fn unapplied_pending_intent_preserves_older_baseline_after_pipe_eof() -> Result<(), String> {
    exercise("pending-unapplied", FixtureExit::Clean)
}

#[test]
fn unapplied_pending_intent_preserves_older_baseline_after_parent_death() -> Result<(), String> {
    exercise("pending-unapplied", FixtureExit::KillParent)
}

#[test]
fn cleared_cpu_set_restores_its_exact_baseline_after_parent_death() -> Result<(), String> {
    exercise(CPU_SETS_PENDING_APPLIED, FixtureExit::KillParent)
}

#[test]
fn owned_cpu_sets_restore_after_either_recovery_owner_terminates() -> Result<(), String> {
    exercise(CPU_SETS_RUNTIME_EXIT, FixtureExit::KillParent)?;
    exercise(CPU_SETS_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn owned_processor_affinity_restores_after_either_recovery_owner_terminates() -> Result<(), String>
{
    exercise(AFFINITY_RUNTIME_EXIT, FixtureExit::KillParent)?;
    exercise(AFFINITY_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn smoke_mode_rejects_non_unicode_arguments_without_panicking() -> Result<(), String> {
    let invalid = OsString::from_wide(&[0xd800]);
    let mut child = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_winderust"))
            .args(["--recovery-smoke-parent", "committed"])
            .arg(invalid)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("Could not start fixture: {error}"))?,
    );
    assert_eq!(wait_child(&mut child.0)?.code(), Some(2));
    Ok(())
}

fn exercise(scenario: &str, exit: FixtureExit) -> Result<(), String> {
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    let path = Path::new(&system_root).join("System32").join("ping.exe");
    let mut target = OwnedChild(
        Command::new(&path)
            .args(["-n", "45", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
            .spawn()
            .map_err(|error| format!("Could not start disposable target: {error}"))?,
    );
    let identity = Identity {
        id: target.0.id(),
        creation_time: creation_time(target.0.as_raw_handle().cast())?,
        executable_path: process_path(target.0.as_raw_handle().cast())?,
    };
    let observed_priority = priority(&target.0)?;
    if observed_priority != NORMAL_PRIORITY_CLASS {
        return Err(format!(
            "Disposable target for {scenario} (PID {}) had priority class {observed_priority:#x} \
             at the initial check, expected Normal ({NORMAL_PRIORITY_CLASS:#x}).",
            identity.id
        ));
    }
    let original_affinity = (scenario == AFFINITY_RUNTIME_EXIT)
        .then(|| affinity(&target.0))
        .transpose()?;
    let original_cpu_set = (scenario == CPU_SETS_RUNTIME_EXIT)
        .then(|| default_cpu_set(&target.0))
        .transpose()?;
    let identity_json = serde_json::to_string(&identity).map_err(|error| error.to_string())?;
    let mut parent = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_winderust"))
            .args(["--recovery-smoke-parent", scenario, &identity_json])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("Could not start fixture parent: {error}"))?,
    );
    let messages = read_fixture_messages(
        parent
            .0
            .stdout
            .take()
            .ok_or_else(|| "Fixture stdout is unavailable.".to_owned())?,
    );
    let cpu_set_baseline = if scenario == CPU_SETS_PENDING_APPLIED {
        let FixtureState::CpuSetSetup { id } = next_state(&messages)? else {
            return Err("Expected a CPU Set ID before starting the helper.".to_owned());
        };
        seed_default_cpu_set(&target.0, id)?;
        parent
            .0
            .stdin
            .as_mut()
            .ok_or_else(|| "Fixture stdin is unavailable.".to_owned())?
            .write_all(b"S")
            .map_err(|error| format!("Could not acknowledge the CPU Set baseline: {error}"))?;
        Some(id)
    } else {
        None
    };
    let spawned = next_state(&messages)?;
    if matches!(spawned, FixtureState::Unsupported)
        && (original_affinity.is_some() || original_cpu_set.is_some())
        && wait_child(&mut parent.0)?.success()
    {
        println!("This machine cannot exercise {scenario}.");
        return Ok(());
    }
    let FixtureState::Spawned { helper } = spawned else {
        return Err("Expected helper identity before readiness.".to_owned());
    };
    let helper = HelperGuard::open(&helper)?;
    let FixtureState::Ready {
        target: reported_target,
        priority: reported_priority,
        rejected,
    } = next_state(&messages)?
    else {
        return Err("Expected readiness after helper identity.".to_owned());
    };
    let expected = match scenario {
        "pending-unapplied" => BELOW_NORMAL_PRIORITY_CLASS,
        CPU_SETS_PENDING_APPLIED | CPU_SETS_RUNTIME_EXIT | AFFINITY_RUNTIME_EXIT => {
            NORMAL_PRIORITY_CLASS
        }
        _ => IDLE_PRIORITY_CLASS,
    };
    let expected_rejections = if cpu_set_baseline.is_some() { 9 } else { 6 };
    if reported_target != identity.id
        || reported_priority != expected
        || rejected != expected_rejections
        || priority(&target.0)? != expected
    {
        return Err(
            "Fixture readiness did not establish acknowledged transitions and scope rejection."
                .to_owned(),
        );
    }
    if cpu_set_baseline.is_some() && default_cpu_set(&target.0)?.is_some() {
        return Err("The target CPU Set was not cleared before parent termination.".to_owned());
    }
    if let Some(original) = original_affinity {
        if affinity(&target.0)? == original {
            return Err(
                "The target reached readiness without applying Processor Affinity.".to_owned(),
            );
        }
    }
    if let Some(original) = original_cpu_set {
        if default_cpu_set(&target.0)? == original {
            return Err("The target reached readiness without applying CPU Sets.".to_owned());
        }
    }
    let kill_helper = matches!(exit, FixtureExit::KillHelper | FixtureExit::KillBoth);
    let kill_parent = matches!(exit, FixtureExit::KillParent | FixtureExit::KillBoth);
    if kill_helper {
        helper.terminate()?;
    }
    if kill_parent {
        parent
            .0
            .kill()
            .map_err(|error| format!("Could not terminate the fixture parent: {error}"))?;
    } else {
        drop(parent.0.stdin.take());
    }
    if exit == FixtureExit::KillHelper
        && !matches!(next_state(&messages)?, FixtureState::AcquisitionBlocked)
    {
        return Err("Fixture did not verify new acquisition was blocked.".to_owned());
    }
    let status = wait_child(&mut parent.0)?;
    if kill_parent && status.success() {
        return Err("Terminated fixture parent reported a successful exit.".to_owned());
    }
    if exit == FixtureExit::KillHelper && status.code() != Some(2) {
        return Err(format!("Fixture did not report helper failure: {status}."));
    }
    if exit == FixtureExit::Clean && !status.success() {
        return Err(format!("Fixture parent failed during clean EOF: {status}."));
    }
    if !kill_helper {
        let code = helper.exit_code()?;
        if code != 0 {
            return Err(format!("Smoke helper exited with code {code}."));
        }
    }
    if target
        .0
        .try_wait()
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("Disposable target exited before restoration could be established.".to_owned());
    }
    let expected_priority = if exit == FixtureExit::KillBoth {
        expected
    } else {
        NORMAL_PRIORITY_CLASS
    };
    let actual = priority(&target.0)?;
    if actual != expected_priority {
        return Err(format!(
            "Disposable target has priority {actual}, expected {expected_priority}."
        ));
    }
    if let Some(expected) = cpu_set_baseline {
        let restored = default_cpu_set(&target.0)?;
        if restored != Some(expected) {
            return Err(format!(
                "Helper exited with CPU Set {restored:?}. Expected original CPU Set {expected}."
            ));
        }
        println!("Restored default CPU Set {expected} after fixture parent termination.");
    }
    if let Some(expected) = original_affinity {
        let actual = affinity(&target.0)?;
        if actual != expected {
            return Err(format!(
                "Processor Affinity is {actual:#x}, expected {expected:#x}."
            ));
        }
        println!("Restored Processor Affinity baseline {expected:#x} in {scenario}.");
    }
    if let Some(expected) = original_cpu_set {
        let actual = default_cpu_set(&target.0)?;
        if actual != expected {
            return Err(format!(
                "Default CPU Set is {actual:?}, expected {expected:?}."
            ));
        }
        println!("Restored default CPU Set baseline {expected:?} in {scenario}.");
    }
    Ok(())
}

fn read_fixture_messages(stdout: std::process::ChildStdout) -> Receiver<Result<String, String>> {
    let (sender, receiver) = mpsc::sync_channel(2);
    // This reader owns only stdout. Keep state waits bounded instead of joining a
    // stalled pipe; the owned-parent cleanup closes its writer on every exit path.
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            let result = match input.by_ref().take(16 * 1024).read_line(&mut line) {
                Ok(0) => return,
                Ok(_) if line.ends_with('\n') => Ok(line),
                Ok(_) => Err(
                    "Fixture output exceeded its bounded line length or ended mid-line.".to_owned(),
                ),
                Err(error) => Err(format!("Could not read fixture output: {error}")),
            };
            let failed = result.is_err();
            if sender.send(result).is_err() || failed {
                return;
            }
        }
    });
    receiver
}

fn next_state(messages: &Receiver<Result<String, String>>) -> Result<FixtureState, String> {
    let line = messages
        .recv_timeout(TIMEOUT)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                format!("Fixture did not report the next state within {TIMEOUT:?}.")
            }
            mpsc::RecvTimeoutError::Disconnected => {
                "Fixture output closed before reporting the next state.".to_owned()
            }
        })??;
    serde_json::from_str(&line).map_err(|error| format!("Invalid fixture state: {error}: {line}"))
}

#[test]
fn fixture_state_reports_closed_output() {
    let (sender, messages) = mpsc::channel();
    drop(sender);
    assert_eq!(
        next_state(&messages).unwrap_err(),
        "Fixture output closed before reporting the next state."
    );
}

fn wait_child(child: &mut Child) -> Result<ExitStatus, String> {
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

fn priority(child: &Child) -> Result<u32, String> {
    // SAFETY: Child owns this exact live process handle with query access.
    let value = unsafe { GetPriorityClass(child.as_raw_handle().cast()) };
    if value == 0 {
        Err(format!(
            "Could not query target priority: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(value)
    }
}

fn affinity(child: &Child) -> Result<usize, String> {
    let mut process_mask = 0;
    let mut system_mask = 0;
    // SAFETY: Child owns the exact fixture process with query access. Both output masks are writable.
    let ok = unsafe {
        GetProcessAffinityMask(
            child.as_raw_handle().cast(),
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

fn default_cpu_set(child: &Child) -> Result<Option<u32>, String> {
    let mut id = 0;
    let mut count = 0;
    // SAFETY: Child owns the process handle with query access. Both outputs are writable.
    let ok =
        unsafe { GetProcessDefaultCpuSets(child.as_raw_handle().cast(), &mut id, 1, &mut count) };
    if ok == 0 {
        return Err(format!(
            "Could not query the fixture's single default CPU Set: {}",
            std::io::Error::last_os_error()
        ));
    }
    match count {
        0 => Ok(None),
        1 => Ok(Some(id)),
        _ => Err(format!(
            "The fixture returned an unexpected CPU Set count {count}."
        )),
    }
}

fn seed_default_cpu_set(child: &Child, id: u32) -> Result<(), String> {
    // SAFETY: Child owns the exact fixture process handle with set access. The ID is initialized.
    if unsafe { SetProcessDefaultCpuSets(child.as_raw_handle().cast(), &id, 1) } == 0 {
        return Err(format!(
            "Could not set the fixture's default CPU Set {id}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if default_cpu_set(child)? != Some(id) {
        return Err(format!("Windows did not report the fixture CPU Set {id}."));
    }
    Ok(())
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
