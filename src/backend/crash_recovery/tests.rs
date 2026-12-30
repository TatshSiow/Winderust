use super::transport::{RecoveryBuffers, RecoveryRequest, RecoveryTransportError};
use super::*;
use crate::platform::windows::{job, process_termination, thread_suspension};
use std::sync::mpsc;
use std::{
    io::Cursor,
    os::windows::io::AsRawHandle,
    process::{Child, Command, Stdio},
};

use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_ACCESS_DENIED, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0,
    },
    Security::{
        AdjustTokenPrivileges, Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
        DuplicateTokenEx, ImpersonateLoggedOnUser, SecurityImpersonation, SetKernelObjectSecurity,
        TokenImpersonation, DACL_SECURITY_INFORMATION, TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE,
        TOKEN_IMPERSONATE, TOKEN_QUERY,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        },
        JobObjects::{
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{
            CreateEventW, CreateProcessW, GetCurrentProcess, GetProcessIdOfThread,
            OpenProcessToken, ResumeThread, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS,
            CREATE_SUSPENDED, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_INFORMATION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_QUERY_INFORMATION, STARTUPINFOW,
            THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL,
        },
    },
};

#[test]
fn watchdog_handoff_reserves_the_mutex_through_the_operation() -> std::io::Result<()> {
    use std::{io::ErrorKind, process, thread};

    let name = format!(r"Local\Winderust.RecoveryHandoff.Test.{}", process::id());
    thread::scope(|scope| {
        let prior_owner =
            NamedMutexGuard::acquire(&name, 0)?.expect("test owns its recovery handoff mutex");
        let blocked: std::io::Result<()> = scope
            .spawn(|| {
                with_named_watchdog_handoff(&name, 0, || {
                    panic!("startup work ran while previous recovery owned the handoff");
                })
            })
            .join()
            .expect("previous recovery check completes");
        assert_eq!(
            blocked
                .expect_err("work waits for previous recovery")
                .kind(),
            ErrorKind::TimedOut
        );
        drop(prior_owner);

        let can_acquire = || {
            scope
                .spawn(|| NamedMutexGuard::acquire(&name, 0).map(|guard| guard.is_some()))
                .join()
                .expect("competing recovery probe completes")
        };
        let entered_during_work = with_named_watchdog_handoff(&name, 0, can_acquire)??;
        assert!(
            !entered_during_work,
            "handoff must remain owned during work"
        );
        assert!(can_acquire()?, "handoff must release after work");
        Ok(())
    })
}

pub(crate) fn with_test_watchdog(check: impl FnOnce(u32)) {
    // Holding the journal lock also verifies protection never tries to re-lock it.
    let _runtime = RUNTIME.lock().unwrap();
    struct RestoreId(u32);
    impl Drop for RestoreId {
        fn drop(&mut self) {
            WATCHDOG_PROCESS_ID.store(self.0, Ordering::Relaxed);
        }
    }
    let _restore = RestoreId(WATCHDOG_PROCESS_ID.swap(u32::MAX, Ordering::Relaxed));
    check(u32::MAX);
}

#[test]
fn recovery_helper_is_rejected_by_every_process_control_acquisition() {
    use crate::control::process::{self, ProcessControlTarget};
    with_test_watchdog(|id| {
        let target = ProcessControlTarget::automatic(
            id,
            "renamed-helper.exe".into(),
            r"C:/Apps/renamed-helper.exe".into(),
            1,
        );
        assert!(is_watchdog_process(target.id));
        assert!(!is_watchdog_process(0));
        assert!(!is_watchdog_process(std::process::id()));
        process::assert_helper_access_denied(&target);
    });
}

struct FrozenJobCleanup {
    job: job::JobHandle,
}

impl Drop for FrozenJobCleanup {
    fn drop(&mut self) {
        let mut thaw = JobObjectFreezeInformation::new(false);
        // SAFETY: the test owns this live Job Object handle and thaw has the exact buffer
        // layout required by the same contract exercised by the test.
        let _ = unsafe {
            SetInformationJobObject(
                self.job.raw(),
                JOB_OBJECT_FREEZE_INFORMATION_CLASS,
                (&mut thaw as *mut JobObjectFreezeInformation).cast(),
                std::mem::size_of::<JobObjectFreezeInformation>() as u32,
            )
        };
        // SAFETY: the test owns this disposable Job Object and terminates only its test tree.
        let _ = unsafe { TerminateJobObject(self.job.raw(), 1) };
    }
}

fn dispose_suspended_test_root(process: &WinHandle, setup_error: String) -> String {
    let termination = process_termination::terminate(process);
    // SAFETY: CreateProcessW returned this exact process handle with synchronization access.
    let wait = unsafe { WaitForSingleObject(process.raw(), 5_000) };
    let wait_failure = match wait {
        WAIT_OBJECT_0 => return setup_error,
        WAIT_FAILED => format!("Windows error {}", last_error()),
        result => format!("wait result {result}"),
    };
    format!(
        "{setup_error} Could not confirm the suspended test root exited ({wait_failure}, termination result {termination:?})."
    )
}

struct DisposableChild {
    child: Child,
}

impl DisposableChild {
    fn spawn() -> Result<Self, String> {
        let system_root = std::env::var_os("SystemRoot")
            .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
        let executable = Path::new(&system_root).join("System32").join("ping.exe");
        let child = Command::new(executable)
            .args(["127.0.0.1", "-n", "120", "-w", "1000"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Failed to start disposable test process: {error}"))?;
        Ok(Self { child })
    }

    fn process_handle(&self) -> Result<WinHandle, String> {
        // SAFETY: child.id identifies the disposable process created by this test.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION
                    | PROCESS_QUERY_LIMITED_INFORMATION
                    | PROCESS_SET_INFORMATION,
                0,
                self.child.id(),
            )
        };
        (!handle.is_null())
            .then(|| WinHandle::new(handle))
            .ok_or_else(|| {
                format!(
                    "OpenProcess(test child) failed with error {}.",
                    last_error()
                )
            })
    }
}

impl Drop for DisposableChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn test_runtime(mut child: Child) -> Result<RecoveryRuntime, String> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "The recovery helper stdin pipe is unavailable.".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "The recovery helper stdout pipe is unavailable.".to_owned())?;
    Ok(RecoveryRuntime {
        child,
        transport: RecoveryTransport::start(
            stdin,
            BufReader::new(stdout),
            Duration::from_secs(2),
            |_| {},
        )?,
        next_intent_id: 1,
    })
}

fn spawn_test_helper(exit_code: u32) -> Result<Child, String> {
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    let executable = Path::new(&system_root).join("System32").join("cmd.exe");
    Command::new(executable)
        .args(["/D", "/C"])
        .arg(format!("exit {exit_code}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Failed to spawn test recovery helper: {error}"))
}

fn test_thread_handle(process_id: u32) -> Result<WinHandle, String> {
    // SAFETY: a thread snapshot takes no borrowed pointers and returns an owned handle.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "CreateToolhelp32Snapshot failed with error {}.",
            last_error()
        ));
    }
    let snapshot = WinHandle::new(snapshot);
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: snapshot is live and entry has its required initialized size.
    let mut present = unsafe { Thread32First(snapshot.raw(), &mut entry) } != 0;
    while present {
        if entry.th32OwnerProcessID == process_id {
            // SAFETY: the thread ID came from the current system snapshot.
            let thread = unsafe {
                OpenThread(
                    THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
                    0,
                    entry.th32ThreadID,
                )
            };
            if !thread.is_null() {
                let thread = WinHandle::new(thread);
                // SAFETY: the test owns this query-capable thread handle.
                if unsafe { GetProcessIdOfThread(thread.raw()) } == process_id {
                    return Ok(thread);
                }
            }
        }
        // SAFETY: snapshot remains live and entry remains writable for the next record.
        present = unsafe { Thread32Next(snapshot.raw(), &mut entry) } != 0;
    }
    Err("No queryable thread was found for the disposable test process.".to_owned())
}

fn committed(entries: impl IntoIterator<Item = RecoveryEntry>) -> CommittedJournal {
    let mut journal = CommittedJournal::default();
    for entry in entries {
        journal.commit(entry);
    }
    journal
}

impl CommittedJournal {
    fn ordered(&self) -> Vec<RecoveryEntry> {
        self.clone().into_entries()
    }
}

#[test]
fn recovery_defers_an_uncertain_path_but_skips_reused_pids_without_comparing() {
    let saved = identity();
    assert_eq!(
        matches_recovery_process(&saved, 12, || panic!("reused PID")),
        Ok(false)
    );
    assert!(matches_recovery_process(&saved, 11, || Ok(None)).is_err());
    assert_eq!(
        matches_recovery_process(&saved, 11, || Ok(Some(false))),
        Ok(false)
    );
    assert_eq!(
        matches_recovery_process(&saved, 11, || Ok(Some(true))),
        Ok(true)
    );
}

fn identity() -> ProcessIdentity {
    ProcessIdentity {
        id: 7,
        creation_time: 11,
        executable_path: "C:\\app.exe".to_owned(),
    }
}

fn captured_test_thread(process: &WinHandle) -> Result<thread_suspension::CapturedThread, String> {
    thread_suspension::capture_threads(process.raw())
        .map_err(|error| format!("{error:?}"))?
        .into_iter()
        .next()
        .ok_or_else(|| "No thread was captured for the disposable test process.".to_owned())
}

#[test]
fn recovery_client_finish_is_idempotent_without_an_active_runtime() {
    let mut client = RecoveryClient {
        completion: Completion::Finished(Ok(())),
    };
    assert!(client.finish().is_ok());
    assert!(client.finish().is_ok());
}

#[test]
fn recovery_runtime_finish_accepts_successful_helper_exit() -> Result<(), String> {
    let runtime = test_runtime(spawn_test_helper(0)?)?;
    finish_recovery_runtime(runtime)
}

#[test]
fn recovery_runtime_finish_reports_helper_exit_code() -> Result<(), String> {
    let helper = spawn_test_helper(11)?;
    let result = finish_recovery_runtime(test_runtime(helper)?);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("Crash recovery helper exited unexpectedly with status code 11."));
    Ok(())
}

