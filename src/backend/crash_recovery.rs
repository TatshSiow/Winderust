use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    io::{BufRead, BufReader, Write},
    os::windows::ffi::OsStrExt,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard, OnceLock,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use windows_sys::{
    Wdk::Graphics::Direct3D::{
        D3DKMTGetProcessSchedulingPriorityClass, D3DKMTSetProcessSchedulingPriorityClass,
        D3DKMT_SCHEDULINGPRIORITYCLASS,
    },
    Win32::{
        Foundation::{
            ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, STILL_ACTIVE,
        },
        System::{
            JobObjects::{OpenJobObjectW, SetInformationJobObject},
            SystemServices::JOB_OBJECT_SET_ATTRIBUTES,
            Threading::{
                GetExitCodeProcess, GetExitCodeThread, GetPriorityClass, GetProcessAffinityMask,
                GetProcessDefaultCpuSets, GetProcessId, GetProcessInformation,
                GetProcessPriorityBoost, GetProcessTimes, GetThreadId, GetThreadPriority,
                GetThreadTimes, OpenProcess, OpenThread, ProcessMemoryPriority,
                ProcessPowerThrottling, SetPriorityClass, SetProcessAffinityMask,
                SetProcessDefaultCpuSets, SetProcessInformation, SetProcessPriorityBoost,
                SetThreadPriority, MEMORY_PRIORITY_INFORMATION,
                PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_STATE,
                PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SET_INFORMATION, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
            },
        },
    },
};

use crate::{
    action_log::MUTATION_RECOVERY_BLOCKED,
    config::ExecutableIdentity,
    platform::windows::{
        executable_identity::WindowsIdentity,
        process::{exit_confirmed, image_path_from_handle},
        suspension::{JobObjectFreezeInformation, JOB_OBJECT_FREEZE_INFORMATION_CLASS},
        thread_suspension::{self, CapturedThread, ThreadSuspensionError},
    },
    power::powercfg::{active_plan, delete_stale_inactive_adaptive_plans, set_active},
    win_util::{last_error, NamedMutexGuard, WinHandle},
};

mod journal;
mod transport;
use journal::{
    append_pending_intents, unwind_power_plan_guid, unwind_process_value, unwind_thread_priority,
    CommittedJournal, RecoveryKey,
};
use transport::RecoveryTransport;

const WATCHDOG_ARGUMENT: &str = "--winderust-recovery-watchdog";
const WATCHDOG_HANDOFF_MUTEX: &str = r"Local\Winderust.RecoveryHandoff";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROCESS_IO_PRIORITY: u32 = 33;
const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;

static RUNTIME: Mutex<Option<RecoveryRuntime>> = Mutex::new(None);
static RECOVERY_COMMANDS_BLOCKED: AtomicBool = AtomicBool::new(false);

mod watchdog_pid {
    use std::sync::atomic::{AtomicU32, Ordering};

    // Readers may already hold a recovery intent's RUNTIME mutex.
    pub(super) static WATCHDOG_PROCESS_ID: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn is_watchdog_process(process_id: u32) -> bool {
        process_id != 0 && process_id == WATCHDOG_PROCESS_ID.load(Ordering::Relaxed)
    }
}

pub(crate) use watchdog_pid::is_watchdog_process;
use watchdog_pid::WATCHDOG_PROCESS_ID;

static STARTUP_ERROR: OnceLock<String> = OnceLock::new();

#[cfg(feature = "recovery-smoke")]
pub(crate) mod smoke;

