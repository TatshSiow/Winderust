# Watchdog and process safety APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## Keep Running

Policy lives in `src/features/watchdog/keep_running.rs`; the bounded
worker and intake ordering live in `src/runtime/automation/keep_running.rs`.
Within `src/runtime/automation/keep_running/`, `observations.rs` checks retained
handles and conflicting rules. `launch.rs` requests fresh scans before preparation
and reservation. `native.rs` adapts those requests to the control layer.
`src/control/keep_running.rs` applies the shared protected-process and exact-target
acquisition checks. The raw boundary is `src/platform/windows/keep_running.rs`.

- [GetShellWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getshellwindow)
  selects the actual shell, without enumerating substitute Explorer processes.
  Launch window-station/desktop names come from `GetProcessWindowStation`,
  `GetThreadDesktop`, and `GetUserObjectInformationW`. Retained shell and member
  handles must agree on ordinary user/logon/session/token facts. This does not
  establish which desktop each observed app originally used.
- [GetTokenInformation](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation)
  supplies SID, authentication ID, session, integrity, elevation, AppContainer,
  UIAccess, groups, privileges, and restricting SIDs. Fixed queries use their
  specific native output types. Counted data and SIDs must fit within the exact
  response length. An elevated caller's [linked token](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_linked_token)
  must bind to the selected ordinary shell. This conservative
  comparison does not prove arbitrary token equivalence. It changes no token
  privileges and calls no token-based process-creation API.
- [CreateEnvironmentBlock](https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-createenvironmentblock)
  builds a fresh shell-user environment with inheritance disabled. Explicit
  executable and literal arguments go to
  [CreateProcessW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw).
  `src/platform/windows/keep_running.rs::prepare` supplies the resolved
  executable's parent folder as `lpCurrentDirectory`.
  No shell expansion, command-line discovery, or Winderust environment inheritance
  is used. Creation is suspended at Normal priority with no inherited handles.
- [UpdateProcThreadAttribute](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)
  supplies the selected parent and atomic Job List. A private unnamed job starts
  with `KILL_ON_JOB_CLOSE | BREAKAWAY_OK`. The root requests no breakaway and does
  not modify inherited jobs. Native verification covers its token object DACL
  and mandatory label, executable, retained identity, context, priority, and job.
- Keep Running compares the DACL and mandatory-label ACL as borrowed bytes from
  the self-relative [GetKernelObjectSecurity](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-getkernelobjectsecurity)
  response. The [ACL](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-acl)
  header and full byte length must fit the returned descriptor size.
- `ResumeThread` runs once. Successful clearing of the private job's kill flag is
  irreversible acceptance; later readback or publication failure cannot authorize
  termination. Explicit disposal targets only the exact unaccepted created root,
  then confirms exit through its retained synchronization handle. Accepted-member
  observation duplicates that same process object, avoiding a PID-reopen race.
- [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)
  define nested-job and breakaway behavior. Ordinary descendants may remain in
  the private job; explicit breakaway children can escape it. Cleanup is not a
  descendant rollback guarantee. Kill-on-close protects the provisional root only
  while armed; it cannot make native disarm and result publication atomic.
- Toolhelp enumeration inspects accessible candidates and uses
  [CompareStringOrdinal](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal)
  on the original UTF-16 filenames for path rules. Name rules use the shared
  filename matcher on the candidate and require agreement with the verified
  image basename. The explicit launch path still receives the pinned file-identity
  check. Inspection failures for a possible match
  leave absence unknown. Resolved aliases use volume serial
  plus [FILE_ID_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)
  file ID. The control layer checks retained members against the same verified
  file identity used by the scan. An inaccessible differently named alias cannot
  be ruled out, and a path's current file identity does not prove an unchanged
  loaded image section.
  Manual Stop and Stop Process Tree use the same retained-member verification
  to match a hard-link alias against a rule's pinned executable identity.
  In an ordinary pass with multiple enabled rules, Keep Running reads each
  catalog row once and retains its raw name, readback, or failure until the
  pass ends. The cache holds no process handles. The scans before preparation
  and launch reservation each re-enumerate and verify independently.
  Retained exact process handles, not missing enumeration, prove member exit.

No undocumented token layouts, privilege enabling, service/session launch,
credentials, or crash-helper launch recovery are used. Console apps, custom
token changes, shell replacement, and unusual inherited jobs require separate
compatibility evidence; unsupported contexts fail closed.

## Instance Limits

