# CPU Limiter and App Suspension APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## CPU Limiter duty cycling

CPU Limiter defaults for the selected power profile target 1% to 100% Allowed CPU Time for Focus, Visible Window,
and Background app groups within a fixed 100 ms cycle. Each rule tier can use Profile Limit for Winderust's
matching target, Custom for its own 1% to 100% target, or No Time Cap to turn off the cap for that tier. Winderust
schedules duty cycling only for targets below 100%. This is wall-clock duty cycling, not processor affinity and not
Windows Job Object CPU-rate control. During the awake phase the app may use any processors Windows schedules for
it; during the frozen phase its selected backend prevents execution. Future child processes normally join the
primary Job Object backend. At very low values, timer and freeze/thaw transition latency can raise observed CPU use
above the target, so those settings are approximate.

Before assigning a matched child its own limiter job, the shared suspension controller revalidates the child and
uses `IsProcessInJob` against each active Winderust ancestor job identified by the verified process snapshot. A
child already covered by that job keeps the ancestor's duty cycle and does not receive a nested limiter job. A
pre-existing or breakaway child that is not a member still receives its own exact job.

Job Object acquisition remains primary. Only `SuspensionError::NotSupported`, which identifies an incompatible
existing Job Object, selects the private fallback in
`src/control/cpu_limiter/thread_fallback.rs`; access-denied, exited, protected, reused, and
unverifiable targets remain failures. App Suspension remains Job-only. The fallback captures exact thread IDs,
creation times, and baseline suspend counts through
`src/platform/windows/thread_suspension.rs`, owns exactly one suspend-count increment per thread,
and refuses conflicting counts. Each frozen worker batch freezes known threads, takes one Toolhelp inventory for
all due fallback processes, and Process-Snapshots only processes with unknown thread IDs before adopting them.

The external watchdog records each exact thread before suspension and calls `ResumeThread` once only when process
identity, thread identity, and the current count all match the recorded owned increment. It checks the previous
count returned by Windows to confirm it released that increment. A conflicting return leaves the release
unconfirmed and closes replay for that thread key because the operation may already have changed the count.
Ordinary awake phases retain the recovery entry; final release thaws before forgetting it. CPU Limiter target
refresh and process appearance discovery stay at a one-second maximum while a valid limiter rule is active,
including hidden and Adaptive Engine modes.

`src/control/cpu_limiter.rs` owns one worker and every target schedule.
`src/platform/windows/cpu_limiter.rs` owns the high-resolution waitable timer, command event, and
multi-object wait. `src/control/suspension.rs` owns exact-process Job Object acquisition and combines CPU Limiter
and App Suspension owner phases into one effective frozen state. Recovery stays armed across limiter duty cycles
and is forgotten only after the last owner releases the job.

The opt-in mechanism comparison in `src/runtime/benchmark/cpu_limiter.rs` uses these production controllers and the CPU allocation coordinator on disposable child processes. It reads process CPU time through the existing [`GetProcessTimes`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) adapter, brackets counter reads with a monotonic clock, and verifies exact baseline affinity/CPU Sets restoration before each child exits. It adds no native mutation adapter or automatic CPU Limiter policy.

`src/platform/windows/runtime_benchmark.rs`, gated by `runtime-benchmark`, adds
read-only accounting diagnostics. It borrows the worker's retained compute-thread
`JoinHandle`s and queries its current handler-thread pseudo-handle with
[`GetThreadTimes`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes). Pseudo-handles are never owned or closed. The host records the existing
`src/cpu.rs::PerProcessorUsageMonitor` result as whole-system busy time, preserving
an unavailable observation or processor-count mismatch rather than substituting zero. These counters do not
establish per-thread processor residency.

Each worker also queries `IsProcessInJob` and [`QueryInformationJobObject`](https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject) with a null job handle before and after restraint. A null handle selects the calling process's immediate job. The adapter retains native query errors and interprets the [`JOBOBJECT_CPU_RATE_CONTROL_INFORMATION`](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_cpu_rate_control_information) union only for its enabled mode. Disabled or conflicting modes supply no rate interpretation. Weight, minimum/maximum rates, and hard-cap rates stay distinct. Ancestor-job limits remain unknown: [nested job CPU limits](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs) can apply beyond the queried job. Diagnostics neither change nor bypass them.