/// Read-only notifications. Host owns logging and supplies a sink before any pipe starts.
pub(crate) enum RecoveryDiagnostic<'a> {
    StartupFailed(&'a str),
    Unresolved(&'a str),
    Rejected(&'a str),
    Uncertain(&'a str),
    LateResult(&'static str),
}

type Report = fn(RecoveryDiagnostic<'_>);

#[derive(Debug)]
struct RecoveryRuntime {
    child: Child,
    transport: RecoveryTransport,
    next_intent_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum RecoveryCommand {
    Begin {
        id: u64,
        entry: RecoveryEntry,
    },
    Commit {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    ForgetProcess {
        process_id: u32,
        creation_time: u64,
        value: ProcessValue,
    },
    ForgetThreadPriority {
        process_id: u32,
        process_creation_time: u64,
        thread_id: u32,
        thread_creation_time: u64,
    },
    ForgetThreadSuspension {
        process_id: u32,
        process_creation_time: u64,
        thread_id: u32,
        thread_creation_time: u64,
    },
    ForgetPowerPlan,
    ForgetJob {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProcessIdentity {
    id: u32,
    creation_time: u64,
    executable_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "property", content = "value", rename_all = "snake_case")]
pub(crate) enum ProcessValue {
    PriorityClass(u32),
    PowerThrottling {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    },
    Affinity(u64),
    CpuSets(Vec<u32>),
    DynamicPriorityBoostDisabled(bool),
    IoPriority(u32),
    GpuPriority(u32),
    MemoryPriority(u32),
}

impl ProcessValue {
    pub(crate) fn power_throttling(state: PROCESS_POWER_THROTTLING_STATE) -> Self {
        Self::PowerThrottling {
            version: state.Version,
            control_mask: state.ControlMask,
            state_mask: state.StateMask,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
enum RecoveryEntry {
    Process {
        identity: ProcessIdentity,
        original: ProcessValue,
        expected: ProcessValue,
    },
    ThreadPriority {
        process: ProcessIdentity,
        thread_id: u32,
        thread_creation_time: u64,
        original: i32,
        expected: i32,
    },
    ThreadSuspension {
        process: ProcessIdentity,
        thread_id: u32,
        thread_creation_time: u64,
        original_suspend_count: u16,
        expected_suspend_count: u16,
    },
    PowerPlan {
        original_guid: String,
        expected_guid: String,
    },
    SuspendedJob {
        name: String,
        process: ProcessIdentity,
    },
}

#[must_use = "dropping a recovery intent cancels it; commit it after the mutation succeeds"]
pub(crate) struct RecoveryIntent {
    runtime: Option<MutexGuard<'static, Option<RecoveryRuntime>>>,
    id: u64,
    entry: Option<RecoveryEntry>,
}

pub(crate) struct DeferredRecoveryIntent {
    // The watchdog already holds the acknowledged Begin, including its original value.
    id: Option<u64>,
}

impl DeferredRecoveryIntent {
    pub(crate) fn resolve(&mut self, applied: bool) -> Result<(), String> {
        if self.id.is_none() {
            return Ok(());
        }
        let mut runtime = RUNTIME
            .lock()
            .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
        let runtime = runtime.as_mut().ok_or_else(|| {
            "Crash recovery stopped before deferred mutation resolution.".to_owned()
        })?;
        self.resolve_with_runtime(runtime, applied)
    }

    fn resolve_with_runtime(
        &mut self,
        runtime: &mut RecoveryRuntime,
        applied: bool,
    ) -> Result<(), String> {
        let Some(id) = self.id else {
            return Ok(());
        };
        let command = if applied {
            RecoveryCommand::Commit { id }
        } else {
            RecoveryCommand::Cancel { id }
        };
        runtime.transport.send(command)?;
        self.id = None;
        Ok(())
    }
}

impl RecoveryIntent {
    fn noop() -> Self {
        Self {
            runtime: None,
            id: 0,
            entry: None,
        }
    }

    pub(crate) fn commit(mut self) -> Result<(), String> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Ok(());
        };
        self.entry
            .take()
            .ok_or_else(|| "Recovery intent was already completed.".to_owned())?;
        let runtime = runtime
            .as_mut()
            .ok_or_else(|| "Crash recovery stopped before mutation commit.".to_owned())?;
        commit_recovery_entry(runtime, self.id)
    }

    pub(crate) fn defer(mut self) -> DeferredRecoveryIntent {
        let pending = DeferredRecoveryIntent {
            id: self.entry.take().map(|_| self.id),
        };
        // Keep the acknowledged Begin pending in the helper without holding the
        // global mutex while the controller waits for a conclusive observation.
        drop(self.runtime.take());
        pending
    }

    pub(crate) fn retain_pending(mut self, reason: &str) -> Result<(), String> {
        // Disable Drop's Cancel even when internal state is unexpectedly missing.
        let entry = self.entry.take();
        let Some(runtime) = self.runtime.as_mut() else {
            return if entry.is_none() {
                Ok(())
            } else {
                Err("Recovery intent lost its runtime before pending retention.".to_owned())
            };
        };
        let runtime = runtime
            .as_mut()
            .ok_or_else(|| "Crash recovery stopped before pending retention.".to_owned())?;
        let Some(entry) = entry else {
            let error = "Recovery intent was already completed before pending retention.";
            runtime.transport.block(|| error.to_owned());
            return Err(error.to_owned());
        };
        let report = runtime.transport.report;
        retain_pending_recovery(runtime, self.id, &entry, reason, |message| {
            report(RecoveryDiagnostic::Unresolved(&message));
        });
        Ok(())
    }

    pub(crate) fn relinquish_process(mut self) -> Result<(), String> {
        let Some(entry) = self.entry.take() else {
            return if self.runtime.is_none() {
                Ok(())
            } else {
                Err("Recovery intent was already completed.".to_owned())
            };
        };
        let RecoveryEntry::Process {
            identity, expected, ..
        } = entry
        else {
            return Err("Expected a process-property recovery intent.".to_owned());
        };
        let runtime = self
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.as_mut())
            .ok_or_else(|| "Crash recovery stopped before relinquishment.".to_owned())?;
        forget_process_change_in(runtime, identity.id, identity.creation_time, expected)
    }

    pub(crate) fn commit_or_defer(mut self) -> Result<(), (String, DeferredRecoveryIntent)> {
        let result = self.commit_acknowledged();
        result.map_err(|error| (error, self.defer()))
    }

    fn commit_acknowledged(&mut self) -> Result<(), String> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Ok(());
        };
        self.entry
            .as_ref()
            .ok_or_else(|| "Recovery intent was already completed.".to_owned())?;
        let runtime = runtime
            .as_mut()
            .ok_or_else(|| "Crash recovery stopped before mutation commit.".to_owned())?;
        runtime
            .transport
            .send(RecoveryCommand::Commit { id: self.id })?;
        self.entry = None;
        Ok(())
    }
}

fn commit_recovery_entry(runtime: &mut RecoveryRuntime, id: u64) -> Result<(), String> {
    if let Err(error) = runtime.transport.send(RecoveryCommand::Commit { id }) {
        // The applied transition must stay recoverable whether Commit reached the
        // helper or left its exact Begin pending. Generic callers do not retain
        // that ID, so even an explicit rejection must prevent later mutations.
        let error = runtime.transport.block(|| {
            format!("{error} Recovery commit is unconfirmed; further recovery commands are blocked and outstanding recovery ownership is retained.")
        });
        return Err(error.clone());
    }
    Ok(())
}

fn retain_pending_recovery(
    runtime: &mut RecoveryRuntime,
    id: u64,
    entry: &RecoveryEntry,
    reason: &str,
    report: impl FnOnce(String),
) {
    runtime.transport.block(|| {
        // Keep the first failure even if later blocked requests fill the Action Log.
        // Do not serialize the journal entry, which includes executable paths.
        report(format!(
            "Intent {id}, {}. {reason}",
            entry.diagnostic_target()
        ));
        MUTATION_RECOVERY_BLOCKED.to_owned()
    });
}

impl Drop for RecoveryIntent {
    fn drop(&mut self) {
        if self.entry.is_some() {
            if let Some(runtime) = self.runtime.as_mut().and_then(|runtime| runtime.as_mut()) {
                let _ = runtime
                    .transport
                    .send(RecoveryCommand::Cancel { id: self.id });
            }
        }
    }
}

impl RecoveryEntry {
    fn diagnostic_target(&self) -> String {
        match self {
            Self::Process {
                identity, expected, ..
            } => {
                let property = match expected {
                    ProcessValue::PriorityClass(_) => "Process Priority",
                    ProcessValue::PowerThrottling { .. } => "Efficiency Mode",
                    ProcessValue::Affinity(_) => "Processor Affinity (Hard)",
                    ProcessValue::CpuSets(_) => "CPU Sets (Soft)",
                    ProcessValue::DynamicPriorityBoostDisabled(_) => "Dynamic Priority Boost",
                    ProcessValue::IoPriority(_) => "I/O Priority",
                    ProcessValue::GpuPriority(_) => "GPU Priority",
                    ProcessValue::MemoryPriority(_) => "Memory Priority",
                };
                format!("{property}, PID {}", identity.id)
            }
            Self::ThreadPriority {
                process, thread_id, ..
            } => {
                format!("Thread Priority, PID {}, TID {thread_id}", process.id)
            }
            Self::ThreadSuspension {
                process, thread_id, ..
            } => {
                format!("Thread suspension, PID {}, TID {thread_id}", process.id)
            }
            Self::SuspendedJob { process, .. } => format!("Suspended job, PID {}", process.id),
            Self::PowerPlan { .. } => "Power Plan Control".to_owned(),
        }
    }

    fn job_name_and_access(&self) -> Option<(&str, u32)> {
        match self {
            Self::SuspendedJob { name, .. } => Some((name, JOB_OBJECT_SET_ATTRIBUTES)),
            _ => None,
        }
    }
}

pub(crate) fn with_watchdog_handoff<T>(work: impl FnOnce() -> T) -> std::io::Result<T> {
    with_named_watchdog_handoff(WATCHDOG_HANDOFF_MUTEX, 5_000, work)
}

fn with_named_watchdog_handoff<T>(
    name: &str,
    wait_ms: u32,
    work: impl FnOnce() -> T,
) -> std::io::Result<T> {
    let _handoff = NamedMutexGuard::acquire(name, wait_ms)?.ok_or(std::io::ErrorKind::TimedOut)?;
    Ok(work())
}

pub(crate) fn run_watchdog_if_requested(
    open_diagnostics: impl FnOnce() -> Report,
) -> Option<Result<(), String>> {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|argument| argument != WATCHDOG_ARGUMENT)
    {
        return None;
    }
    let report = open_diagnostics();
    // Take ownership before acknowledging any mutation, and hold it through recovery.
    Some(
        match with_watchdog_handoff(|| {
            run_watchdog_loop(
                BufReader::new(std::io::stdin()),
                std::io::stdout(),
                report,
                |_| Ok(()),
                |_| delete_stale_inactive_adaptive_plans(),
            )
        }) {
            Ok(outcome) => outcome,
            Err(error) => Err(format!("Could not acquire the recovery handoff: {error}")),
        },
    )
}

fn run_watchdog_loop(
    mut input: impl BufRead,
    mut output: impl Write,
    mut report: impl FnMut(RecoveryDiagnostic<'_>),
    mut authorize: impl FnMut(&RecoveryCommand) -> Result<(), String>,
    mut cleanup: impl FnMut(bool) -> Result<(), String>,
) -> Result<(), String> {
    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();
    let mut line = String::new();
    loop {
        line.clear();
        let read = input.read_line(&mut line);
        if matches!(read, Ok(0)) {
            break;
        }
        let result = read
            .map_err(|error| format!("Failed to read recovery command: {error}"))
            .and_then(|_| {
                serde_json::from_str::<RecoveryCommand>(&line)
                    .map_err(|error| format!("Invalid recovery command: {error}"))
            })
            .and_then(|command| {
                authorize(&command)?;
                apply_watchdog_command(command, &mut entries, &mut pending, &mut jobs)
            });
        let sent = match result {
            Ok(()) => output.write_all(b"ok\n"),
            Err(error) => {
                report(RecoveryDiagnostic::Rejected(&error));
                writeln!(output, "error:{error}")
            }
        };
        if sent.and_then(|()| output.flush()).is_err() {
            break;
        }
    }
    let mut entries = entries.into_entries();
    let committed_len = append_pending_intents(&mut entries, pending);
    recover_with_retry_using(
        |replay| {
            recover_journal_keys(&entries, replay, |entry, key| {
                recover_entry(entry, key, &entries, committed_len, &jobs)
            })
        },
        || cleanup(!entries.is_empty()),
    )
}

fn apply_watchdog_command(
    command: RecoveryCommand,
    entries: &mut CommittedJournal,
    pending: &mut Vec<(u64, RecoveryEntry)>,
    jobs: &mut HashMap<String, WinHandle>,
) -> Result<(), String> {
    apply_watchdog_command_with_open_job(command, entries, pending, jobs, open_job)
}

fn apply_watchdog_command_with_open_job(
    command: RecoveryCommand,
    entries: &mut CommittedJournal,
    pending: &mut Vec<(u64, RecoveryEntry)>,
    jobs: &mut HashMap<String, WinHandle>,
    open_retained_job: impl FnOnce(&str, u32) -> Result<WinHandle, String>,
) -> Result<(), String> {
    match command {
        RecoveryCommand::Begin { id, entry } => {
            if let Some((name, desired_access)) = entry.job_name_and_access() {
                if !jobs.contains_key(name) {
                    jobs.insert(name.to_owned(), open_retained_job(name, desired_access)?);
                }
            }
            pending.push((id, entry));
        }
        RecoveryCommand::Commit { id } => {
            if let Some(index) = pending.iter().position(|(candidate, _)| *candidate == id) {
                let (_, entry) = pending.remove(index);
                entries.commit(entry);
            }
        }
        RecoveryCommand::Cancel { id } => {
            if let Some(index) = pending.iter().position(|(candidate, _)| *candidate == id) {
                let (_, entry) = pending.remove(index);
                if let Some((name, _)) = entry.job_name_and_access() {
                    let key = RecoveryKey::SuspendedJob(name);
                    if !entries.contains(key)
                        && !pending.iter().any(|(_, entry)| entry.key() == key)
                    {
                        jobs.remove(name);
                    }
                }
            }
        }
        RecoveryCommand::ForgetProcess {
            process_id,
            creation_time,
            value,
        } => {
            let key = RecoveryKey::Process {
                process_id,
                creation_time,
                property: std::mem::discriminant(&value),
            };
            entries.forget(key);
            pending.retain(|(_, entry)| entry.key() != key);
        }
        RecoveryCommand::ForgetThreadPriority {
            process_id,
            process_creation_time,
            thread_id,
            thread_creation_time,
        } => {
            let key = RecoveryKey::ThreadPriority {
                process_id,
                process_creation_time,
                thread_id,
                thread_creation_time,
            };
            entries.forget(key);
            pending.retain(|(_, entry)| entry.key() != key);
        }
        RecoveryCommand::ForgetThreadSuspension {
            process_id,
            process_creation_time,
            thread_id,
            thread_creation_time,
        } => {
            let key = RecoveryKey::ThreadSuspension {
                process_id,
                process_creation_time,
                thread_id,
                thread_creation_time,
            };
            entries.forget(key);
            pending.retain(|(_, entry)| entry.key() != key);
        }
        RecoveryCommand::ForgetPowerPlan => {
            entries.forget(RecoveryKey::PowerPlan);
            pending.retain(|(_, entry)| !matches!(entry, RecoveryEntry::PowerPlan { .. }));
        }
        RecoveryCommand::ForgetJob { name } => {
            let key = RecoveryKey::SuspendedJob(&name);
            entries.forget(key);
            pending.retain(|(_, entry)| entry.key() != key);
            jobs.remove(&name);
        }
    }
    Ok(())
}

fn recover_with_retry_using<'a>(
    mut recover: impl FnMut(&mut JournalReplay<'a>) -> Result<(), String>,
    mut cleanup: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let mut replay = JournalReplay::default();
    let mut cleanup_pending = true;
    let mut last_error = None;
    for attempt in 0..3 {
        let recovery_result = recover(&mut replay);
        // An unresolved plan chain can still reference a temporary scheme.
        let cleanup_result = if cleanup_pending && !replay.power_plan_unresolved {
            let result = cleanup();
            cleanup_pending = result.is_err();
            result
        } else {
            Ok(())
        };
        match (recovery_result, cleanup_result) {
            (Ok(()), Ok(())) => return Ok(()),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => last_error = Some(error),
            (Err(recovery), Err(cleanup)) => {
                last_error = Some(format!(
                    "{recovery} Adaptive plan cleanup failed: {cleanup}"
                ));
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    Err(last_error.unwrap_or_else(|| "Unknown recovery failure.".to_owned()))
}

pub(crate) struct RecoveryClient {
    completion: Completion,
}

enum Completion {
    Pending,
    #[cfg(test)]
    Simulated(Box<dyn FnOnce() -> Result<(), String> + Send>),
    Interrupted,
    Finished(Result<(), String>),
}

impl RecoveryClient {
    #[cfg(test)]
    pub(crate) fn with_test_wait(
        wait: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> Self {
        Self {
            completion: Completion::Simulated(Box::new(wait)),
        }
    }

    pub(crate) fn start(report: Report) -> Self {
        let completion = match initialize_inner(report) {
            Ok(()) => Completion::Pending,
            Err(error) => {
                let message = format!("Crash recovery protection is unavailable: {error}");
                report(RecoveryDiagnostic::StartupFailed(&message));
                let _ = STARTUP_ERROR.set(message);
                Completion::Finished(Ok(()))
            }
        };
        Self { completion }
    }

    pub(crate) fn finish(&mut self) -> Result<(), String> {
        // The exit worker and Host fallback share the client mutex. Once the
        // helper is detached, a second caller cannot infer success from an empty slot.
        let outcome = match std::mem::replace(&mut self.completion, Completion::Interrupted) {
            Completion::Pending => {
                let runtime = RUNTIME
                    .lock()
                    .map_err(|_| "Crash recovery state is poisoned.".to_owned())
                    .map(|mut slot| slot.take());
                runtime
                    .and_then(|helper| {
                        helper.ok_or_else(|| {
                            "Crash recovery helper is missing. Recovery is unconfirmed.".to_owned()
                        })
                    })
                    .and_then(finish_recovery_runtime)
            }
            #[cfg(test)]
            Completion::Simulated(wait) => wait(),
            Completion::Interrupted => {
                Err("Crash recovery shutdown was interrupted; recovery is unconfirmed.".to_owned())
            }
            Completion::Finished(result) => result,
        };
        self.completion = Completion::Finished(outcome.clone());
        outcome
    }
}

fn finish_recovery_runtime(mut runtime: RecoveryRuntime) -> Result<(), String> {
    drop(runtime.transport);
    wait_for_watchdog(&mut runtime.child, Duration::from_secs(5))
}

fn wait_for_watchdog(child: &mut Child, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("Failed to wait for crash recovery helper: {error}"))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            return Err("Crash recovery helper shutdown timed out; recovery is unconfirmed. The helper has been left running with its recovery journal.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(format!(
            "Crash recovery helper exited unexpectedly with status code {}.",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

impl Drop for RecoveryClient {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn initialize_inner(report: Report) -> Result<(), String> {
    let (child, stdin, stdout) = spawn_watchdog()?;
    let watchdog_id = child.id();
    let mut runtime = RecoveryRuntime {
        child,
        transport: RecoveryTransport::start(stdin, stdout, Duration::from_secs(2), report)?,
        next_intent_id: 1,
    };
    let mut current = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    RECOVERY_COMMANDS_BLOCKED.store(false, Ordering::Relaxed);
    runtime.transport.blocked = Some(&RECOVERY_COMMANDS_BLOCKED);
    current.replace(runtime);
    WATCHDOG_PROCESS_ID.store(watchdog_id, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn startup_error() -> Option<String> {
    STARTUP_ERROR.get().cloned()
}

/// Scheduling must not wait on a busy journal. The transport enforces the block.
pub(crate) fn recovery_commands_blocked() -> bool {
    RECOVERY_COMMANDS_BLOCKED.load(Ordering::Relaxed)
}

pub(crate) fn recovery_helper_has_exited() -> bool {
    RUNTIME.lock().is_ok_and(|mut runtime| {
        runtime
            .as_mut()
            .is_some_and(|runtime| matches!(runtime.child.try_wait(), Ok(Some(_))))
    })
}

pub(crate) fn record_process_change(
    handle: HANDLE,
    original: ProcessValue,
    expected: ProcessValue,
) -> Result<RecoveryIntent, String> {
    if std::mem::discriminant(&original) != std::mem::discriminant(&expected) {
        return Err("Recovery values describe different process properties.".to_owned());
    }
    if original == expected {
        return Ok(RecoveryIntent::noop());
    }
    record_entry(RecoveryEntry::Process {
        identity: process_identity(handle)?,
        original,
        expected,
    })
}

pub(crate) fn record_thread_priority_change(
    process_handle: HANDLE,
    thread_handle: HANDLE,
    original: i32,
    expected: i32,
) -> Result<RecoveryIntent, String> {
    if original == expected {
        return Ok(RecoveryIntent::noop());
    }
    record_entry(RecoveryEntry::ThreadPriority {
        process: process_identity(process_handle)?,
        thread_id: thread_id(thread_handle)?,
        thread_creation_time: thread_creation_time(thread_handle)?,
        original,
        expected,
    })
}

pub(crate) fn record_thread_suspension(
    process_handle: HANDLE,
    thread_handle: HANDLE,
    original_suspend_count: u16,
) -> Result<RecoveryIntent, String> {
    let expected_suspend_count = original_suspend_count
        .checked_add(1)
        .ok_or_else(|| "Thread suspend count cannot exceed 65535.".to_owned())?;
    record_entry(RecoveryEntry::ThreadSuspension {
        process: process_identity(process_handle)?,
        thread_id: thread_id(thread_handle)?,
        thread_creation_time: thread_creation_time(thread_handle)?,
        original_suspend_count,
        expected_suspend_count,
    })
}

pub(crate) fn record_power_plan_change(
    original: &str,
    expected: &str,
) -> Result<RecoveryIntent, String> {
    if original.eq_ignore_ascii_case(expected) {
        return Ok(RecoveryIntent::noop());
    }
    record_entry(RecoveryEntry::PowerPlan {
        original_guid: original.to_owned(),
        expected_guid: expected.to_owned(),
    })
}

pub(crate) fn forget_power_plan_changes() -> Result<(), String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    let Some(runtime) = runtime.as_mut() else {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        return Err("The external recovery watchdog is unavailable.".to_owned());
    };
    runtime.transport.send(RecoveryCommand::ForgetPowerPlan)
}

pub(crate) fn suspension_job_name(process_id: u32, creation_time: u64) -> String {
    job_name("Suspend", process_id, creation_time)
}

fn job_name(mechanism: &str, process_id: u32, creation_time: u64) -> String {
    let executable_hash = std::env::current_exe()
        .ok()
        .map(|path| fnv1a64(path.as_os_str().encode_wide()))
        .unwrap_or(0x5f3f_2a4e_13a5_59f0);
    format!("Local\\Winderust.{mechanism}.{executable_hash:016x}.{process_id}.{creation_time}")
}

pub(crate) fn record_suspended_job(
    name: &str,
    process_handle: HANDLE,
) -> Result<RecoveryIntent, String> {
    record_entry(RecoveryEntry::SuspendedJob {
        name: name.to_owned(),
        process: process_identity(process_handle)?,
    })
}

pub(crate) fn forget_suspended_job(name: &str) -> Result<(), String> {
    forget_job(name)
}

fn forget_job(name: &str) -> Result<(), String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    let Some(runtime) = runtime.as_mut() else {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        return Err("The external recovery watchdog is unavailable.".to_owned());
    };
    runtime.transport.send(RecoveryCommand::ForgetJob {
        name: name.to_owned(),
    })
}

pub(crate) fn forget_dynamic_priority_boost_change(
    process_id: u32,
    creation_time: u64,
) -> Result<(), String> {
    forget_process_change(
        process_id,
        creation_time,
        ProcessValue::DynamicPriorityBoostDisabled(false),
    )
}

pub(crate) fn forget_priority_class_change(
    process_id: u32,
    creation_time: u64,
) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::PriorityClass(0))
}

pub(crate) fn forget_power_throttling_change(
    process_id: u32,
    creation_time: u64,
) -> Result<(), String> {
    forget_process_change(
        process_id,
        creation_time,
        ProcessValue::PowerThrottling {
            version: 0,
            control_mask: 0,
            state_mask: 0,
        },
    )
}

pub(crate) fn forget_affinity_change(process_id: u32, creation_time: u64) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::Affinity(0))
}

pub(crate) fn forget_cpu_sets_change(process_id: u32, creation_time: u64) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::CpuSets(Vec::new()))
}

pub(crate) fn forget_io_priority_change(process_id: u32, creation_time: u64) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::IoPriority(0))
}

pub(crate) fn forget_gpu_priority_change(
    process_id: u32,
    creation_time: u64,
) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::GpuPriority(0))
}

pub(crate) fn forget_memory_priority_change(
    process_id: u32,
    creation_time: u64,
) -> Result<(), String> {
    forget_process_change(process_id, creation_time, ProcessValue::MemoryPriority(0))
}

pub(crate) fn forget_thread_priority_change(
    process_id: u32,
    process_creation_time: u64,
    thread_id: u32,
    thread_creation_time: u64,
) -> Result<(), String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    let Some(runtime) = runtime.as_mut() else {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        return Err("The external recovery watchdog is unavailable.".to_owned());
    };
    runtime
        .transport
        .send(RecoveryCommand::ForgetThreadPriority {
            process_id,
            process_creation_time,
            thread_id,
            thread_creation_time,
        })
}

pub(crate) fn forget_thread_suspension(
    process_id: u32,
    process_creation_time: u64,
    thread_id: u32,
    thread_creation_time: u64,
) -> Result<(), String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    let Some(runtime) = runtime.as_mut() else {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        return Err("The external recovery watchdog is unavailable.".to_owned());
    };
    runtime
        .transport
        .send(RecoveryCommand::ForgetThreadSuspension {
            process_id,
            process_creation_time,
            thread_id,
            thread_creation_time,
        })
}