The optional preview reuses the existing verified read-only membership and cycle foreground PID.
Only exact path spelling, PID and creation time leave the collector for preview. It retains no native handle,
opens no second catalog and never requests mutation rights.

The [model](../src/config/instance_limits.rs) checks the limit, [path syntax](../src/config/executable_validation.rs)
and reserved Winderust name first. Each remaining exact path needs a fresh self lookup from the
[Windows identity reader](../src/platform/windows/executable_identity.rs). Failed lookups, unsupported Unicode
in the current path and failed ordinal comparisons stop validation. Instance Balancing shares the fallible
ordinal comparison for duplicates and requires no self lookup.

For name rules, [`instance_limits_paths`](../src/platform/windows/executable_identity.rs) compares observed
installations and prior incident paths. Identical spellings after slash normalization need no file access.
Case variants require both `std::fs::canonicalize` calls to succeed. Compare the resolved spellings exactly.
A failed lookup leaves the comparison unresolved, including two failures on ASCII variants.
This rule applies only to observed installation paths. Exact selectors retain their ordinal comparison and
final-path checks.

`src/platform/windows/instance_limits.rs` owns the read-only catalog, path, token
and liveness queries. `src/control/instance_limits.rs` applies shared protected-process checks on the same retained
handle. The native result retains exact PID, creation time, observed image path and observation handle after a
final liveness check. `collect_selector_members` preserves those observations for Instance Balancing.
For Instance Limits, `collect_counts` exposes totals and observed path strings. Runtime consumes this
evidence before committing the sample, releasing each handle during projection. Scope is sampled during
acquisition, so retained membership alone does not authorize a later process
mutation. `member_state` refreshes retained-handle liveness and current SID/session scope for Instance Balancing,
distinguishing confirmed exit from a known scope mismatch or unavailable evidence. The balancing producer repeats
complete catalog/topology/eligibility preparation before a group plan and rechecks each retained member before the
shared mutation preflight. These sampled reads do not make a native group update atomic. Policy lives in
`src/features/watchdog/instance_limits.rs`; runtime intake and notification
ordering live in `src/runtime/automation/instance_limits.rs`.