#[test]
fn deferred_power_intent_resolves_the_exact_id_only_after_acknowledgement() -> Result<(), String> {
    for applied in [false, true] {
        let runtime = test_runtime(spawn_test_helper(0)?)?;
        let baseline = RecoveryEntry::PowerPlan {
            original_guid: "original".to_owned(),
            expected_guid: "first".to_owned(),
        };
        let pending_entry = RecoveryEntry::PowerPlan {
            original_guid: "first".to_owned(),
            expected_guid: "second".to_owned(),
        };
        static FIXTURE: Mutex<Option<RecoveryRuntime>> = Mutex::new(None);
        assert_eq!(RecoveryIntent::noop().defer().id, None);
        let mut guard = FIXTURE.lock().unwrap();
        *guard = Some(runtime);
        let mut deferred = RecoveryIntent {
            runtime: Some(guard),
            id: 42,
            entry: Some(pending_entry.clone()),
        }
        .defer();
        let mut runtime = FIXTURE.try_lock().unwrap().take().unwrap();
        let (requests, incoming) = mpsc::channel::<RecoveryRequest>();
        runtime.transport = RecoveryTransport::with_test_channel(requests, Duration::from_secs(1));
        let helper = std::thread::spawn(move || {
            let mut entries = committed([baseline]);
            let mut pending = vec![(42, pending_entry)];
            let mut jobs = HashMap::new();
            for rejected in [true, false] {
                let (command, response) = incoming.recv().unwrap();
                assert_eq!(
                    command,
                    if applied {
                        RecoveryCommand::Commit { id: 42 }
                    } else {
                        RecoveryCommand::Cancel { id: 42 }
                    }
                );
                let result = if rejected {
                    Err(RecoveryTransportError::Rejected(
                        "injected rejection".to_owned(),
                    ))
                } else {
                    apply_watchdog_command(command, &mut entries, &mut pending, &mut jobs)
                        .map_err(RecoveryTransportError::Rejected)
                };
                response.send(result).unwrap();
            }
            let current = if applied { "second" } else { "first" };
            for command in [
                RecoveryCommand::Begin {
                    id: 43,
                    entry: RecoveryEntry::PowerPlan {
                        original_guid: current.to_owned(),
                        expected_guid: "third".to_owned(),
                    },
                },
                RecoveryCommand::Commit { id: 43 },
            ] {
                apply_watchdog_command(command, &mut entries, &mut pending, &mut jobs).unwrap();
            }
            let mut entries = entries.into_entries();
            let committed_len = append_pending_intents(&mut entries, pending);
            assert_eq!(
                unwind_power_plan_guid("third", &entries, committed_len),
                "original"
            );
        });
        assert!(deferred
            .resolve_with_runtime(&mut runtime, applied)
            .is_err());
        assert_eq!(deferred.id, Some(42));
        deferred.resolve_with_runtime(&mut runtime, applied)?;
        assert_eq!(deferred.id, None);
        deferred.resolve_with_runtime(&mut runtime, !applied)?;
        helper.join().unwrap();
        finish_recovery_runtime(runtime)?;
    }
    Ok(())
}

#[test]
fn rejected_generic_commit_blocks_later_mutations_and_preserves_eof_recovery() -> Result<(), String>
{
    let mut runtime = test_runtime(spawn_test_helper(0)?)?;
    let baseline = RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "first".to_owned(),
    };
    let transition = RecoveryEntry::PowerPlan {
        original_guid: "first".to_owned(),
        expected_guid: "second".to_owned(),
    };
    let (requests, incoming) = mpsc::channel::<RecoveryRequest>();
    static BLOCKED: AtomicBool = AtomicBool::new(false);
    runtime.transport = RecoveryTransport::with_test_channel(requests, Duration::from_secs(1));
    runtime.transport.blocked = Some(&BLOCKED);
    let helper = std::thread::spawn(move || {
        let (command, response) = incoming.recv().unwrap();
        assert_eq!(command, RecoveryCommand::Commit { id: 42 });
        response
            .send(Err(RecoveryTransportError::Rejected(
                "injected Commit rejection".to_owned(),
            )))
            .unwrap();
        assert!(matches!(
            incoming.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        let mut entries = vec![baseline];
        let committed_len = append_pending_intents(&mut entries, vec![(42, transition)]);
        assert_eq!(
            unwind_power_plan_guid("second", &entries, committed_len),
            "original"
        );
    });
    let commit_error = commit_recovery_entry(&mut runtime, 42).unwrap_err();
    assert!(BLOCKED.load(Ordering::Relaxed));
    assert!(commit_error.contains("further recovery commands are blocked"));
    let later_error = runtime
        .transport
        .send(RecoveryCommand::Begin {
            id: 43,
            entry: RecoveryEntry::PowerPlan {
                original_guid: "second".to_owned(),
                expected_guid: "third".to_owned(),
            },
        })
        .unwrap_err();
    assert_eq!(later_error, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(runtime.transport.failed.as_ref(), Some(&commit_error));
    finish_recovery_runtime(runtime)?;
    helper.join().unwrap();
    Ok(())
}

#[test]
fn retaining_uncertain_compensation_keeps_pending_edges_and_blocks_new_mutations(
) -> Result<(), String> {
    let mut runtime = test_runtime(spawn_test_helper(0)?)?;
    let baseline = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    };
    let uncertain = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(2),
        expected: ProcessValue::PriorityClass(3),
    };
    let mut diagnostics = Vec::new();
    let cause = "Verification failed. Compensation failed: access denied.";
    static BLOCKED: AtomicBool = AtomicBool::new(false);
    runtime.transport.blocked = Some(&BLOCKED);
    retain_pending_recovery(&mut runtime, 42, &uncertain, cause, |msg| {
        diagnostics.push(msg)
    });
    assert!(BLOCKED.load(Ordering::Relaxed));
    retain_pending_recovery(&mut runtime, 43, &baseline, "later failure", |msg| {
        diagnostics.push(msg)
    });
    assert_eq!(
        diagnostics,
        [format!("Intent 42, Process Priority, PID 7. {cause}")]
    );
    assert!(runtime
        .transport
        .send(RecoveryCommand::Begin {
            id: 43,
            entry: uncertain.clone(),
        })
        .unwrap_err()
        .contains("intent remains pending"));
    let mut helper_entries = vec![baseline];
    let committed_len = append_pending_intents(&mut helper_entries, vec![(42, uncertain)]);
    let key = helper_entries[0].key();
    for current in [2, 3] {
        assert_eq!(
            unwind_process_value(
                key,
                &ProcessValue::PriorityClass(current),
                &helper_entries,
                committed_len
            ),
            ProcessValue::PriorityClass(1)
        );
    }
    assert_eq!(
        unwind_process_value(
            key,
            &ProcessValue::PriorityClass(4),
            &helper_entries,
            committed_len
        ),
        ProcessValue::PriorityClass(4)
    );
    finish_recovery_runtime(runtime)
}

#[test]
fn mutation_diagnostics_identify_the_thread_without_the_executable_path() {
    let entry = RecoveryEntry::ThreadPriority {
        process: identity(),
        thread_id: 92,
        thread_creation_time: 12,
        original: 0,
        expected: 1,
    };
    assert_eq!(entry.diagnostic_target(), "Thread Priority, PID 7, TID 92");
}

#[test]
fn power_plan_replay_preserves_an_external_selection_before_the_final_setter() {
    let entries = [RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "managed".to_owned(),
    }];
    let mut queries = [Ok("managed".to_owned()), Ok("external".to_owned())].into_iter();
    recover_power_plan_key_with(
        &entries,
        1,
        || queries.next().unwrap(),
        |_| panic!("an external selection must not be overwritten"),
    )
    .unwrap();
}

#[test]
fn power_plan_replay_verifies_restoration_and_preserves_failures_for_retry() {
    let entries = [RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "managed".to_owned(),
    }];
    for readback in [
        Ok("ORIGINAL".to_owned()),
        Ok("MANAGED".to_owned()),
        Err("readback failed".to_owned()),
    ] {
        let success = matches!(&readback, Ok(guid) if guid == "ORIGINAL");
        let mut queries =
            [Ok("managed".to_owned()), Ok("managed".to_owned()), readback].into_iter();
        let mut applied = Vec::new();
        let result = recover_power_plan_key_with(
            &entries,
            1,
            || queries.next().unwrap(),
            |guid| {
                applied.push(guid.to_owned());
                Ok(())
            },
        );
        if success {
            assert_eq!(result, Ok(()));
        } else {
            assert!(matches!(result, Err(ReplayError::Retryable(_))));
        }
        assert_eq!(applied, ["original"]);
    }
    for queries in [
        vec![Err("initial query failed".to_owned())],
        vec![
            Ok("managed".to_owned()),
            Err("final query failed".to_owned()),
        ],
    ] {
        let mut queries = queries.into_iter();
        assert!(recover_power_plan_key_with(
            &entries,
            1,
            || queries.next().unwrap(),
            |_| panic!("a failed ownership query must block mutation"),
        )
        .is_err());
    }
}

#[test]
fn power_plan_replay_preserves_a_former_managed_plan_after_third_value_readback() {
    use std::cell::Cell;

    let entries = [RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "managed".to_owned(),
    }];
    let active = Cell::new("managed");
    let writes = Cell::new(0);
    let mut recover = |_: &RecoveryEntry, _key: RecoveryKey<'_>| {
        recover_power_plan_key_with(
            &entries,
            entries.len(),
            || Ok(active.get().to_owned()),
            |guid| {
                assert_eq!(guid, "original");
                writes.set(writes.get() + 1);
                active.set("external");
                Ok(())
            },
        )
    };
    let mut replay = JournalReplay::default();
    let error = recover_journal_keys(&entries, &mut replay, &mut recover).unwrap_err();
    assert!(error.contains("Windows reported external"));

    active.set("managed");
    assert_eq!(
        recover_journal_keys(&entries, &mut replay, recover),
        Err(error)
    );
    assert_eq!(writes.get(), 1);
    assert_eq!(active.get(), "managed");
}

#[test]
fn wrong_process_readback_retries_only_while_ownership_is_retained() {
    use std::cell::{Cell, RefCell};

    let baseline = ProcessValue::PriorityClass(NORMAL_PRIORITY_CLASS);
    let managed = ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS);
    let drift = ProcessValue::PriorityClass(BELOW_NORMAL_PRIORITY_CLASS);
    let entries = [
        RecoveryEntry::Process {
            identity: identity(),
            original: baseline.clone(),
            expected: managed.clone(),
        },
        RecoveryEntry::Process {
            identity: ProcessIdentity {
                id: identity().id + 1,
                ..identity()
            },
            original: baseline.clone(),
            expected: managed.clone(),
        },
    ];
    let failed_key = entries[0].key();
    for (first_readback, value_at_retry, expected, writes_for_failed_key) in [
        (managed.clone(), managed.clone(), baseline.clone(), 2),
        (managed.clone(), drift.clone(), drift.clone(), 1),
        (drift, managed.clone(), managed.clone(), 1),
    ] {
        let ownership_lost = first_readback != managed;
        let values = [RefCell::new(managed.clone()), RefCell::new(managed.clone())];
        let writes = [Cell::new(0), Cell::new(0)];
        let mut recover = |_: &RecoveryEntry, key: RecoveryKey<'_>| {
            let index = usize::from(key != failed_key);
            replay_verified_property(
                format_args!("process priority"),
                || Ok(values[index].borrow().clone()),
                |current| unwind_process_value(key, current, &entries, entries.len()),
                |desired| {
                    let previous_writes = writes[index].get();
                    writes[index].set(previous_writes + 1);
                    let next = if index == 0 && previous_writes == 0 {
                        &first_readback
                    } else {
                        desired
                    };
                    values[index].replace(next.clone());
                    Ok(())
                },
            )
        };
        let mut replay = JournalReplay::default();
        let error = recover_journal_keys(&entries, &mut replay, &mut recover).unwrap_err();
        assert!(error.contains("Windows reported"));
        assert_eq!(replay.resolved.contains(&failed_key), ownership_lost);
        assert_eq!(*values[1].borrow(), baseline);

        // The foreign value can change back to the formerly managed value before retry.
        values[0].replace(value_at_retry);
        values[1].replace(managed.clone());
        let result = recover_journal_keys(&entries, &mut replay, recover);
        assert_eq!(result, if ownership_lost { Err(error) } else { Ok(()) });
        assert_eq!(writes[0].get(), writes_for_failed_key);
        assert_eq!(*values[0].borrow(), expected);
        assert_eq!(writes[1].get(), 1);
        assert_eq!(*values[1].borrow(), managed);
    }
}