fn forget_process_change(
    process_id: u32,
    creation_time: u64,
    value: ProcessValue,
) -> Result<(), String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    let Some(runtime) = runtime.as_mut() else {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        return Err("The external recovery watchdog is unavailable.".to_owned());
    };
    forget_process_change_in(runtime, process_id, creation_time, value)
}

fn forget_process_change_in(
    runtime: &mut RecoveryRuntime,
    process_id: u32,
    creation_time: u64,
    value: ProcessValue,
) -> Result<(), String> {
    runtime.transport.send(RecoveryCommand::ForgetProcess {
        process_id,
        creation_time,
        value,
    })
}

fn record_entry(entry: RecoveryEntry) -> Result<RecoveryIntent, String> {
    let mut runtime = RUNTIME
        .lock()
        .map_err(|_| "Crash recovery state is poisoned.".to_owned())?;
    if runtime.is_none() {
        #[cfg(test)]
        return Ok(RecoveryIntent::noop());
        #[cfg(not(test))]
        return Err(
            "The external recovery watchdog was not initialized; the change was blocked."
                .to_owned(),
        );
    }
    let state = runtime
        .as_mut()
        .ok_or_else(|| "Crash recovery state disappeared.".to_owned())?;
    let id = state.next_intent_id;
    state.next_intent_id = state.next_intent_id.wrapping_add(1).max(1);
    state.transport.send(RecoveryCommand::Begin {
        id,
        entry: entry.clone(),
    })?;
    Ok(RecoveryIntent {
        runtime: Some(runtime),
        id,
        entry: Some(entry),
    })
}

