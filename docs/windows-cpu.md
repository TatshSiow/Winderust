# CPU allocation and timing APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## CPU Sets (Soft) and Processor Affinity (Hard)

- CPU Sets (Soft), the recommended option, resolves saved `{ group, number }` members to current IDs. Group presets
  include all verified group members. Processor Affinity (Hard) and Adaptive Engine use group 0. Require exactly
  group 0 from `GetProcessGroupAffinity` before new hard handoffs to avoid reinterpreting masks. Compensation,
  release and recovery follow their own checks.
- The [coordinator](architecture.md#safety-invariants) never owns both methods on one instance. Guarded exact and
  relative Limit Background Processors claims read default Sets before writing. Reduce affinity (Hard) selects a
  stable subset of the captured group-0 mask. Yield on external changes.
- After confirmed helper exit, restore even without Begin acknowledgment. Check expected state and verify
  restoration on the same handle. Verify group 0 before writing affinity.

`src/control/cpu_allocation/child_affinity.rs` checks the inherited hard mask of
direct child processes. It verifies Toolhelp parent identity against retained process handles and compares the child creation time with the verified narrowing time. It uses the existing group, affinity, CPU Set, and recovery boundaries. A live mask can match an inherited mask even when the child set the same value independently. [Process inheritance](https://learn.microsoft.com/en-us/windows/win32/procthread/inheritance) · [Toolhelp process entry](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w)

Windows process affinity sets one group-relative mask. On Windows 11 and Windows Server 2022, default affinity may span groups while process mask readback exposes the primary group. CPU Sets (Soft) provide the cross-group placement workflow. [SetProcessAffinityMask](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-setprocessaffinitymask) · [GetProcessAffinityMask](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getprocessaffinitymask)

`src/platform/windows/cpu_allocation.rs::cpu_set_inventory_from_bytes` reads
`SYSTEM_CPU_SET_INFORMATION.CpuSet.Group`,
`LogicalProcessorIndex` and `Allocated` (`AllFlags` bit 1). `CpuSetRecord` retains allocation state. A null process
handle cannot classify
`AllocatedToTargetProcess`. Unallocated status never guarantees eligibility.

`src/control/cpu_allocation.rs::CpuSetInventory` caches flags and IDs per operation.
Reject duplicate IDs, duplicate identities or missing selected members before handoff. CPU Sets (Soft) and Adaptive
Engine resolve both allocation states. Windows decides the effect. Never persist sampled IDs or flags. Apply,
verify, compensate and restore full lists, including empty baselines.

Readback confirms the process-default assignment, not effective thread residency. Windows documents that thread-selected CPU Sets supersede process defaults, hard affinity takes precedence, reserved CPU Sets may be unavailable, and assignments outside a thread's hard-affinity groups may be ignored. Winderust does not alter thread affinity to work around these restrictions. See [CPU Sets](https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets) and [SYSTEM_CPU_SET_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information).

### Window observations

Efficiency Mode exposes both detection switches. CPU time and explicit placement rules distinguish Focus, Visible
Window and Background. Include same-image siblings. Visible windows must be top-level, visible, unminimized and
uncloaked. Occlusion alone does not affect `IsWindowVisible`. Missing or stale absolute paths retain the observed
PID but cannot establish siblings. Require verified foreground images for differing Focus actions and window
observations for differing Visible Window and Background actions.

### Implementation paths

- See [placement and topology](architecture.md#processor-placement-and-topology) for policy, controller and adapter
  ownership. `src/runtime/automation/static_placement.rs` keeps a separate pending status for each static
  owner. The release error takes precedence until the coordinator settles that owner. The next status still
  reports the original observation failure or power-source pause.
- `src/features/cpu_control/cpu_limiter/affinity.rs` qualifies instance CPU counters. Intersect requested and live
  masks and check external default Sets before writes.
- `src/backend/crash_recovery.rs` independently replays both properties.

- `src/foreground/process_list.rs::process_age` checks the expected creation time before reading
  [GetSystemTimeAsFileTime](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemtimeasfiletime)
  for the focus and launch grace period. A missing sample or changed creation time yields no age.
- The Windows topology reader serves the runtime, the observation provider and the CPU placement editors.
  Adaptive Processor Power may estimate processor count for load reporting if discovery fails. That estimate
  never supplies a mask to the placement coordinator.

### Handoffs and verification

Bind claims to PID, creation time and normalized absolute path. On release queue the key, never execute a stored
lower claim directly. At pass end, after all producers run, `RuntimeCore` resolves again and reopens under current
cross-session policy. Restore unclaimed baselines only against expected live state. Relinquish journal ownership on
drift. Fresh explicit or Adaptive claims may reapply after capturing the new baseline. Equality cannot prove Commit
acknowledgment.

Shutdown skips handoffs and restores in reverse order. Retry cleanup after 1 to 60 seconds without duplicate Action
Log failures. New handoffs bypass old deadlines.

For direct and delayed Instance Balancing claims require original allowed affinity, empty original default Sets,
complete mappings, whole active SMT cores and unallocated Sets. Reject uncertain reads or journals. Recheck
affinity and default Sets immediately before applying. Reads cannot lock out external writes. The producer plans
disjoint shares for sampled membership. The backend validates individual shares. Neither guarantees exclusivity or
performance.

`GetProcessDefaultCpuSets` buffer discovery accepts
`ERROR_INSUFFICIENT_BUFFER` as the only larger-buffer signal. A successful
zero-count probe represents a genuinely empty CPU Set list. Both the live Windows adapter and crash-recovery mirror
follow this contract.

`scripts/adaptive_runtime_benchmark.ps1` reads generated workers' default Sets to reject dirty baselines
and verify allocation with CPU Pressure Restraint off. Runtime and recovery retain ownership.

### CPU Allocation APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessAffinityMask` | `src/platform/windows/process_properties/affinity.rs` reads the current process and system affinity masks before the coordinator changes them. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessaffinitymask |
| `SetProcessAffinityMask` | The same adapter is the sole live writer for the coordinator's configured hard affinity mask; crash recovery retains a separate replay-only writer. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessaffinitymask |
| `GetSystemCpuSetInformation` | `src/platform/windows/cpu_allocation.rs` uses aligned storage and checks Windows' returned byte count before parsing variable-length records into group-qualified CPU Set mappings. It skips unknown record types and retains the documented `Allocated` flag. The null process argument leaves target-specific reservation ownership unclassified. | [GetSystemCpuSetInformation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemcpusetinformation), [SYSTEM_CPU_SET_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information) |
| `GetProcessGroupAffinity` | The adapter verifies new hard-affinity targets belong only to group 0 before releasing another allocation. Unknown, multiple, or nonzero groups decline new claims without preventing owned-state restoration. | https://learn.microsoft.com/en-us/windows/win32/api/processtopologyapi/nf-processtopologyapi-getprocessgroupaffinity |
| `GetProcessDefaultCpuSets` | The adapter reads existing process default CPU Set IDs so the coordinator can capture and restore the exact baseline. The runtime benchmark helper also reads generated workers' IDs to verify real-runtime allocation. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessdefaultcpusets |
| `SetProcessDefaultCpuSets` | The adapter is the sole live writer that applies or clears process default CPU Set IDs; crash recovery retains a separate replay-only writer. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessdefaultcpusets |
| `GetActiveProcessorGroupCount` | Detects multi-group systems where single-mask affinity APIs are group-relative. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getactiveprocessorgroupcount |
| Processor Groups | Explains why hard affinity masks are group-relative and why multi-group systems need special handling. | https://learn.microsoft.com/en-us/windows/win32/procthread/processor-groups |
| CPU Sets | Explains soft processor preference while remaining more compatible with OS power management. | https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets |
| `GetForegroundWindow` / `GetWindowThreadProcessId` | Resolves the current active top-level window for Focus-tier selection and foreground-protection features. | [GetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getforegroundwindow) / [GetWindowThreadProcessId](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowthreadprocessid) |
| `EnumWindows` / `IsWindowVisible` / `IsIconic` | Enumerates top-level windows and filters hidden or minimized windows for Visible Window tiers and visible-window protection. | [EnumWindows](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows) / [IsWindowVisible](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-iswindowvisible) / [IsIconic](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-isiconic) |
| `DwmGetWindowAttribute(DWMWA_CLOAKED)` | Excludes windows hidden by DWM, including windows not shown on the current virtual desktop. | [DwmGetWindowAttribute](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmgetwindowattribute) / [DWMWINDOWATTRIBUTE](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute) |

### Dynamic Resource Zones allocation contract

[Adaptive Engine](../src/runtime/automation/adaptive_engine.rs) submits the complementary CPU Sets (Soft)
to [generation reconciliation](../src/runtime/automation/placement_generation.rs). The [policy](../src/features/cpu_control/cpu_allocation/generation.rs)
requires an effective background assignment before any foreground attempt. Partial foreground success
withdraws the zone roles and evaluates the independent fallback. Only the coordinator owns restoration.
Zoning declines topology
unless `GetActiveProcessorGroupCount` returns exactly one and native topology discovery succeeds; it does not use
fallback topology. Existing baseline restoration preserves an empty process-default list as empty, rather than an
explicit All list. No new native setter or undocumented contract is introduced.

`src/platform/windows/cpu_allocation/topology.rs` queries `RelationAll` with a
bounded buffer retry and checks the returned byte count. Unaligned reads are limited to native structures whose
integer fields accept every byte pattern. The parser advances by each record's declared size, checks variable
arrays, and rejects partial, empty, duplicate, or inconsistent core/group membership. Unknown relationship records
are skipped only after their bounds are verified. Processor numbers stay group-qualified. Processor Affinity (Hard)
and Adaptive Engine mask consumers receive an explicit group-0 projection.

Cache records supply cache level, byte size, type, and full processor membership. CPU Sets (Soft) offers complete
L3 unified/data cache domains across discovered groups. Processor Affinity (Hard) offers only fully
group-0-representable domains. Cache sharing does not establish CCD identity. NUMA membership remains a separate
fact, including nodes spanning groups. `RelationAll` avoids the primary-group-only NUMA view on recent Windows;
legacy NUMA zero `GroupCount` uses the documented single `GroupMask`. The current SDK also overlays cache
`GroupMasks` with the legacy single-mask layout. Winderust interprets cache `GroupCount == 0` as that single, fully
bounds-checked mask. Microsoft's cache member documentation does not specify this version transition: this is an
explicit ABI assumption, not an inferred multi-group cache or CCD contract. Malformed data is unavailable rather
than a partial successful discovery.

The processor picker shows cache sizes and sharing from those same validated records.
`src/cpu.rs::processor_reported_clocks` reuses the read-only
`ProcessorInformation` query and snapshots `MaxMhz` once for the picker. This
field reports the clock specification Windows exposes. It can match the nominal base clock even on processors with
higher turbo limits. The record carries only a system processor number, so the picker uses it only for a verified
single group 0 with a complete, unique match to its active processor IDs. Missing or zero readings and ambiguous
group mappings leave the frequency unavailable.

Official references:

- [GetLogicalProcessorInformationEx](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getlogicalprocessorinformationex)
- [SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_logical_processor_information_ex)
- [PROCESSOR_RELATIONSHIP](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-processor_relationship)
- [GROUP_RELATIONSHIP](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-group_relationship)
- [CACHE_RELATIONSHIP](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-cache_relationship)
- [CallNtPowerInformation](https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-callntpowerinformation)
- [PROCESSOR_POWER_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/power/processor-power-information-str)
- [NUMA_NODE_RELATIONSHIP](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-numa_node_relationship)
- [Microsoft SDK cache layout](https://github.com/microsoft/win32metadata/blob/main/generation/WinSDK/RecompiledIdlHeaders/um/winnt.h)

- https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getactiveprocessorgroupcount ? zero means failure; multiple groups are outside this mask domain.
- https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets ? thread-selected sets and restrictive affinity still apply; placement is not exclusive physical-core ownership.
- https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessdefaultcpusets ? a null list with zero count clears the process-default assignment.

## Exact identity and CPU Set observations

`src/platform/windows.rs::ProcessOperationError` preserves invalid-parameter
errors from retained-handle operations as failures. For example, [SetProcessAffinityMask](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-setprocessaffinitymask) can report `ERROR_INVALID_PARAMETER` for an unsupported mask or processor-group layout while the process is alive. This must retain the controller's baseline and recovery ownership. Missing-PID classification stays at the separate
`OpenProcess` acquisition boundary in `src/platform/windows/process.rs`.

`src/cpu.rs::CpuUsageMonitor` uses [GetActiveProcessorGroupCount](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getactiveprocessorgroupcount) to select its total CPU counter. On one group, [GetSystemTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes) supplies cumulative times with idle included in kernel time. On multiple groups, GetSystemTimes is limited to the primary group on systems with more than 64 logical processors. Winderust uses the [system-wide Processor Information counter](https://learn.microsoft.com/en-us/windows/win32/perfctrs/using-the-perflib-functions-to-consume-counter-data) `\Processor Information(_Total)\% Processor Time` via [PdhAddEnglishCounterW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw). An unknown group count or an unavailable aggregate reports unknown usage. A group count change discards the baseline, and the grouped counter needs [two collections](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhgetformattedcountervalue) after startup or failure. Grouped selection and recovery were verified with simulated groups, and the PDH counter was exercised on a single-group host.

`src/cpu.rs::PerProcessorUsageMonitor` reads the NT records in processor order.
[Observe](../src/runtime/observations/cpu_samples.rs) calculates the deltas. A failed or empty
per-processor read discards the baseline. A changed length or one invalid interval makes the
whole vector unavailable and primes the next interval. A failed single-group system read
retains the preceding cumulative counters while the group stays the same.

Observe also calculates effective frequency and averages nonzero current and maximum MHz
independently. Winread selects the query, primes PDH and checks its status. It requests power
records only when the live frequency or base frequency is missing. Matching processor numbers
to the active mask stays with the Windows records.

- `src/backend/win_util.rs::WinHandle::process_times` returns creation and CPU counters from one [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) call, preserving its native failure code. `src/control/process.rs` treats failed reads as unavailable rather than proof of exit.
- `src/foreground/process_list.rs::query_process_image_path` preserves [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) errors. Successful path or creation mismatches remain identity failures.
- `src/runtime/observations.rs::foreground_process_group_ids` validates creation times on ancestry edges. Parent PID can identify an exited or reused process: [Win32_Process](https://learn.microsoft.com/en-us/windows/win32/cimwin32prov/win32-process).
- `src/platform/windows/cpu_allocation.rs::cpu_set_inventory` captures [GetSystemCpuSetInformation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemcpusetinformation) with the existing null process argument. `src/control/cpu_allocation.rs::CpuSetInventory` shares one complete group-qualified mapping, including each Set's allocated/unallocated state, or failure per operation. Partial records, duplicate mappings, and incomplete selected membership are rejected. The allocation bit follows the documented [SYSTEM_CPU_SET_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information) layout; target-specific reservation ownership is not queried. Processor Affinity (Hard) and Adaptive Engine retain group-0 limits. No undocumented API was introduced.

## Interrupt Timing

Start at [the Windows capture adapter](../src/platform/windows/interrupt_timing.rs).

The diagnostic starts one bounded real-time system logger with DPC, interrupt, and image events. The app generates
a capture-specific name and sends it through the inherited pipe before the helper starts ETW. The fixed logger GUID
limits Winderust to one live trace across app instances. Raw capture data stays in memory. Users can export the
summarized report after the capture finishes.

| API | Used for | Reference |
| --- | --- | --- |
| `CoCreateGuid` | Generates the capture identity appended to the descriptive logger name. | https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-cocreateguid |
| `StartTraceW` | Creates the system logger with QPC timestamps and bounded ETW buffers. | https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-starttracew |
| `QueryPerformanceCounter` and `QueryPerformanceFrequency` | Establish and validate the five-second raw timestamp window after the trace starts. | https://learn.microsoft.com/en-us/windows/win32/api/profileapi/nf-profileapi-queryperformancecounter, https://learn.microsoft.com/en-us/windows/win32/api/profileapi/nf-profileapi-queryperformancefrequency |
| Rust `SystemTime::now` | Samples UTC in the QPC bracket at capture startup for exported log correlation. | https://doc.rust-lang.org/std/time/struct.SystemTime.html#platform-specific-behavior |
| `OpenTraceW`, `ProcessTrace`, `CloseTrace` | Consumes real-time `EVENT_RECORD` callbacks with raw timestamps and closes the consumer handle. | https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-opentracew, https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-processtrace, https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-closetrace |
| `EVENT_RECORD.BufferContext` | Reads the 16-bit processor index or 8-bit processor number according to the event header flag. | https://learn.microsoft.com/en-us/windows/win32/api/evntrace/ns-evntrace-etw_buffer_context, https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-dtyp/fa4f7836-06ee-4ab6-8688-386a5a85f8c5 |
| `GetLogicalProcessorInformationEx` | Reuses the Windows CPU topology query to confirm the same single processor group with contiguous active CPU numbers at both ends of the capture. | https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getlogicalprocessorinformationex |
| `ControlTraceW` | Queries the exact name, verifies the returned name and logger GUID, then stops the capture by name and reads loss counters. | https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-controltracew |
| `RegCreateKeyExW`, `RegOpenKeyExW` and `GetSecurityInfo` | Create and reopen a volatile key in the 64-bit `HKLM\SOFTWARE` view. Check the owner and protected access list before trusting a reopened key's capture ID. | https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regcreatekeyexw, https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regopenkeyexw, https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo |
| `GetAclInformation`, `ACL_SIZE_INFORMATION`, `ACCESS_ALLOWED_ACE` | `src/platform/windows/interrupt_timing/lease.rs` reads only the bytes in use in the retained DACL. Both access-allowed entries must contain a complete aligned SID within their own declared size before the code checks for SYSTEM and Administrators. | [GetAclInformation](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-getaclinformation), [ACL_SIZE_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-acl_size_information), [ACCESS_ALLOWED_ACE](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-access_allowed_ace) |
| `CreateMutexW`, `WaitForSingleObject`, `ReleaseMutex` | Serialize capture and cleanup across Winderust instances and Windows sessions. A zero-timeout wait skips a live owner and an abandoned mutex can be acquired. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createmutexw, https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject, https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-releasemutex |
| Classic `PerfInfo` and `Image_Load` events | Computes inclusive routine duration from QPC timestamps and resolves routine addresses against timestamped kernel image lifetimes. | https://learn.microsoft.com/en-us/windows/win32/etw/dpc, https://learn.microsoft.com/en-us/windows/win32/etw/isr, https://learn.microsoft.com/en-us/windows/win32/etw/image-load |

`src/platform/windows/interrupt_timing/lease.rs` owns the temporary registry
value and the machine-wide mutex. Startup and the next capture can recover a trace after both processes terminate.
The surviving app supervises the exact child process handle and reads a size-capped report concurrently. On timeout
it requests termination through that handle and confirms exit before matching the recorded capture. Cleanup clears
the value once ETW confirms the trace stopped or was absent and keeps the value on failure. Each generated capture
name is used once. Query and stop are separate operations because ETW provides no documented atomic identity check
for stop.

The decoder accepts the x64 `PerfInfo` v2 and `Image_Load` v2/v3 layouts observed in live traces. Both report
boundaries use the QPC sample taken after
`StartTraceW` succeeds and the QPC frequency. A failed start sample triggers
cleanup of the owned session. The drain-time QPC sample identifies impossible future timestamps. ETW loss counters and malformed-record warnings cover the full collection. ISR opcode 50 follows the [TraceEvent parser](https://github.com/microsoft/perfview/blob/main/src/TraceEvent/Parsers/KernelTraceEventParser.cs). The routine module is the loaded image containing the address in the ETW event. A [framework routine that calls a driver callback](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/servicing-an-interrupt) can therefore be reported under the framework's module. An x64 `Image_Load` v2/v3 load or rundown record with a verified kernel address range and an unreadable basename retains an unattributed lifetime and counts as one invalid module record. A load with a readable kernel base and timestamp but an invalid size ends attribution to the previous image at that base and counts as one invalid module record. Ambiguous image evidence also leaves the routine unattributed. Per-CPU sums accepted, positive-duration regular and timer DPCs and ISRs, including events whose modules could not be resolved. Threaded DPC appears in module totals as its own event type. An unverified CPU number or topology omits the CPU breakdown while preserving module and timeline totals. The timeline sums QPC duration against one-second boundaries relative to the capture start, with DPC, ISR, and Threaded DPC accumulated separately across processors. The sums can overlap across processors or nested routines. The diagnostic changes no driver settings.

## Timer Resolution

[Control](../src/control/timer_resolution.rs) queries bounds and pairs requests through the
[WinMM adapter](../src/platform/windows/timer_resolution.rs). The [runtime contract](runtime-suspension.md#timer-resolution)
covers selection and release failures.

| API | Used for | Reference |
| --- | --- | --- |
| `timeGetDevCaps` | Reads the timer service's supported minimum and maximum periods. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timegetdevcaps |
| `timeBeginPeriod` | Requests the millisecond period selected by the active foreground rule. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timebeginperiod |
| `timeEndPeriod` | Releases the matching request with the same period. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timeendperiod |
| Timer Resolution | Documents WinMM timer-resolution behavior and lifecycle requirements. | https://learn.microsoft.com/en-us/windows/win32/multimedia/timer-resolution |

Every successful `timeBeginPeriod` request must have one matching
`timeEndPeriod` call with the same period. Starting with Windows 10 version
2004, requests are primarily per-process; on Windows 11, Windows may not honor a higher resolution for an occluded,
minimized, invisible, and inaudible window-owning process. Microsoft classifies multimedia timers as legacy and
recommends Multimedia Class Scheduler Service where it fits; Winderust retains WinMM here because this feature is
explicit timer-resolution control.

## Win32 Priority Separation

Implementation entry points:

- `src/application/win32_priority_separation.rs`
- `src/ui/advanced_controls.rs`
- `src/control/win32_priority_separation.rs`

Winderust reads and writes the machine-wide `Win32PrioritySeparation` DWORD under the Windows PriorityControl key
and stores the original value as a Winderust-owned per-user backup before the first change. Apply keeps an existing
backup and verifies a new one before changing the machine value. Restore Backup rereads the backup and compares
the complete DWORD with the value shown, including bits outside the editor's supported fields. If it changed,
the editor refreshes both values and requires a new Restore action before writing. Apply and Restore Backup
verify the written DWORD with a fresh read. Missing values, access or type errors, and mismatched readback remain
distinct. After a failed verification, the editor refreshes current and backup values and keeps the user's
pending selection for review.

| API / Contract | Used for | Reference |
| --- | --- | --- |
| Windows Registry functions | Defines registry key/value access, access rights, and Win32 error handling. The two `winreg` writes live in `src/control/win32_priority_separation.rs`. Persistent transaction ordering is in `src/application/win32_priority_separation.rs`. | https://learn.microsoft.com/en-us/windows/win32/sysinfo/registry-functions |
| `RegSetValueExW` and `RegQueryValueExW` | `winreg` writes each DWORD and queries the stored value for separate readback verification. | [Value writes](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regsetvalueexw), [value reads](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regqueryvalueexw) |
| `Win32PrioritySeparation` value and bit layout | Decodes quantum duration, quantum behavior, and foreground boost for the Advanced page. | The compatibility-sensitive project contract and its tests live in `src/application/win32_priority_separation.rs`. |

Treat the value layout as compatibility-sensitive. Keep reading, backup, writing, bit decoding, and tests aligned.
Registry verification confirms stored data. Windows may require a restart to apply the scheduler settings.