#[test]
fn thread_priority_replay_preserves_prewrite_drift_and_reports_failed_readback() {
    let entry = RecoveryEntry::ThreadPriority {
        process: identity(),
        thread_id: 2,
        thread_creation_time: 3,
        original: THREAD_PRIORITY_NORMAL,
        expected: THREAD_PRIORITY_LOWEST,
    };
    let entries = [entry];
    let key = entries[0].key();
    let unwind = |current: &i32| unwind_thread_priority(key, *current, &entries, entries.len());
    let mut queries = [THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_BELOW_NORMAL].into_iter();
    replay_verified_property(
        format_args!("thread priority"),
        || Ok(queries.next().unwrap()),
        unwind,
        |_| panic!("prewrite drift must be preserved"),
    )
    .unwrap();

    let mut queries = [
        Ok(THREAD_PRIORITY_LOWEST),
        Ok(THREAD_PRIORITY_LOWEST),
        Err("injected readback failure".to_owned()),
    ]
    .into_iter();
    let result = replay_verified_property(
        format_args!("thread priority"),
        || queries.next().unwrap(),
        unwind,
        |desired| {
            assert_eq!(*desired, THREAD_PRIORITY_NORMAL);
            Ok(())
        },
    );
    assert_eq!(
        result,
        Err(ReplayError::Retryable(
            "injected readback failure".to_owned()
        ))
    );
}

#[test]
fn stale_adaptive_cleanup_waits_until_the_older_journal_baseline_is_recovered() {
    let entries = [RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "adaptive".to_owned(),
    }];
    let current = std::cell::Cell::new("adaptive");
    let recovery_calls = std::cell::Cell::new(0);
    let cleanup_calls = std::cell::Cell::new(0);
    recover_with_retry_using(
        |replay| {
            recover_journal_keys(&entries, replay, |_, _| {
                let calls = recovery_calls.get() + 1;
                recovery_calls.set(calls);
                assert_eq!(current.get(), "adaptive");
                if calls == 1 {
                    return Err(ReplayError::Retryable(
                        "injected journal query failure".to_owned(),
                    ));
                }
                current.set("original");
                Ok(())
            })
        },
        || {
            cleanup_calls.set(cleanup_calls.get() + 1);
            assert_eq!(current.get(), "original");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(recovery_calls.get(), 2);
    assert_eq!(cleanup_calls.get(), 1);
    assert_eq!(current.get(), "original");
}

#[test]
fn stale_adaptive_cleanup_is_deferred_while_power_plan_replay_is_unresolved() {
    let entries = [RecoveryEntry::PowerPlan {
        original_guid: "original".to_owned(),
        expected_guid: "adaptive".to_owned(),
    }];
    for ownership_lost in [false, true] {
        let replay_calls = std::cell::Cell::new(0);
        let error = recover_with_retry_using(
            |replay| {
                recover_journal_keys(&entries, replay, |_, _| {
                    replay_calls.set(replay_calls.get() + 1);
                    let detail = "injected power-plan replay failure".to_owned();
                    Err(if ownership_lost {
                        ReplayError::UnconfirmedOwnershipLost(detail)
                    } else {
                        ReplayError::Retryable(detail)
                    })
                })
            },
            || panic!("an unresolved plan chain blocks deleting its temporary plans"),
        )
        .unwrap_err();
        assert_eq!(error, "injected power-plan replay failure");
        assert_eq!(replay_calls.get(), if ownership_lost { 1 } else { 3 });
    }
}

#[test]
fn stale_adaptive_cleanup_runs_despite_unrelated_replay_failure() {
    let entries = [RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(NORMAL_PRIORITY_CLASS),
        expected: ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS),
    }];
    let cleanup_calls = std::cell::Cell::new(0);
    let error = recover_with_retry_using(
        |replay| {
            recover_journal_keys(&entries, replay, |_, _| {
                Err(ReplayError::UnconfirmedOwnershipLost(
                    "injected process replay failure".to_owned(),
                ))
            })
        },
        || {
            cleanup_calls.set(cleanup_calls.get() + 1);
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error, "injected process replay failure");
    assert_eq!(cleanup_calls.get(), 1);
}

#[test]
fn watchdog_reports_rejection_and_keeps_the_pipe_usable() {
    let mut rejected = Vec::new();
    let mut output = Vec::new();
    run_watchdog_loop(
        Cursor::new(b"invalid\n{\"command\":\"forget_power_plan\"}\n"),
        &mut output,
        |diagnostic| match diagnostic {
            RecoveryDiagnostic::Rejected(message) => rejected.push(message.to_owned()),
            _ => panic!("unexpected watchdog diagnostic"),
        },
        |_| Ok(()),
        |has_entries| {
            assert!(!has_entries);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].starts_with("Invalid recovery command:"));
    assert_eq!(output, format!("error:{}\nok\n", rejected[0]).as_bytes());
}

#[test]
fn watchdog_attempts_adaptive_cleanup_with_an_empty_journal() {
    let mut cleanup_calls = 0;
    run_watchdog_loop(
        std::io::empty(),
        std::io::sink(),
        |_| panic!("unexpected watchdog diagnostic"),
        |_| panic!("the journal is empty"),
        |had_replay_entries| {
            assert!(!had_replay_entries);
            cleanup_calls += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(cleanup_calls, 1);
}

#[test]
fn interleaved_commits_keep_global_order_and_distinct_thread_generations() {
    let thread =
        |thread_id, thread_creation_time, original, expected| RecoveryEntry::ThreadPriority {
            process: identity(),
            thread_id,
            thread_creation_time,
            original,
            expected,
        };
    let first = thread(7, 13, 0, 1);
    let second = thread(9, 10, 0, -1);
    let reused = thread(7, 14, 0, -2);
    let process = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    };
    let mut entries = committed([
        first.clone(),
        second.clone(),
        process.clone(),
        reused.clone(),
    ]);
    // An external change starts a separate segment. Returning to its baseline reveals the first one.
    entries.commit(thread(7, 13, -2, -1));
    entries.commit(thread(9, 10, -1, -2));
    entries.commit(thread(7, 13, -1, -2));
    assert_eq!(
        entries.ordered(),
        [first, thread(9, 10, 0, -2), process.clone(), reused.clone()]
    );
    entries.commit(thread(7, 13, 1, 0));
    entries.forget(process.key());
    entries.commit(thread(9, 10, -2, 0));
    entries.commit(second.clone());
    let mut entries = entries.into_entries();
    let pending = thread(7, 14, -2, 1);
    let boundary = append_pending_intents(&mut entries, vec![(99, pending.clone())]);
    assert_eq!(boundary, 2);
    assert_eq!(entries, [reused.clone(), second, pending]);
    for live in [-2, 1] {
        assert_eq!(
            unwind_thread_priority(reused.key(), live, &entries, boundary),
            0
        );
    }
}

#[test]
fn external_state_break_starts_a_new_recovery_segment() {
    let mut entries = CommittedJournal::default();
    entries.commit(RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    });
    entries.commit(RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(4),
        expected: ProcessValue::PriorityClass(3),
    });
    let entries = entries.into_entries();
    assert_eq!(entries.len(), 2);
    let key = entries[0].key();
    assert_eq!(
        unwind_process_value(
            key,
            &ProcessValue::PriorityClass(3),
            &entries,
            entries.len()
        ),
        ProcessValue::PriorityClass(4)
    );
    assert_eq!(
        unwind_process_value(
            key,
            &ProcessValue::PriorityClass(2),
            &entries,
            entries.len()
        ),
        ProcessValue::PriorityClass(2)
    );
}

#[test]
fn every_process_value_kind_compacts_and_returns_to_its_baseline() {
    let cases = [
        (
            ProcessValue::PriorityClass(1),
            ProcessValue::PriorityClass(2),
            ProcessValue::PriorityClass(3),
        ),
        (
            ProcessValue::PowerThrottling {
                version: 1,
                control_mask: 1,
                state_mask: 0,
            },
            ProcessValue::PowerThrottling {
                version: 1,
                control_mask: 1,
                state_mask: 1,
            },
            ProcessValue::PowerThrottling {
                version: 1,
                control_mask: 3,
                state_mask: 1,
            },
        ),
        (
            ProcessValue::Affinity(1),
            ProcessValue::Affinity(3),
            ProcessValue::Affinity(7),
        ),
        (
            ProcessValue::CpuSets(vec![]),
            ProcessValue::CpuSets(vec![1]),
            ProcessValue::CpuSets(vec![1, 2]),
        ),
        (
            ProcessValue::DynamicPriorityBoostDisabled(false),
            ProcessValue::DynamicPriorityBoostDisabled(true),
            ProcessValue::DynamicPriorityBoostDisabled(true),
        ),
        (
            ProcessValue::IoPriority(0),
            ProcessValue::IoPriority(1),
            ProcessValue::IoPriority(2),
        ),
        (
            ProcessValue::GpuPriority(0),
            ProcessValue::GpuPriority(1),
            ProcessValue::GpuPriority(2),
        ),
        (
            ProcessValue::MemoryPriority(1),
            ProcessValue::MemoryPriority(2),
            ProcessValue::MemoryPriority(3),
        ),
    ];

    for (baseline, middle, final_value) in cases {
        let mut entries = CommittedJournal::default();
        entries.commit(RecoveryEntry::Process {
            identity: identity(),
            original: baseline.clone(),
            expected: middle.clone(),
        });
        entries.commit(RecoveryEntry::Process {
            identity: identity(),
            original: middle,
            expected: final_value.clone(),
        });
        assert_eq!(
            entries.ordered(),
            vec![RecoveryEntry::Process {
                identity: identity(),
                original: baseline.clone(),
                expected: final_value.clone(),
            }]
        );
        entries.commit(RecoveryEntry::Process {
            identity: identity(),
            original: final_value,
            expected: baseline,
        });
        assert!(entries.ordered().is_empty());
    }
}