#[cfg(test)]
fn recover_journal(entries: &[RecoveryEntry]) -> Result<(), String> {
    let jobs = HashMap::new();
    recover_journal_keys(entries, &mut JournalReplay::default(), |entry, key| {
        recover_entry(entry, key, entries, entries.len(), &jobs)
    })
}

#[derive(Default)]
struct JournalReplay<'a> {
    resolved: HashSet<RecoveryKey<'a>>,
    unconfirmed: Vec<String>,
    power_plan_unresolved: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum ReplayError {
    Retryable(String),
    UnconfirmedOwnershipLost(String),
}

impl From<String> for ReplayError {
    fn from(error: String) -> Self {
        Self::Retryable(error)
    }
}

fn recover_journal_keys<'a>(
    entries: &'a [RecoveryEntry],
    replay: &mut JournalReplay<'a>,
    mut recover: impl FnMut(&RecoveryEntry, RecoveryKey<'a>) -> Result<(), ReplayError>,
) -> Result<(), String> {
    let mut failures = Vec::new();
    let mut retry_keys = Vec::new();
    for entry in entries.iter().rev() {
        let key = entry.key();
        if replay.resolved.insert(key) {
            let outcome = recover(entry, key);
            if matches!(entry, RecoveryEntry::PowerPlan { .. }) {
                replay.power_plan_unresolved = outcome.is_err();
            }
            match outcome {
                Ok(()) => {}
                Err(ReplayError::Retryable(error)) => {
                    failures.push(error);
                    retry_keys.push(key);
                }
                Err(ReplayError::UnconfirmedOwnershipLost(error)) => {
                    // Keep this key closed even if the former managed value returns.
                    replay.unconfirmed.push(error);
                }
            }
        }
    }
    // Reopen failed keys after the pass so each attempt still unwinds one chain per key.
    for key in retry_keys {
        replay.resolved.remove(&key);
    }
    failures.extend(replay.unconfirmed.iter().cloned());
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join(" "))
    }
}

