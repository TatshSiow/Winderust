# Priority and efficiency APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## Efficiency Mode

`PriorityEfficiencyController` combines EcoQoS (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED` via
`SetProcessInformation`)
and `IDLE_PRIORITY_CLASS` in one transaction. Process List reports enabled only after observing both.

### Efficiency Mode implementation

`src/control/priority_efficiency.rs` arbitrates automatic and manual claims.
`src/platform/windows/process_properties/priority_efficiency.rs` reads and converts priority and power state.
`src/platform/windows/priority_efficiency.rs` applies changes.
See [feature owners](features.md#priority-control) and
[Adaptive Engine sampling](adaptive-engine-implementation.md#runtime-behavior).

### Eligibility and application

Apply [Process Guard, identity and access checks](runtime-contracts.md#restoration-and-process-safety) plus each
producer's exclusions, foreground and window protections. CPU Pressure Restraint also protects active audio. Reopen
and verify PID, creation time and exact path before reads or writes. Capture each original property once.

### Precedence and restoration

- Priority precedence is Efficiency Mode > Process Priority > CPU Pressure Restraint. Restraint uses
  `GetPriorityClass` to verify `NORMAL_PRIORITY_CLASS` before claiming `BELOW_NORMAL_PRIORITY_CLASS` or optional
  `IDLE_PRIORITY_CLASS` with `SetPriorityClass`. Windows documents that child processes can inherit the Idle class.
  The controller restores directly managed process instances. Efficiency Mode owns automatic Power Throttling
  claims.
- It restores only while the live value still equals Winderust's expected value. An external change relinquishes
  ownership and the matching crash journal entry without overwriting the external state.
- `src/control/priority_efficiency.rs` rereads the property after the helper acknowledges Begin. When a write needs
  compensation, it checks that the live value still matches the attempted value before restoring the prior one. An
  observed external value clears the exact pending and committed journal entries together. Failed acknowledgment
  keeps release pending.
- It restores managed state when claims disappear, automation is disabled, or Winderust exits, in reverse
  successful-application order.

After confirmed helper exit, the Efficiency Mode controller can release a verified Power Throttling override
through the same adapter. It checks the last managed state and reads back the restored baseline on the exact
process.

### EcoQoS APIs

| API | Used for | Reference |
| --- | --- | --- |
| `SetProcessInformation` | `src/platform/windows/priority_efficiency.rs` applies `ProcessPowerThrottling` with `PROCESS_POWER_THROTTLING_STATE` to enable or clear EcoQoS. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation |
| `GetProcessInformation` | The same adapter reads the current `PROCESS_POWER_THROTTLING_STATE` before Winderust changes it, so the controller can restore the exact state later. It initializes `Version = PROCESS_POWER_THROTTLING_CURRENT_VERSION` before every query; zero initialization is invalid for this information class. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation |
| `PROCESS_INFORMATION_CLASS` | Defines `ProcessPowerThrottling`, the information class used for process power throttling. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ne-processthreadsapi-process_information_class |
| `PROCESS_POWER_THROTTLING_STATE` | Holds the throttling version, control mask, and state mask used for EcoQoS. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_power_throttling_state |
| Quality of Service | Explains Windows QoS levels and that `SetProcessInformation` can explicitly tag a process as EcoQoS by toggling `PROCESS_POWER_THROTTLING_EXECUTION_SPEED`. | https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service |

Important behavior from Microsoft: enabling `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` classifies the process as
EcoQoS. Windows then tries to improve power efficiency through strategies such as lower CPU frequency or more
efficient CPU cores. EcoQoS should be used for work that is not part of the foreground user experience.

### Priority APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GetPriorityClass` | `src/platform/windows/process_properties/priority_efficiency.rs` reads the existing priority class before the controller changes it. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass |
| `SetPriorityClass` | The same adapter applies the controller's effective Process Priority owner, including Idle priority as the priority half of Efficiency Mode, then restores the captured baseline. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass |
| Scheduling Priorities | Documents process priority classes such as idle and normal. | https://learn.microsoft.com/en-us/windows/win32/procthread/scheduling-priorities |

### Process access APIs

The Process Path picker uses query handles for observed images and [`GetSystemWindowsDirectoryW`](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemwindowsdirectoryw) in `src/foreground/process_list.rs` to look for installed executables whose Process Guard switch is off. A path can be available for selection before a process runs or when only query access is available. All process control features use the saved guard for their target. `src/control/process.rs` verifies the live executable path and creation time on acquisition. The retained handle still needs the Windows access for the operation and verified noncritical, unprotected status. The controller retains the exact identity for restoration.

| API | Used for | Reference |
| --- | --- | --- |
| `CreateToolhelp32Snapshot` / `PROCESSENTRY32W` | `src/runtime/observations.rs` keeps raw process rows from `src/foreground/process_list.rs` for the current catalog. Scoped path matching uses executable filenames and prior PIDs to select rows before opening query handles. A full consumer can finish reading the same rows without recapturing the snapshot or repeating earlier metadata attempts. A raw filename or PID only selects a candidate. Exact identity, path, and protection checks use the existing query paths. | [Toolhelp snapshot](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot) / [Process row](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w) |
| `OpenProcess` | `src/platform/windows/process_command.rs` accepts a command constructed by `src/control/process.rs`. `src/platform/windows/verified_process.rs` selects the access profile and checks for that operation. `src/platform/windows/process.rs` maps the profile to minimum rights and owns raw acquisition. `src/platform/windows/verified_process.rs` then verifies the target for the controller, including PID, creation time, absolute executable path, session policy, process name, critical/protected state, and operation-specific capability on that same retained handle. Other read-only discovery and recovery paths keep their independently justified openers. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess |
| `GetProcessTimes` | Captures creation time when the shared process catalog reads a row's metadata using its existing query handle. Adaptive Engine samples candidate CPU counters in `src/foreground/process_list.rs` and requires creation time to match the catalog row's generation. Without an exact-path exclusion, a candidate that still needs its executable path can use the same `PROCESS_QUERY_LIMITED_INFORMATION` handle for both `GetProcessTimes` and `QueryFullProcessImageNameW`. Typed controls revalidate creation time and exact path immediately before mutation. `src/runtime/observations.rs` sums verified foreground descendant CPU counters. When Adaptive Processor Power is the sole consumer, `src/foreground/process_list.rs` supplies an ancestry snapshot using query access only. By Running App checks the captured creation time before accepting a candidate path. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes |
| `QueryFullProcessImageNameW` | `src/platform/windows/process.rs` shares a checked image-path read across the Process List, Keep Running, Instance Limits, and crash recovery. It starts with 512 UTF-16 units on the stack, grows on `ERROR_INSUFFICIENT_BUFFER` up to 32,768 units including the terminator, and checks the returned count before converting it to a Windows `OsString`. The Process List and Keep Running preserve those code units in paths. Instance Limits rejects invalid Unicode. When `src/runtime/observations.rs` fills a fresh row with its path, the path and creation time share the metadata query handle. Path enrichment for a previously observed row checks its captured generation before accepting the result. By Running App verifies and reads the image even when the catalog contains a path. Rules in one By Running App evaluation share that read. Process mutation paths also revalidate the expected executable path on the same opened handle immediately before the change. Process Guard selects listed executable names across locations. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew |
| `CompareStringOrdinal` | Identifies potential Unicode casing aliases in `src/platform/windows/executable_identity.rs::executable_path_match` using the Windows ordinal case table. CPU Allocation (`src/features/cpu_control/cpu_allocation.rs`), By Running App (`src/features/power_plan_control/by_running_app.rs`), Sleep Prevention (`src/features/watchdog/sleep_prevention.rs`), Resource Thresholds (`src/features/watchdog/resource_thresholds.rs`), and the shared match preview (`src/application/process_rules/picker.rs`) use ordinal name matching to select candidates for full executable-path verification. Unicode casing aliases require matching canonical path readbacks before Winderust accepts a path match. | https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal |
| `GetExitCodeProcess` | After an identity-query failure, `src/platform/windows/verified_process.rs` asks `src/platform/windows/process.rs::exit_confirmed` for positive termination evidence on the same handle. Confirmed exits enter existing restoration cleanup; `STILL_ACTIVE` (including explicit exit code 259) and failed queries preserve the original identity error. Existing query rights suffice; no debug privilege or additional access is requested. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess |
| Process handles and identifiers | Documents that a process ID is valid only until process termination and can be reused, while an open handle continues to identify that process object. Winderust pairs executable-path checks with creation-time checks wherever sampled state crosses into a later mutation. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-handles-and-identifiers |
| Process Security and Access Rights | Documents the query-only `PROCESS_QUERY_LIMITED_INFORMATION` right and the `PROCESS_SET_INFORMATION` right required by `SetProcessInformation`. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights |

Winderust does not enable debug privilege. Elevated process access continues to follow the target process's Windows
access checks alongside Winderust's Process Guard, identity, minimal-access, critical-process and protected-process
checks.

## Executable identity

Exact executable-path comparisons and Process List grouping in
`src/foreground/process_list.rs` preserve whitespace in the native filename.
Windows permits distinct filenames with trailing Unicode whitespace. The extended path namespace can also preserve trailing ASCII spaces. [Windows filename whitespace](https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/file-folder-name-whitespace-characters) [Windows file namespaces](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file)

Executable name rules in By Focus, By Running App, and Resource Thresholds use the
[Windows identity reader](../src/platform/windows/executable_identity.rs) for whole-filename
comparison. It uses `CompareStringOrdinal` with the Windows uppercase table for Unicode casing and preserves
whitespace and the original Unicode spelling. Positive matches still require an observed absolute executable path.

`try_same_name` and `try_same_path` distinguish a match, a mismatch and unavailable evidence.

- Identical native paths match. Differing paths with a non-Unicode spelling stay distinct.
  Otherwise, identical spellings after separator normalization match without filesystem reads.
- A failed ordinal comparison leaves identity unresolved. For case variants, two successful
  canonicalizations must agree exactly after separator normalization. One failed read leaves
  identity unresolved. When both reads fail, only ASCII case differences qualify for the
  existing fallback match. Other case variants remain unresolved.

Live process verification and crash recovery check creation time before path identity.
An unresolved comparison blocks the operation and preserves recovery for retry. A known
generation mismatch still rejects a reused PID. By Running App reports unavailable evidence
through its existing incomplete-observation path. [Memory Trim](runtime-watchdog.md#memory-trim)
also defers trimming when it cannot check a saved exclusion.

The positive-only `same_name` and `same_path` wrappers still require a confirmed match.
Process tree confirmation and CPU Limiter path checks still use Boolean results without
distinguishing missing evidence from a mismatch.

[Visible Window Detection](runtime-priority.md#detection-and-restoration) tracks reuse separately.
An ordinal error or any canonicalization makes that comparison ineligible for reuse on the next pass.
Even a verified match can require a fresh comparison.

## Priority Control

An empty At launch rule list skips the self lookup. Otherwise validation reads Winderust's executable
once before checking rows, including disabled rows. A failed lookup stops validation. The
[self-target check](../src/config/process_priority_at_launch.rs) rejects a path match.
Duplicate checks compare separator-normalized names without resolving aliases. An unresolved
self or duplicate comparison stops validation so the user can retry.
[Instance Limits and Instance Balancing](windows-watchdog.md#instance-limits)
propagate ordinal errors from exact-path validation.

**At launch priorities.** The adapter in
`src/application/process_priority_at_launch.rs` uses the 64-bit
HKLM Image File Execution Options (IFEO) registry view. The image key contains
`UseFilter=1` and an ownership record. Each Winderust filter has the exact
`FilterFullPath` and one or more `PerfOptions` DWORDs. Windows reads the policy
during process creation. Process Lasso documents registry enforcement for the same three priority types. IFEO's public documentation identifies the image key. The priority encoding and full-path lookup are Windows implementation details. [Microsoft IFEO reference](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/xperf/image-file-execution-options) · [Process Lasso priority enforcement](https://bitsum.com/apps/process-lasso/docs/rules/priorities/#enforce-by-windows-registry) · [FilterFullPath lookup](https://www.geoffchappell.com/studies/windows/win32/ntdll/api/rtl/rtlexec/openimagefileoptionskey.htm)

| `PerfOptions` DWORD | Supported values |
| --- | --- |
| `CpuPriorityClass` | Idle 1, Below Normal 5, Normal 2, Above Normal 6, High 3 |
| `IoPriority` | Very Low 0, Low 1, Normal 2 |
| `PagePriority` | Very Low 1, Low 2, Medium 3, Below Normal 4, Normal 5 |

Windows 11 build 26300.9974 honored these values on suspended test processes. With a Below Normal parent,
`CpuPriorityClass=4` left the child at Below Normal.
`IoPriority=3` left I/O Priority at Normal. A same-name executable outside the
selected path retained its baseline. Process Priority readback uses
`GetPriorityClass`. Memory Priority uses `GetProcessInformation` with
`ProcessMemoryPriority`, and I/O Priority uses the existing NT query class 33.
[GetPriorityClass](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) · [Memory Priority information](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-memory_priority_information)

Winderust writes only fresh image keys or keys whose entire contents match its recorded filters. Each image update uses a registry transaction and committed readback. A conflict leaves that image intact and allows independent updates. Removing the last filter removes the owned image key. Windows resumes its own initial priority selection on the next launch. [Transacted registry creation](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regcreatekeytransactedw) · [Transacted registry deletion](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regdeletekeytransactedw)

Immediate Action starts a fresh read through `src/application/process_list_values.rs::read_current`. For query-only properties, `src/platform/windows/verified_process.rs::open_property_query` verifies creation time, executable identity and session on a handle opened with `PROCESS_QUERY_LIMITED_INFORMATION`. Priority and Efficiency Mode use the existing priority and power-throttling readers. The affinity reader verifies the supported processor group before displaying its mask. [GetPriorityClass](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) · [GetProcessAffinityMask](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getprocessaffinitymask)

Dynamic Priority Boost, I/O Priority and Memory Priority use the same identified query handle. Thread Priority
opens query-only thread handles and verifies the owning process. GPU Priority uses the saved guard and the existing
set-information access profile. The D3DKMT getter does not document its required access mask. A disposable Direct3D
process on the tested Windows system returned
`STATUS_ACCESS_DENIED` for both limited and full query-only handles and
succeeded with `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION`. [GetProcessPriorityBoost](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesspriorityboost) · [GetThreadPriority](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadpriority) · [D3DKMTGetProcessSchedulingPriorityClass](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtgetprocessschedulingpriorityclass)

### Priority Control entry points

The [feature modules](features.md#priority-control) own tiering, rules, preservation, suppression, pending GPU
contexts, status and Action Log attribution. See the
[controller and adapter pairs](architecture.md#runtime-and-priority-controllers). Each property has one live
writer. Process List sends a typed choice to `src/application/process_list_values.rs::request_priority`.
The controller requests fresh verification through `src/control/process.rs` and the Control adapter in
`src/platform/windows/process_command.rs`. A displayed value cannot grant permission to change a process.

### Process, thread, and boost controllers

Applicable policy, Adaptive and Process List claims share one exact-identity raw baseline and expected value per
property. Controllers arbitrate, journal Begin, apply, verify, Commit, compensate and release. External changes
relinquish ownership.
`src/backend/crash_recovery.rs` retains independent replay-only setters. Winderust self-power remains separate.

### I/O, GPU, and memory priority adapters

- `src/runtime/automation/gpu_priority/skip_log.rs` retains the controller's operation and observed
  NTSTATUS on a temporary skip. A query or set returning `0xC000000D` is
  normally retried. That status alone does not establish why the request was invalid.
  Identity errors retain their Win32 operation and error code.
- `src/platform/windows/gpu_priority.rs` checks
  [GetProcessMitigationPolicy](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessmitigationpolicy)
  with `ProcessSystemCallDisablePolicy` only after an unmanaged automatic
  initial query reports `STATUS_INVALID_PARAMETER`. The original process
  handle keeps its existing rights. `src/platform/windows/process.rs` opens a
  separate query-only handle with `PROCESS_QUERY_INFORMATION` using
  [OpenProcess](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess).
  The probe compares [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)
  creation times and checks for exit. Only the enforced
  [DisallowWin32kSystemCalls flag](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-process_mitigation_system_call_disable_policy)
  qualifies. Audit-only, mismatched, exited or inconclusive observations never
  qualify. The association with this GPU query status is empirical. Windows
  does not document the status as proof of this restriction.


| Product feature / API | Used for | Reference |
| --- | --- | --- |
| Process Priority: `GetPriorityClass` / `SetPriorityClass` | Share priority class across Process Priority, Efficiency Mode, CPU Pressure Restraint and Process List. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass) |
| Process Power Throttling: `GetProcessInformation` / `SetProcessInformation` | Initialize the current version before reads. During verified restraint change only the execution-speed bit pair, preserving timer-resolution bits. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation) / [Windows QoS](https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service) |
| Thread Priority: `WaitForSingleObject` | Open with `THREAD_SYNCHRONIZE`. Poll the retained handle with zero timeout before identity, query, journal and write. Clean up exited threads. Propagate access and journal errors. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject |
| Thread Priority and CPU Limiter: `CreateToolhelp32Snapshot`, `Thread32First`, and `Thread32Next` | `src/platform/windows/thread_inventory.rs` rejects incomplete snapshots or `dwSize` truncating thread/owner IDs. Preserve order in fresh grouped readback. Limit CPU Limiter inventory to selected processes. Revalidate exact threads. | [Snapshot](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot) / [First](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32first) / [Next](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32next) |
| Thread Priority: `GetThreadPriority` / `SetThreadPriority` | Preserve baselines outside the seven ordinary priorities, including realtime offsets. Locally, background mode returned -4 but setting it failed with error 87. Never clamp this undocumented offset or infer exit from 87. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadpriority) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setthreadpriority) |
| Thread Priority: `GetThreadTimes` | Bind ownership and replay to creation time against thread ID reuse. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes |
| Thread Priority: `GetProcessIdOfThread` | Reject owner PID mismatches immediately before query, journal or write. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessidofthread |
| Dynamic Priority Boost: `GetProcessPriorityBoost` / `SetProcessPriorityBoost` | Share the exact-process boost state across owners. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesspriorityboost) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocesspriorityboost) |
| Memory Priority: `GetProcessInformation` / `SetProcessInformation` | Arbitrate simultaneous claims and preserve unknown raw classes. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation) |
| `MEMORY_PRIORITY_INFORMATION` | Raw process memory priority. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-memory_priority_information |
| I/O Priority: `NtQueryInformationProcess` / `NtSetInformationProcess` | `src/platform/windows/process_properties/io_priority.rs` defines class 33 and reads it. `src/platform/windows/io_priority.rs` uses the same constant for writes. Preserve unknown values. Dedicated rules and manual choices outrank verified Adaptive restraint. | https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess |
| I/O Priority privilege | `src/platform/windows/io_priority.rs::with_privilege_retry` retries a privilege-denied operation once after enabling only SeIncreaseBasePriorityPrivilege on the current primary token; it checks both the API result and ERROR_NOT_ALL_ASSIGNED. Successful setup is cached; failures remain retryable. Live writes and crash replay share this helper; operations Windows permits without the privilege remain allowed. Missing privilege/access errors suppress new application retries, never discard pending restoration. Numeric class 33 and its privilege requirement remain an undocumented NT contract described by phnt. | [AdjustTokenPrivileges](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-adjusttokenprivileges) / [phnt ProcessIoPriority](https://github.com/winsiderss/systeminformer/blob/master/phnt/include/ntpsapi.h) |
| GPU Priority: `D3DKMTGetProcessSchedulingPriorityClass` / `D3DKMTSetProcessSchedulingPriorityClass` | `src/platform/windows/process_properties/gpu_priority.rs` classifies `STATUS_INVALID_PARAMETER` as a temporary context for the getter and the setter in `src/platform/windows/gpu_priority.rs`. | [Get](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtgetprocessschedulingpriorityclass) / [Set](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtsetprocessschedulingpriorityclass) |
| `D3DKMT_SCHEDULINGPRIORITYCLASS` | GPU scheduling classes. | https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/ne-d3dkmthk-_d3dkmt_schedulingpriorityclass |

Compatibility note: Microsoft documents `NtQueryInformationProcess` as an internal interface that can change and
recommends public alternatives where available. The numeric I/O priority class and `NtSetInformationProcess` use in
Winderust are not documented as stable public SDK contracts. Keep their declarations and class constant beside the
typed I/O Priority adapter, preserve failure handling, and revalidate them against supported Windows versions when
that boundary changes.

Microsoft defines the six `D3DKMT_SCHEDULINGPRIORITYCLASS` values in increasing order from Idle through Realtime.
The Get and Set documentation does not define
`STATUS_INVALID_PARAMETER` as a formal "no GPU context" signal. Winderust's
typed GPU adapter treats that status as a temporary unavailable/pending condition based on observed Windows
behavior and the previous product contract; keep this inference isolated in the adapter and revalidate it when the
WDK boundary or supported Windows versions change.

## Shared Thread Priority inventory

`src/control/thread_priority.rs::ThreadInventory` scopes discovery to one reconciliation or manual operation.
For up to four automatic targets requiring a check, the controller can use
`src/control/process.rs::open_process_for_thread_snapshot` and
`src/platform/windows/thread_suspension.rs::capture_threads`. This calls
[PssCaptureSnapshot](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psscapturesnapshot)
with [PSS_CAPTURE_THREADS](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/ne-processsnapshot-pss_capture_flags)
and reads thread IDs with [PssWalkSnapshot](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psswalksnapshot).
The snapshot handle requires a separate process open with `PROCESS_QUERY_INFORMATION` here.
Limited query access failed in local Windows testing. If the stronger access is unavailable or the snapshot
is unusable, the controller switches to the shared inventory for the rest of the pass.

Larger updates, manual actions and grouped readbacks use
`src/platform/windows/process_properties/thread_priority.rs::thread_inventory` to capture a complete PID-indexed map once.
Both discovery paths keep the ordinary process and thread access checks. The adapter opens and validates each
selected thread and queries its live relative priority. Snapshot priorities never drive a write or restoration.

`src/platform/windows/process_snapshot.rs` calls
[NtQuerySystemInformation](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#systemprocessinformation)
with `SystemProcessInformation`. The query reuses an aligned buffer on the calling thread,
with at most three attempts and a 16 MiB limit. `src/platform/windows/process_properties/thread_priority/inventory.rs`
reads the [process and thread records](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#system_process_information)
using the Windows binding offsets. It bounds the thread array by the process record,
checks that each thread names its owner and verifies that the calling thread is present.
On an unavailable or invalid response it discards the entire result and takes a fresh Toolhelp
inventory. Denied-handle ownership checks and CPU Limiter retain their independent Toolhelp walks.

- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot : TH32CS_SNAPTHREAD is system-wide and ignores the PID parameter.
- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32next : ERROR_NO_MORE_FILES marks successful exhaustion.
- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-threadentry32 : owner PID and TID are discovery fields; tpBasePri is a kernel base priority.

### Thread operation errors and liveness

`src/platform/windows/process_properties/thread_priority.rs::denied_thread_is_stale` serves only
managed Thread Priority restoration in `src/control/thread_priority.rs` and
`src/backend/crash_recovery.rs`. After a denied reopen, a separate
[`OpenThread`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openthread)
request uses `THREAD_QUERY_LIMITED_INFORMATION | SYNCHRONIZE` without set rights.
The probe checks for a [signaled thread](https://learn.microsoft.com/en-us/windows/win32/procthread/terminating-a-thread),
then compares [owner PID](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessidofthread)
and [creation time](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes).
If the probe cannot resolve identity, a complete Tool Help walk may establish
that the same TID now has a different, nonzero
[`th32OwnerProcessID`](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-threadentry32).
An absent row, failed snapshot or matching owner without generation evidence
cannot clear a denial. No probe handle is used to modify a thread.


`src/platform/windows/process_properties/thread_priority.rs` captures the original native error before checking a retained handle with
a zero-timeout wait. Only WAIT_OBJECT_0 establishes termination; timeout or failed liveness checks preserve the
original operation failure. Error 87 from timing, owner, priority, set or wait operations is not classified as
exit. The existing OpenThread-only interpretation of error 87 for a vanished TID with the fixed valid access mask
remains a Windows behavior assumption, not a documented universal error-to-exit contract.

- [GetThreadTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes): a failed query reports GetLastError.
- [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject): signaled, timeout and failure are distinct outcomes.
- [System error codes](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499-): ERROR_INVALID_PARAMETER (87) is an invalid parameter, not generic exit evidence.