#[test]
fn thread_and_power_plan_changes_compact_to_the_original_baseline() {
    let mut thread_entries = CommittedJournal::default();
    thread_entries.commit(RecoveryEntry::ThreadPriority {
        process: identity(),
        thread_id: 13,
        thread_creation_time: 17,
        original: 0,
        expected: 1,
    });
    thread_entries.commit(RecoveryEntry::ThreadPriority {
        process: identity(),
        thread_id: 13,
        thread_creation_time: 17,
        original: 1,
        expected: 2,
    });
    assert!(matches!(
        thread_entries.ordered().as_slice(),
        [RecoveryEntry::ThreadPriority {
            original: 0,
            expected: 2,
            ..
        }]
    ));
    thread_entries.commit(RecoveryEntry::ThreadPriority {
        process: identity(),
        thread_id: 13,
        thread_creation_time: 17,
        original: 2,
        expected: 0,
    });
    assert!(thread_entries.into_entries().is_empty());

    let mut plan_entries = CommittedJournal::default();
    plan_entries.commit(RecoveryEntry::PowerPlan {
        original_guid: "plan-a".to_owned(),
        expected_guid: "plan-b".to_owned(),
    });
    plan_entries.commit(RecoveryEntry::PowerPlan {
        original_guid: "PLAN-B".to_owned(),
        expected_guid: "plan-c".to_owned(),
    });
    assert!(matches!(
        plan_entries.ordered().as_slice(),
        [RecoveryEntry::PowerPlan {
            original_guid,
            expected_guid,
        }] if original_guid == "plan-a" && expected_guid == "plan-c"
    ));
    plan_entries.commit(RecoveryEntry::PowerPlan {
        original_guid: "PLAN-C".to_owned(),
        expected_guid: "PLAN-A".to_owned(),
    });
    assert!(plan_entries.into_entries().is_empty());
}

#[test]
fn thread_suspension_resume_gate_requires_exactly_one_owned_count() {
    assert!(should_resume_thread_suspension(4, 5, 5));
    assert!(!should_resume_thread_suspension(4, 5, 4));
    assert!(!should_resume_thread_suspension(4, 5, 6));
    assert!(!should_resume_thread_suspension(4, 6, 6));
    assert!(!should_resume_thread_suspension(u16::MAX, 0, 0));
}

#[test]
fn thread_suspension_replay_latches_a_conflicting_resume_count() {
    let entry = RecoveryEntry::ThreadSuspension {
        process: identity(),
        thread_id: 13,
        thread_creation_time: 17,
        original_suspend_count: 4,
        expected_suspend_count: 5,
    };
    let mut replay = JournalReplay::default();
    let mut calls = 0;
    for previous in [6, 5] {
        let error = recover_journal_keys(std::slice::from_ref(&entry), &mut replay, |_, _| {
            replay_thread_suspend_increment(13, 4, 5, 5, || {
                calls += 1;
                Ok(previous)
            })
        })
        .unwrap_err();
        assert!(error.contains("expected a previous suspend count of 5, but Windows reported 6"));
    }
    assert_eq!(calls, 1);
}

#[test]
fn thread_suspension_begin_is_pending_before_mutation_commit() {
    let entry = RecoveryEntry::ThreadSuspension {
        process: identity(),
        thread_id: 13,
        thread_creation_time: 17,
        original_suspend_count: 0,
        expected_suspend_count: 1,
    };
    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 1,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("thread suspension must not open jobs".to_owned()),
    )
    .unwrap();
    assert!(entries.ordered().is_empty());
    assert_eq!(pending, vec![(1, entry.clone())]);

    apply_watchdog_command_with_open_job(
        RecoveryCommand::Commit { id: 1 },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("commit must not open jobs".to_owned()),
    )
    .unwrap();
    assert_eq!(entries.into_entries(), vec![entry]);
    assert!(pending.is_empty());
}

#[test]
fn record_thread_suspension_rejects_suspend_count_overflow_before_handle_queries() {
    match record_thread_suspension(std::ptr::null_mut(), std::ptr::null_mut(), u16::MAX) {
        Ok(_) => panic!("overflow must be rejected before either handle is queried"),
        Err(error) => assert_eq!(error, "Thread suspend count cannot exceed 65535."),
    }
}

#[test]
fn pending_intents_preserve_committed_baselines_at_eof() {
    for (kind, pending_value) in (0..3).flat_map(|kind| [1, 3].map(|value| (kind, value))) {
        let mut entries = CommittedJournal::default();
        let mut pending = Vec::new();
        let mut jobs = HashMap::new();
        let entry = |original: u32, expected: u32| match kind {
            0 => RecoveryEntry::Process {
                identity: identity(),
                original: ProcessValue::PriorityClass(original),
                expected: ProcessValue::PriorityClass(expected),
            },
            1 => RecoveryEntry::ThreadPriority {
                process: identity(),
                thread_id: 7,
                thread_creation_time: 8,
                original: original as i32,
                expected: expected as i32,
            },
            _ => RecoveryEntry::PowerPlan {
                original_guid: original.to_string(),
                expected_guid: expected.to_string(),
            },
        };
        for command in [
            RecoveryCommand::Begin {
                id: 1,
                entry: entry(1, 2),
            },
            RecoveryCommand::Commit { id: 1 },
            RecoveryCommand::Begin {
                id: 2,
                entry: entry(2, pending_value),
            },
        ] {
            apply_watchdog_command(command, &mut entries, &mut pending, &mut jobs).unwrap();
        }
        let mut entries = entries.into_entries();
        let committed_len = append_pending_intents(&mut entries, pending);
        let key = entries[0].key();
        for (actual, expected) in [(2, 1), (pending_value, 1), (4, 4)] {
            match kind {
                0 => assert_eq!(
                    unwind_process_value(
                        key,
                        &ProcessValue::PriorityClass(actual),
                        &entries,
                        committed_len
                    ),
                    ProcessValue::PriorityClass(expected)
                ),
                1 => assert_eq!(
                    unwind_thread_priority(key, actual as i32, &entries, committed_len),
                    expected as i32
                ),
                _ => assert_eq!(
                    unwind_power_plan_guid(&actual.to_string(), &entries, committed_len),
                    expected.to_string()
                ),
            }
        }
    }
}

#[test]
fn watchdog_commands_cover_begin_cancel_commit_replacement_and_clean_release() {
    let entry = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    };
    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 1,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("process entries must not open jobs".to_owned()),
    )
    .unwrap();
    assert_eq!(pending, vec![(1, entry.clone())]);
    apply_watchdog_command_with_open_job(
        RecoveryCommand::Cancel { id: 1 },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("cancel must not open jobs".to_owned()),
    )
    .unwrap();
    assert!(pending.is_empty());
    assert!(entries.ordered().is_empty());

    apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 2,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("process entries must not open jobs".to_owned()),
    )
    .unwrap();
    apply_watchdog_command_with_open_job(
        RecoveryCommand::Commit { id: 2 },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("commit must not open jobs".to_owned()),
    )
    .unwrap();
    assert_eq!(entries.ordered().len(), 1);

    let release = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(2),
        expected: ProcessValue::PriorityClass(1),
    };
    apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 3,
            entry: release,
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("process entries must not open jobs".to_owned()),
    )
    .unwrap();
    apply_watchdog_command_with_open_job(
        RecoveryCommand::Commit { id: 3 },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("commit must not open jobs".to_owned()),
    )
    .unwrap();
    assert!(entries.ordered().is_empty());
    assert!(pending.is_empty());
}