fn recover_entry(
    entry: &RecoveryEntry,
    key: RecoveryKey<'_>,
    entries: &[RecoveryEntry],
    committed_len: usize,
    jobs: &HashMap<String, WinHandle>,
) -> Result<(), ReplayError> {
    match entry {
        RecoveryEntry::Process {
            identity, expected, ..
        } => recover_process_key(key, identity, expected, entries, committed_len),
        RecoveryEntry::ThreadPriority {
            process,
            thread_id,
            thread_creation_time,
            ..
        } => recover_thread_key(
            key,
            process,
            *thread_id,
            *thread_creation_time,
            entries,
            committed_len,
        ),
        RecoveryEntry::ThreadSuspension {
            process,
            thread_id,
            thread_creation_time,
            original_suspend_count,
            expected_suspend_count,
        } => recover_thread_suspension(
            process,
            *thread_id,
            *thread_creation_time,
            *original_suspend_count,
            *expected_suspend_count,
        ),
        RecoveryEntry::PowerPlan { .. } => recover_power_plan_key(entries, committed_len),
        RecoveryEntry::SuspendedJob { name, .. } => {
            let handle = jobs.get(name).ok_or_else(|| {
                ReplayError::UnconfirmedOwnershipLost(format!(
                    "The recovery helper has no retained handle for suspended job {name}."
                ))
            })?;
            thaw_job(handle).map_err(ReplayError::Retryable)
        }
    }
}