- Counts use [SystemBasicProcessInformation](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#systembasicprocessinformation) through `src/platform/windows/basic_snapshot.rs`. Each raw UTF-16 name reaches the count reader before display filtering. An unsupported query, invalid record layout or missing idle or current PID triggers a fresh Toolhelp read. Instance Balancing always uses Toolhelp.
- The [idle process](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess) has PID 0. The adapter uses the observed Toolhelp label `[System Process]` for that PID so matching selectors still encounter an unqueryable candidate. The label is a Windows convention without a documented spelling guarantee.
- Both the basic reader and [PROCESSENTRY32W](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w) supply candidate executable filenames. Missing, malformed, unterminated or potentially truncated names cannot prove absence. Windows does not guarantee spelling equivalence across aliases and renames. A discovered contradiction invalidates the entire pass.
- [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) with flags zero supplies the Win32 full image path, using limited-query access. [CompareStringOrdinal](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal) compares explicit UTF-16 lengths with ordinal case ignoring; zero is an error. Name selectors match the verified image basename. Slash normalization does not resolve aliases or identify files.
- [GetFinalPathNameByHandleW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew) checks the selected file's normalized DOS path through a read-attributes handle shared for read, write and deletion. Only documented extended DOS/UNC prefixes are converted for comparison. A different resolved spelling is unavailable, rather than silently changing the rule. Hardlink file IDs are never merged.
- [GetTokenInformation](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation) reads TokenUser and TokenSessionId with TOKEN_QUERY. Caller and candidate must agree on SID and session. No authentication-ID, integrity, elevation, restriction, AppContainer or UIAccess equality is required for this read-only count.
- [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) with zero timeout verifies liveness through a SYNCHRONIZE handle. Query-only fallback can rule out a known different path or scope, but STILL_ACTIVE cannot prove liveness because it is also a possible exit code. Exact PID/creation keys and retained handles avoid PID-only joins; the catalog is still non-atomic.

No privilege enabling, process mutation, launch prevention or recovery journal is involved. Ordinary/elevated local
fixtures establish a bounded compatibility claim; UNC, unusual filesystem naming, process renames and actual PID
reuse need separate controlled evidence.

## Resource Thresholds notifications and termination

- `src/backend/tray.rs::show_notification` uses [Shell_NotifyIconW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw) with `NIM_MODIFY` and `NIF_INFO | NIF_SHOWTIP` on the existing `(HWND, uID)` registration. [NOTIFYICONDATAW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw) uses `NIIF_WARNING` for Warning and `NIIF_ERROR` for Critical; these are severity styles, not an alarm or a bypass of Windows notification preferences. Fixed UTF-16 fields stay terminated without splitting surrogate pairs. `NIN_BALLOONUSERCLICK` requests restoration of the workspace. An atomic published tray-host HWND is cleared on invalidation/drop; Shell failure is returned and logged. No undocumented Windows contract is used.
- Resource Thresholds, Instance Limits, and Keep Running share this adapter.
  `src/ui/lifecycle.rs::sync_icon` derives tray registration from saved,
  enabled rules that can send alerts. Each feature checks its rule's notification
  policy before requesting delivery.
- [Runtime](../src/runtime/automation/resource_thresholds.rs) supplies the catalog, verified image reader and
  resource batch to [Policy](../src/features/watchdog/resource_thresholds.rs). Exact path selectors can request
  a missing image only for a known generation. The image reader checks the creation time on the opened handle.
  An unavailable path comparison stays unresolved for this pass. Each CPU delta belongs to one generation.
  Combined working sets may count shared pages more than once.
- [Dispatch](../src/runtime/automation/runner/resource_thresholds.rs) submits configured termination requests
  to [Control](../src/control/process_termination.rs), which owns the
  [TerminateProcess](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess)
  adapter. Before termination, the controller verifies the entire target batch again, including PID, creation
  time, name, path, critical and protected status, recovery helper exclusion, session policy and access rights.
  Sampled identity alone cannot authorize a mutation.

## Resource Thresholds app restart

`src/control/process_restart.rs` owns restart preflight, exact-instance termination, bounded exit waits, and one replacement. `src/control/process.rs` reuses identity/protection/Windows access checks with query/terminate/synchronize/create-process rights and additionally requires a known current Windows session and non-service account. Restart deliberately rejects other sessions even when cross-session process control is enabled.

Before reserving a restart cooldown, `src/runtime/automation/runner/resource_thresholds.rs` checks the
incident's targets through `src/control/suspension.rs`. The controller verifies
each target's identity with an observation handle and uses the existing
[IsProcessInJob](https://learn.microsoft.com/en-us/windows/win32/api/jobapi/nf-jobapi-isprocessinjob)
adapter against jobs App Suspension has frozen, including jobs awaiting a thaw
retry. This detects inherited membership through the target's own process
handle. A match or verification failure stops Restart before pausing Keep
Running or creating a replacement.
Resuming the new primary thread would leave an inherited job freeze in effect.

After [preparing with `CREATE_SUSPENDED`](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags),
`src/control/process_restart.rs` asks the runtime to authorize stopping the original
processes. If policy or session state now forbids the restart, the controller stops
the suspended replacement and verifies its exit through the retained handle. The
original handles receive no termination requests.

`src/platform/windows/process_restart.rs` queries the oldest captured instance's token through [OpenProcessToken](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocesstoken), verifies a common Windows logon through [TOKEN_STATISTICS.AuthenticationId](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_statistics), and uses [CreateEnvironmentBlock](https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-createenvironmentblock) without inheriting Winderust's environment. [UpdateProcThreadAttribute](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute) supplies PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, whose documented inheritance includes the parent's token, affinity, priority, and job. [CreateProcessW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw) uses EXTENDED_STARTUPINFO_PRESENT and CREATE_SUSPENDED to prepare the exact explicit executable before any original process is stopped. Its parent directory is the working directory. No executable arguments are restored. No alternate-user, elevation, or unrestricted-job fallback is allowed. Failure to prepare leaves the original app running. A captured process may exit between preflight and termination. [TerminateProcess](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess) then returns ERROR_ACCESS_DENIED even through its retained valid handle.

`src/control/process_restart.rs` accepts a failed stop only when a zero-time wait on the same handle confirms exit. [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) uses one shared two-second budget for accepted termination requests. A stop or wait failure cancels the replacement and reduces the remaining exit checks to zero-time polls. Failure feedback counts only confirmed exits. Same-cycle Resource Thresholds deduplication covers both accepted termination requests and confirmed exits. [ResumeThread](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-resumethread) must consume the single creation-time suspension. Failure before resume destroys the owned suspended replacement through the existing termination adapter. Process-creation and resume success do not guarantee application initialization or restored documents.

With Restore affinity before restart enabled, `src/control/cpu_allocation/restart_affinity.rs`
releases the validated parent's confirmed Adaptive Engine hard-affinity assignment before the
restart platform prepares the replacement. The coordinator reuses its exact identity,
ownership and readback checks. The prepared replacement inherits from that parent through
the existing [process inheritance](https://learn.microsoft.com/en-us/windows/win32/procthread/inheritance)
mechanism and remains subject to Windows job and process restrictions.

Parent-token inheritance does not preserve the new token object's security descriptor. An elevated creator can produce a high-label token object for an unelevated browser, which was verified to make Vivaldi exit after a successful resume. Before stopping originals, the restart adapter reads the source token's DACL and mandatory label with [GetKernelObjectSecurity](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-getkernelobjectsecurity), confirms a distinct replacement TOKEN_STATISTICS.TokenId, and applies only those fields to the owned suspended replacement's primary token with [SetKernelObjectSecurity](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-setkernelobjectsecurity). The original token is never modified. [SECURITY_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/secauthz/security-information) specifies READ_CONTROL for both queries, WRITE_DAC for the DACL update, and WRITE_OWNER for the mandatory-label update; LABEL_SECURITY_INFORMATION does not request the full audit SACL. Failure cancels the replacement before any original is stopped. This token-object security behavior is an empirically validated Windows boundary, not an additional guarantee of PROC_THREAD_ATTRIBUTE_PARENT_PROCESS. The native regression compares both fields using owned suspended test processes with a lower token-object label; neither test child executes.

## Memory Trim

[Bulk Memory Trim](../src/runtime/automation/memory_trim.rs),
[Resource Thresholds](../src/runtime/automation/runner/resource_thresholds.rs) and the
[Process List command](../src/runtime/automation/runner.rs) use the same
[controller](../src/control/memory_trim.rs). Each trim reopens the target and checks
the minimum working set on the handle used for the irreversible operation.

| API | Used for | Reference |
| --- | --- | --- |
| `GlobalMemoryStatusEx` | `src/platform/windows/system_memory.rs` reads the physical memory load percentage for bulk Memory Trim. A failed read breaks idle qualification. | https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-globalmemorystatusex |
| `GetProcessTimes`, `QueryFullProcessImageNameW` | With focus exclusion enabled, Memory Trim uses the foreground image associated with the current catalog generation. When the catalog has no image, `src/foreground/process_list.rs::observed_process_executable_path` confirms the observed creation time and reads the image on one query handle. Trimming pauses if this image is unavailable. | [Times](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) / [Image path](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) |
| `EnumWindows`, `IsWindowVisible`, `IsIconic` | With visible-window exclusion enabled, Runtime uses the [pass-local window inventory](../src/runtime/observations/priority_windows.rs) and shares Process Priority's PID and executable-path protection. Trimming pauses if the inventory is unavailable. | [EnumWindows](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows) / [IsWindowVisible](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-iswindowvisible) / [IsIconic](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-isiconic) |
| `K32GetProcessMemoryInfo` | The controller measures the working-set reduction on the same handle. A failed post-trim query leaves the reduction unknown. A successful read can report zero. | https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo |
| `SetProcessWorkingSetSize` | `src/platform/windows/memory_trim.rs` alone passes `SIZE_T(-1)` for both bounds to remove as many pages as possible. `MemoryTrimController` supplies a handle with exact creation/path identity, critical/PPL, current-session policy, and `PROCESS_SET_QUOTA` validation immediately before the irreversible call. | https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-setprocessworkingsetsize |

## Service host detection

`src/platform/windows/service_hosts.rs` opens the local Service Control Manager with
`SC_MANAGER_ENUMERATE_SERVICE` and reads active `SERVICE_WIN32` service process IDs.
The adapter pages aligned `SC_ENUM_PROCESS_INFO` buffers within the documented 256 KiB limit and closes its SCM
handle. Windows may omit services when the caller lacks
`SERVICE_QUERY_STATUS`. `src/runtime/observations.rs` lazily shares the enumeration
result within the current reconciliation pass. Adaptive Engine uses it for eligible policies with Exclude service hosts on. Priority Control defaults and bulk Memory Trim also require a known non-service account and a nonzero session. An enumeration failure withdraws guarded Adaptive Engine and default Priority Control claims and pauses bulk trimming. Policy selection still precedes exact-target validation and Windows access checks. [OpenSCManagerW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-openscmanagerw) · [EnumServicesStatusExW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-enumservicesstatusexw) · [CloseServiceHandle](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-closeservicehandle)