#[test]
fn suspended_job_begin_requires_a_retained_handle_before_acknowledgement() {
    let entry = RecoveryEntry::SuspendedJob {
        name: "Local\\Winderust.Suspend.test".to_owned(),
        process: identity(),
    };
    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();

    let error = apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 1,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("job open failed".to_owned()),
    )
    .unwrap_err();
    assert_eq!(error, "job open failed");
    assert!(pending.is_empty());
    assert!(jobs.is_empty());

    apply_watchdog_command_with_open_job(
        RecoveryCommand::Begin {
            id: 2,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| {
            // SAFETY: null security attributes/name are allowed; the returned owned event
            // handle is used only as a deterministic stand-in for the retained Job handle.
            let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            (!handle.is_null())
                .then(|| WinHandle::new(handle))
                .ok_or_else(|| "CreateEventW failed".to_owned())
        },
    )
    .unwrap();
    assert_eq!(pending, vec![(2, entry)]);
    assert!(jobs.contains_key("Local\\Winderust.Suspend.test"));
    apply_watchdog_command_with_open_job(
        RecoveryCommand::Commit { id: 2 },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("commit must not open jobs".to_owned()),
    )
    .unwrap();
    assert_eq!(entries.ordered().len(), 1);
    apply_watchdog_command_with_open_job(
        RecoveryCommand::ForgetJob {
            name: "Local\\Winderust.Suspend.test".to_owned(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("forget must not open jobs".to_owned()),
    )
    .unwrap();
    assert!(entries.ordered().is_empty());
    assert!(jobs.is_empty());
}

#[test]
fn forget_power_plan_removes_committed_and_pending_edges_without_other_ownership() {
    let property = RecoveryEntry::Process {
        identity: identity(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    };
    let old_plan = RecoveryEntry::PowerPlan {
        original_guid: "original".into(),
        expected_guid: "managed".into(),
    };
    let mut entries = committed([old_plan.clone(), property.clone()]);
    let mut pending = vec![(1, old_plan), (2, property.clone())];
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::ForgetPowerPlan,
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("forget power plan must not open jobs".into()),
    )
    .unwrap();

    assert_eq!(entries.ordered(), vec![property.clone()]);
    assert_eq!(pending, vec![(2, property)]);
    let mut entries = entries.into_entries();
    let committed_len = append_pending_intents(&mut entries, pending);
    assert_eq!(
        unwind_power_plan_guid("managed", &entries, committed_len),
        "managed"
    );
}

#[test]
fn forget_process_removes_only_the_exact_instance_property() {
    let process = identity();
    let boost = RecoveryEntry::Process {
        identity: process.clone(),
        original: ProcessValue::DynamicPriorityBoostDisabled(false),
        expected: ProcessValue::DynamicPriorityBoostDisabled(true),
    };
    let priority = RecoveryEntry::Process {
        identity: process.clone(),
        original: ProcessValue::PriorityClass(1),
        expected: ProcessValue::PriorityClass(2),
    };
    let mut replacement = process.clone();
    replacement.creation_time += 1;
    let replacement_boost = RecoveryEntry::Process {
        identity: replacement,
        original: ProcessValue::DynamicPriorityBoostDisabled(false),
        expected: ProcessValue::DynamicPriorityBoostDisabled(true),
    };
    let mut entries = committed([boost.clone(), priority.clone()]);
    let mut pending = vec![(7, boost), (8, replacement_boost.clone())];
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::ForgetProcess {
            process_id: process.id,
            creation_time: process.creation_time,
            value: ProcessValue::DynamicPriorityBoostDisabled(false),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("forget process must not open jobs".to_owned()),
    )
    .unwrap();

    assert_eq!(entries.into_entries(), vec![priority]);
    assert_eq!(pending, vec![(8, replacement_boost)]);
}

#[test]
fn forget_thread_priority_removes_only_the_exact_thread_instance() {
    let process = identity();
    let target = RecoveryEntry::ThreadPriority {
        process: process.clone(),
        thread_id: 13,
        thread_creation_time: 17,
        original: 0,
        expected: 1,
    };
    let replacement_thread = RecoveryEntry::ThreadPriority {
        process: process.clone(),
        thread_id: 13,
        thread_creation_time: 18,
        original: 0,
        expected: 1,
    };
    let other_thread = RecoveryEntry::ThreadPriority {
        process: process.clone(),
        thread_id: 14,
        thread_creation_time: 17,
        original: 0,
        expected: 1,
    };
    let mut entries = committed([target.clone(), replacement_thread.clone()]);
    let mut pending = vec![(7, target), (8, other_thread.clone())];
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::ForgetThreadPriority {
            process_id: process.id,
            process_creation_time: process.creation_time,
            thread_id: 13,
            thread_creation_time: 17,
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("forget thread priority must not open jobs".to_owned()),
    )
    .unwrap();

    assert_eq!(entries.into_entries(), vec![replacement_thread]);
    assert_eq!(pending, vec![(8, other_thread)]);
}

#[test]
fn forget_thread_suspension_preserves_reused_thread_and_thread_priority() {
    let process = identity();
    let target = RecoveryEntry::ThreadSuspension {
        process: process.clone(),
        thread_id: 13,
        thread_creation_time: 17,
        original_suspend_count: 0,
        expected_suspend_count: 1,
    };
    let reused = RecoveryEntry::ThreadSuspension {
        process: process.clone(),
        thread_id: 13,
        thread_creation_time: 18,
        original_suspend_count: 0,
        expected_suspend_count: 1,
    };
    let priority = RecoveryEntry::ThreadPriority {
        process: process.clone(),
        thread_id: 13,
        thread_creation_time: 17,
        original: 0,
        expected: 1,
    };
    let mut entries = committed([target.clone(), reused.clone(), priority.clone()]);
    let mut pending = vec![(7, target), (8, reused.clone()), (9, priority.clone())];
    let mut jobs = HashMap::new();

    apply_watchdog_command_with_open_job(
        RecoveryCommand::ForgetThreadSuspension {
            process_id: process.id,
            process_creation_time: process.creation_time,
            thread_id: 13,
            thread_creation_time: 17,
        },
        &mut entries,
        &mut pending,
        &mut jobs,
        |_, _| Err("forget thread suspension must not open jobs".to_owned()),
    )
    .unwrap();

    assert_eq!(
        entries.into_entries(),
        vec![reused.clone(), priority.clone()]
    );
    assert_eq!(pending, vec![(8, reused), (9, priority)]);
}

#[test]
fn timeout_reports_the_first_command_once_and_coalesces_later_cleanup() {
    // A live receiver that never picks up the request models queue starvation
    // without depending on thread scheduling or touching a process.
    let (requests, queued) = mpsc::channel();
    let mut transport = RecoveryTransport::with_test_channel(requests, Duration::ZERO);
    let error = transport
        .send(RecoveryCommand::Begin {
            id: 17,
            entry: RecoveryEntry::SuspendedJob {
                process: identity(),
                name: "private job name".into(),
            },
        })
        .unwrap_err();
    assert!(error.contains("Begin intent 17"));
    assert!(error.contains("queued for transport"));
    assert!(!error.contains("private job name"));
    assert!(!error.contains(&identity().executable_path));
    for thread_id in 1..=300 {
        let reason = transport
            .send(RecoveryCommand::ForgetThreadPriority {
                process_id: 10,
                process_creation_time: 5,
                thread_id,
                thread_creation_time: 9,
            })
            .unwrap_err();
        let failure = crate::control::process::ProcessControlError::Recovery(reason);
        assert!(failure.is_mutation_recovery_blocked());
    }
    assert_eq!(transport.failed.as_deref(), Some(error.as_str()));
    let (_, late_reply) = queued.try_recv().unwrap();
    assert!(late_reply.send(Ok(())).is_err());
    assert!(matches!(queued.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn live_nonreplying_watchdog_cannot_block_transport_or_shutdown() {
    let mut child = DisposableChild {
        child: Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep -Seconds 30",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap(),
    };
    let mut transport = RecoveryTransport::start(
        child.child.stdin.take().unwrap(),
        BufReader::new(child.child.stdout.take().unwrap()),
        Duration::from_millis(50),
        |_| {},
    )
    .unwrap();
    let started = Instant::now();
    let command = RecoveryCommand::Cancel { id: 1 };
    let error = transport.send(command.clone()).unwrap_err();
    assert!(error.contains("outcome is unknown"));
    assert!(error.contains("Cancel intent 1"));
    assert!(error.contains("Reply limit: 50 ms"));
    assert_eq!(
        transport.send(command).unwrap_err(),
        MUTATION_RECOVERY_BLOCKED
    );
    assert_eq!(transport.failed.as_ref(), Some(&error));
    assert!(child.child.try_wait().unwrap().is_none());
    drop(transport);
    assert!(wait_for_watchdog(&mut child.child, Duration::from_millis(50)).is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(child.child.try_wait().unwrap().is_none());
    // Only this disposable test helper is terminated by DisposableChild's Drop.
}

#[test]
fn blocked_write_times_out_and_late_ack_cannot_acknowledge_another_command() {
    struct GatedWriter {
        gate: Option<mpsc::Receiver<()>>,
        writes: std::sync::Arc<Mutex<Vec<u8>>>,
        dropped: mpsc::Sender<()>,
    }
    impl Write for GatedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(gate) = self.gate.take() {
                gate.recv().map_err(std::io::Error::other)?;
            }
            self.writes.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Drop for GatedWriter {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }
    let (release, gate) = mpsc::channel();
    let (dropped, closed) = mpsc::channel();
    let writes = std::sync::Arc::new(Mutex::new(Vec::new()));
    let mut transport = RecoveryTransport::start(
        GatedWriter {
            gate: Some(gate),
            writes: writes.clone(),
            dropped,
        },
        Cursor::new(b"ok\n"),
        Duration::from_millis(50),
        |_| {},
    )
    .unwrap();
    let command = RecoveryCommand::Cancel { id: 9 };
    assert!(transport
        .send(command.clone())
        .unwrap_err()
        .contains("outcome is unknown"));
    release.send(()).unwrap();
    assert!(transport.send(RecoveryCommand::Cancel { id: 10 }).is_err());
    assert!(closed.recv_timeout(Duration::from_millis(50)).is_err());
    drop(transport);
    closed.recv_timeout(Duration::from_secs(3)).unwrap();
    let written = writes.lock().unwrap();
    assert_eq!(
        serde_json::from_slice::<RecoveryCommand>(&written).unwrap(),
        command
    );
}

#[test]
fn lost_begin_or_commit_reply_blocks_more_commands_and_recovers_the_child() -> Result<(), String> {
    use std::io::{pipe, ErrorKind, PipeWriter};

    struct Replies {
        writer: PipeWriter,
        attempts: usize,
        fail_at: usize,
    }
    impl Write for Replies {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            assert_eq!(bytes, b"ok\n");
            self.attempts += 1;
            if self.attempts == self.fail_at {
                return Err(ErrorKind::BrokenPipe.into());
            }
            self.writer.write_all(bytes)?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.writer.flush()
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Lost {
        Begin,
        Commit,
        Cancel,
        ForgetProcess,
    }

    for (lost, fail_at) in [
        (Lost::Begin, 1),
        (Lost::Commit, 2),
        (Lost::Cancel, 4),
        (Lost::ForgetProcess, 3),
    ] {
        let child = DisposableChild::spawn()?;
        let process = child.process_handle()?;
        let read = || query_process_value(process.raw(), &ProcessValue::PriorityClass(0));
        let original = read()?;
        let expected = if original == ProcessValue::PriorityClass(BELOW_NORMAL_PRIORITY_CLASS) {
            ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS)
        } else {
            ProcessValue::PriorityClass(BELOW_NORMAL_PRIORITY_CLASS)
        };
        let identity = process_identity(process.raw())?;
        let begin = |id, from: &ProcessValue, to: &ProcessValue| RecoveryCommand::Begin {
            id,
            entry: RecoveryEntry::Process {
                identity: identity.clone(),
                original: from.clone(),
                expected: to.clone(),
            },
        };
        let (input, sender) = pipe().unwrap();
        let (receiver, writer) = pipe().unwrap();
        let mut transport = RecoveryTransport::start(
            sender,
            BufReader::new(receiver),
            Duration::from_secs(5),
            |_| {},
        )?;
        // Break only the reply, after the watchdog has accepted the entire command.
        let watchdog = std::thread::spawn(move || {
            let mut replies = Replies {
                writer,
                attempts: 0,
                fail_at,
            };
            let mut journal_at_cleanup = None;
            let result = run_watchdog_loop(
                BufReader::new(input),
                &mut replies,
                |_| panic!("unexpected watchdog diagnostic"),
                |_| Ok(()),
                |has_entries| {
                    journal_at_cleanup = Some(has_entries);
                    Ok(())
                },
            );
            assert_eq!(replies.attempts, replies.fail_at);
            assert_eq!(
                journal_at_cleanup,
                Some(lost != Lost::ForgetProcess),
                "{lost:?}"
            );
            result
        });
        if lost != Lost::Begin {
            transport.send(begin(1, &original, &expected))?;
            assert_eq!(read()?, original);
            apply_process_value(process.raw(), &expected)?;
            assert_eq!(read()?, expected);
        }
        if matches!(lost, Lost::Cancel | Lost::ForgetProcess) {
            transport.send(RecoveryCommand::Commit { id: 1 })?;
        }
        let failed = match lost {
            Lost::Begin => begin(1, &original, &expected),
            Lost::Commit => RecoveryCommand::Commit { id: 1 },
            Lost::Cancel => {
                // A release failed before its setter. Cancel only the release intent.
                transport.send(begin(2, &expected, &original))?;
                assert_eq!(read()?, expected);
                RecoveryCommand::Cancel { id: 2 }
            }
            Lost::ForgetProcess => {
                // A verified third value ends ownership even if the external owner
                // returns to the former managed value before the helper receives Forget.
                let external = [
                    NORMAL_PRIORITY_CLASS,
                    BELOW_NORMAL_PRIORITY_CLASS,
                    IDLE_PRIORITY_CLASS,
                ]
                .into_iter()
                .map(ProcessValue::PriorityClass)
                .find(|value| *value != original && *value != expected)
                .unwrap();
                apply_process_value(process.raw(), &external)?;
                assert_eq!(read()?, external);
                let forget = RecoveryCommand::ForgetProcess {
                    process_id: identity.id,
                    creation_time: identity.creation_time,
                    value: ProcessValue::PriorityClass(0),
                };
                apply_process_value(process.raw(), &expected)?;
                assert_eq!(read()?, expected);
                forget
            }
        };
        let error = transport.send(failed).unwrap_err();
        assert!(error.contains("outcome is unknown"));
        assert!(
            error.contains("Invalid recovery watchdog response")
                || error.contains("Failed to read the recovery watchdog response"),
            "{error}"
        );
        assert_eq!(
            transport.send(RecoveryCommand::Cancel { id: 1 }),
            Err(MUTATION_RECOVERY_BLOCKED.to_owned())
        );
        assert_eq!(
            transport.send(begin(3, &original, &expected)),
            Err(MUTATION_RECOVERY_BLOCKED.to_owned())
        );
        assert_eq!(transport.failed.as_ref(), Some(&error));
        drop(transport);
        watchdog.join().unwrap()?;
        let after = if lost == Lost::ForgetProcess {
            expected
        } else {
            original
        };
        assert_eq!(read()?, after, "{lost:?}");
    }
    Ok(())
}

#[test]
fn explicit_watchdog_rejection_does_not_poison_a_synchronized_transport() {
    let mut transport = RecoveryTransport::start(
        Vec::new(),
        Cursor::new(b"error:rejected\nok\n"),
        Duration::from_secs(1),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        transport
            .send(RecoveryCommand::Cancel { id: 1 })
            .unwrap_err(),
        "rejected"
    );
    assert!(transport.send(RecoveryCommand::Cancel { id: 2 }).is_ok());
}

#[test]
fn recovery_transport_requires_an_acknowledgement_before_returning_success() {
    let command = RecoveryCommand::Begin {
        id: 9,
        entry: RecoveryEntry::Process {
            identity: identity(),
            original: ProcessValue::PriorityClass(1),
            expected: ProcessValue::PriorityClass(2),
        },
    };
    let mut written = Vec::new();
    let mut buffers = RecoveryBuffers::default();
    let mut ok = Cursor::new(b"ok\n");
    buffers
        .send_command(&mut written, &mut ok, &command)
        .unwrap();
    let encoded = String::from_utf8(written).unwrap();
    assert!(encoded.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<RecoveryCommand>(encoded.trim()).unwrap(),
        command
    );

    let mut written = Vec::new();
    let mut rejected = Cursor::new(b"error:watchdog rejected Begin\n");
    assert!(
        matches!(buffers.send_command(&mut written, &mut rejected, &command), Err(RecoveryTransportError::Rejected(error)) if error == "watchdog rejected Begin")
    );

    let mut written = Vec::new();
    let mut invalid = Cursor::new(b"maybe\n");
    assert!(
        matches!(buffers.send_command(&mut written, &mut invalid, &command), Err(RecoveryTransportError::Uncertain(error)) if error == "Invalid recovery watchdog response: maybe")
    );
}

#[test]
fn watchdog_frames_are_flushed_individually_and_replies_cannot_be_reused() {
    struct Pipe {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
        max_write: usize,
        fail_flush: bool,
    }
    impl Write for Pipe {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            let n = bytes.len().min(self.max_write);
            self.bytes.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            if self.fail_flush {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        }
    }
    let mut pipe = Pipe {
        bytes: Vec::new(),
        writes: 0,
        flushes: 0,
        max_write: usize::MAX,
        fail_flush: false,
    };
    let mut buffers = RecoveryBuffers::default();
    let mut replies = Cursor::new(b"ok\nok\n");
    let begin = RecoveryCommand::Begin {
        id: 9,
        entry: RecoveryEntry::Process {
            identity: identity(),
            original: ProcessValue::CpuSets(vec![1, 3, 5]),
            expected: ProcessValue::CpuSets(Vec::new()),
        },
    };
    let cancel = RecoveryCommand::Cancel { id: 9 };
    buffers
        .send_command(&mut pipe, &mut replies, &begin)
        .unwrap();
    assert_eq!((pipe.writes, pipe.flushes), (1, 1));
    pipe.max_write = 3;
    buffers
        .send_command(&mut pipe, &mut replies, &cancel)
        .unwrap();
    assert_eq!(pipe.flushes, 2);
    let expected = format!(
        "{}\n{}\n",
        serde_json::to_string(&begin).unwrap(),
        serde_json::to_string(&cancel).unwrap()
    );
    assert_eq!(pipe.bytes, expected.as_bytes());

    // The watchdog must accept these frames separately and see no outstanding intent at EOF.
    let mut output = Vec::new();
    run_watchdog_loop(
        Cursor::new(&pipe.bytes),
        &mut output,
        |_| panic!("unexpected watchdog diagnostic"),
        |_| Ok(()),
        |has_entries| {
            assert!(!has_entries);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(output, b"ok\nok\n");
    assert!(matches!(
        buffers.send_command(&mut pipe, &mut replies, &cancel),
        Err(RecoveryTransportError::Uncertain(_))
    ));

    let mut unread = Cursor::new(b"ok\n");
    pipe.fail_flush = true;
    assert!(matches!(
        buffers.send_command(&mut pipe, &mut unread, &cancel),
        Err(RecoveryTransportError::Uncertain(_))
    ));
    pipe.max_write = 0;
    assert!(matches!(
        buffers.send_command(&mut pipe, &mut unread, &cancel),
        Err(RecoveryTransportError::Uncertain(_))
    ));
    assert_eq!(unread.position(), 0);
}

#[test]
fn failed_clean_process_release_keeps_journal_for_helper_recovery() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let original = query_process_value(process.raw(), &ProcessValue::PriorityClass(0))?;
    let original_priority = match original {
        ProcessValue::PriorityClass(priority) => priority,
        _ => unreachable!("priority query must produce a priority value"),
    };
    let expected_priority = if original_priority != BELOW_NORMAL_PRIORITY_CLASS {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        IDLE_PRIORITY_CLASS
    };
    let expected = ProcessValue::PriorityClass(expected_priority);
    let original = ProcessValue::PriorityClass(original_priority);
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    assert_eq!(
        query_process_value(process.raw(), &expected)?,
        expected,
        "the disposable process must reach the journal's expected state"
    );

    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();
    apply_watchdog_command(
        RecoveryCommand::Begin {
            id: 1,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;
    apply_watchdog_command(
        RecoveryCommand::Commit { id: 1 },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;

    let failed_release = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: expected.clone(),
        expected: original.clone(),
    };
    apply_watchdog_command(
        RecoveryCommand::Begin {
            id: 2,
            entry: failed_release,
        },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;
    // A clean restore that fails drops its uncommitted intent, which sends Cancel. The
    // earlier committed mutation must remain available to the helper when its pipe closes.
    apply_watchdog_command(
        RecoveryCommand::Cancel { id: 2 },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;
    let entries = entries.into_entries();
    assert_eq!(entries, vec![entry]);
    assert!(pending.is_empty());

    recover_journal(&entries)?;
    assert_eq!(
        query_process_value(process.raw(), &expected)?,
        original,
        "recovery must restore the captured process baseline"
    );
    Ok(())
}

#[test]
fn power_throttling_recovery_restores_a_disposable_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::PowerThrottling {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: 0,
    };
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::PowerThrottling {
        version,
        control_mask,
        state_mask,
    } = original
    else {
        unreachable!("power-throttling query must produce a power value")
    };
    let expected = ProcessValue::PowerThrottling {
        version,
        control_mask: control_mask | PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: state_mask ^ PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    };
    let original = ProcessValue::PowerThrottling {
        version,
        control_mask,
        state_mask,
    };
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    assert_eq!(query_process_value(process.raw(), &expected)?, expected);
    recover_journal(&[entry])?;
    assert_eq!(query_process_value(process.raw(), &original)?, original);
    Ok(())
}

#[test]
fn dynamic_priority_boost_recovery_restores_a_disposable_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::DynamicPriorityBoostDisabled(false);
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::DynamicPriorityBoostDisabled(original_disabled) = original else {
        unreachable!("dynamic priority boost query must produce a boost value");
    };
    let original = ProcessValue::DynamicPriorityBoostDisabled(original_disabled);
    let expected = ProcessValue::DynamicPriorityBoostDisabled(!original_disabled);
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    assert_eq!(query_process_value(process.raw(), &expected)?, expected);

    recover_journal(&[entry])?;

    assert_eq!(query_process_value(process.raw(), &original)?, original);
    Ok(())
}

#[test]
fn affinity_recovery_restores_a_disposable_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::Affinity(0);
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::Affinity(original_mask) = original else {
        unreachable!("affinity query must produce an affinity value");
    };
    if original_mask.count_ones() <= 1 {
        return Ok(());
    }
    let expected = ProcessValue::Affinity(1 << original_mask.trailing_zeros());
    let original = ProcessValue::Affinity(original_mask);
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    let changed = query_process_value(process.raw(), &expected);
    let recovery_result = recover_journal(&[entry]);
    let observed = query_process_value(process.raw(), &original);
    let cleanup_result = match &observed {
        Ok(value) if value == &original => Ok(()),
        _ => apply_process_value(process.raw(), &original),
    };
    recovery_result?;
    let observed = observed?;
    cleanup_result?;
    let changed = changed?;
    if changed != expected {
        return Err(format!(
            "Processor Affinity setup returned {changed:?}, expected {expected:?}."
        ));
    }
    if observed != original {
        return Err(format!(
            "Processor Affinity recovery returned {observed:?}, expected {original:?}."
        ));
    }
    Ok(())
}

#[test]
fn cpu_sets_recovery_restores_a_disposable_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::CpuSets(Vec::new());
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::CpuSets(mut original_ids) = original else {
        unreachable!("CPU Sets query must produce CPU Set IDs");
    };
    original_ids.sort_unstable();
    original_ids.dedup();
    let inventory = crate::platform::windows::cpu_allocation::cpu_set_inventory()
        .map_err(|error| format!("Recovery fixture CPU Set inventory failed: {error:?}."))?;
    let expected_ids = inventory
        .iter()
        .map(|record| vec![record.id()])
        .find(|ids| *ids != original_ids);
    let Some(expected_ids) = expected_ids else {
        return Ok(());
    };
    let original = ProcessValue::CpuSets(original_ids);
    let expected = ProcessValue::CpuSets(expected_ids);
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    let changed = query_process_value(process.raw(), &expected);
    let recovery_result = recover_journal(&[entry]);
    let observed = query_process_value(process.raw(), &original);
    let cleanup_result = match &observed {
        Ok(value) if value == &original => Ok(()),
        _ => apply_process_value(process.raw(), &original),
    };
    recovery_result?;
    let observed = observed?;
    cleanup_result?;
    let changed = changed?;
    if changed != expected {
        return Err(format!(
            "CPU Sets setup returned {changed:?}, expected {expected:?}."
        ));
    }
    if observed != original {
        return Err(format!(
            "CPU Sets recovery returned {observed:?}, expected {original:?}."
        ));
    }
    Ok(())
}

#[test]
fn io_priority_recovery_restores_a_disposable_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::IoPriority(0);
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::IoPriority(original_priority) = original else {
        unreachable!("I/O priority query must produce an I/O priority value");
    };
    let original = ProcessValue::IoPriority(original_priority);
    let expected = ProcessValue::IoPriority(if original_priority == 0 { 1 } else { 0 });
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    assert_eq!(query_process_value(process.raw(), &expected)?, expected);

    recover_journal(&[entry])?;

    assert_eq!(query_process_value(process.raw(), &original)?, original);
    Ok(())
}

#[test]
#[ignore = "modifies and restores the explicit WINDERUST_GPU_TEST_PID target; run in integration QA"]
fn gpu_priority_recovery_restores_an_explicit_gpu_process() -> Result<(), String> {
    use crate::control::process::{open_process_for_set_information, ProcessControlTarget};

    let process_id = std::env::var("WINDERUST_GPU_TEST_PID")
        .map_err(|_| "Set WINDERUST_GPU_TEST_PID to a disposable GPU-using process.".to_owned())?
        .parse::<u32>()
        .map_err(|error| format!("WINDERUST_GPU_TEST_PID is invalid: {error}"))?;
    let executable_path = std::env::var_os("WINDERUST_GPU_TEST_PATH").ok_or_else(|| {
        "Set WINDERUST_GPU_TEST_PATH to that process's absolute executable path.".to_owned()
    })?;
    let target = crate::foreground::capture_process_action_target(
        process_id,
        Path::new(&executable_path),
        false,
    )
    .map_err(|error| error.to_string())?;
    let target = ProcessControlTarget::from_action_target(&target);
    let (_, process) =
        open_process_for_set_information(&target, false).map_err(|error| error.to_string())?;
    let probe = ProcessValue::GpuPriority(0);
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::GpuPriority(original_priority) = original else {
        unreachable!("GPU priority query must produce a GPU priority value");
    };
    let original = ProcessValue::GpuPriority(original_priority);
    let expected = ProcessValue::GpuPriority(if original_priority == 0 { 1 } else { 0 });
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    let changed = query_process_value(process.raw(), &expected);
    let recovery_result = recover_journal(&[entry]);
    let observed = query_process_value(process.raw(), &original);
    let cleanup_result = match &observed {
        Ok(value) if value == &original => Ok(()),
        _ => apply_process_value(process.raw(), &original),
    };
    recovery_result?;
    let observed = observed?;
    cleanup_result?;
    let changed = changed?;
    if changed != expected {
        return Err(format!(
            "GPU priority setup returned {changed:?}, expected {expected:?}."
        ));
    }
    if observed != original {
        return Err(format!(
            "GPU priority recovery returned {observed:?}, expected {original:?}."
        ));
    }
    Ok(())
}

#[test]
#[ignore = "modifies and restores a disposable Windows process; run in explicit integration QA"]
fn memory_priority_recovery_restores_an_explicit_process() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let probe = ProcessValue::MemoryPriority(0);
    let original = query_process_value(process.raw(), &probe)?;
    let ProcessValue::MemoryPriority(original_priority) = original else {
        unreachable!("Memory Priority query must produce a Memory Priority value");
    };
    let original = ProcessValue::MemoryPriority(original_priority);
    let expected = ProcessValue::MemoryPriority(if original_priority == 1 { 2 } else { 1 });
    let entry = RecoveryEntry::Process {
        identity: process_identity(process.raw())?,
        original: original.clone(),
        expected: expected.clone(),
    };

    apply_process_value(process.raw(), &expected)?;
    let changed = query_process_value(process.raw(), &expected);
    let recovery_result = recover_journal(&[entry]);
    let observed = query_process_value(process.raw(), &original);
    let cleanup_result = match &observed {
        Ok(value) if value == &original => Ok(()),
        _ => apply_process_value(process.raw(), &original),
    };
    recovery_result?;
    let observed = observed?;
    cleanup_result?;
    let changed = changed?;
    if changed != expected {
        return Err(format!(
            "Memory Priority setup returned {changed:?}, expected {expected:?}."
        ));
    }
    if observed != original {
        return Err(format!(
            "Memory Priority recovery returned {observed:?}, expected {original:?}."
        ));
    }
    Ok(())
}

#[test]
fn thread_priority_recovery_requires_positive_evidence_after_open_denial() {
    assert_eq!(
        recovery_thread_open_failure(73, ERROR_ACCESS_DENIED, || false),
        Err("OpenThread(73) failed with error 5.".into())
    );
    assert!(recovery_thread_open_failure(73, ERROR_ACCESS_DENIED, || true).is_ok());
    assert!(recovery_thread_open_failure(73, ERROR_INVALID_PARAMETER, || unreachable!()).is_ok());
    assert!(recovery_thread_open_failure(73, 8, || unreachable!()).is_err());
}

#[test]
fn thread_priority_recovery_restores_without_process_set_information() -> Result<(), String> {
    // A dedicated thread contains impersonation even on early return or panic; its exit
    // releases the token without changing the test worker or the process-wide token.
    match std::thread::spawn(thread_priority_recovery_without_token_privileges).join() {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn thread_priority_recovery_without_token_privileges() -> Result<(), String> {
    let mut token = null_mut();
    // SAFETY: GetCurrentProcess returns this test process's pseudo-handle; token is writable.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        return Err(format!(
            "Test token acquisition failed with error {}.",
            last_error()
        ));
    }
    let token = WinHandle::new(token);
    let mut unprivileged = null_mut();
    // SAFETY: token has duplicate access; no security descriptor is supplied, and
    // unprivileged receives an owned impersonation token for the same authenticated user.
    if unsafe {
        DuplicateTokenEx(
            token.raw(),
            TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_PRIVILEGES,
            null_mut(),
            SecurityImpersonation,
            TokenImpersonation,
            &mut unprivileged,
        )
    } == 0
    {
        return Err(format!(
            "Test token duplication failed with error {}.",
            last_error()
        ));
    }
    let unprivileged = WinHandle::new(unprivileged);
    // SAFETY: only this owned duplicate is changed; TRUE disables all its privileges,
    // ignores NewState, and requires no previous-state buffer.
    let disabled = unsafe {
        AdjustTokenPrivileges(unprivileged.raw(), 1, null_mut(), 0, null_mut(), null_mut())
    };
    let disable_error = last_error();
    if disabled == 0 || disable_error != 0 {
        return Err(format!(
            "Test token privilege disabling failed with error {disable_error}."
        ));
    }
    // SAFETY: this same-user impersonation token has query/impersonate access. Only this dedicated
    // thread impersonates it, and impersonation ends when the thread exits after this call.
    if unsafe { ImpersonateLoggedOnUser(unprivileged.raw()) } == 0 {
        return Err(format!(
            "Test token impersonation failed with error {}.",
            last_error()
        ));
    }

    let child = DisposableChild::spawn()?;
    let descriptor_text = crate::win_util::wide_null(&format!(
        "D:(D;;0x{PROCESS_SET_INFORMATION:x};;;WD)(A;;0x{PROCESS_QUERY_LIMITED_INFORMATION:x};;;WD)"
    ));
    let mut descriptor = null_mut();
    // SAFETY: descriptor_text is terminated SDDL and descriptor is a writable allocation output.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor_text.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(format!(
            "Test DACL conversion failed with error {}.",
            last_error()
        ));
    }
    // SAFETY: Child retains its original owned handle with WRITE_DAC; only this disposable
    // process is changed, and its threads retain their independent access permissions.
    let changed = unsafe {
        SetKernelObjectSecurity(
            child.child.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    let change_error = (changed == 0).then(last_error);
    // SAFETY: successful SDDL conversion allocated descriptor, which is no longer used.
    unsafe { LocalFree(descriptor) };
    if let Some(error) = change_error {
        return Err(format!(
            "Test process DACL change failed with error {error}."
        ));
    }
    // SAFETY: the test owns this child's PID and requests only the right denied above.
    let denied = unsafe { OpenProcess(PROCESS_SET_INFORMATION, 0, child.child.id()) };
    if !denied.is_null() {
        let _unexpected_access = WinHandle::new(denied);
        return Err("The test process DACL did not deny PROCESS_SET_INFORMATION.".to_owned());
    }
    assert_eq!(last_error(), ERROR_ACCESS_DENIED);
    let identity = process_identity(child.child.as_raw_handle())?;
    let target = crate::control::process::ProcessControlTarget::automatic(
        identity.id,
        "ping.exe".to_owned(),
        identity.executable_path.clone().into(),
        identity.creation_time,
    );
    let (_, process) = crate::control::process::open_process_for_thread_control(&target, true)
        .map_err(|error| format!("Thread Priority acquisition failed: {error:?}"))?;
    let thread = test_thread_handle(child.child.id())?;
    // SAFETY: thread is a live, queryable thread owned by the disposable test process.
    let original = unsafe { GetThreadPriority(thread.raw()) };
    if original == THREAD_PRIORITY_ERROR_RETURN {
        return Err(format!(
            "GetThreadPriority failed with error {}.",
            last_error()
        ));
    }
    let expected = if original != THREAD_PRIORITY_BELOW_NORMAL {
        THREAD_PRIORITY_BELOW_NORMAL
    } else {
        THREAD_PRIORITY_LOWEST
    };
    let entry = RecoveryEntry::ThreadPriority {
        process: process_identity(process.raw())?,
        thread_id: thread_id(thread.raw())?,
        thread_creation_time: thread_creation_time(thread.raw())?,
        original,
        expected,
    };
    let mut entries = CommittedJournal::default();
    let mut pending = Vec::new();
    let mut jobs = HashMap::new();
    apply_watchdog_command(
        RecoveryCommand::Begin {
            id: 1,
            entry: entry.clone(),
        },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;
    assert_eq!(pending, [(1, entry)]);

    // SAFETY: thread is a live, queryable thread owned by the disposable test process.
    if unsafe { SetThreadPriority(thread.raw(), expected) } == 0 {
        return Err(format!(
            "SetThreadPriority failed with error {}.",
            last_error()
        ));
    }
    // SAFETY: thread remains live and is still owned by the disposable process.
    assert_eq!(unsafe { GetThreadPriority(thread.raw()) }, expected);
    apply_watchdog_command(
        RecoveryCommand::Commit { id: 1 },
        &mut entries,
        &mut pending,
        &mut jobs,
    )?;
    assert!(pending.is_empty());
    recover_journal(&entries.into_entries())?;
    // SAFETY: thread remains live and is still owned by the disposable process.
    assert_eq!(unsafe { GetThreadPriority(thread.raw()) }, original);
    Ok(())
}

#[test]
fn thread_suspension_recovery_resumes_exact_owned_count_once() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let captured = captured_test_thread(&process)?;
    let thread = thread_suspension::open_exact_thread(child.child.id(), captured)
        .map_err(|error| format!("{error:?}"))?;
    let original = captured.suspend_count;
    let expected = original
        .checked_add(1)
        .ok_or_else(|| "Disposable thread suspend count overflowed.".to_owned())?;
    assert_eq!(
        thread_suspension::suspend_once(&thread).map_err(|error| format!("{error:?}"))?,
        u32::from(original)
    );
    let entry = RecoveryEntry::ThreadSuspension {
        process: process_identity(process.raw())?,
        thread_id: captured.id,
        thread_creation_time: captured.creation_time,
        original_suspend_count: original,
        expected_suspend_count: expected,
    };

    recover_journal(&[entry])?;

    assert_eq!(
        thread_suspension::exact_suspend_count(process.raw(), captured.id, captured.creation_time,)
            .map_err(|error| format!("{error:?}"))?,
        original
    );
    Ok(())
}

#[test]
fn thread_suspension_recovery_leaves_identity_mismatch_unchanged() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let captured = captured_test_thread(&process)?;
    let thread = thread_suspension::open_exact_thread(child.child.id(), captured)
        .map_err(|error| format!("{error:?}"))?;
    let original = captured.suspend_count;
    let expected = original
        .checked_add(1)
        .ok_or_else(|| "Disposable thread suspend count overflowed.".to_owned())?;
    thread_suspension::suspend_once(&thread).map_err(|error| format!("{error:?}"))?;

    recover_journal(&[RecoveryEntry::ThreadSuspension {
        process: process_identity(process.raw())?,
        thread_id: captured.id,
        thread_creation_time: captured.creation_time.wrapping_add(1),
        original_suspend_count: original,
        expected_suspend_count: expected,
    }])?;
    assert_eq!(
        thread_suspension::exact_suspend_count(process.raw(), captured.id, captured.creation_time,)
            .map_err(|error| format!("{error:?}"))?,
        expected
    );
    Ok(())
}

#[test]
fn thread_suspension_recovery_leaves_conflicting_count_unchanged() -> Result<(), String> {
    let child = DisposableChild::spawn()?;
    let process = child.process_handle()?;
    let captured = captured_test_thread(&process)?;
    let thread = thread_suspension::open_exact_thread(child.child.id(), captured)
        .map_err(|error| format!("{error:?}"))?;
    let original = captured.suspend_count;
    let expected = original
        .checked_add(1)
        .ok_or_else(|| "Disposable thread suspend count overflowed.".to_owned())?;
    let conflicting = original
        .checked_add(2)
        .ok_or_else(|| "Disposable thread suspend count cannot be raised twice.".to_owned())?;
    thread_suspension::suspend_once(&thread).map_err(|error| format!("{error:?}"))?;
    thread_suspension::suspend_once(&thread).map_err(|error| format!("{error:?}"))?;
    recover_journal(&[RecoveryEntry::ThreadSuspension {
        process: process_identity(process.raw())?,
        thread_id: captured.id,
        thread_creation_time: captured.creation_time,
        original_suspend_count: original,
        expected_suspend_count: expected,
    }])?;
    assert_eq!(
        thread_suspension::exact_suspend_count(process.raw(), captured.id, captured.creation_time,)
            .map_err(|error| format!("{error:?}"))?,
        conflicting
    );
    Ok(())
}

#[test]
fn thread_suspension_recovery_ignores_an_exited_process() -> Result<(), String> {
    let entry = {
        let child = DisposableChild::spawn()?;
        let process = child.process_handle()?;
        let captured = captured_test_thread(&process)?;
        let original = captured.suspend_count;
        RecoveryEntry::ThreadSuspension {
            process: process_identity(process.raw())?,
            thread_id: captured.id,
            thread_creation_time: captured.creation_time,
            original_suspend_count: original,
            expected_suspend_count: original
                .checked_add(1)
                .ok_or_else(|| "Disposable thread suspend count overflowed.".to_owned())?,
        }
    };

    recover_journal(&[entry])
}

#[test]
#[ignore = "uses the undocumented JobObjectFreezeInformation contract; run in explicit Windows integration QA"]
fn suspended_job_recovery_thaws_descendants_after_the_recorded_root_exits() -> Result<(), String> {
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    let system32 = Path::new(&system_root).join("System32");
    let command = system32.join("cmd.exe");
    let ping = system32.join("ping.exe");
    let wide_command = command
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut command_line = "cmd.exe /D /C start \"\" /B \""
        .encode_utf16()
        .chain(ping.as_os_str().encode_wide())
        .chain("\" 127.0.0.1 -n 15 -w 1000".encode_utf16())
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_information = PROCESS_INFORMATION::default();
    // SAFETY: all pointers reference live, correctly sized buffers; the mutable command line
    // is terminated UTF-16 and the returned handles are owned by this test.
    let created = unsafe {
        CreateProcessW(
            wide_command.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process_information,
        )
    };
    if created == 0 {
        return Err(format!(
            "CreateProcessW(test root) failed with error {}.",
            last_error()
        ));
    }
    let process = WinHandle::new(process_information.hProcess);
    let thread = WinHandle::new(process_information.hThread);
    let dispose = |error| dispose_suspended_test_root(&process, error);
    let identity = process_identity(process.raw()).map_err(dispose)?;
    let name = suspension_job_name(identity.id, identity.creation_time);
    let created = job::create_job(&name).map_err(|error| {
        dispose(format!(
            "Creating the disposable Job Object failed ({error:?})."
        ))
    })?;
    if created.already_existed {
        return Err(dispose(
            "The disposable Job Object already exists.".to_owned(),
        ));
    }
    let job = created.handle;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: this newly created job is owned by the test and limits uses the documented layout.
    if unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(dispose(format!(
            "Arming disposable Job Object cleanup failed with error {}.",
            last_error()
        )));
    }
    job::assign_process(&job, &process, identity.id).map_err(|error| {
        dispose(format!(
            "Assigning the disposable Job Object failed ({error:?})."
        ))
    })?;
    let cleanup = FrozenJobCleanup { job };
    let retained = open_job(&name, JOB_OBJECT_SET_ATTRIBUTES)?;
    // SAFETY: thread is the suspended primary thread created above and has not been resumed.
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        return Err(format!(
            "ResumeThread(test root) failed with error {}.",
            last_error()
        ));
    }
    // SAFETY: process is a live disposable handle; this bounded wait retains no pointer.
    if unsafe { WaitForSingleObject(process.raw(), 5_000) } != WAIT_OBJECT_0 {
        return Err("The disposable Job Object root did not exit in time.".to_owned());
    }
    let active_processes = || -> Result<u32, String> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: cleanup owns the live Job Object handle and accounting is writable for the
        // exact information-class buffer size.
        if unsafe {
            QueryInformationJobObject(
                cleanup.job.raw(),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(format!(
                "QueryInformationJobObject failed with error {}.",
                last_error()
            ));
        }
        Ok(accounting.ActiveProcesses)
    };
    if active_processes()? == 0 {
        return Err("The disposable root did not leave an inherited child in the job.".to_owned());
    }
    let mut freeze = JobObjectFreezeInformation::new(true);
    // SAFETY: job is live and freeze is writable for exactly the supplied structure size.
    if unsafe {
        SetInformationJobObject(
            cleanup.job.raw(),
            JOB_OBJECT_FREEZE_INFORMATION_CLASS,
            (&mut freeze as *mut JobObjectFreezeInformation).cast(),
            std::mem::size_of::<JobObjectFreezeInformation>() as u32,
        )
    } == 0
    {
        return Err(format!(
            "SetInformationJobObject(freeze) failed with error {}.",
            last_error()
        ));
    }
    if active_processes()? == 0 {
        return Err("The disposable descendant exited before the job was frozen.".to_owned());
    }

    let missing = recover_journal(&[RecoveryEntry::SuspendedJob {
        name: name.clone(),
        process: identity.clone(),
    }]);
    assert!(missing.is_err_and(|error| error.contains("no retained handle")));

    // Use an alias that cannot be opened by name to exercise only the held job handle.
    let replay_name = format!("{name}.replay-fixture");
    let entry = RecoveryEntry::SuspendedJob {
        name: replay_name.clone(),
        process: identity,
    };
    let jobs = HashMap::from([(replay_name, retained)]);
    let entries = std::slice::from_ref(&entry);
    recover_journal_keys(entries, &mut JournalReplay::default(), |entry, key| {
        recover_entry(entry, key, entries, entries.len(), &jobs)
    })?;
    // The frozen descendant can finish only after recovery thaws it. Observe that progress
    // while cleanup still owns the job, before its Drop implementation can thaw anything.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if active_processes()? == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("The recovered Job Object descendant did not finish in time.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct PowerPlanCleanup {
    original_guid: String,
    disposable_guid: Option<String>,
}