fn recover_process_key(
    key: RecoveryKey<'_>,
    identity: &ProcessIdentity,
    value_kind: &ProcessValue,
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> Result<(), ReplayError> {
    let Some(process) = open_matching_process(identity)? else {
        return Ok(());
    };
    let result = replay_verified_property(
        format_args!("process {}", identity.id),
        || query_process_value(process.raw(), value_kind),
        |current| unwind_process_value(key, current, entries, committed_len),
        |desired| apply_process_value(process.raw(), desired),
    );
    if matches!(&result, Err(ReplayError::Retryable(_)))
        && exit_confirmed(&process).is_ok_and(|exited| exited)
    {
        return Ok(());
    }
    result
}

fn replay_verified_property<T: PartialEq + std::fmt::Debug>(
    target: std::fmt::Arguments<'_>,
    mut query: impl FnMut() -> Result<T, String>,
    unwind: impl FnOnce(&T) -> T,
    apply: impl FnOnce(&T) -> Result<(), String>,
) -> Result<(), ReplayError> {
    let current = query()?;
    let desired = unwind(&current);
    if desired == current || query()? != current {
        return Ok(());
    }
    apply(&desired)?;
    let actual = query()?;
    if actual == desired {
        return Ok(());
    }
    let error =
        format!("Recovery for {target} expected {desired:?}, but Windows reported {actual:?}.");
    if actual == current {
        Err(ReplayError::Retryable(error))
    } else {
        Err(ReplayError::UnconfirmedOwnershipLost(format!(
            "{error} Recovery stopped for this property."
        )))
    }
}

fn recovery_thread_open_failure(
    thread_id: u32,
    error: u32,
    confirmed_stale: impl FnOnce() -> bool,
) -> Result<(), String> {
    match error {
        ERROR_INVALID_PARAMETER => Ok(()),
        windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED if confirmed_stale() => Ok(()),
        _ => Err(format!(
            "OpenThread({thread_id}) failed with error {error}."
        )),
    }
}

fn recover_thread_key(
    key: RecoveryKey<'_>,
    process: &ProcessIdentity,
    thread_id: u32,
    expected_creation_time: u64,
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> Result<(), ReplayError> {
    let Some(process_handle) =
        open_matching_process_with_access(process, PROCESS_QUERY_LIMITED_INFORMATION)?
    else {
        return Ok(());
    };
    // SAFETY: thread_id came from the recovery journal and no inherited handle is requested.
    let handle = unsafe {
        OpenThread(
            THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
            0,
            thread_id,
        )
    };
    if handle.is_null() {
        return recovery_thread_open_failure(thread_id, last_error(), || {
            crate::platform::windows::thread_priority::denied_thread_is_stale(
                process.id,
                thread_id,
                expected_creation_time,
            )
        })
        .map_err(ReplayError::Retryable);
    }
    let thread = WinHandle::new(handle);
    if thread_creation_time(thread.raw())? != expected_creation_time {
        return Ok(());
    }
    // SAFETY: thread is live and opened with query access.
    let owner =
        unsafe { windows_sys::Win32::System::Threading::GetProcessIdOfThread(thread.raw()) };
    if owner == 0 {
        return Err(ReplayError::Retryable(format!(
            "GetProcessIdOfThread({thread_id}) failed with error {}.",
            last_error()
        )));
    }
    if owner != process.id || process_creation_time(process_handle.raw())? != process.creation_time
    {
        return Ok(());
    }
    let result = replay_verified_property(
        format_args!("thread {thread_id} priority"),
        || {
            // SAFETY: thread owns a query handle revalidated against the recorded instance.
            let current = unsafe { GetThreadPriority(thread.raw()) };
            (current != THREAD_PRIORITY_ERROR_RETURN)
                .then_some(current)
                .ok_or_else(|| {
                    format!(
                        "GetThreadPriority({thread_id}) failed with error {}.",
                        last_error()
                    )
                })
        },
        |current| unwind_thread_priority(key, *current, entries, committed_len),
        |desired| {
            // SAFETY: desired was previously read from this validated thread instance.
            let ok = unsafe { SetThreadPriority(thread.raw(), *desired) };
            (ok != 0).then_some(()).ok_or_else(|| {
                format!(
                    "SetThreadPriority({thread_id}) failed with error {}.",
                    last_error()
                )
            })
        },
    );
    if matches!(&result, Err(ReplayError::Retryable(_))) {
        let mut exit_code = 0;
        // SAFETY: the retained thread handle has query access and exit_code is writable.
        let queried = unsafe { GetExitCodeThread(thread.raw(), &mut exit_code) };
        // A thread may itself return STILL_ACTIVE; treat it as inconclusive.
        if queried != 0 && exit_code != STILL_ACTIVE as u32 {
            return Ok(());
        }
    }
    result
}

fn should_resume_thread_suspension(original: u16, expected: u16, current: u16) -> bool {
    original.checked_add(1) == Some(expected) && current == expected
}

fn recover_thread_suspension(
    process: &ProcessIdentity,
    thread_id: u32,
    thread_creation_time: u64,
    original_suspend_count: u16,
    expected_suspend_count: u16,
) -> Result<(), ReplayError> {
    let Some(process_handle) =
        open_matching_process_with_access(process, PROCESS_QUERY_INFORMATION)?
    else {
        return Ok(());
    };
    let Some(thread) = recoverable_thread_suspension_result(
        thread_suspension::open_exact_thread(
            process.id,
            CapturedThread {
                id: thread_id,
                creation_time: thread_creation_time,
                suspend_count: expected_suspend_count,
            },
        ),
        thread_id,
    )?
    else {
        return Ok(());
    };
    let Some(current_suspend_count) = recoverable_thread_suspension_result(
        thread_suspension::exact_suspend_count(
            process_handle.raw(),
            thread_id,
            thread_creation_time,
        ),
        thread_id,
    )?
    else {
        return Ok(());
    };
    replay_thread_suspend_increment(
        thread_id,
        original_suspend_count,
        expected_suspend_count,
        current_suspend_count,
        || thread_suspension::resume_once(&thread),
    )
}

fn replay_thread_suspend_increment(
    thread_id: u32,
    original: u16,
    expected: u16,
    current: u16,
    resume: impl FnOnce() -> Result<u32, ThreadSuspensionError>,
) -> Result<(), ReplayError> {
    if !should_resume_thread_suspension(original, expected, current) {
        return Ok(());
    }
    let Some(previous) = recoverable_thread_suspension_result(resume(), thread_id)? else {
        return Ok(());
    };
    if previous != u32::from(expected) {
        return Err(ReplayError::UnconfirmedOwnershipLost(format!(
            "Thread suspension recovery for thread {thread_id} expected a previous suspend count of {expected}, but Windows reported {previous}."
        )));
    }
    Ok(())
}

fn recoverable_thread_suspension_result<T>(
    result: Result<T, ThreadSuspensionError>,
    thread_id: u32,
) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(
            ThreadSuspensionError::ProcessExited
            | ThreadSuspensionError::ThreadExited { .. }
            | ThreadSuspensionError::IdentityChanged { .. }
            | ThreadSuspensionError::SuspendCountConflict { .. },
        ) => Ok(None),
        Err(error) => Err(format!(
            "Thread suspension recovery for thread {thread_id} failed: {error:?}."
        )),
    }
}