| API or behavior | Used for | Reference |
| --- | --- | --- |
| `CreateWaitableTimerExW` | Creates the worker's high-resolution waitable timer with `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createwaitabletimerexw |
| `SetWaitableTimer` | Arms one relative deadline for the next target phase transition. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-setwaitabletimer |
| `WaitForMultipleObjects` | Waits for either the next timer deadline or a target/shutdown command. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitformultipleobjects |
| `SetInformationJobObject` | Applies the compatibility-sensitive Job Object freeze/thaw operation shared with App Suspension. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-setinformationjobobject |
| `IsProcessInJob` | Confirms whether a matched child is already covered by an active Winderust ancestor job before creating another limiter job. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi/nf-jobapi-isprocessinjob |
| Job Objects | Documents default child membership and Job Object lifetime. | https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects |
| Nested Jobs | Documents that assigning a process already in a job can create a nested hierarchy, which CPU Limiter avoids for an already-covered child. | https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs |
| `PssCaptureSnapshot`, `PssWalkSnapshot`, and `PSS_THREAD_ENTRY` | Captures exact thread identity and baseline suspend counts when preparing or extending a fallback target. The fallback opens the exact process through `open_process_for_thread_snapshot` with `PROCESS_QUERY_INFORMATION`; limited query access returned access denied in a disposable-process integration test. The watchdog already uses full query access for suspend-count recovery. | [Capture](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psscapturesnapshot) / [Walk](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psswalksnapshot) / [Entry](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/ns-processsnapshot-pss_thread_entry) |
| `SuspendThread` / `ResumeThread` | Adds and removes exactly one CPU Limiter-owned suspend-count increment after recovery is armed. | [Suspend](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-suspendthread) / [Resume](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-resumethread) |
| `OpenThread` / `WaitForSingleObject` | `src/platform/windows/thread_suspension.rs` opens each exact CPU Limiter fallback thread with `THREAD_SYNCHRONIZE` after selecting its captured identity. A zero-timeout wait on the retained handle detects exit even when a thread returns 259. Crash recovery opens its exact thread with query and suspend/resume rights. | [OpenThread](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openthread) / [Wait](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) / [Exit code 259](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodethread) |

## App Suspension

Winderust App Suspension is manual Win32 Job Object freezing. It is not the same as Windows-managed UWP app
suspension shown by Task Manager for some Store apps.

### App Suspension implementation