impl PowerPlanCleanup {
    fn restore_and_delete(&mut self) -> Result<(), String> {
        set_active(&self.original_guid)?;
        if let Some(guid) = self.disposable_guid.as_deref() {
            crate::power::powercfg::delete_plan(guid)?;
            self.disposable_guid = None;
        }
        Ok(())
    }
}

impl Drop for PowerPlanCleanup {
    fn drop(&mut self) {
        let _ = set_active(&self.original_guid);
        if let Some(guid) = self.disposable_guid.take() {
            let _ = crate::power::powercfg::delete_plan(&guid);
        }
    }
}

#[test]
#[ignore = "changes the machine-wide active Windows power plan; run manually on a disposable Windows session"]
fn power_plan_recovery_restores_the_original_plan_and_deletes_the_disposable_plan(
) -> Result<(), String> {
    let original_guid = active_plan()?.guid;
    let disposable_guid = crate::power::powercfg::duplicate_adaptive_plan(&original_guid)?;
    let mut cleanup = PowerPlanCleanup {
        original_guid: original_guid.clone(),
        disposable_guid: Some(disposable_guid.clone()),
    };
    crate::power::powercfg::initialize_adaptive_plan(&disposable_guid, &original_guid)?;

    set_active(&disposable_guid)?;
    recover_journal(&[RecoveryEntry::PowerPlan {
        original_guid: original_guid.clone(),
        expected_guid: disposable_guid,
    }])?;
    assert!(active_plan()?.guid.eq_ignore_ascii_case(&original_guid));
    cleanup.restore_and_delete()?;
    Ok(())
}