fn recover_power_plan_key(
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> Result<(), ReplayError> {
    recover_power_plan_key_with(
        entries,
        committed_len,
        || active_plan().map(|plan| plan.guid),
        set_active,
    )
}

fn recover_power_plan_key_with(
    entries: &[RecoveryEntry],
    committed_len: usize,
    mut active_guid: impl FnMut() -> Result<String, String>,
    mut activate: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), ReplayError> {
    let current = active_guid()?;
    let desired = unwind_power_plan_guid(&current, entries, committed_len);
    if desired.eq_ignore_ascii_case(&current) || !active_guid()?.eq_ignore_ascii_case(&current) {
        return Ok(());
    }
    activate(&desired)?;
    let actual = active_guid()?;
    if actual.eq_ignore_ascii_case(&desired) {
        return Ok(());
    }
    let error = format!("Power-plan recovery expected {desired}, but Windows reported {actual}.");
    if actual.eq_ignore_ascii_case(&current) {
        Err(ReplayError::Retryable(error))
    } else {
        Err(ReplayError::UnconfirmedOwnershipLost(format!(
            "{error} Recovery stopped for the active power plan."
        )))
    }
}

fn query_process_value(handle: HANDLE, kind: &ProcessValue) -> Result<ProcessValue, String> {
    match kind {
        ProcessValue::PriorityClass(_) => {
            // SAFETY: handle is live and opened with query access.
            let value = unsafe { GetPriorityClass(handle) };
            (value != 0)
                .then_some(ProcessValue::PriorityClass(value))
                .ok_or_else(|| format!("GetPriorityClass failed with error {}.", last_error()))
        }
        ProcessValue::PowerThrottling { .. } => {
            let mut state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ..Default::default()
            };
            // SAFETY: state is writable for exactly the supplied structure size.
            let ok = unsafe {
                GetProcessInformation(
                    handle,
                    ProcessPowerThrottling,
                    (&mut state as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
            };
            (ok != 0)
                .then_some(ProcessValue::power_throttling(state))
                .ok_or_else(|| format!("GetProcessInformation failed with error {}.", last_error()))
        }
        ProcessValue::Affinity(_) => {
            let mut process_mask = 0;
            let mut system_mask = 0;
            // SAFETY: both outputs are writable for this live process handle.
            let ok = unsafe { GetProcessAffinityMask(handle, &mut process_mask, &mut system_mask) };
            (ok != 0)
                .then_some(ProcessValue::Affinity(process_mask as u64))
                .ok_or_else(|| {
                    format!("GetProcessAffinityMask failed with error {}.", last_error())
                })
        }
        ProcessValue::CpuSets(_) => query_cpu_sets(handle).map(ProcessValue::CpuSets),
        ProcessValue::DynamicPriorityBoostDisabled(_) => {
            let mut disabled = 0;
            // SAFETY: disabled is writable for this live process handle.
            let ok = unsafe { GetProcessPriorityBoost(handle, &mut disabled) };
            (ok != 0)
                .then_some(ProcessValue::DynamicPriorityBoostDisabled(disabled != 0))
                .ok_or_else(|| {
                    format!(
                        "GetProcessPriorityBoost failed with error {}.",
                        last_error()
                    )
                })
        }
        ProcessValue::IoPriority(_) => {
            let mut raw = 0_u32;
            // SAFETY: raw is writable for exactly the supplied size.
            let status = unsafe {
                NtQueryInformationProcess(
                    handle,
                    PROCESS_IO_PRIORITY,
                    (&mut raw as *mut u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                    null_mut(),
                )
            };
            nt_success(status, "NtQueryInformationProcess")?;
            Ok(ProcessValue::IoPriority(raw))
        }
        ProcessValue::GpuPriority(_) => {
            let mut raw = 0;
            // SAFETY: raw is writable for this live process handle.
            let status = unsafe { D3DKMTGetProcessSchedulingPriorityClass(handle, &mut raw) };
            nt_success(status, "D3DKMTGetProcessSchedulingPriorityClass")?;
            Ok(ProcessValue::GpuPriority(
                u32::try_from(raw).map_err(|_| format!("Invalid GPU priority {raw}."))?,
            ))
        }
        ProcessValue::MemoryPriority(_) => {
            let mut info = MEMORY_PRIORITY_INFORMATION::default();
            // SAFETY: info is writable for exactly the supplied structure size.
            let ok = unsafe {
                GetProcessInformation(
                    handle,
                    ProcessMemoryPriority,
                    (&mut info as *mut MEMORY_PRIORITY_INFORMATION).cast(),
                    std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
                )
            };
            (ok != 0)
                .then_some(ProcessValue::MemoryPriority(info.MemoryPriority))
                .ok_or_else(|| format!("GetProcessInformation failed with error {}.", last_error()))
        }
    }
}

fn apply_process_value(handle: HANDLE, value: &ProcessValue) -> Result<(), String> {
    let ok = match value {
        ProcessValue::PriorityClass(value) => {
            // SAFETY: value was previously read from this validated process instance.
            unsafe { SetPriorityClass(handle, *value) }
        }
        ProcessValue::PowerThrottling {
            version,
            control_mask,
            state_mask,
        } => {
            let state = PROCESS_POWER_THROTTLING_STATE {
                Version: *version,
                ControlMask: *control_mask,
                StateMask: *state_mask,
            };
            // SAFETY: state is initialized for exactly the supplied structure size.
            unsafe {
                SetProcessInformation(
                    handle,
                    ProcessPowerThrottling,
                    (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
            }
        }
        ProcessValue::Affinity(value) => {
            let value = usize::try_from(*value)
                .map_err(|_| format!("Affinity mask {value:#x} does not fit this platform."))?;
            // SAFETY: value was previously read from this validated process instance.
            unsafe { SetProcessAffinityMask(handle, value) }
        }
        ProcessValue::CpuSets(ids) => {
            let (pointer, count) = if ids.is_empty() {
                (null_mut(), 0)
            } else {
                (ids.as_ptr() as *mut u32, ids.len() as u32)
            };
            // SAFETY: pointer covers count IDs for this synchronous call.
            unsafe { SetProcessDefaultCpuSets(handle, pointer, count) }
        }
        ProcessValue::DynamicPriorityBoostDisabled(disabled) => {
            // SAFETY: disabled is converted to the documented BOOL representation.
            unsafe { SetProcessPriorityBoost(handle, i32::from(*disabled)) }
        }
        ProcessValue::IoPriority(raw) => {
            let mut raw = *raw;
            crate::platform::windows::io_priority::with_privilege_retry(|| {
                // SAFETY: raw points to exactly the supplied u32 size.
                unsafe {
                    NtSetInformationProcess(
                        handle,
                        PROCESS_IO_PRIORITY,
                        (&mut raw as *mut u32).cast(),
                        std::mem::size_of::<u32>() as u32,
                    )
                }
            })
            .map_err(|error| error.to_string())?;
            return Ok(());
        }
        ProcessValue::GpuPriority(raw) => {
            let priority = D3DKMT_SCHEDULINGPRIORITYCLASS::try_from(*raw)
                .map_err(|_| format!("Invalid GPU priority {raw}."))?;
            // SAFETY: priority was validated by the SDK enum conversion.
            let status = unsafe { D3DKMTSetProcessSchedulingPriorityClass(handle, priority) };
            nt_success(status, "D3DKMTSetProcessSchedulingPriorityClass")?;
            return Ok(());
        }
        ProcessValue::MemoryPriority(raw) => {
            let info = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: *raw,
            };
            // SAFETY: info is initialized for exactly the supplied structure size.
            unsafe {
                SetProcessInformation(
                    handle,
                    ProcessMemoryPriority,
                    (&info as *const MEMORY_PRIORITY_INFORMATION).cast(),
                    std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
                )
            }
        }
    };
    (ok != 0)
        .then_some(())
        .ok_or_else(|| format!("Recovery mutation failed with error {}.", last_error()))
}

fn open_matching_process(identity: &ProcessIdentity) -> Result<Option<WinHandle>, String> {
    open_matching_process_with_access(
        identity,
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
    )
}

fn open_matching_process_with_access(
    identity: &ProcessIdentity,
    access: u32,
) -> Result<Option<WinHandle>, String> {
    // SAFETY: identity.id came from a persisted validated process handle.
    let handle = unsafe { OpenProcess(access, 0, identity.id) };
    if handle.is_null() {
        return match last_error() {
            ERROR_INVALID_PARAMETER => Ok(None),
            error => Err(format!(
                "OpenProcess({}) failed with error {error}.",
                identity.id
            )),
        };
    }
    let handle = WinHandle::new(handle);
    let mut exit_code = 0;
    // SAFETY: handle is live and opened with process query access; exit_code is writable.
    if unsafe { GetExitCodeProcess(handle.raw(), &mut exit_code) } == 0 {
        return Err(format!(
            "GetExitCodeProcess({}) failed with error {}.",
            identity.id,
            last_error()
        ));
    }
    if exit_code != STILL_ACTIVE as u32 {
        return Ok(None);
    }
    let same = matches_recovery_process(identity, process_creation_time(handle.raw())?, || {
        let observed = process_executable_path(handle.raw())?;
        Ok(WindowsIdentity
            .try_same_path(Path::new(&observed), Path::new(&identity.executable_path)))
    })?;
    Ok(same.then_some(handle))
}

fn matches_recovery_process(
    identity: &ProcessIdentity,
    creation: u64,
    compare: impl FnOnce() -> Result<Option<bool>, String>,
) -> Result<bool, String> {
    if creation != identity.creation_time {
        return Ok(false);
    }
    compare()?.ok_or_else(|| {
        format!(
            "Could not compare executable paths for process {}.",
            identity.id
        )
    })
}

fn process_identity(handle: HANDLE) -> Result<ProcessIdentity, String> {
    // SAFETY: handle is live and opened with query access.
    let id = unsafe { GetProcessId(handle) };
    if id == 0 {
        return Err(format!("GetProcessId failed with error {}.", last_error()));
    }
    Ok(ProcessIdentity {
        id,
        creation_time: process_creation_time(handle)?,
        executable_path: process_executable_path(handle)?,
    })
}

fn process_creation_time(handle: HANDLE) -> Result<u64, String> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: every FILETIME output is writable for this live process handle.
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    (ok != 0)
        .then_some(filetime_to_u64(creation))
        .ok_or_else(|| format!("GetProcessTimes failed with error {}.", last_error()))
}

fn process_executable_path(handle: HANDLE) -> Result<String, String> {
    let path = image_path_from_handle(handle).map_err(|error| {
        format!(
            "QueryFullProcessImageNameW failed with error {}.",
            error.code()
        )
    })?;
    Ok(path
        .into_string()
        .unwrap_or_else(|non_unicode| non_unicode.to_string_lossy().into_owned()))
}

fn thread_id(handle: HANDLE) -> Result<u32, String> {
    // SAFETY: handle is live and opened with query access.
    let id = unsafe { GetThreadId(handle) };
    (id != 0)
        .then_some(id)
        .ok_or_else(|| format!("GetThreadId failed with error {}.", last_error()))
}

fn thread_creation_time(handle: HANDLE) -> Result<u64, String> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: every FILETIME output is writable for this live thread handle.
    let ok = unsafe { GetThreadTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    (ok != 0)
        .then_some(filetime_to_u64(creation))
        .ok_or_else(|| format!("GetThreadTimes failed with error {}.", last_error()))
}

fn query_cpu_sets(handle: HANDLE) -> Result<Vec<u32>, String> {
    let mut required = 0;
    // SAFETY: a null buffer with zero capacity requests the required count.
    let probe_ok = unsafe { GetProcessDefaultCpuSets(handle, null_mut(), 0, &mut required) };
    if probe_ok == 0 {
        let error = last_error();
        if error != ERROR_INSUFFICIENT_BUFFER {
            return Err(format!(
                "GetProcessDefaultCpuSets failed with error {error}."
            ));
        }
    }
    if required == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![0_u32; required as usize];
    // SAFETY: ids provides required writable entries.
    let ok = unsafe {
        GetProcessDefaultCpuSets(handle, ids.as_mut_ptr(), ids.len() as u32, &mut required)
    };
    if ok == 0 {
        return Err(format!(
            "GetProcessDefaultCpuSets failed with error {}.",
            last_error()
        ));
    }
    ids.truncate(required as usize);
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn thaw_job(handle: &WinHandle) -> Result<(), String> {
    let mut info = JobObjectFreezeInformation::new(false);
    // SAFETY: the watchdog holds the exact job with SET_ATTRIBUTES access, and info is writable
    // for the supplied size. Descendants may remain frozen after the job's root process exits.
    let ok = unsafe {
        SetInformationJobObject(
            handle.raw(),
            JOB_OBJECT_FREEZE_INFORMATION_CLASS,
            (&mut info as *mut JobObjectFreezeInformation).cast(),
            std::mem::size_of::<JobObjectFreezeInformation>() as u32,
        )
    };
    (ok != 0)
        .then_some(())
        .ok_or_else(|| format!("Thawing suspended job failed with error {}.", last_error()))
}

fn open_job(name: &str, desired_access: u32) -> Result<WinHandle, String> {
    let wide = name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    // SAFETY: wide is terminated UTF-16 and the returned handle is owned here.
    let handle = unsafe { OpenJobObjectW(desired_access, 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(format!(
            "OpenJobObjectW failed with error {}.",
            last_error()
        ));
    }
    Ok(WinHandle::new(handle))
}

fn spawn_watchdog() -> Result<(Child, ChildStdin, BufReader<ChildStdout>), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Failed to resolve the Winderust executable: {error}"))?;
    let mut child = Command::new(executable)
        .arg(WATCHDOG_ARGUMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Failed to start the recovery watchdog: {error}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "The recovery watchdog stdin pipe is unavailable.".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "The recovery watchdog stdout pipe is unavailable.".to_owned())?;
    Ok((child, stdin, BufReader::new(stdout)))
}

fn nt_success(status: i32, operation: &str) -> Result<(), String> {
    (status >= 0)
        .then_some(())
        .ok_or_else(|| format!("{operation} failed with NTSTATUS 0x{:08X}.", status as u32))
}

fn filetime_to_u64(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn fnv1a64(input: impl IntoIterator<Item = u16>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for unit in input {
        for byte in unit.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

unsafe extern "system" {
    fn NtQueryInformationProcess(
        process_handle: HANDLE,
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn NtSetInformationProcess(
        process_handle: HANDLE,
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
    ) -> i32;
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::with_test_watchdog;