See [freeze ownership](architecture.md#process-actions-timers-and-suspension) and
[rule policy](runtime-suspension.md).
`src/runtime/automation/app_suspension/wake_activity.rs` requests audio and network evidence
only for enabled targets. `src/backend/crash_recovery.rs` holds jobs independently.

Control owns TCP counter enrollment in `src/platform/windows/tcp_statistics.rs`.
For each eligible connection Runtime requests [IPv4 enrollment](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-setpertcpconnectionestats)
or [IPv6 enrollment](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-setpertcp6connectionestats)
immediately before reading the counters. Enrollment is best effort. Only readback
with collection enabled supplies evidence of payload activity.

Network wake reads [GetExtendedTcpTable](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable) into aligned storage with bounded size and growth retries. It checks the declared entry count against the available bytes and uses the first-row offset and stride from the [IPv4 owner PID table](https://learn.microsoft.com/en-us/windows/win32/api/tcpmib/ns-tcpmib-mib_tcptable_owner_pid) or [IPv6 owner PID table](https://learn.microsoft.com/en-us/windows/win32/api/tcpmib/ns-tcpmib-mib_tcp6table_owner_pid) layout. An incomplete table reports network detection unavailable.

### Target selection and verification

- Winderust finds selected apps from the App Suspension custom rules.
- Automatic rules and Suspend on the App Suspension page require a foreground image for the catalog generation. `catalog_process_executable_path` in `src/foreground/process_list.rs` uses the cached native path when available or checks creation time and reads the image on one handle. If the image cannot be established, new freezes pause. [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes), [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew)
- When an enabled rule has different actions for Visible Window and Background, App Suspension uses the shared
  visible-window observation described in the [CPU Allocation APIs table](windows-cpu.md#cpu-allocation-apis).
  Unavailable visibility pauses new freezes.
- When a rule candidate lacks a catalog image, `verified_process_executable_path` checks creation time and reads
  the executable path on the same query handle. A candidate whose image cannot be verified remains unresolved.

### Freeze and release

- After the delay, verify PID, creation time, path, session, service account, critical/PPL state and assignment
  rights on one handle. Assign the named job and freeze with `SetInformationJobObject`. Rules and manual actions
  share typed RuntimeCore commands. Cross-session preferences gate acquisition only.
- Release on focus. Rule removal, shutdown, Resume and recovery retain ownership checks. Process List Resume treats
  verified eligible group members without claims as resumed, leaving other owners and thaw timers untouched.
- A released member stays in its thawed job. Reuse names only after `IsProcessInJob` proves membership. Reject
  collisions.
- Retry failed thaw with bounded delay. After thaw, report thawed even if journal cleanup remains. Retry cleanup
  alone on subsequent passes. Prune records after compensation removes ownership.
- App switching temporarily thaws top-level window owners. Taskbar or tray interactions can thaw all App Suspension
  jobs, including windowless apps. Repeated interactions retain the existing interval.

Network wake in `src/platform/windows/tcp_activity.rs` enumerates IPv4 and IPv6 TCP connections with their owning PIDs. It returns counters only when the EStats query succeeds and `EnableCollection` is set.
Observe computes per-connection payload deltas in `src/runtime/observations/tcp_activity.rs`.
Policy applies the configured thresholds in `src/features/watchdog/app_suspension/wake.rs`. [TCP tables](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable), [IPv4 counters](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getpertcpconnectionestats), [IPv6 counters](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getpertcp6connectionestats)

### Job Object freeze APIs

| API | Used for | Reference |
| --- | --- | --- |
| `OpenProcess` | Opens the exact target with query, `PROCESS_SET_QUOTA`, and `PROCESS_TERMINATE`; Winderust first attempts to include `SYNCHRONIZE` but does not require it because the owned Job Object, not root-process liveness, governs restoration. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess |
| `CreateJobObjectW` | `src/platform/windows/job.rs` creates the instance-bound named job, or reopens its still-live exact name after a prior thaw/release; each controller permits existing-name reuse only after exact membership validation. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-createjobobjectw |
| `AssignProcessToJobObject` | The adapter assigns the controller-validated exact target process to Winderust's private job object. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-assignprocesstojobobject |
| `IsProcessInJob` | The adapter checks exact membership and whether an assignment failure reflects a process already constrained by another job; controller policy fails closed. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi/nf-jobapi-isprocessinjob |
| `SetInformationJobObject` | The adapter is the sole normal freeze/thaw writer for the controller; crash recovery retains an independent replay path using the same shared layout contract. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-setinformationjobobject |
| `QueryInformationJobObject` | `src/platform/windows/job.rs` reads `JobObjectBasicAccountingInformation` on the owned Job. App Suspension uses a successful zero-active count to retire a Process List freeze whose members have exited. Shared CPU Limiter ownership keeps its own cleanup path. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject |
| Job Objects | Documents that children normally join their parent's job and that a job persists until its last handle closes and all associated processes terminate. This is why recovery thaws the helper-held job even after the recorded root exits. | https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects |

Compatibility note: `SetInformationJobObject` is public, but Microsoft does not document information class 18 or
Winderust's
`JobObjectFreezeInformation` layout as a public SDK contract. Keep the class
constant, structure, freeze/thaw call sites, and layout test aligned between
`platform/windows/suspension.rs` and `backend/crash_recovery.rs`; revalidate
this boundary against supported Windows versions when it changes.

Winderust keeps App Suspension opt-in and limited to explicitly selected apps because freezing a process is
disruptive by design. The shared built-in process list also blocks Windows shell, input, and UWP lifecycle
processes such as `SearchApp.exe`, `SearchHost.exe`, and `SystemSettings.exe`, even if App Suspension custom rules
match them.

### Safety and filtering APIs

| API | Used for | Reference |
| --- | --- | --- |
| `std::process::id` | Gets Winderust's own process ID so Winderust never suspends itself. | https://doc.rust-lang.org/std/process/fn.id.html |
| `ProcessIdToSessionId` | Captures the session suffix/fallback shown in the Process List User column, enforces same-session targeting when Allow cross-session process control is disabled, and keeps Session 0 outside App Suspension. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-processidtosessionid |
| `WaitForSingleObject` | `src/platform/windows/process.rs` polls the verified process handle with `PROCESS_SYNCHRONIZE` and a zero timeout before Process List Resume accepts an already-unmanaged target. A signaled handle establishes exit even when the process returns `STILL_ACTIVE` as its exit code. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject |
| `IsProcessCritical` | Marks Windows-critical processes as `Protected system process`, excludes them from rule candidates and automation targets, and makes unverifiable targets fail closed. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-isprocesscritical |
| `OpenProcess(PROCESS_SET_INFORMATION)` | Performs a non-mutating access-right probe during process discovery. Processes that expose query metadata but deny this mutation right, including protected security services, are classified as inaccessible and excluded from process-control rules. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights |
| `GetProcessInformation(ProcessProtectionLevelInfo)` | Reads `PROCESS_PROTECTION_LEVEL_INFORMATION` during process discovery. Any level other than `PROTECTION_LEVEL_NONE` identifies a Protected Process Light target and makes it inaccessible to Winderust controls. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_protection_level_information |
| `NtQueryObject(ObjectBasicInformation)` | Reads `PUBLIC_OBJECT_BASIC_INFORMATION.GrantedAccess` from Winderust's own opened process handle so kernel security callbacks that silently strip requested rights are detected. Discovery probes `PROCESS_SET_INFORMATION`; action validation probes the operation-specific mask (`PROCESS_TERMINATE`, `PROCESS_SET_INFORMATION`, or job-assignment rights) while retaining critical/PPL checks. This API is documented by Microsoft but explicitly compatibility-sensitive; failure is treated as inaccessible. | https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryobject |
| `OpenProcessToken` | Opens each queryable process token once per enrichment with `TOKEN_QUERY` for service-account safety. Full Process List enrichment also uses the same captured SID for its User column. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocesstoken |
| `GetTokenInformation(TokenUser)` | The Process List, Instance Limits, and Keep Running share a one-call account SID read into aligned stack storage sized for the documented maximum `SE_TOKEN_USER` response. They use the SID only after checking it within the exact returned bytes. | [GetTokenInformation](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation), [SE_TOKEN_USER](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_se_token_user) |
| `IsWellKnownSid` | Makes App Suspension automation, Process List actions, and process-picker eligibility fail closed for LocalSystem, LocalService, and NetworkService process tokens while leaving unrelated process controls available. Within a single Process List refresh, `src/foreground/process_list.rs` reuses the service classification alongside a resolved account name only after reading and validating the same full SID from each process token. | https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-iswellknownsid |
| `LookupAccountSidW` | Full Process List enrichment resolves the process token SID to its account name. Each refresh reuses successful lookups by the validated SID bytes. Missing names keep the `Unavailable · S#` fallback and can be retried. Runtime and picker enrichment omit this display-only lookup. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-lookupaccountsidw |
| `IsValidSid`, `GetLengthSid` | `src/platform/windows.rs` checks the complete, aligned SID within the returned token bytes before lending it for account lookup or comparing token identities. | [IsValidSid](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-isvalidsid), [GetLengthSid](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-getlengthsid) |
| `CloseHandle` | Closes process and job handles after use. | https://learn.microsoft.com/en-us/windows/win32/api/handleapi/nf-handleapi-closehandle |
| `SetLastError` / `GetLastError` | Clears the thread error slot immediately before `CreateJobObjectW`, then captures it immediately afterward so `ERROR_ALREADY_EXISTS` cannot be confused with a stale success-path value; other failures likewise capture their error before another Win32 call. | [Set](https://learn.microsoft.com/en-us/windows/win32/api/errhandlingapi/nf-errhandlingapi-setlasterror) / [Get](https://learn.microsoft.com/en-us/windows/win32/api/errhandlingapi/nf-errhandlingapi-getlasterror) |

The full Process List catalog in `src/foreground/process_list.rs::list_processes_with_paths` reads creation time,
critical/protection state, the image path, and account data using one `PROCESS_QUERY_LIMITED_INFORMATION` handle
per process. The existing
`PROCESS_SET_INFORMATION` access probe uses a separate handle while the query
handle remains open. Windows retains the process ID until all handles close and the process object is freed. [Process IDs and handle lifetime](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_information) The running-app picker in `src/foreground/process_list.rs::list_process_candidates` uses the same query handle for image and service-account checks. The picker shows a live PID only when the process is non-critical and unprotected, has a known creation time, and its image path agrees with the snapshot filename. Control access determines which apps the picker offers as suggestions.
`observe_process_metadata` keeps the query handle open while reading the session by
PID so a returned session belongs to the same process as the handle metadata. A failed query open still allows a
best-effort session lookup for display. Process names and parent IDs come from the earlier catalog snapshot.

Implementation paths: process account/session capture and one-time target validation are in
`src/foreground/process_list.rs`; rule-driven filtering is applied by the
individual process-control managers under `src/features/`. Winderust Behaviour owns
`general.allow_cross_session_process_control`, which defaults on. Enabling it removes only the session-equality
filter: self-process protection, built-in exclusions, target identity revalidation, minimal access masks, and
Windows process DACL/protected-process enforcement remain active.

### Related Windows behavior

| Topic | Why it matters | Reference |
| --- | --- | --- |
| UWP app lifecycle | Explains Windows-managed UWP app suspension. This is the yellow pause/suspended state Task Manager can show for Store/UWP apps. Winderust App Suspension is different. | https://learn.microsoft.com/en-us/windows/uwp/launch-resume/app-lifecycle |

### Supplemental security context

These third-party articles explain risk context only; they are not API contracts or substitutes for Microsoft
documentation.

| Topic | Why it matters | Reference |
| --- | --- | --- |
| UWP lifecycle and Job Object abuse | Supports keeping App Suspension opt-in, excluding sensitive shell/UWP lifecycle processes, and avoiding broad background freezing. | https://www.orangecyberdefense.com/global/blog/threat/attack-technique-abuse-of-the-uwp-lifecycle-and-windows-job-objects |
| Remote thread hijacking | Supports avoiding memory writing, thread-context mutation, or injection-adjacent suspension behavior. | https://www.ired.team/offensive-security/code-injection-process-injection/injecting-to-remote-process-via-thread-hijacking |
