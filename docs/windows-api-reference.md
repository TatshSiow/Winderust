# Windows API Reference

This file collects the Windows API references behind Winderust features.
It covers feature-defining and compatibility-sensitive boundaries; routine
window rendering and infrastructure calls are not duplicated here.

## Maintenance Contract

- Keep each product surface mapped to its current implementation entry point.
- Link directly to Microsoft Learn API pages when they exist; use topic pages
  only for behavior shared by several calls.
- Mark NT, WDK, numeric information-class, or manually declared interfaces
  explicitly. Do not imply that an undocumented structure or value is a stable
  public SDK contract.
- Update this file in the same change that adds, removes, or changes a Windows
  API boundary.

## Feature API Index

| Product surface | Implementation | Windows boundary |
| --- | --- | --- |
| Power Plan Control and Advanced Power Plan Tuning | `src/rules/decision_engine.rs`, `src/control/power_plan.rs`, `src/application/advanced_power_plan_tuning.rs`, `src/power/powercfg.rs`, and `src/platform/windows/power_plan.rs` | Power policy, automatic lifecycle/recovery, typed persistent tuning, domain façade, and the sole native power-scheme boundary |
| Automation event wake handling | `src/runtime/automation.rs`, `src/activity/input_hook.rs`, and `src/backend/windows_events.rs` | Runtime-owned low-level input hooks, foreground/window WinEvent hooks, power, suspend/resume, and session notifications |
| Winderust self-power | `src/backend/self_power.rs` and `src/platform/windows/self_power.rs` | Strict baseline/composition lifecycle plus the sole raw current-process priority and Power Throttling adapter |
| System tray lifecycle | `src/backend/tray.rs` and `src/ui/lifecycle.rs` | Independent hidden native host, notification-area icon, popup menu, restore/quit messages, and bounded install failure |
| Administrator relaunch and single-instance handoff | `src/backend/privilege.rs` and `src/main.rs` | Synchronous UAC process creation plus an explicit mutex handoff from the closing standard instance to its elevated replacement |
| Start with Windows | `src/backend/startup.rs` and `src/application/settings.rs` | Per-user Run key with the quoted executable path |
| Crash recovery watchdog | `src/backend/crash_recovery.rs` | Private inherited stdin journal, process/thread identity validation, reversible state replay, retained App Suspension and CPU Limiter freeze jobs, and automatic power-plan recovery |
| Adaptive Engine | `src/features/cpu_control/adaptive_engine_process.rs`, `adaptive_engine_process/policy.rs`, `adaptive_engine_process/process_control.rs`, and `src/control/priority_efficiency.rs` | CPU scheduling decisions, read-only process sampling, and temporary Process Priority claims; processor placement routes through the CPU allocation coordinator |
| Interrupt Timing | `src/platform/windows/interrupt_timing.rs` and `src/platform/windows/interrupt_timing/` | On-demand real-time ETW session, DPC and ISR timing, and kernel image attribution |
| Efficiency Mode | `src/features/priority_control/efficiency_mode.rs` and `src/control/priority_efficiency.rs` | Policy-only target selection plus shared compound Process Priority and process Power Throttling ownership |
| Memory Trim | `src/features/watchdog/memory_trim.rs`, `src/control/memory_trim.rs`, and `src/platform/windows/memory_trim.rs` | Memory-pressure policy, typed exact-process command, and raw working-set adapter |
| Stop Process / Stop Process Tree | `src/foreground/process_list.rs`, `src/control/process_termination.rs`, and `src/platform/windows/process_termination.rs` | Read-side tree capture, typed batch command, and raw termination adapter |
| Keep Running | `src/features/watchdog/keep_running.rs`, `src/runtime/automation/keep_running/`, `src/control/keep_running.rs`, and `src/platform/windows/keep_running.rs` | Current shell context, retained process membership, provisional-launch ownership, atomic Job List creation, and one-shot native acceptance |
| CPU Control | `src/features/cpu_control/`, `src/control/cpu_allocation.rs`, `src/control/cpu_limiter.rs`, `src/control/suspension.rs`, and the CPU allocation, CPU Limiter timing, and shared Job Object adapters under `src/platform/windows/` | Policy, shared affinity/CPU Set ownership, wall-clock duty-cycle scheduling, shared freeze/thaw ownership, and narrow raw Windows adapters |
| Priority Control | `src/features/priority_control/`, `src/control/process.rs`, `src/control/priority_efficiency.rs`, `src/control/thread_priority.rs`, `src/control/dynamic_priority_boost.rs`, `src/control/io_priority.rs`, `src/control/gpu_priority.rs`, `src/control/memory_priority.rs`, and mechanism adapters in `src/platform/windows/` | Policy-only feature routes, typed property ownership/transactions, and narrow raw Windows adapters, including the compound Process Priority / Power Throttling adapter |
| Shared process-control acquisition | `src/control/process.rs` and `src/platform/windows/process.rs` | Typed exact identity/safety validation plus the sole operation-specific `OpenProcess` adapter for control commands |
| App Suspension | `src/features/watchdog/app_suspension.rs`, `src/control/suspension.rs`, `src/platform/windows/job.rs`, `src/platform/windows/suspension.rs`, and `app_suspension/wake_activity.rs` | Policy, shared App Suspension / CPU Limiter lifecycle controller, named Job Object primitives, compatibility-sensitive freeze information class, and audio/network wake detection |
| Timer Resolution | `src/features/advanced_controls/timer_resolution.rs`, `src/control/timer_resolution.rs`, and `src/platform/windows/timer_resolution.rs` | Foreground-rule policy, process-lifetime ownership, and the sole raw WinMM adapter |
| Win32 Priority Separation | `src/application/win32_priority_separation.rs`, `src/backend/win_registry.rs`, and `src/ui/advanced_controls.rs` | Typed persistent backup/apply/restore service, narrow registry adapter, and UI presentation for the `Win32PrioritySeparation` value |
| Update checks | `src/backend/update_checker.rs` and `src/ui/settings_pages/updates.rs` | One synchronous HTTPS WinHTTP request on a worker, bounded manifest parsing, and typed diagnostic errors |

## Interrupt Timing

The diagnostic starts one bounded real-time system logger with DPC, interrupt,
and image events. The app generates a capture-specific name and sends it through
the inherited pipe before the helper starts ETW. The fixed logger GUID limits
Winderust to one live trace across app instances. Raw capture data stays in
memory. Users can export the summarized report after the capture finishes.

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
value and the machine-wide mutex. Startup and the next capture can recover a
trace after both processes terminate. The surviving app supervises the exact
child process handle and reads a size-capped report concurrently. On timeout it
requests termination through that handle and confirms exit before matching the
recorded capture. Cleanup clears the
value once ETW confirms the trace stopped or was absent and keeps the value on
failure. Each generated capture name is used once. Query and stop are separate
operations because ETW provides no documented atomic identity check for stop.

The decoder accepts the x64 `PerfInfo` v2 and `Image_Load` v2/v3 layouts observed
in live traces. Both report boundaries use the QPC sample taken after
`StartTraceW` succeeds and the QPC frequency. A failed start sample triggers
cleanup of the owned session. The drain-time QPC sample identifies impossible
future timestamps. ETW loss counters and malformed-record warnings cover the
full collection. ISR opcode
50 follows the [TraceEvent parser](https://github.com/microsoft/perfview/blob/main/src/TraceEvent/Parsers/KernelTraceEventParser.cs).
The routine module is the loaded image containing the address in the ETW event.
A [framework routine that calls a driver callback](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/servicing-an-interrupt)
can therefore be reported under the framework's module.
An x64 `Image_Load` v2/v3 load or rundown record with a verified kernel address
range and an unreadable basename retains an unattributed lifetime and counts
as one invalid module record. A load with a readable kernel base and timestamp
but an invalid size ends attribution to the previous image at that base and
counts as one invalid module record. Ambiguous image evidence also leaves the
routine unattributed. Per-CPU sums accepted, positive-duration regular and timer
DPCs and ISRs, including events whose modules could not be resolved. Threaded DPC
appears in module totals as its own event type. An unverified CPU number or
topology omits the CPU breakdown while preserving module and timeline totals.
The timeline sums QPC duration against one-second boundaries relative to the
capture start, with DPC, ISR, and Threaded DPC accumulated separately across
processors. The sums can overlap across processors or nested routines. The
diagnostic changes no driver settings.

## Update Checks

`src/backend/update_checker.rs` owns the WinHTTP handles for one HTTPS GET to
[`updates.json`](https://tatshsiow.github.io/Winderust/updates.json). It requires
successful timeout and redirect policy configuration and captures native errors
immediately. Only HTTP 200 may supply a manifest. The client requires both
channel fields and validates semantic versions before constructing links under
the fixed Winderust release URL. There is no GitHub REST request from the app.

| API | Used for | Reference |
| --- | --- | --- |
| `WinHttpSetTimeouts` | Sets five-second resolve, connect, send, and receive timeouts per operation. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpsettimeouts |
| `WinHttpSetOption` | Sets [`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`](https://learn.microsoft.com/en-us/windows/win32/winhttp/option-flags#winhttp_option_redirect_policy) on the unsent request. Redirects return a status to the caller. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpsetoption |
| `WinHttpQueryHeaders` | Reads numeric HTTP status into a DWORD after receiving headers. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpqueryheaders |
| `WinHttpReadData` | Reads through EOF with a 4 KiB limit and one extra byte to detect overflow. The five-second body budget is checked after each synchronous read. An in-flight read can extend the total time. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpreaddata |

## Process Icons

`src/backend/process_icon.rs` draws extracted icons into a private DIB section.
It calls [GdiFlush](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-gdiflush)
and checks drawing and flush success before copying the pixels. This
synchronizes direct pixel access with GDI drawing as required by
[CreateDIBSection](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-createdibsection).
The selected object is restored before releasing the bitmap and device context.
The [32-bit top-down BI_RGB format](https://learn.microsoft.com/en-us/previous-versions/dd183376(v=vs.85))
stores pixels in BGR byte order with an unused high byte. The backend converts
the copy to opaque RGBA for direct use in a CPUI bitmap.

## Power Plan Switching

Winderust switches Windows power plans through the native Win32 power management APIs. It does not call the `powercfg` command-line tool.

Implementation paths:

- `src/rules/decision_engine.rs`: unchanged ordinary power-plan precedence and page/rule selections.
- `src/runtime/automation/runner/power_plan_control.rs` coordinates ordinary power-plan decisions and validates manual selections against installed schemes.
- `src/control/power_plan.rs`: automatic baseline, expected state, recovery transaction, verification, compensation, retry suppression, external and manual rebase, and Adaptive-plan lifecycle.
- `src/power/powercfg.rs`: typed plan enumeration/tuning semantics and exact managed-plan recognition.
- `src/platform/windows/power_plan.rs`: GUID conversion, native power-scheme enumeration/mutation,
  processor-setting reads/writes, and effective-power-mode callback registration.

User-facing behavior:

- Winderust enumerates available Windows power schemes.
- It reads each scheme's friendly display name.
- It reads the currently active scheme GUID.
- The Power Plan Control selector verifies manual changes with the same native
  switch and readback. It checks the managed plan name and description before
  allowing a scheme to be selected.
- By Activity maps its visible `Idle plan` and `Active plan` settings to Windows power scheme GUIDs.
- By Focus, By Running App, By CPU Load, and By Time store a selected GUID on each rule; missing selections do not fall back to a global plan.
- Ordinary power-plan checks sample total CPU usage only when By CPU Load
  has a configured plan and ordinary switching is allowed. When CPU usage is
  needed again after all consumers yielded it, sampling starts with a fresh
  baseline.
- By Focus resolves the app with input focus through `src/foreground/active_window.rs`
  and [GetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getforegroundwindow).
  A temporarily null window is an unavailable observation.
  The foreground observation reads the image path and critical state from the
  same query handle in `src/foreground/process_list.rs`. By Focus and Timer
  Resolution require a confirmed noncritical process. [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew), [IsProcessCritical](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-isprocesscritical)
- The global Automatic power plan restoration policy belongs to
  the Power Plan Control landing page and `src/control/power_plan.rs`. Capture the
  actual active GUID before the first verified automatic switch, preserve it
  across all ordinary feature, CPU Else, and Activity Active plan handoffs, and
  restore only while the expected GUID is still owned and every rule yields.
  Unavailable process, CPU, and activity observations defer
  affected fallthrough; they are not confirmed exits. Restoration uses the
  existing power-scheme APIs and recovery transaction; it adds no native mutation
  owner or persistent power-plan tuning.
- When automation decides to switch mode, Winderust calls the Windows API to set the selected scheme as active.
- Adaptive Processor Power uses `src/control/power_plan.rs` to create and release the temporary `Winderust Adaptive` plan. Startup recovery recognizes the exact current Winderust name and description pair.
- Ordinary automation and the temporary Adaptive plan are mutually exclusive typed controller owners. Window visibility changes cadence, not ownership.
- Before each automatic mutation, the controller records a recovery intent, applies and verifies the active GUID, then commits the intent. Failed application or verification compensates only while a fresh query still reports the attempted target, and confirms the restored GUID before canceling the intent. An observed external selection is preserved.
- Uncertain compensation leaves the acknowledged intent pending without holding
  the recovery mutex. A later verified observation must acknowledge its Commit,
  Cancel, or ownership release before another mutation. A failed Commit
  acknowledgment leaves the verified target in place for the helper; rolling it
  back could hide an earlier restoration baseline behind a committed mismatch.
  Power-plan retries retain the exact intent ID, so an already processed Commit
  can be acknowledged idempotently before another transition begins.
- If an external actor breaks Winderust's expected GUID chain, the controller
  requires the live helper to acknowledge forgetting committed and pending power-plan
  edges before relinquishing or rebasing local ownership. Failed acknowledgment
  keeps release pending and blocks further switches. Restoration rechecks the
  expected managed GUID immediately before switching and skips an observed
  external choice.
- If the retained recovery helper has exited, a verified automatic or Adaptive
  switch can release its captured plan through the same active-scheme APIs. The
  controller checks the Windows GUID before and after the switch. A third GUID
  ends ownership, and an unresolved journal change blocks this fallback.

### Power Scheme APIs

| API | Used for | Reference |
| --- | --- | --- |
| `PowerEnumerate` | Enumerates available power schemes using `ACCESS_SCHEME`. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerenumerate |
| `PowerReadFriendlyName` | Reads the display name for a power scheme GUID. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreadfriendlyname |
| `PowerReadDescription` | Reads the description of schemes named `Winderust Adaptive` to identify the temporary managed plan. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreaddescription |
| `PowerGetActiveScheme` | Reads the currently active power scheme GUID. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powergetactivescheme |
| `PowerSetActiveScheme` | Sets the selected Windows power scheme as active. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powersetactivescheme |
| PowrProf API header | Lists power management functions exposed by `powrprof.h` / `PowrProf.dll`. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/ |

### Power Plan Support APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GUID` | Identifies each Windows power scheme. `src/platform/windows/power_plan.rs` converts them to lowercase settings strings and rejects malformed or non-ASCII input without slicing panics. | https://learn.microsoft.com/en-us/windows/win32/api/guiddef/ns-guiddef-guid |
| `LocalFree` | Frees the GUID pointer returned by `PowerGetActiveScheme`. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-localfree |
| System error codes | Power APIs return Win32 error codes such as `ERROR_SUCCESS`, `ERROR_MORE_DATA`, and `ERROR_NO_MORE_ITEMS`. | https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes |
| `PowerRegisterForEffectivePowerModeNotifications` | Registers the callback that keeps the displayed Windows effective power mode current. Only `S_OK` indicates successful registration. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerregisterforeffectivepowermodenotifications |
| `PowerUnregisterFromEffectivePowerModeNotifications` | Unregisters the callback and waits for active callbacks to complete. If it returns failure, Winderust retains the callback context for process lifetime because Windows may still reference it. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerunregisterfromeffectivepowermodenotifications |

`src/backend/power_source.rs` reports an unknown source for a failed read or
an unknown `ACLineStatus`. `src/runtime/automation/requirements.rs` uses that
result to defer ordinary plan rules when their policy depends on the source.
`src/ui/widgets.rs` disables On Battery profile editing when the same read
reports `BATTERY_FLAG_NO_BATTERY`. A failed read or `BATTERY_FLAG_UNKNOWN`
keeps both editing profiles available.
[GetSystemPowerStatus](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getsystempowerstatus), [SYSTEM_POWER_STATUS](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-system_power_status).

## Automation Event Watcher

`RuntimeHandle` owns `src/backend/windows_events.rs` as an RAII event source. The watcher retains one dedicated hidden-window thread for event-driven automation wakes. Full coverage requires the hidden window, foreground hook, window-creation hook, every configured power-setting notification, suspend/resume notification, and current-session notification. Adaptive CPU Pressure Restraint, Limit Background Processors, and Dynamic Resource Zones can request a hidden window with only the suspend/resume registration. Event-driven safety gates still require full watcher coverage. Each mode releases partial registrations on startup failure. Runtime mode changes join the previous watcher before starting a replacement. Runtime shutdown joins the watcher before joining the automation worker.

When only Windows appearance matters, the hidden top-level window handles theme,
system-color, and DWM colorization messages without installing global hooks or
registering for power or session events. [Settings-change broadcast](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-settingchange) · [DWM colorization broadcast](https://learn.microsoft.com/en-us/windows/win32/dwm/wm-dwmcolorizationcolorchanged).

When A/C and Battery differ in whether Adaptive Engine CPU policies, System
Bottleneck, or Adaptive Processor Power run, the worker requests full coverage
for power-source notifications. Without full coverage it rechecks the source
every second, including when the window is hidden and System Bottleneck sampling
is paused.

The watcher also notifies its owner when its thread stops, including startup
failure or unwinding. Its exit guard marks liveness false before invoking that
notification, so `is_running` cannot report an already-stopping source as active
while the thread finishes. The owner checks liveness again after publishing
startup availability. If a subscriber panics during native dispatch, the watcher
removes it immediately and posts a quit message to its own queue. It publishes
lost coverage before unregistering its event sources. Losing full coverage wakes
automation to release Sleep Prevention requests. Ordinary feature polling
remains available.

The watcher classifies A/C source and power-scheme personality notifications and
suspend/resume broadcasts without dereferencing their payloads. These events
wake automation to recheck the active plan. `src/runtime/automation.rs` samples
the power source for profile selection. `RuntimeCore::note_settings` in
`src/runtime/automation/runner.rs` resets CPU qualification, holds, cached usage,
and the sampling baseline on actual source transitions or suspend/resume. Rules
then wait for a fresh CPU interval. This preserves a CPU rule across notifications
generated by its own successful plan switch. External plan changes invalidate
held state through the controller's active-GUID observation.
[Power-setting notifications](https://learn.microsoft.com/en-us/windows/win32/power/pbt-powersettingchange).

Resource Thresholds alone uses the suspend/resume-only watcher. The runtime
discards its unfinished intervals and CPU baselines on suspend, resume, session
changes reported by the full watcher, or watcher loss. Its sampling gap limit
also invalidates intervals when notifications are unavailable.

| API | Used for | Reference |
| --- | --- | --- |
| `SetWinEventHook` | Receives foreground changes, including transitions to a Winderust window. The top-level window creation hook excludes events from Winderust's own process. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwineventhook |
| `PostQuitMessage` | Shuts down the watcher message loop after a subscriber panic. The hidden window and out-of-context hooks dispatch on the watcher thread, so the quit request affects only that thread. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postquitmessage |
| `RegisterPowerSettingNotification` | Delivers A/C source and power-scheme personality changes to the hidden window. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerpowersettingnotification |
| `RegisterSuspendResumeNotification` | Delivers suspend and resume notifications to the hidden window. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registersuspendresumenotification |
| `WTSRegisterSessionNotification` | Delivers current-session lock, unlock, logon, logoff, and related session changes. | https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsregistersessionnotification |
| `CreateEventW`, `SetEvent`, `MsgWaitForMultipleObjectsEx`, `PeekMessageW` | `src/platform/windows/message_loop.rs` lets the watcher and input hook wait for a private stop event or Windows messages. Shutdown wakes a blocked worker independently of message queue capacity. Each worker checks the stop request while processing queued messages. The watcher publishes lost availability on exit, including on a failed native wait. | [CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw), [SetEvent](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-setevent), [MsgWaitForMultipleObjectsEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-msgwaitformultipleobjectsex), [PeekMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-peekmessagew) |
| `WaitForSingleObject` | Before replacing an event watcher or input hook, `src/platform/windows/message_loop.rs` waits up to one second for its native thread to terminate. A timed-out source is cancelled and retained for retirement before replacement. Readiness uses a separate one-second deadline. Each source cleans up its own registrations. | [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) |

## By Time clock invalidation

`src/backend/windows_events.rs` forwards [WM_TIMECHANGE](https://learn.microsoft.com/en-us/windows/win32/sysinfo/wm-timechange) and [WM_SETTINGCHANGE](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-settingchange) as `ClockChanged`. All setting-change broadcasts conservatively recheck By Time, including time-zone changes, without dereferencing the optional message string. `src/runtime/automation.rs` wakes configured By Time rules in either power profile and `src/runtime/scheduler.rs` invalidates only the power-plan deadline. Policy and the next local-time boundary are recomputed; elapsed-time domains retain monotonic deadlines. Ambiguous local boundaries consider both clock occurrences and select the earliest one still in the future; nonexistent boundaries are skipped. Scheduled checks wait at most 60 seconds so local offset transitions can change rule applicability without a broadcast or a representable endpoint. Earlier rule endpoints and clock events still wake immediately when due.

`src/platform/windows/local_clock.rs` supplies the captured Windows time zone shared by a By Time decision and its deadline scan. `src/features/power_plan_control/by_time.rs` reuses annual offsets for the bounded scan. Timing conversion failures retry at the configured polling interval, capped at 60 seconds. An unreadable local clock alone does not release the current plan, and higher-priority rules and explicit pause or disable still take effect.

| API | Used for | Reference |
| --- | --- | --- |
| `GetDynamicTimeZoneInformation` | Captures the active Windows zone and daylight saving configuration. | [GetDynamicTimeZoneInformation](https://learn.microsoft.com/en-us/windows/win32/api/timezoneapi/nf-timezoneapi-getdynamictimezoneinformation) |
| `GetTimeZoneInformationForYear` | Retrieves the standard and daylight offsets for a local calendar year. | [GetTimeZoneInformationForYear](https://learn.microsoft.com/en-us/windows/win32/api/timezoneapi/nf-timezoneapi-gettimezoneinformationforyear) |
| `SystemTimeToTzSpecificLocalTimeEx`, `SystemTimeToTzSpecificLocalTime` | Projects UTC to the selected local time and verifies candidate rule boundaries by round trip. A zone with dynamic rules disabled or without a registry key uses its captured static rules. Static rules may still include daylight transitions. | [Dynamic conversion](https://learn.microsoft.com/en-us/windows/win32/api/timezoneapi/nf-timezoneapi-systemtimetotzspecificlocaltimeex), [Static conversion](https://learn.microsoft.com/en-us/windows/win32/api/timezoneapi/nf-timezoneapi-systemtimetotzspecificlocaltime), [Dynamic time-zone information](https://learn.microsoft.com/en-us/windows/win32/api/timezoneapi/ns-timezoneapi-dynamic_time_zone_information) |

## Automation Input Hook

`RuntimeHandle` owns `src/activity/input_hook.rs` as an RAII event source. The low-level keyboard and mouse hooks retain their dedicated Windows message-loop thread so hook installation, callback dispatch, unhooking, and thread exit remain paired. Callbacks ignore injected input, recognize activity and app-switch intent, coalesce one typed notification path, and never run feature policy or a Windows mutation. Dropping the source signals its private stop event and joins the thread.

If the subscriber panics, the hook retires it and requests shutdown of its own
message loop. Events still pass to the next native hook. The runtime clears the
retired generation's input timestamps and pending app-switch events, then
rechecks By Activity. Selected devices with no observation remain Unknown.
Late notifications from a previous generation cannot change a replacement.

| API | Used for | Reference |
| --- | --- | --- |
| `SetWindowsHookExW` | Installs low-level keyboard and mouse hooks on their owning message-loop thread. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowshookexw |
| `UnhookWindowsHookEx` | Removes each installed hook exactly once before the source thread exits. | https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-unhookwindowshookex |
| `CallNextHookEx`, `PostQuitMessage` | Forwards native event arguments unchanged, including when a failed subscriber has been retired. Low-level callbacks run on their installing thread, whose message loop exits on the quit request. | [CallNextHookEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-callnexthookex), [PostQuitMessage](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postquitmessage), [LowLevelKeyboardProc](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc), [LowLevelMouseProc](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelmouseproc) |
| `PeekMessageW`, `MsgWaitForMultipleObjectsEx` | Creates the thread's message queue before installing hooks. The shared message loop dispatches callbacks until the stop event is signaled. | [PeekMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-peekmessagew), [MsgWaitForMultipleObjectsEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-msgwaitformultipleobjectsex) |

By Activity uses per-source physical keyboard/mouse timestamps from `src/activity/input_tracker.rs` and controller polling in `src/runtime/automation/runner.rs`. Classification and idle deadlines use only selected sources. Observation starts with a full idle grace period and unavailable selected sources remain Unknown. Home uses the runtime observation for the matching power source, enabled input devices, and idle timeout.

By Activity requests the selected physical input hooks only from enabled power
profiles with a configured plan that can run. App Suspension requests both hooks
while enabled so switch and click events can release manually suspended apps.
Windows can silently remove a low-level hook after a callback timeout. The
documented API provides no removal notification. Worker liveness and generation
tracking cover exits observed by Winderust.

### CPU Pressure Restraint Idle Detection

`src/platform/windows/input_idle.rs` samples [GetLastInputInfo](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getlastinputinfo)
for the session Winderust is running in. The runtime reads it at the existing
Adaptive Engine cadence while CPU Pressure Restraint and Pause when idle are
enabled. It computes elapsed input time with the wrapping 32-bit
[GetTickCount](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-gettickcount)
clock. Failed reads, future ticks, and deltas outside the unambiguous half-range
produce an unavailable observation. Windows can report non-incrementing ticks
and can include input submitted through SendInput.

## System Tray Lifecycle

`src/platform/windows/menu_theme.rs` prepares the native tray menu before each opening. It follows Windows' app light/dark preference using private UxTheme ordinals 135 (`SetPreferredAppMode`, Default=0 / AllowDark=1), 133 (`AllowDarkModeForWindow`), 104 (`RefreshImmersiveColorPolicyState`), and 136 (`FlushMenuThemes`), as used by [Microsoft PowerToys](https://github.com/microsoft/PowerToys/blob/main/src/modules/ZoomIt/ZoomIt/Utility.cpp). These are undocumented exports, not stable SDK contracts. [RtlGetVersion](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdm/nf-wdm-rtlgetversion) gates the changed ordinal-135 signature to Windows 10 build 18362 or later; all exports must resolve from a System32-only `LoadLibraryExW` load retained for the process lifetime. Missing support preserves the standard menu. [SystemParametersInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow) with `SPI_GETHIGHCONTRAST` preserves native high-contrast rendering; failed accessibility queries also select Default. No owner-drawn menu or persistent Windows preference change is used.

`src/ui/lifecycle.rs` assigns the executable's embedded Winderust icon when the native window becomes available, independently of tray installation. `src/backend/tray.rs::set_window_icon` reuses the shared resource loaded by [LoadImageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-loadimagew) and sets both `ICON_SMALL` (caption) and `ICON_BIG` (Alt+Tab) with [WM_SETICON](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-seticon). Shared icon handles remain valid for the process lifetime and must not be destroyed by the caller.

`src/backend/tray.rs` uses a separate native host for tray callbacks. Each successful `NIM_ADD` is followed by `NIM_SETVERSION` with `NOTIFYICON_VERSION_4`, including after Explorer restarts. Failed version negotiation removes the incomplete registration so the existing tray retry can recover. `NIF_SHOWTIP` retains the standard tooltip. The low word of the callback's `lParam` contains the event and the high word identifies the icon. Keyboard activation (`NIN_KEYSELECT`), selection (`NIN_SELECT`), and balloon clicks request Show Winderust. Keyboard and mouse context requests both arrive as `WM_CONTEXTMENU`. See [Shell_NotifyIconW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw) and [NOTIFYICONDATAW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw).

For `WM_CONTEXTMENU`, the callback's `wParam` has no documented coordinates. [Shell_NotifyIconGetRect](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyicongetrect) supplies signed screen coordinates and an exclusion rectangle for [TrackPopupMenuEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenuex). [GetCursorPos](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getcursorpos) supplies a fallback if the shell cannot locate the icon. The tray host requests foreground before tracking and posts `WM_NULL` afterwards for normal repeated popup dismissal. `NIM_SETFOCUS` returns focus to the notification area when the menu closes without opening Winderust or its Exit prompt. See [TrackPopupMenu remarks](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenu#remarks).

The hidden tray host runs the stop-event message loop in `src/platform/windows/message_loop.rs`. `src/backend/tray.rs` also sends a pointer-free stop message with [SendNotifyMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendnotifymessagew) so the owner can call [EndMenu](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-endmenu) during nested popup tracking. The owner releases shortcuts and destroys its own window after tracking returns. The caller uses a bounded [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) on the thread handle and records a shutdown error if the owner stalls.

Tray toggle items use native [AppendMenuW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-appendmenuw) `MF_CHECKED` flags and `MF_POPUP` submenus grouped by navigation section. Attached submenus are owned by the root menu; unattached menus are destroyed on failure. The callback queues typed actions for the UI tick instead of mutating runtime settings. The tray reads the power source when the menu opens and uses that observation for persisted checkmarks and the queued action. When Windows cannot report the source, the menu keeps the master switch and shared feature toggles available and omits profile-specific toggles. `SettingsEditor` persists only the chosen master/feature flag, preserving other drafts and the other power-source profile, and rolling back on save failure. Dashboard/process pause controls are not tray actions.

The main-window subclass in `src/ui/lifecycle.rs` and the tray's hidden top-level
window in `src/backend/tray.rs` acknowledge
[`WM_QUERYENDSESSION`](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-queryendsession)
immediately. A confirmed
[`WM_ENDSESSION`](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-endsession)
closes runtime intake and wakes the normal exit path. A canceled notification
leaves the app running. Cleanup runs outside the window callbacks and can be
interrupted by Windows ending the session.

Tray Exit publishes one quit request. The lifecycle restores the window and
`Workspace` owns confirmation and shutdown. Cancelling preserves Hide to tray
behavior.


| API | Used for | Reference |
| --- | --- | --- |
| `Shell_NotifyIconW` | Adds and removes the icon, enables version-4 callbacks, and returns focus to the notification area after tracking. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw |
| `GetForegroundWindow`, `IsIconic` | Route background or minimized close requests to the quit prompt and foreground close requests through Hide to tray. The decision uses the current window state. | [GetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getforegroundwindow), [IsIconic](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-isiconic) |

## External Web Links

`src/backend/win_util.rs::open_url` opens About and update links through `ShellExecuteW`.
It accepts HTTPS URLs only, rejects credentials and control/whitespace characters, passes
no shell command or parameters, and reports return codes at or below 32 as failures.
`src/ui/settings_pages.rs` reports failures in the workspace.

| API | Used for | Reference |
| --- | --- | --- |
| `ShellExecuteW` | Opens a validated HTTPS link with the registered Windows handler. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecutew |

## Administrator Relaunch And Single-Instance Handoff

`src/main.rs` acquires the session-local single-instance mutex before its administrator check. A fresh
normal launch therefore requests elevation immediately through `src/backend/privilege.rs`, then
exits while the elevated replacement waits for its mutex ownership to end. `ShellExecuteExW` uses
the private elevated-relaunch argument. `SEE_MASK_NOASYNC` completes process creation before the
standard process exits, and `SEE_MASK_NOCLOSEPROCESS` confirms that Windows returned a live
replacement-process handle. If an instance already owns the mutex, an ordinary duplicate instead
signals the session-local auto-reset event that restores the existing window through
`src/backend/tray.rs`; it does not open another UAC prompt or elevated waiter. The primary waits on
that event from a blocked listener thread, so the handoff adds no polling wake source. A failed
mutex wait is reported separately from an occupied mutex. The relaunch code treats
`ERROR_CANCELLED` from `ShellExecuteExW` as the user's response to the elevation prompt and
reports other launch failures.

| API | Used for | Reference |
| --- | --- | --- |
| `ShellExecuteExW` / `SHELLEXECUTEINFOW` | Starts the current executable with the `runas` verb and confirms creation of the elevated replacement before the caller exits. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw / https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| `SEE_MASK_NOASYNC` | Keeps shell activation synchronous because the standard instance exits immediately after a successful launch. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| `SEE_MASK_NOCLOSEPROCESS` | Requests the replacement process handle used to distinguish accepted shell execution from an actual process launch. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| Named mutex / `WaitForSingleObject` | Keeps normal launches single-instance and protects watchdog recovery from startup cleanup. `src/backend/win_util.rs` releases ownership on the acquiring thread. | https://learn.microsoft.com/en-us/windows/win32/sync/mutex-objects / https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject |
| `CreateEventW` / `OpenEventW` / `SetEvent` | Carries a duplicate normal launch to the existing process as a coalescing restore request without polling. A failure to create the event or start its listener appears as a startup warning. An unexpected event wait failure stops the listener and records the native error. | [CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw), [OpenEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-openeventw), [SetEvent](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-setevent), [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) |

## Start with Windows

`src/backend/startup.rs` registers Winderust in the
[per-user Run key](https://learn.microsoft.com/en-us/windows/win32/setupapi/run-and-runonce-registry-keys).
The command quotes the resolved executable path. Launching the executable from the Run key
opens the same CPUI workspace as a normal launch. Registration checks the full command
against the documented 260-character limit before opening the key for writing.

## Winderust Self-Power

`src/backend/self_power.rs` owns Winderust's own process-lifetime priority and Power Throttling state. Before its first write, `SelfPowerController` strictly reads both original values. Failure to capture either reversible baseline blocks the transition. Hidden-to-tray requests EcoQoS and keeps the captured priority when automation is enabled and either saved power profile enables Adaptive Engine process policies. Otherwise it requests Idle priority. Updates are verified and compensated if a write or verification fails. Showing the window and clean shutdown restore execution speed and priority to their captured or directly updated external values. Unrelated changes such as timer-resolution throttling preserve their observed bits without changing the execution-speed baseline. This state is scoped to the Winderust process lifetime.

[Microsoft QoS guidance](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation) reserves EcoQoS for work that does not contribute to the foreground user experience.

`src/platform/windows/self_power.rs` owns the current-process pseudo-handle and every raw query/set
for this lifecycle. It converts the Windows structure to the shared platform-layer typed Power
Throttling value and initializes `PROCESS_POWER_THROTTLING_STATE.Version` to
`PROCESS_POWER_THROTTLING_CURRENT_VERSION` before every read; a zero-initialized query structure is
rejected on supported Windows versions.

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessInformation(ProcessPowerThrottling)` | Captures and verifies Winderust's process power-throttling state. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation |
| `SetProcessInformation(ProcessPowerThrottling)` | Applies and compensates Winderust's composed EcoQoS state without claiming timer-resolution behavior. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation |
| `GetPriorityClass` | Captures and verifies Winderust's original process priority. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass |
| `SetPriorityClass` | Applies Idle priority in the tray when automation is off or both profiles lack Adaptive Engine process policies. Restores the priority baseline. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass |

## Crash Recovery Watchdog

`src/backend/crash_recovery.rs` starts `winderust.exe` in a hidden watchdog
mode before runtime mutations are allowed. The parent sends a pending recovery
intent through the child's inherited standard-input pipe before each reversible
mutation and waits for the child's acknowledgement, then commits or cancels it
after the Win32 result. Pipe closure triggers replay after a crash or forced
termination; a clean shutdown first restores normal feature ownership, then
closes the pipe. The watchdog also invokes the existing narrowly identified
`Winderust Adaptive` stale-plan cleanup. No recovery journal is persisted to
disk.

The parent launches its own executable with private inherited stdin/stdout
pipes and the parent's Windows token. The helper entry point does not elevate.
The protocol trusts the writer that holds the inherited pipe and revalidates
each native target before restoration. The production loop has no additional
command allowlist. The fixture's allowlist limits its test scope.

The optional `recovery-smoke` feature adds isolated subprocess fixtures in
`src/backend/crash_recovery/smoke.rs`, exercised by `tests/recovery_smoke.rs`.
They use the same `run_watchdog_loop`, command acknowledgements, exact-process
validation, native priority adapter, and retrying journal replay as the normal
helper. A command gate limits Process Priority and CPU Sets entries to one
exact disposable `System32\ping.exe` identity. Power-plan, job, thread, and
other process-property entries are rejected before handling. The fixture injects
no-op stale-plan cleanup and bypasses application startup. The production helper
uses `delete_stale_inactive_adaptive_plans`; these tests do not establish
machine-wide plan recovery coverage.

`PowerPlanController` is the sole producer of automatic power-plan journal
transactions. It verifies the active GUID before committing, preserves observed
external selections during compensation, and leaves an acknowledged intent
pending when compensation cannot prove restoration. Pending transitions retain
their distinction from committed edges until a later observation resolves them.

The shared `RecoveryIntent` boundary in `src/backend/crash_recovery.rs` blocks
its transport after a generic Commit failure. Process Priority, Efficiency Mode,
Thread Priority, Dynamic Priority Boost, I/O Priority, GPU Priority, Memory
Priority, and CPU Allocation retain their verified target and original baseline
on that failure. If compensation itself is uncertain, these controllers retain
the acknowledged Begin as pending and block journal reuse until helper recovery;
committing it could conceal an earlier baseline when Windows already restored
the previous value but its readback failed.

`src/control/process.rs::apply_journaled_change` cancels the current intent if
the exact target exits during mutation, verification, or compensation.
`retained_process_error` uses `src/platform/windows/process.rs::exit_confirmed`
on the same handle. A successful [GetExitCodeProcess](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess)
query must return a value other than `STILL_ACTIVE` (259) to confirm exit.
`src/platform/windows/thread_priority.rs::ensure_active` checks the retained
thread with a zero-timeout [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject).
Only `WAIT_OBJECT_0` confirms termination on that handle. Query failures and
access denials preserve uncertainty and the existing recovery safeguards.

Power-plan journal replay in the same module rechecks the live GUID immediately
before restoring and verifies the resulting baseline. In `src/power/powercfg.rs`,
startup stale Adaptive cleanup rechecks activation after matching the current
name and description. It verifies restoration before deleting an active managed
plan. If the source is unavailable, startup reports the failure and preserves the
active plan. The crash helper checks the live GUID before deleting an inactive
managed plan. It runs cleanup for an empty journal or after unrelated replays
fail, provided the Power Plan journal key has finished. The helper uses journal
replay alone to restore an active GUID.

Recovery reopens a process only when its PID, creation time, and executable path
still identify the recorded instance. It restores a property only while the
live value matches the value Winderust expected, so later external changes stop
that recovery chain. A live controller that detects an external ownership break
uses an acknowledged exact-instance/property forget command before abandoning
its local baseline, preventing the watchdog from later replaying a relinquished
entry. Thread recovery additionally validates the thread creation
time and owning process. Process-property and Thread Priority recovery recheck
the observed value before writing and read back the restored value on the same
handle. A failed read or the unchanged managed value leaves the property eligible
for retry while the target may still be alive. A readback with a third value
reports unconfirmed restoration and disables replay for that property. Thread Priority uses
[`GetThreadPriority`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadpriority)
and can confirm exit through
[`GetExitCodeThread`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodethread)
on the same query handle. `STILL_ACTIVE` is inconclusive because a thread can
return it as an exit code. If the retained recovery helper has exited,
`src/control/thread_priority.rs` can release a verified priority claim on the same
thread after checking the expected priority and confirming the restored baseline.
An observed third priority prevents further writes for that claim.

`src/control/process.rs::restore_process_property_without_journal` provides the
same release check for I/O Priority, GPU Priority, Memory Priority, and Dynamic
Priority Boost. Their existing Windows adapters recheck the last managed value
and verify the restored baseline on the exact process after helper exit.

After the helper has
opened and retained the exact named Job Object at Begin, recovery thaws that
job even when the recorded root process has exited. Job descendants join by
default and can remain frozen after their root exits, so root liveness is not a
valid precondition for restoring a helper-owned job. If the watchdog cannot
accept an intent, Winderust blocks the corresponding mutation.

`src/backend/crash_recovery.rs::recover_thread_key` requests only
`PROCESS_QUERY_LIMITED_INFORMATION` for the parent process, matching live Thread
Priority acquisition. Mutation access is requested separately on the exact thread;
a restrictive process DACL must not prevent restoration of an independently
permitted thread change. Process and thread objects have separate security
descriptors and access checks: [process rights](https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights)
and [thread rights](https://learn.microsoft.com/en-us/windows/win32/procthread/thread-security-and-access-rights).
The owned-child regression in `src/backend/crash_recovery/tests.rs` denies parent
process-setting access while preserving thread access and verifies replay.
It runs on a dedicated test thread using a copy of its own primary token:
[DuplicateTokenEx](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-duplicatetokenex)
preserves user/group identity in an impersonation token;
[AdjustTokenPrivileges](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-adjusttokenprivileges)
with `DisableAllPrivileges=TRUE` disables privileges only on that copy, and
[ImpersonateLoggedOnUser](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-impersonateloggedonuser)
applies it only to that thread until exit. This makes the denial assertion
independent of CI runner privileges without changing the process token or
production access checks. Token setup failures fail the test.

For App Suspension and CPU Limiter freeze intents, the watchdog opens and retains its own Job Object
handle before acknowledging the pending freeze. This keeps the object alive if
the main process is force-terminated. The handle requests only
`JOB_OBJECT_SET_ATTRIBUTES`, which is sufficient for the thaw operation and
object retention. The name includes Winderust's executable hash plus the
captured PID and creation time; the retained handle prevents name rebinding
before recovery. Replay thaws through that same handle, including when the recorded root
exits and its descendants remain frozen in the job.

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessId`, `GetProcessTimes`, and `QueryFullProcessImageNameW` | Bind recovery entries to a process instance and prevent PID-reuse restoration. Recovery reads the image through the shared adapter in `src/platform/windows/process.rs` and keeps its existing lossy Unicode journal representation. | [ID](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessid) / [Times](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) / [Path](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) |
| `GetThreadTimes` and `GetProcessIdOfThread` | Revalidate a recorded thread instance and owner before restoring thread priority. | [Times](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes) / [Owner](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessidofthread) |
| `OpenJobObjectW` | Reopens a named App Suspension or CPU Limiter freeze job so the watchdog can retain and thaw it. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-openjobobjectw |

## Efficiency Mode

Efficiency Mode applies Windows EcoQoS and Idle process priority to eligible
processes. Process Priority, Efficiency Mode, Adaptive Engine, and Process List
actions share `PriorityEfficiencyController`. The controller captures one
baseline and selects a single effective owner for overlapping requests.

Implementation paths:

- `src/features/priority_control/efficiency_mode.rs` owns Efficiency Mode target
  policy, protections, exclusions, suppression, status, and Action Log attribution.
- `src/features/cpu_control/adaptive_engine_process.rs`: temporary CPU
  Pressure Restraint priority claims for sustained background CPU use.
- `src/features/cpu_control/adaptive_engine_process/process_control.rs`: read-only
  workload process sampling and identity helpers.
- `src/features/priority_control/process_priority.rs`: static Process Priority
  policy.
- `src/control/priority_efficiency.rs`: sole live process Priority Class and
  Power Throttling baseline, arbitration, mutation, verification, compensation,
  recovery-journal relinquishment, and clean-release authority.
- `src/platform/windows/priority_efficiency.rs`: sole live priority-class and process Power
  Throttling query/set adapter, Windows constant mapping, state conversion, and raw error
  classification.
- `src/backend/crash_recovery.rs`: independent crash-replay mirror.

User-facing behavior:

- Winderust finds eligible processes under the configured cross-session policy
  and preserves all protected-process and access checks. CPU Pressure Restraint
  protects the focused process group, visible-window apps, and active audio.
  Efficiency Mode uses its own foreground and window protection policy.
- It skips Winderust itself, executables whose Process Guard is on,
  protected processes, inaccessible processes, exclusions, and any process
  protected by the active feature's tier policy.
- The runtime worker reopens and revalidates PID, creation time, and exact
  executable path immediately before a read or write.
- It reads the process's existing Power Throttling and Priority Class values
  before the first Winderust mutation and retains one baseline per property and
  exact process instance.
- It enables EcoQoS by setting `PROCESS_POWER_THROTTLING_EXECUTION_SPEED`
  through `SetProcessInformation` and sets `IDLE_PRIORITY_CLASS` as one compound
  Efficiency Mode transaction.
- The Process List context-menu action uses the same Task Manager-style
  invariant. Efficiency Mode reports enabled only when both EcoQoS and Idle
  process priority are observed.
- Priority precedence is Efficiency Mode > Process Priority > CPU Pressure
  Restraint. Restraint uses `GetPriorityClass` to verify `NORMAL_PRIORITY_CLASS`
  before claiming `BELOW_NORMAL_PRIORITY_CLASS` or optional `IDLE_PRIORITY_CLASS`
  with `SetPriorityClass`. Windows documents that child processes can inherit the
  Idle class. The controller restores directly managed process instances.
  Efficiency Mode owns automatic Power Throttling claims.
- It restores only while the live value still equals Winderust's expected
  value. An external change relinquishes ownership and the matching crash
  journal entry without overwriting the external state.
- `src/control/priority_efficiency.rs` rereads the property after the helper
  acknowledges Begin. When a write needs compensation, it checks that the
  live value still matches the attempted value before restoring the prior one.
  An observed external value clears the exact pending and committed journal
  entries together. Failed acknowledgment keeps release pending.
- It restores managed state when claims disappear, automation is disabled, or
  Winderust exits, in reverse successful-application order.

After confirmed helper exit, the Efficiency Mode controller can release a
verified Power Throttling override through the same adapter. It checks the last
managed state and reads back the restored baseline on the exact process.

### EcoQoS APIs

| API | Used for | Reference |
| --- | --- | --- |
| `SetProcessInformation` | `src/platform/windows/priority_efficiency.rs` applies `ProcessPowerThrottling` with `PROCESS_POWER_THROTTLING_STATE` to enable or clear EcoQoS. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation |
| `GetProcessInformation` | The same adapter reads the current `PROCESS_POWER_THROTTLING_STATE` before Winderust changes it, so the controller can restore the exact state later. It initializes `Version = PROCESS_POWER_THROTTLING_CURRENT_VERSION` before every query; zero initialization is invalid for this information class. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation |
| `PROCESS_INFORMATION_CLASS` | Defines `ProcessPowerThrottling`, the information class used for process power throttling. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ne-processthreadsapi-process_information_class |
| `PROCESS_POWER_THROTTLING_STATE` | Holds the throttling version, control mask, and state mask used for EcoQoS. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_power_throttling_state |
| Quality of Service | Explains Windows QoS levels and that `SetProcessInformation` can explicitly tag a process as EcoQoS by toggling `PROCESS_POWER_THROTTLING_EXECUTION_SPEED`. | https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service |

Important behavior from Microsoft: enabling `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` classifies the process as EcoQoS. Windows then tries to improve power efficiency through strategies such as lower CPU frequency or more efficient CPU cores. EcoQoS should be used for work that is not part of the foreground user experience.

### Priority APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GetPriorityClass` | `src/platform/windows/priority_efficiency.rs` reads the existing priority class before the controller changes it. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass |
| `SetPriorityClass` | The same adapter applies the controller's effective Process Priority owner, including Idle priority as the priority half of Efficiency Mode, then restores the captured baseline. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass |
| Scheduling Priorities | Documents process priority classes such as idle and normal. | https://learn.microsoft.com/en-us/windows/win32/procthread/scheduling-priorities |

### Process Access APIs

The Process Path picker uses query handles for observed images and
[`GetSystemWindowsDirectoryW`](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemwindowsdirectoryw)
in `src/foreground/process_list.rs` to look for installed executables whose
Process Guard switch is off. A path can be available for selection before a
process runs or when only query access is available. All process control
features use the saved guard for their target. `src/control/process.rs` verifies
the live executable path and creation time on acquisition. The retained handle
still needs the Windows access for the operation and verified noncritical,
unprotected status. The controller retains the exact identity for restoration.

| API | Used for | Reference |
| --- | --- | --- |
| `CreateToolhelp32Snapshot` / `PROCESSENTRY32W` | `src/runtime/observations.rs` keeps raw process rows from `src/foreground/process_list.rs` for the current catalog. Scoped path matching uses executable filenames and prior PIDs to select rows before opening query handles. A full consumer can finish reading the same rows without recapturing the snapshot or repeating earlier metadata attempts. A raw filename or PID only selects a candidate. Exact identity, path, and protection checks use the existing query paths. | [Toolhelp snapshot](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot) / [Process row](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w) |
| `OpenProcess` | `src/platform/windows/process.rs` maps each typed control operation to its minimal access profile and owns raw acquisition for process-control commands. `src/control/process.rs` then validates PID, creation time, absolute executable path, session policy, process name, critical/protected state, and operation-specific capability on that same retained handle. Other read-only discovery and recovery paths keep their independently justified openers. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess |
| `GetProcessTimes` | Captures creation time when the shared process catalog reads a row's metadata using its existing query handle. Adaptive Engine samples candidate CPU counters in `src/foreground/process_list.rs` and requires creation time to match the catalog row's generation. Without an exact-path exclusion, a candidate that still needs its executable path can use the same `PROCESS_QUERY_LIMITED_INFORMATION` handle for both `GetProcessTimes` and `QueryFullProcessImageNameW`. Typed controls revalidate creation time and exact path immediately before mutation. `src/runtime/observations.rs` sums verified foreground descendant CPU counters. When Adaptive Processor Power is the sole consumer, `src/foreground/process_list.rs` supplies an ancestry snapshot using query access only. By Running App checks the captured creation time before accepting a candidate path. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes |
| `QueryFullProcessImageNameW` | `src/platform/windows/process.rs` shares a checked image-path read across the Process List, Keep Running, Instance Limits, and crash recovery. It starts with 512 UTF-16 units on the stack, grows on `ERROR_INSUFFICIENT_BUFFER` up to 32,768 units including the terminator, and checks the returned count before converting it to a Windows `OsString`. The Process List and Keep Running preserve those code units in paths. Instance Limits rejects invalid Unicode. When `src/runtime/observations.rs` fills a fresh row with its path, the path and creation time share the metadata query handle. Path enrichment for a previously observed row checks its captured generation before accepting the result. By Running App verifies and reads the image even when the catalog contains a path. Rules in one By Running App evaluation share that read. Process mutation paths also revalidate the expected executable path on the same opened handle immediately before the change. Process Guard selects listed executable names across locations. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew |
| `CompareStringOrdinal` | Identifies potential Unicode casing aliases in `src/foreground/process_list.rs::same_executable_path` using the Windows ordinal case table. CPU Allocation (`src/features/cpu_control/cpu_allocation.rs`), By Running App (`src/features/power_plan_control/by_running_app.rs`), Sleep Prevention (`src/features/watchdog/sleep_prevention.rs`), Resource Thresholds (`src/features/watchdog/resource_thresholds.rs`), and the shared match preview (`src/ui/rule_picker.rs`) use ordinal name matching to select candidates for full executable-path verification. Unicode casing aliases require matching canonical path readbacks before Winderust accepts a path match. | https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal |
| `GetExitCodeProcess` | After an identity-query failure, `src/control/process.rs` asks `src/platform/windows/process.rs::exit_confirmed` for positive termination evidence on the same handle. Confirmed exits enter existing restoration cleanup; `STILL_ACTIVE` (including explicit exit code 259) and failed queries preserve the original identity error. Existing query rights suffice; no debug privilege or additional access is requested. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess |
| Process handles and identifiers | Documents that a process ID is valid only until process termination and can be reused, while an open handle continues to identify that process object. Winderust pairs executable-path checks with creation-time checks wherever sampled state crosses into a later mutation. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-handles-and-identifiers |
| Process Security and Access Rights | Documents the query-only `PROCESS_QUERY_LIMITED_INFORMATION` right and the `PROCESS_SET_INFORMATION` right required by `SetProcessInformation`. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights |

Winderust does not enable debug privilege. Elevated process access continues to follow the target process's Windows access checks alongside Winderust's Process Guard, identity, minimal-access, critical-process and protected-process checks.

Exact executable-path comparisons and Process List grouping in
`src/foreground/process_list.rs` preserve whitespace in the native filename.
Windows permits distinct filenames with trailing Unicode whitespace. The
extended path namespace can also preserve trailing ASCII spaces.
[Windows filename whitespace](https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/file-folder-name-whitespace-characters)
[Windows file namespaces](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file)

Executable name rules in By Focus, By Running App, and Resource Thresholds use
`src/foreground/process_list.rs::same_executable_name` for whole-filename
comparison. It uses `CompareStringOrdinal` with the Windows uppercase table
for Unicode casing and preserves whitespace and the original Unicode spelling.
Positive matches still require an observed absolute executable path.

## Advanced Power Plan Tuning

Winderust can apply separate AC and battery processor-power percentages, energy
performance preference, processor boost modes, and long/short-running thread
scheduling policies to a selected Windows power plan. Presets can supply values
for this system-wide tuning.

Implementation paths:

- `src/ui/advanced_power_plan.rs`: plan selection,
  presets, separate A/C and battery controls, and apply/reset UI.
- `src/application/advanced_power_plan_tuning.rs`: typed persistent read,
  staged apply, and mandatory post-attempt readback service. The Windows store
  rechecks the selected GUID using `src/power/powercfg.rs::validate_tuning_plan`
  before writing. It rejects managed Adaptive plans identified by scheme name and
  description through the existing [Power Scheme APIs](#power-scheme-apis).
- `src/power/powercfg.rs`: typed normalization, ordered stages, active-plan refresh decision, and
  managed/persistent domain semantics.
- `src/platform/windows/power_plan.rs`: raw processor-setting reads/writes, scheme activation, GUID
  conversion, and native power-policy boundary.

The explicit tuning service writes changed A/C and battery processor percentages
first, followed by changed boost modes and scheduling policies. It compares the
requested fields with the verified pre-apply values. Adaptive Processor Power
uses the same stage order to write its full profile. Persistent tuning retains
the exact failing stage and re-reads the selected plan after every attempt,
including a partial failure. Success requires readback to match the requested
values on both power sources. Unavailable settings and optional fields omitted
from a preset stay untouched. Unavailable or out-of-range required processor
percentages fail the plan read. Persistent tuning stays outside the automatic
power-plan recovery journal and claim ledger.

Adaptive Processor Power applies optional restraint floors in
`src/control/power_plan.rs` on the temporary scheme. The Windows adapter in
`src/platform/windows/power_plan.rs` addresses class 0 through `CPMINCORES`
and class 1 through `CPMINCORES1` (`GUID_PROCESSOR_CORE_PARKING_MIN_CORES_1`
in `winnt.h`). The class 1 floor requires a matching processor efficiency
class in the Windows topology. The controller retains the normal values
for restoration after a partial write and rechecks active-plan ownership
before restoring them. A 100% minimum disables parking for that class
within each NUMA node.
[Microsoft CPMinCores](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-core-parking-cpmincores)
[Microsoft processor power management](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configure-processor-power-management-options)

If the active-plan query or reactivation fails after values were stored, Apply
can retry once the full readback matches the reviewed result. The retry checks
the stored values again and skips unchanged setting writes. It calls
[PowerSetActiveScheme](https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powersetactivescheme)
only when a fresh query identifies the selected plan as active. After a verified
Apply retry, Restore previous values uses the original pre-write snapshot.

| API / Setting | Used for | Reference |
| --- | --- | --- |
| `PowerWriteACValueIndex` / `PowerWriteDCValueIndex` | Writes separate AC and battery processor settings in the selected power plan. | [AC](https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerwriteacvalueindex) / [DC](https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerwritedcvalueindex) |
| `PowerReadACValueIndex` / `PowerReadDCValueIndex` | Reads separate AC and battery processor settings in the selected power plan. | [AC](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreadacvalueindex) / [DC](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreaddcvalueindex) |
| Processor power management options | Defines the processor settings and profiles used by Windows. | https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configure-processor-power-management-options |
| Core parking minimum cores | Sets the percentage of logical processors that must remain unparked. | https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-core-parking-cpmincores |
| Processor performance min/max | Sets minimum and maximum processor performance percentages. | [Minimum](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-perf-state-engine-minperformance) / [Maximum](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-perf-state-engine-maxperformance) |
| `PerfEnergyPreference` (`PERFEPP`) | Reads and writes the optional 0–100 scheme value through `src/platform/windows/power_plan.rs`. The SDK's `GUID_PROCESSOR_PERF_ENERGY_PERFORMANCE_PREFERENCE` (`36687f9e-e3a5-4dbf-b1dc-15eb381c6863`) identifies this setting in the processor subgroup. Windows uses it on systems with CPPC v2 and autonomous mode enabled. Readback verifies the stored policy only. Winderust leaves the separate efficiency-class override (`PERFEPP1`) alone. | [PerfEnergyPreference](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-perf-state-engine-perfenergypreference) |
| Processor performance boost mode | Controls Windows processor boost policy values such as disabled, enabled, aggressive, and efficient modes. | https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-perf-state-engine-perfboostmode |

Optional setting details:

- `src/power/plan.rs` maps documented indices 0–5 to `ProcessorSchedulingPolicy`.
  Explicit tuning and preset values contain optional scheduling overrides.
  Adaptive processor profiles supply no scheduling or energy preference overrides.
- `src/platform/windows/power_plan.rs` reads SDK `GUID_PROCESSOR_PERFORMANCE_BOOST_MODE`
  (`be337238-0d82-4146-a960-4f3749d470c7`), `GUID_PROCESSOR_THREAD_SCHEDULING_POLICY`
  (`93b8b6dc-0698-4d1c-9ee4-0644e900c85d`) and `GUID_PROCESSOR_SHORT_THREAD_SCHEDULING_POLICY`
  (`bae08b81-2d5e-4688-ad6a-13243356654b`) from the processor subgroup.
  `src/power/powercfg.rs` classifies each optional read independently for AC and
  battery. `ERROR_FILE_NOT_FOUND` becomes missing, other read failures become
  unreadable, and unrecognized indices retain their raw value for display and
  stale review checks.
- `src/ui/advanced_power_plan.rs` shows the availability of each control.
  Presets can only edit controls with recognized values. Apply and Restore skip
  unavailable settings and re-read the plan after an attempted write.
- [SchedulingPolicy](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configuration-for-hetero-power-scheduling-schedulingpolicy): long-running threads, alias `SCHEDPOLICY`, indices 0 All / 1 Performance / 2 Prefer performance / 3 Efficiency / 4 Prefer efficiency / 5 Automatic.
- [ShortSchedulingPolicy](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configuration-for-hetero-power-scheduling-shortschedulingpolicy): short-running threads, alias `SHORTSCHEDPOLICY`, same six values. Windows determines the short/long threshold; Winderust does not change that threshold.
- [Microsoft SDK declarations](https://github.com/microsoft/win32metadata/blob/main/generation/WinSDK/RecompiledIdlHeaders/um/winnt.h): direct source for the two scheduling GUIDs.

## Priority Control

**At launch priorities.** The adapter in
`src/application/process_priority_at_launch.rs` uses the 64-bit
HKLM Image File Execution Options (IFEO) registry view. The image key contains
`UseFilter=1` and an ownership record. Each Winderust filter has the exact
`FilterFullPath` and one or more `PerfOptions` DWORDs. Windows reads the policy
during process creation. Process Lasso documents registry enforcement for the
same three priority types. IFEO's public documentation identifies the image key.
The priority encoding and full-path lookup are Windows implementation details.
[Microsoft IFEO reference](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/xperf/image-file-execution-options) · [Process Lasso priority enforcement](https://bitsum.com/apps/process-lasso/docs/rules/priorities/#enforce-by-windows-registry) · [FilterFullPath lookup](https://www.geoffchappell.com/studies/windows/win32/ntdll/api/rtl/rtlexec/openimagefileoptionskey.htm)

| `PerfOptions` DWORD | Supported values |
| --- | --- |
| `CpuPriorityClass` | Idle 1, Below Normal 5, Normal 2, Above Normal 6, High 3 |
| `IoPriority` | Very Low 0, Low 1, Normal 2 |
| `PagePriority` | Very Low 1, Low 2, Medium 3, Below Normal 4, Normal 5 |

Windows 11 build 26300.9974 honored these values on suspended test processes.
With a Below Normal parent, `CpuPriorityClass=4` left the child at Below Normal.
`IoPriority=3` left I/O Priority at Normal. A same-name executable outside the
selected path retained its baseline. Process Priority readback uses
`GetPriorityClass`. Memory Priority uses `GetProcessInformation` with
`ProcessMemoryPriority`, and I/O Priority uses the existing NT query class 33.
[GetPriorityClass](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) · [Memory Priority information](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-memory_priority_information)

Winderust writes only fresh image keys or keys whose entire contents match its
recorded filters. Each image update uses a registry transaction and committed
readback. A conflict leaves that image intact and allows independent updates.
Removing the last filter removes the owned image key. Windows resumes its own
initial priority selection on the next launch.
[Transacted registry creation](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regcreatekeytransactedw) · [Transacted registry deletion](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regdeletekeytransactedw)

Immediate Action uses `src/control/process.rs::open_process_for_property_query`
to verify creation time, executable identity and session on a handle opened
with `PROCESS_QUERY_LIMITED_INFORMATION`. Priority and Efficiency Mode use the
existing priority and power-throttling readers. The affinity reader verifies
the supported processor group before displaying its mask.
[GetPriorityClass](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) · [GetProcessAffinityMask](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getprocessaffinitymask)

Dynamic Priority Boost, I/O Priority and Memory Priority use the same identified
query handle. Thread Priority opens query-only thread handles and verifies the
owning process. GPU Priority uses the saved guard and the existing set-information
access profile. The D3DKMT getter does not document its required access mask.
A disposable Direct3D process on the tested Windows system returned
`STATUS_ACCESS_DENIED` for both limited and full query-only handles and
succeeded with `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION`.
[GetProcessPriorityBoost](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesspriorityboost) · [GetThreadPriority](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadpriority) · [D3DKMTGetProcessSchedulingPriorityClass](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtgetprocessschedulingpriorityclass)

Implementation entry points:

- `src/features/priority_control/process_priority.rs`
- `src/control/priority_efficiency.rs`: sole Process Priority and process Power
  Throttling baseline, owner arbitration, compound Efficiency Mode transition,
  mutation, verification, compensation, journal relinquishment, and
  clean-release authority.
- `src/platform/windows/priority_efficiency.rs`: sole live priority-class and process Power
  Throttling constant conversion, query/set, and Win32 failure-classification adapter; crash
  recovery and Winderust self-power retain their separate allowlisted contracts.
- `src/features/priority_control/thread_priority.rs`
- `src/features/priority_control/dynamic_priority_boost.rs`: Dynamic Priority Boost policy, tiering, rules, suppression, status, and Action Log.
- `src/control/process.rs`: shared exact process identity and mechanism-specific access safety boundary.
- `src/control/thread_priority.rs`: sole Thread Priority process/thread identity,
  enumeration, baseline, owner, mutation, verification, compensation, journal
  relinquishment, and clean-release authority.
- `src/platform/windows/thread_priority.rs`: sole live Toolhelp enumeration, thread open/owner/time
  query, priority constant mapping, and priority query/set adapter; crash recovery retains its
  separate replay-only thread path.
- `src/control/dynamic_priority_boost.rs`: sole Dynamic Priority Boost baseline, owner, transaction, verification, compensation, and clean-release authority.
- `src/platform/windows/dynamic_priority_boost.rs`: sole live Dynamic Priority Boost query/set adapter; crash recovery retains its independent replay-only mirror.
- `src/features/priority_control/io_priority.rs`: I/O Priority policy, tiering, rules, preservation, suppression, status, and Action Log.
- `src/control/io_priority.rs`: sole I/O Priority process identity, raw baseline, owner, transaction, verification, compensation, journal relinquishment, and clean-release authority.
- `src/platform/windows/io_priority.rs`: sole live NT declaration, numeric information class, query/set, and NTSTATUS-classification adapter; crash recovery retains its independent replay-only mirror.
- `src/features/priority_control/gpu_priority.rs`: GPU Priority policy, tiering, rules, preservation, suppression, pending-context handling, status, and Action Log.
  `gpu_priority/skip_log.rs` retains the controller's operation and observed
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
- `src/control/gpu_priority.rs`: sole GPU Priority process identity, raw baseline, owner, transaction, verification, compensation, journal relinquishment, and clean-release authority.
- `src/platform/windows/gpu_priority.rs`: sole live D3DKMT query/set and NTSTATUS-classification adapter; crash recovery retains its independent replay-only mirror.
- `src/features/priority_control/memory_priority.rs`: Memory Priority target policy, tiering, rules, preservation, suppression, status, and Action Log attribution.
- `src/control/memory_priority.rs`: sole Memory Priority process identity, simultaneous-owner arbitration, raw baseline, transaction, verification, compensation, journal relinquishment, and clean-release authority.
- `src/platform/windows/memory_priority.rs`: sole live Memory Priority raw-class conversion and query/set adapter; crash recovery retains its independent replay-only mirror.

| Product feature / API | Used for | Reference |
| --- | --- | --- |
| Process Priority: `GetPriorityClass` / `SetPriorityClass` | `src/platform/windows/priority_efficiency.rs` is the sole live query/set adapter. The typed controller owns exact-process baselines, owner arbitration, Begin/apply/verify/Commit, compensation, relinquishment, and clean release. Process Priority, Efficiency Mode, CPU Pressure Restraint, and Process List commands share it. Crash recovery retains a separate replay-only setter. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getpriorityclass) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass) |
| Process Power Throttling: `GetProcessInformation` / `SetProcessInformation` | `src/platform/windows/priority_efficiency.rs` is the sole live `ProcessPowerThrottling` adapter and initializes the required current-version field before reads. `src/control/priority_efficiency.rs` owns the raw baseline, Efficiency Mode transaction, verification, compensation, and restoration. Adaptive Engine can independently set the execution-speed bit pair during verified CPU restraint and preserves timer-resolution bits. Crash recovery retains a separate replay-only setter. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation) / [Windows QoS](https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service) |
| Thread Priority: `WaitForSingleObject` | `src/platform/windows/thread_priority.rs` opens threads with `THREAD_SYNCHRONIZE` and checks the retained handle with a zero timeout. `src/control/thread_priority.rs` validates liveness before identity checks, queries, journaling, and writes so exited threads follow typed cleanup instead of restoration failure. Real access and journal errors remain failures. | https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject |
| Thread Priority and CPU Limiter: `CreateToolhelp32Snapshot`, `Thread32First`, and `Thread32Next` | `src/platform/windows/thread_inventory.rs` owns the snapshot for both features. It checks the returned `dwSize` against the full thread and owner ID fields and rejects an incomplete inventory. Thread Priority preserves snapshot order and shares one fresh inventory for grouped Process List readback. CPU Limiter collects threads only for its selected processes. Before acting on a candidate, each controller verifies its exact thread identity. | [Snapshot](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot) / [First](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32first) / [Next](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32next) |
| Thread Priority: `GetThreadPriority` / `SetThreadPriority` | The same adapter is the sole live query/set boundary. The typed controller reads, applies, verifies, compensates, and restores per-thread state; static policy, Adaptive replacement policy, and Process List commands share exact baseline/expected chains. Crash recovery retains a separate replay-only setter. Before new mutations, the controller preserves baselines outside the seven ordinary Win32 priority values, including realtime-only offsets. Background mode was locally observed returning -4 from GetThreadPriority, which SetThreadPriority rejected with error 87; that raw offset is not a documented portable restoration contract. Do not clamp it or treat error 87 as proof of exit. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadpriority) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setthreadpriority) |
| Thread Priority: `GetThreadTimes` | The adapter reads creation time; the controller binds ownership and recovery to it so a recycled thread ID cannot receive or restore another thread's state. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes |
| Thread Priority: `GetProcessIdOfThread` | The adapter reads the owning PID immediately before a controller query, journal transaction, or write; the controller rejects any mismatch with the verified process identity. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessidofthread |
| Dynamic Priority Boost: `GetProcessPriorityBoost` / `SetProcessPriorityBoost` | `src/platform/windows/dynamic_priority_boost.rs` is the sole live query/set adapter. The typed controller owns Begin, apply, verify, Commit, compensation, external-break relinquishment, and clean release. Static policy, Adaptive replacement policy, and Process List commands share its exact-identity baseline/expected chain; crash recovery retains a separate replay-only setter. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesspriorityboost) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocesspriorityboost) |
| Memory Priority: `GetProcessInformation` / `SetProcessInformation` | `src/platform/windows/memory_priority.rs` is the sole live raw-class query/set adapter. The typed controller preserves unknown raw values and owns Begin/apply/verify/Commit, compensation, arbitration, relinquishment, and clean release. Memory Priority and Process List commands share one exact-process raw baseline and expected-value chain. Crash recovery retains a separate replay-only setter. | [Get](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation) / [Set](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation) |
| `MEMORY_PRIORITY_INFORMATION` | Defines the memory-priority value passed to the process information APIs. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-memory_priority_information |
| I/O Priority: `NtQueryInformationProcess` / `NtSetInformationProcess` | `src/platform/windows/io_priority.rs` is the sole live declaration/query/set adapter for numeric process information class 33. The typed controller preserves unknown raw values and owns Begin/apply/verify/Commit, preservation, compensation, relinquishment, and clean release. I/O Priority, verified Adaptive restraint, and Process List commands share one exact-process baseline and expected-value chain. The dedicated policy and manual choices take precedence over Adaptive restraint. Crash recovery retains a separate replay-only setter. | https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess |
| I/O Priority privilege | `src/platform/windows/io_priority.rs::with_privilege_retry` retries a privilege-denied operation once after enabling only SeIncreaseBasePriorityPrivilege on the current primary token; it checks both the API result and ERROR_NOT_ALL_ASSIGNED. Successful setup is cached; failures remain retryable. Live writes and crash replay share this helper; operations Windows permits without the privilege remain allowed. Missing privilege/access errors suppress new application retries, never discard pending restoration. Numeric class 33 and its privilege requirement remain an undocumented NT contract described by phnt. | [AdjustTokenPrivileges](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-adjusttokenprivileges) / [phnt ProcessIoPriority](https://github.com/winsiderss/systeminformer/blob/master/phnt/include/ntpsapi.h) |
| GPU Priority: `D3DKMTGetProcessSchedulingPriorityClass` / `D3DKMTSetProcessSchedulingPriorityClass` | `src/platform/windows/gpu_priority.rs` is the sole live query/set adapter and keeps the observed `STATUS_INVALID_PARAMETER`-as-temporary-context interpretation local. The typed controller owns Begin/apply/verify/Commit, preservation, compensation, relinquishment, and clean release. Static policy, Adaptive replacement policy, and Process List commands share one exact-process baseline/expected chain; crash recovery retains a separate replay-only setter. | [Get](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtgetprocessschedulingpriorityclass) / [Set](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/nf-d3dkmthk-d3dkmtsetprocessschedulingpriorityclass) |
| `D3DKMT_SCHEDULINGPRIORITYCLASS` | Defines the GPU scheduling priority values. | https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/ne-d3dkmthk-_d3dkmt_schedulingpriorityclass |

Compatibility note: Microsoft documents `NtQueryInformationProcess` as an
internal interface that can change and recommends public alternatives where
available. The numeric I/O priority class and `NtSetInformationProcess` use in
Winderust are not documented as stable public SDK contracts. Keep their
declarations and class constant beside the typed I/O Priority adapter, preserve
failure handling, and revalidate them against supported Windows versions when
that boundary changes.

Microsoft defines the six `D3DKMT_SCHEDULINGPRIORITYCLASS` values in increasing
order from Idle through Realtime. The Get and Set documentation does not define
`STATUS_INVALID_PARAMETER` as a formal "no GPU context" signal. Winderust's
typed GPU adapter treats that status as a temporary unavailable/pending
condition based on observed Windows behavior and the previous product contract;
keep this inference isolated in the adapter and revalidate it when the WDK
boundary or supported Windows versions change.

## Memory Trim

Implementation entry points:

- `src/features/watchdog/memory_trim.rs`
- `src/control/memory_trim.rs`
- `src/platform/windows/memory_trim.rs`
- `src/runtime/automation/runner/resource_thresholds.rs` dispatches the Resource
  Thresholds memory response through the same controller as the Process List
  command in `src/runtime/automation/runner.rs`.

| API | Used for | Reference |
| --- | --- | --- |
| `GlobalMemoryStatusEx` | Reads overall physical-memory load and availability. | https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-globalmemorystatusex |
| `GetProcessTimes`, `QueryFullProcessImageNameW` | With focus exclusion enabled, Memory Trim uses the foreground image associated with the current catalog generation. When the catalog has no image, `src/foreground/process_list.rs::observed_process_executable_path` confirms the observed creation time and reads the image on one query handle. Trimming pauses if this image is unavailable. | [Times](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) / [Image path](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) |
| `EnumWindows`, `IsWindowVisible`, `IsIconic` | With visible-window exclusion enabled, `src/features/watchdog/memory_trim.rs` uses the per-cycle window inventory in `src/runtime/observations.rs` and shares Process Priority's PID and executable-path protection. Trimming pauses if the inventory is unavailable. | [EnumWindows](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows) / [IsWindowVisible](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-iswindowvisible) / [IsIconic](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-isiconic) |
| `K32GetProcessMemoryInfo` | The typed command boundary measures before/after working-set reduction, not system RAM reclaimed; failed post-trim queries leave the reduction unknown. | https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo |
| `SetProcessWorkingSetSize` | `src/platform/windows/memory_trim.rs` alone passes `SIZE_T(-1)` for both bounds to remove as many pages as possible. `MemoryTrimController` supplies a handle with exact creation/path identity, critical/PPL, current-session policy, and `PROCESS_SET_QUOTA` validation immediately before the irreversible call. | https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-setprocessworkingsetsize |


## Service host detection

`src/platform/windows/service_hosts.rs` opens the local Service Control Manager with
`SC_MANAGER_ENUMERATE_SERVICE` and reads active `SERVICE_WIN32` service process IDs.
The adapter pages aligned `SC_ENUM_PROCESS_INFO` buffers within the documented 256 KiB
limit and closes its SCM handle. Windows may omit services when the caller lacks
`SERVICE_QUERY_STATUS`. `src/runtime/observations.rs` lazily shares the enumeration
result within the current reconciliation pass. Adaptive Engine uses it for eligible
policies with Exclude service hosts on. Priority Control defaults and bulk Memory
Trim also require a known non-service account and a nonzero session. An enumeration
failure withdraws guarded Adaptive Engine and default Priority Control claims and
pauses bulk trimming. Policy selection still precedes exact-target validation and
Windows access checks.
[OpenSCManagerW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-openscmanagerw) ·
[EnumServicesStatusExW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-enumservicesstatusexw) ·
[CloseServiceHandle](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-closeservicehandle)

## CPU Sets (Soft) and Processor Affinity (Hard)

Winderust exposes two separate per-app rule features. CPU Sets (Soft) applies
preferred Windows CPU Sets and is the recommended default. Its editor and
coordinator retain group-qualified selections, resolving every selected
`{ group, number }` to a current CPU Set ID. A processor-group preset contains all
verified logical processors in that group. Processor Affinity (Hard) applies a
strict process affinity mask and remains limited to group 0. New hard claims
require GetProcessGroupAffinity to report exactly group 0 before any ownership
handoff, preventing a group-0 mask from being reinterpreted in another primary
group. Compensation, release, and recovery do not depend on this new-claim guard.
All automatic CPU allocation shares one coordinator with this order: CPU Sets
(Soft) > Processor Affinity (Hard) > Instance Balancing > CPU Limiter > Adaptive Engine.
CPU Sets and affinity cannot remain simultaneously Winderust-owned for one exact process instance. Adaptive
Engine retains group-0 selection and sampling; its policy choices do not create
another mutation owner.

Limit Background Processors adds guarded exact and relative affinity claims to the same
coordinator. Reduce affinity (Hard) verifies a single group-0 mask, then selects a stable
subset of the captured process affinity. Both guarded methods read the process's default
CPU Sets before writes. If a live mask or CPU Set assignment no longer matches a verified
managed value, the coordinator relinquishes it without overwriting the external assignment.

After the retained recovery helper has exited, `src/control/cpu_allocation.rs`
can restore an owned baseline even if recovery cannot acknowledge Begin. Release
rechecks the expected assignment and verifies the restored value on the same
process handle. The Processor Affinity path verifies group 0 before writing.

`src/control/cpu_allocation/child_affinity.rs` checks the inherited hard mask of
direct child processes. It verifies Toolhelp parent identity against retained
process handles and compares the child creation time with the verified narrowing
time. It uses the existing group, affinity, CPU Set, and recovery boundaries. A
live mask can match an inherited mask even when the child set the same value
independently. [Process inheritance](https://learn.microsoft.com/en-us/windows/win32/procthread/inheritance)
· [Toolhelp process entry](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w)

Windows process affinity sets one group-relative mask. On Windows 11 and Windows
Server 2022, default affinity may span groups while process mask readback exposes
the primary group. CPU Sets (Soft) provide the cross-group placement workflow.
[SetProcessAffinityMask](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-setprocessaffinitymask) ·
[GetProcessAffinityMask](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getprocessaffinitymask)

`src/platform/windows/cpu_allocation.rs::cpu_set_inventory_from_bytes` retains
`SYSTEM_CPU_SET_INFORMATION.CpuSet.Group`, `LogicalProcessorIndex`, and the
`Allocated` flag for every record. `CpuSetRecord` distinguishes allocated from
unallocated mappings; unallocated does not prove scheduling eligibility. The
documented `AllFlags` bit 1 carries `Allocated`. The shared query uses a null
process handle, so it does not classify `AllocatedToTargetProcess`. CPU Set IDs
and allocation flags are sampled runtime facts, not saved processor identities
or reservations made by Winderust.
`src/control/cpu_allocation.rs::CpuSetInventory` rejects duplicate processor
identities, duplicate IDs, and incomplete selected membership before changing
ownership and retains allocation state in the same per-operation cache. Existing
CPU Sets (Soft) and Adaptive Engine selections continue to resolve both allocated
and unallocated IDs; Windows determines their effect. CPU Set application,
verification, compensation, and restoration still
use the complete ID list through the existing process-default APIs; an empty
baseline is restored as an empty list. No new setter, recovery schema, affinity
override, or undocumented multi-group contract is introduced.

Readback confirms the process-default assignment, not effective thread residency.
Windows documents that thread-selected CPU Sets supersede process defaults, hard
affinity takes precedence, reserved CPU Sets may be unavailable, and assignments
outside a thread's hard-affinity groups may be ignored. Winderust does not alter
thread affinity to work around these restrictions. See [CPU Sets](https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets)
and [SYSTEM_CPU_SET_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information).

Efficiency Mode exposes Foreground Detection and Visible Window Detection. CPU Limiter's CPU time method,
CPU Sets (Soft), and Processor Affinity (Hard) classify each matched process as Focus, Visible
Window, or Background and select that tier's policy. Foreground
resolution starts from the active window; visible-window detection keeps top-level windows that are
visible, not minimized, and not DWM-cloaked. Both classifications include sibling processes with
the same executable path. Visible Window sibling matching requires an absolute image tied to the
captured process generation. A missing or stale image leaves the directly observed PID in the
window inventory. A fully covered window still qualifies because `IsWindowVisible` reports window
style state rather than pixel occlusion. CPU allocation requires a verified foreground
executable when the Focus selection differs from either Visible Window or Background. It requires
a visible-window observation when the Visible Window and Background selections differ.

Implementation paths:

- `src/control/cpu_allocation.rs`: sole live affinity and CPU Set ownership coordinator,
  exact-identity validation, claim arbitration, baseline/expected state, mutual exclusion,
  recovery sequencing, compensation, and clean release.
- `src/control/cpu_allocation/instance_balancing.rs` and `eligibility.rs`:
  guarded Instance Balancing backend requests, exact-process drift suppression,
  confirmed original-state eligibility, and whole-core/unallocated-Set validation.
  The automatic producer in `src/runtime/automation/instance_balancing.rs` uses
  retained membership and owner-aware preflight; the feature module owns whole-core
  planning and qualification. Configuration defaults off and is edited in `src/ui/cpu_pages/instance_balancing.rs`.
- `src/platform/windows/cpu_allocation.rs`: sole live affinity/CPU Set query and setter adapter,
  including packed `GetSystemCpuSetInformation` conversion and new-claim processor-group validation.
- `src/platform/windows/cpu_allocation/topology.rs`: read-only `RelationAll` capture and
  packed core, active-group, cache, and NUMA relationship validation.
- `src/cpu_topology.rs`: canonical, validated group-qualified topology facts and
  topology-bound saved selections and fallible group-0 projection; no native APIs or mutation ownership.
- `src/features/cpu_control/cpu_allocation.rs`: explicit-rule discovery,
  Focus/Visible Window/Background tier selection, topology policy, failure suppression,
  status, and Action Log reporting.
- `src/features/cpu_control/cpu_limiter/affinity.rs`: per-instance CPU counter qualification
  for Load-triggered affinity. The coordinator intersects the requested mask with live affinity
  and checks for an external process-default CPU Set selection before applying it.
- `src/features/cpu_control/adaptive_engine_process.rs`: pressure, candidate,
  topology, saturation, and rebalance policy only.
- `src/backend/crash_recovery.rs`: independent crash-recovery mirror for
  affinity and CPU Set values.

Every claim is bound to PID, creation time, and normalized absolute executable
path, then reopened through the shared process-control safety boundary before a
write. A higher-owner release queues the exact process key instead of executing
another producer's stored claim. After all CPU producers have processed that
worker pass, `RuntimeCore` asks the coordinator to re-resolve the effective
claim and reopen it with the current cross-session setting. If no claim remains,
the coordinator restores the first baseline only while the live state still
matches Winderust's expected value. External changes break ownership and are
left untouched after the recovery entry is relinquished. A fresh effective CPU
Sets (Soft), Processor Affinity (Hard), or Adaptive Engine claim can deliberately
reapply its selection after drift, capturing the external value
as its new restoration baseline. Equality with an expected value alone does not
prove a recovery Commit was acknowledged. Shutdown skips the
pass-end handoff and directly restores coordinator-owned state in reverse
application order. Failed release-only cleanup retries with bounded one-to-60
second backoff; repeated identical attempts do not create repeated Action Log
failures, and a newly queued handoff bypasses an older retry deadline.

Instance Balancing uses the same native adapter, process-control safety boundary,
and recovery journal. Its direct claims and delayed handoffs both check the
original allowed affinity, empty original default Sets, complete current CPU Set
mappings, whole active SMT cores, and the documented `Allocated` flag. It excludes
all allocated Sets without interpreting target-specific reservation ownership.
Native read failures and uncertain journal state cannot authorize placement;
expected-value equality alone cannot turn uncertain state into confirmed state.
Fresh affinity/default-Set reads guard the final apply path against observed
drift, but do not lock another process's native writes. The backend validates
individual shares. The producer separately plans sampled cohort membership and
disjoint desired shares; neither layer proves physical-core exclusivity or performance.

`GetProcessDefaultCpuSets` buffer discovery accepts
`ERROR_INSUFFICIENT_BUFFER` as the only larger-buffer signal. A successful
zero-count probe represents a genuinely empty CPU Set list. Both the live
Windows adapter and crash-recovery mirror follow this contract.

The read-only native helper in `scripts/adaptive_runtime_benchmark.ps1` also
queries `GetProcessDefaultCpuSets` for generated benchmark workers. The runner
uses those observations to reject an unclean baseline and confirm actual CPU
Set allocation with CPU Pressure Restraint off. The helper does not set CPU Sets
or own process state; the headless production runtime and its recovery client
retain restoration ownership.

### CPU Allocation APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessAffinityMask` | `src/platform/windows/cpu_allocation.rs` reads the current process and system affinity masks before the coordinator changes them. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessaffinitymask |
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

## CPU Limiter Duty Cycling

CPU Limiter defaults for the selected power profile target 1% to 100% Allowed CPU Time for Focus,
Visible Window, and Background app groups within a fixed 100 ms cycle. Each rule tier can use
Profile Limit for Winderust's matching target, Custom for its own 1% to 100% target, or
No Time Cap to turn off the cap for that tier. Winderust schedules duty cycling only for targets
below 100%.
This is wall-clock duty cycling, not processor affinity and not Windows Job Object
CPU-rate control. During the awake phase the app may use any processors Windows schedules for it;
during the frozen phase its selected backend prevents execution. Future child processes normally
join the primary Job Object backend. At very low values, timer and freeze/thaw transition latency
can raise observed CPU use above the target, so those settings are approximate.

Before assigning a matched child its own limiter job, the shared suspension controller revalidates
the child and uses `IsProcessInJob` against each active Winderust ancestor job identified by the
verified process snapshot. A child already covered by that job keeps the ancestor's duty cycle and
does not receive a nested limiter job. A pre-existing or breakaway child that is not a member still
receives its own exact job.

Job Object acquisition remains primary. Only `SuspensionError::NotSupported`, which identifies an
incompatible existing Job Object, selects the private fallback in
`src/control/cpu_limiter/thread_fallback.rs`; access-denied, exited, protected, reused, and
unverifiable targets remain failures. App Suspension remains Job-only. The fallback captures exact
thread IDs, creation times, and baseline suspend counts through
`src/platform/windows/thread_suspension.rs`, owns exactly one suspend-count increment per thread,
and refuses conflicting counts. Each frozen worker batch freezes known threads, takes one Toolhelp
inventory for all due fallback processes, and Process-Snapshots only processes with unknown thread
IDs before adopting them.

The external watchdog records each exact thread before suspension and calls `ResumeThread` once
only when process identity, thread identity, and the current count all match the recorded owned
increment. It checks the previous count returned by Windows to confirm it released that increment.
A conflicting return leaves the release unconfirmed and closes replay for that thread key because
the operation may already have changed the count. Ordinary awake phases retain the recovery entry;
final release thaws before forgetting it. CPU Limiter target refresh and process appearance discovery
stay at a one-second maximum while a valid limiter rule is active, including hidden and Adaptive
Engine modes.

`src/control/cpu_limiter.rs` owns one worker and every target schedule.
`src/platform/windows/cpu_limiter.rs` owns the high-resolution waitable timer, command event, and
multi-object wait. `src/control/suspension.rs` owns exact-process Job Object acquisition and combines
CPU Limiter and App Suspension owner phases into one effective frozen state. Recovery stays armed
across limiter duty cycles and is forgotten only after the last owner releases the job.

The opt-in mechanism comparison in `src/runtime/benchmark/cpu_limiter.rs`
uses these production controllers and the CPU allocation coordinator on disposable
child processes. It reads process CPU time through the existing
[`GetProcessTimes`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)
adapter, brackets counter reads with a monotonic clock, and verifies exact baseline
affinity/CPU Sets restoration before each child exits. It adds no native mutation
adapter or automatic CPU Limiter policy.

`src/platform/windows/runtime_benchmark.rs`, gated by `runtime-benchmark`, adds
read-only accounting diagnostics. It borrows the worker's retained compute-thread
`JoinHandle`s and queries its current handler-thread pseudo-handle with
[`GetThreadTimes`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes).
Pseudo-handles are never owned or closed. The host records the existing
`src/cpu.rs::PerProcessorUsageMonitor` result as whole-system busy time, preserving
an unavailable observation or processor-count mismatch rather than substituting
zero. These counters do not establish per-thread processor residency.

Each worker also queries `IsProcessInJob` and
[`QueryInformationJobObject`](https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject)
with a null job handle before and after restraint. A null handle selects the
calling process's immediate job. The adapter retains native query errors and
interprets the
[`JOBOBJECT_CPU_RATE_CONTROL_INFORMATION`](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_cpu_rate_control_information)
union only for its enabled mode. Disabled or conflicting modes supply no rate
interpretation. Weight, minimum/maximum rates, and hard-cap rates stay distinct.
Ancestor-job limits remain unknown: [nested job CPU limits](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs)
can apply beyond the queried job. Diagnostics neither change nor bypass them.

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

Winderust App Suspension is manual Win32 Job Object freezing. It is not the same as Windows-managed UWP app suspension shown by Task Manager for some Store apps.

Implementation paths:

- `src/features/watchdog/app_suspension.rs` coordinates suspension, grace periods, suppression, snapshots and the Action Log.
- `src/features/watchdog/app_suspension/targets.rs` matches process identities, rules and window observations.
- `src/control/suspension.rs`: shared exact-process assignment, owner-phase arbitration, Job Object freeze/thaw transaction, retry, and clean-release boundary.
- `src/platform/windows/job.rs`: shared named Job Object creation, assignment, membership, and accounting primitives.
- `src/platform/windows/suspension.rs`: sole normal freeze/thaw writer and freeze-information layout boundary.
- `src/features/watchdog/app_suspension/wake_activity.rs`: audio and IP Helper wake detection.
- `src/backend/crash_recovery.rs`: independent helper-held recovery mirror.

Network wake reads [GetExtendedTcpTable](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable)
into aligned storage with bounded size and growth retries. It checks the
declared entry count against the available bytes and uses the first-row offset
and stride from the [IPv4 owner PID table](https://learn.microsoft.com/en-us/windows/win32/api/tcpmib/ns-tcpmib-mib_tcptable_owner_pid)
or [IPv6 owner PID table](https://learn.microsoft.com/en-us/windows/win32/api/tcpmib/ns-tcpmib-mib_tcp6table_owner_pid)
layout. An incomplete table reports network detection unavailable.

User-facing behavior:

- Winderust finds selected apps from the App Suspension custom rules.
- Automatic rules and Suspend on the App Suspension page require a foreground
  image for the catalog generation. `catalog_process_executable_path` in
  `src/foreground/process_list.rs` uses the cached native path when available or
  checks creation time and reads the image on one handle. If the image cannot be
  established, new freezes pause.
  [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes), [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew)
- When an enabled rule has different actions for Visible Window and Background,
  App Suspension uses the shared visible-window observation described in the
  CPU Allocation APIs table above. Unavailable visibility pauses new freezes.
- When a rule candidate lacks a catalog image, `verified_process_executable_path`
  checks creation time and reads the executable path on the same query handle.
  A candidate whose image cannot be verified remains unresolved.
- After the configured suspension delay, Winderust opens and revalidates PID, creation time, executable path, session, service account, critical/PPL state, and job-assignment rights on the same target handle before assigning an instance-bound named Windows Job Object.
- It freezes that job with `SetInformationJobObject`. App Suspension releases the freeze when the app gains focus and can temporarily thaw it on detected restore intent. Rule withdrawal, feature shutdown, explicit Resume, Exit, and crash recovery retain their ownership and cleanup checks.
- Automatic rules, Suspend on the App Suspension page, and Process List Suspend/Resume all use typed RuntimeCore commands and the same controller. New acquisition honors the current cross-session setting; restoration of an already-owned exact job does not reapply that acquisition gate.
- Process List Resume treats a group member without an App Suspension claim as already resumed after verifying its live identity and eligibility. That read-only check leaves other suspension owners and manual thaw timers alone.
- Windows keeps a Job Object alive until both its last handle is closed and all associated processes exit. A released live process therefore remains in its exact named, thawed job. A later Suspend may reuse that existing name only after `IsProcessInJob` proves the exact target is already a member; an unrelated name collision fails closed.
- A failed thaw retains the frozen job for bounded retry. If thaw succeeds but recovery-journal cleanup fails, status changes to thawed while a cleanup-only record remains; later App Suspension passes reconcile both pending states without another user action. The controller does not falsely report the process as frozen or reapply the OS mutation during cleanup retry, and the feature prunes its exact record once compensation removes controller ownership.
- App-switch shortcuts temporarily thaw suspended processes that own top-level windows. Taskbar and tray shell interaction can temporarily thaw all App Suspension freezes so apps with no enumerated window can restore. Repeated shell interaction keeps the existing thaw window.

Network wake in `src/features/watchdog/app_suspension/wake_activity.rs`
enumerates IPv4 and IPv6 TCP connections with their owning PIDs. It compares the
per-connection payload byte counters between successive observations after
verifying that each EStats query succeeded and `EnableCollection` is set.
[TCP tables](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable),
[IPv4 counters](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getpertcpconnectionestats),
[IPv6 counters](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getpertcp6connectionestats)

### Job Object Freeze APIs

| API | Used for | Reference |
| --- | --- | --- |
| `OpenProcess` | Opens the exact target with query, `PROCESS_SET_QUOTA`, and `PROCESS_TERMINATE`; Winderust first attempts to include `SYNCHRONIZE` but does not require it because the owned Job Object, not root-process liveness, governs restoration. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess |
| `CreateJobObjectW` | `src/platform/windows/job.rs` creates the instance-bound named job, or reopens its still-live exact name after a prior thaw/release; each controller permits existing-name reuse only after exact membership validation. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-createjobobjectw |
| `AssignProcessToJobObject` | The adapter assigns the controller-validated exact target process to Winderust's private job object. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-assignprocesstojobobject |
| `IsProcessInJob` | The adapter checks exact membership and whether an assignment failure reflects a process already constrained by another job; controller policy fails closed. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi/nf-jobapi-isprocessinjob |
| `SetInformationJobObject` | The adapter is the sole normal freeze/thaw writer for the controller; crash recovery retains an independent replay path using the same shared layout contract. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-setinformationjobobject |
| `QueryInformationJobObject` | `src/platform/windows/job.rs` reads `JobObjectBasicAccountingInformation` on the owned Job. App Suspension uses a successful zero-active count to retire a Process List freeze whose members have exited. Shared CPU Limiter ownership keeps its own cleanup path. | https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject |
| Job Objects | Documents that children normally join their parent's job and that a job persists until its last handle closes and all associated processes terminate. This is why recovery thaws the helper-held job even after the recorded root exits. | https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects |

Compatibility note: `SetInformationJobObject` is public, but Microsoft does
not document information class 18 or Winderust's
`JobObjectFreezeInformation` layout as a public SDK contract. Keep the class
constant, structure, freeze/thaw call sites, and layout test aligned between
`platform/windows/suspension.rs` and `backend/crash_recovery.rs`; revalidate
this boundary against supported Windows versions when it changes.

Winderust keeps App Suspension opt-in and limited to explicitly selected apps because freezing a process is disruptive by design. The shared built-in process list also blocks Windows shell, input, and UWP lifecycle processes such as `SearchApp.exe`, `SearchHost.exe`, and `SystemSettings.exe`, even if App Suspension custom rules match them.

### Safety And Filtering APIs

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

The full Process List catalog in `src/foreground/process_list.rs::list_processes_with_paths`
reads creation time, critical/protection state, the image path, and account data
using one `PROCESS_QUERY_LIMITED_INFORMATION` handle per process. The existing
`PROCESS_SET_INFORMATION` access probe uses a separate handle while the query
handle remains open. Windows retains the process ID until all handles close and
the process object is freed. [Process IDs and handle lifetime](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_information)
The running-app picker in `src/foreground/process_list.rs::list_process_candidates`
uses the same query handle for image and service-account checks. The picker
shows a live PID only when the process is non-critical and unprotected, has a
known creation time, and its image path agrees with the snapshot filename.
Control access determines which apps the picker offers as suggestions.
`list_processes_with` keeps the query handle open while reading the session by
PID so a returned session belongs to the same process as the handle metadata.
A failed query open still allows a best-effort session lookup for display.
Toolhelp process names and parent IDs come from the earlier snapshot.

Implementation paths: process account/session capture and one-time target validation are in
`src/foreground/process_list.rs`; rule-driven filtering is applied by the
individual process-control managers under `src/features/`. Winderust Behaviour
owns `general.allow_cross_session_process_control`, which defaults on. Enabling
it removes only the session-equality filter: self-process protection, built-in
exclusions, target identity revalidation, minimal access masks, and Windows
process DACL/protected-process enforcement remain active.

### Related Windows Behavior

| Topic | Why it matters | Reference |
| --- | --- | --- |
| UWP app lifecycle | Explains Windows-managed UWP app suspension. This is the yellow pause/suspended state Task Manager can show for Store/UWP apps. Winderust App Suspension is different. | https://learn.microsoft.com/en-us/windows/uwp/launch-resume/app-lifecycle |

### Supplemental Security Context

These third-party articles explain risk context only; they are not API
contracts or substitutes for Microsoft documentation.

| Topic | Why it matters | Reference |
| --- | --- | --- |
| UWP lifecycle and Job Object abuse | Supports keeping App Suspension opt-in, excluding sensitive shell/UWP lifecycle processes, and avoiding broad background freezing. | https://www.orangecyberdefense.com/global/blog/threat/attack-technique-abuse-of-the-uwp-lifecycle-and-windows-job-objects |
| Remote thread hijacking | Supports avoiding memory writing, thread-context mutation, or injection-adjacent suspension behavior. | https://www.ired.team/offensive-security/code-injection-process-injection/injecting-to-remote-process-via-thread-hijacking |

## Timer Resolution

Implementation paths:

- `src/features/advanced_controls/timer_resolution.rs`: foreground rule, snapshot, and Action Log policy.
- `src/control/timer_resolution.rs`: sole request lifecycle, switch, and clean-release owner.
- `src/platform/windows/timer_resolution.rs`: sole WinMM capability query, begin, and end adapter.

| API | Used for | Reference |
| --- | --- | --- |
| `timeGetDevCaps` | Reads the timer service's supported minimum and maximum periods. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timegetdevcaps |
| `timeBeginPeriod` | Requests the millisecond period selected by the active foreground rule. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timebeginperiod |
| `timeEndPeriod` | Releases the matching request with the same period. | https://learn.microsoft.com/en-us/windows/win32/api/timeapi/nf-timeapi-timeendperiod |
| Timer Resolution | Documents WinMM timer-resolution behavior and lifecycle requirements. | https://learn.microsoft.com/en-us/windows/win32/multimedia/timer-resolution |

Every successful `timeBeginPeriod` request must have one matching
`timeEndPeriod` call with the same period. Starting with Windows 10 version
2004, requests are primarily per-process; on Windows 11, Windows may not honor a
higher resolution for an occluded, minimized, invisible, and inaudible
window-owning process. Microsoft classifies multimedia timers as legacy and
recommends Multimedia Class Scheduler Service where it fits; Winderust retains
WinMM here because this feature is explicit timer-resolution control.

## Win32 Priority Separation

Implementation entry points:

- `src/application/win32_priority_separation.rs`
- `src/ui/advanced_controls.rs`
- `src/backend/win_registry.rs`

Winderust reads and writes the machine-wide `Win32PrioritySeparation` DWORD
under the Windows PriorityControl key and stores the original value as a
Winderust-owned per-user backup before the first change. Apply keeps an existing
backup and verifies a new one before changing the machine value. Apply and
Restore Backup verify the written DWORD with a fresh read. Restore compares
the complete backed-up value, including bits outside the editor's supported
fields. Missing values, access or type errors, and mismatched readback remain
distinct. After a failed verification, the editor refreshes current and backup
values and keeps the user's pending selection for review.

| API / Contract | Used for | Reference |
| --- | --- | --- |
| Windows Registry functions | Defines registry key/value access, access rights, and Win32 error handling. The Rust `winreg` wrapper is isolated in `src/backend/win_registry.rs`; persistent transaction ordering is in `src/application/win32_priority_separation.rs`. | https://learn.microsoft.com/en-us/windows/win32/sysinfo/registry-functions |
| `RegSetValueExW` and `RegQueryValueExW` | `winreg` writes each DWORD and queries the stored value for separate readback verification. | [Value writes](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regsetvalueexw), [value reads](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regqueryvalueexw) |
| `Win32PrioritySeparation` value and bit layout | Decodes quantum duration, quantum behavior, and foreground boost for the Advanced page. | The compatibility-sensitive project contract and its tests live in `src/application/win32_priority_separation.rs`. |

Treat the value layout as compatibility-sensitive. Keep reading, backup,
writing, bit decoding, and tests aligned. Registry verification confirms stored
data. Windows may require a restart to apply the scheduler settings.

## Process List Resource Usage

Implementation entry points: `src/foreground/process_list.rs` for read-side
tree capture and `src/control/process_termination.rs` for the sole mutation
adapter. Sampling runs on
the existing Process List background refresh and treats inaccessible or exited
processes as unavailable rather than failing the complete refresh.
With GPU columns off, `list_processes_with_resources` samples CPU, memory,
and Efficiency Mode on the same limited-query handle as the catalog entry.
One `GetProcessTimes` call supplies creation time and CPU counters. GPU sampling
still checks the captured process generation after collecting the GPU counters.
The image path query starts with a stack buffer and grows on
`ERROR_INSUFFICIENT_BUFFER` up to the Windows extended-path limit.

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessTimes` | Samples per-process kernel and user time in 100-nanosecond units. Consecutive samples report total-system CPU percentage, and their raw totals supply the optional CPU Time column without another query. Creation time prevents PID-reuse comparisons and binds path-enriched automatic process-control observations to the exact process instance. | [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) |
| `K32EnumProcesses` | `src/foreground/process_list.rs` enumerates IDs for process appearance detection and Adaptive Processor Power's process I/O sampling. A full buffer triggers a larger read because Windows can report success for a partial list. Appearance uses IDs only. The I/O sampler retains limited-query handles for IDs in the current sample. Each handle keeps its PID and creation time bound to the same process. The sampler closes handles when a process drops out of the sample or demand sampling stops. | [EnumProcesses](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-enumprocesses), [process ID lifetime](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_information) |
| `NtQuerySystemInformation(SystemBasicProcessInformation)` | `src/foreground/process_list/basic_snapshot.rs` reads the process ID, parent ID, and image name for foreground ancestry without collecting system-wide timing data. The adapter uses information class 252 and validates record and name bounds. Older builds and failed queries use the existing Toolhelp snapshot. Foreground workload membership still requires process creation times from `GetProcessTimes`. | [Microsoft layout and availability](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#systembasicprocessinformation), [class value](https://ntdoc.m417z.com/system_information_class) |
| `K32GetProcessMemoryInfo` | `src/foreground/process_list.rs` reads `WorkingSetSize` and `PrivateUsage` in one `PROCESS_MEMORY_COUNTERS_EX` query on the sampled process handle. Process List requests the query. Resource Thresholds skips it when no enabled rule monitors Memory. `PrivateUsage` reports the process's private commit charge. A failed query leaves both memory counters unavailable. | [GetProcessMemoryInfo](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo), [PROCESS_MEMORY_COUNTERS_EX](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex) |
| `GetProcessInformation(ProcessPowerThrottling)` | Reads the execution-speed control and state masks used to report Efficiency mode where supported. The query is unavailable before Windows 11 22H2 even though `SetProcessInformation` can still apply the state. Query failure leaves status unavailable and blocks a reversible mutation because Winderust cannot capture the original state for clean-exit or crash recovery. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation |
| `TerminateProcess` | `src/platform/windows/process_termination.rs` is the sole raw adapter for Stop Process, Stop Process Tree, and Resource Thresholds. `ProcessTerminationController` retains the selected exact roots through confirmation, requires PID, creation time, name, and path to match, and opens every exact, critical/PPL-safe `PROCESS_TERMINATE` handle before requesting termination. Tree discovery rejects unknown timestamps and stale numeric parent links. Preflight failure sends no requests. An execution failure preserves later attempts and the typed partial result. A successful call records acceptance of an asynchronous termination request. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess |
| `GetSystemWindowsDirectoryW` | Resolves the shared Windows directory and launches its absolute `explorer.exe` path for Open Process Location, avoiding executable-name search through application-controlled directories. | [Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemwindowsdirectoryw) / [Rust `Command`](https://doc.rust-lang.org/stable/std/process/struct.Command.html#method.new) |
| Process security and access rights | Defines the minimal `PROCESS_TERMINATE` right required by `TerminateProcess`; inaccessible processes remain unavailable rather than triggering privilege escalation. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights |

Windows exposes no documented process-wide suspension query. The Process List
therefore reports suspension only for process IDs currently suspended and
tracked by Winderust; it does not infer suspension from undocumented NT thread
state.

### Dedicated GPU Memory and Shared GPU Memory

`src/platform/windows/gpu_memory.rs` reads `\GPU Process Memory(*)\Dedicated Usage`,
`\GPU Process Memory(*)\Shared Usage`, and `\GPU Adapter Memory(*)\Dedicated Usage`
in one local PDH query. The Process List requests the query only when a GPU
memory column is visible. The query uses
[PdhAddEnglishCounterW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw),
[PdhCollectQueryData](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhcollectquerydata),
and [PdhGetFormattedCounterArrayW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhgetformattedcounterarrayw)
to read byte counts without opening GPU memory handles or enabling debug privilege.
A single aligned buffer holds each formatted array in turn. The sampler
aggregates each array before reusing the buffer for the next counter.
The reader retains the query after all three formatted arrays are available.
A partial reading reports available metrics and reopens the query at the next
sample. Hiding both GPU memory columns drops the query. A focused Windows
fixture confirmed the retained wildcard includes a process when it first uses
GPU memory after the query opens.

The provider's instance convention, observed with `typeperf -qx "GPU Process Memory"`,
is `pid_<pid>_luid_<high>_<low>_phys_<index>`. The sampler totals distinct
adapter and physical GPU entries per process. Missing or invalid process readings
stay unavailable. Windows can attribute the same allocation to more than one
process, so Process List omits a total for grouped apps.
[Microsoft's GPU memory breakdown](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/#details-tab)

The adapter counter names use `luid_<high>_<low>_phys_<index>`. A process
reading above its corresponding adapter's dedicated usage in the same collection
makes that PID's Dedicated GPU Memory unavailable for that refresh. The check
uses a single matching valid adapter sample and applies before summing across
GPUs. Shared GPU Memory is evaluated independently. Microsoft documents similar
inflation in per-process dedicated memory counters on affected Windows 10 systems,
including Task Manager's Details pane.
[Microsoft KB 4490156](https://learn.microsoft.com/en-us/troubleshoot/windows-client/performance/gpu-process-memory-counters-report-wrong-value)

## GPU Engine utilization

`src/platform/windows/gpu_usage.rs` owns the English PDH wildcard query for
`\GPU Engine(*)\Utilization Percentage` and query cleanup. PDH uses successive
collections to calculate a rate. GPU Usage and GPU Memory share the reader in
`src/platform/windows/pdh_counter_array.rs`. Each read starts with a zero-byte
sizing call, then clears and reuses aligned storage. The reader bounds item
counts and only borrows NUL-terminated names after the returned item array.
Per-process GPU Usage reads the decimal PID directly from each UTF-16 name.
[PdhAddEnglishCounterW](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw),
[PdhCollectQueryData](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhcollectquerydata),
[PdhGetFormattedCounterArrayW](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhgetformattedcounterarrayw)

The observed provider instance convention is
`pid_<pid>_luid_<high>_<low>_phys_<index>_eng_<index>_engtype_<type>`.
For the system bottleneck observation in `src/bottleneck_classifier.rs`,
the sampler sums process contributions with the same physical-engine suffix,
clamps each engine to 100%, and reports the busiest engine.

Process List requests per-process GPU Usage only while the page and column
are visible. It associates readings only with processes whose creation times
are verified. Each process reports its busiest engine across all GPUs, matching
Task Manager's aggregation. Grouped parents have no usage total. The column
shows a dash while the rate is warming up or when no valid reading is available.
[Microsoft's per-process GPU utilization model](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/#processes-tab)

## Appearance change notifications

- `src/ui/lifecycle.rs` receives appearance notifications on the workspace HWND
  through its existing [window subclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass).
  The workspace refreshes its cached CPUI themes through `src/ui/settings_pages.rs`
  regardless of which automation features are active. Hidden and minimized windows
  defer the refresh until they next draw. The runtime event watcher also forwards
  appearance changes when its current mode handles them. [WM_SETTINGCHANGE](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-settingchange),
  [WM_THEMECHANGED](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-themechanged),
  [WM_DWMCOLORIZATIONCOLORCHANGED](https://learn.microsoft.com/en-us/windows/win32/dwm/wm-dwmcolorizationcolorchanged),
  [WM_SYSCOLORCHANGE](https://learn.microsoft.com/en-us/windows/win32/gdi/wm-syscolorchange).
- `src/platform/windows/appearance.rs` reads UISettings `AccentDark1` for Light
  and `AccentLight2` for Dark and AMOLED via
  [GetColorValue](https://learn.microsoft.com/en-us/uwp/api/windows.ui.viewmanagement.uisettings.getcolorvalue).
  CPUI handles system light and dark mode. Each successful
  [RoInitialize](https://learn.microsoft.com/en-us/windows/win32/api/roapi/nf-roapi-roinitialize)
  is balanced after the UISettings object is released. The custom accent overrides
  those shades until a Windows contrast theme takes priority. The workspace uses
  the CPUI accent as its starting color if the native accent read fails.
- Workspace appearance also checks `SPI_GETHIGHCONTRAST` independently of the
  WinRT appearance read. If active, `src/platform/windows/appearance.rs` reads
  `COLOR_WINDOW`/`COLOR_WINDOWTEXT` and `COLOR_HIGHLIGHT`/`COLOR_HIGHLIGHTTEXT`
  and converts their COLORREF values to RGB for the shared palette. The tray
  shares the contrast flag reader. Repeated native reads return the same
  system-owned scheme pointer, which callers leave untouched. Microsoft's .NET
  implementation documents the discrepancy in the SDK structure guidance.
  [SystemParametersInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow),
  [GetSysColor](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getsyscolor),
  [Microsoft .NET Win32 binding](https://source.dot.net/System.Private.Windows.Core/Windows/Win32/PInvokeCore.SystemParametersInfo.cs.html).

## Process icon extraction

- `src/backend/process_icon.rs` requests a 64px icon with the documented
  [SHDefExtractIconW](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shdefextracticonw)
  large-icon size (LOWORD), renders to a matching bitmap, and releases the HICON
  with DestroyIcon. The shared source supports 20px UI icons at common display scales
  without first reducing them to the system small-icon size. No undocumented contract.

## Executable properties

- `src/foreground/process_list.rs::open_process_properties` validates the executable path
  and invokes [SHObjectProperties](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shobjectproperties)
  with SHOP_FILEPATH and the default page on a background STA thread. Successful
  CoInitializeEx calls are balanced with CoUninitialize; failure returns an error.
  No undocumented contract is used.

## Adaptive Processor Power process I/O

`src/backend/dashboard_metrics.rs::IoUsageMonitor` reads transfer counts with
[GetProcessIoCounters](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getprocessiocounters)
on a query-only handle. It keeps the last successful read and write counts
with that handle. When a power-source wait releases the handle, the next
sample compares the process creation time from
[GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)
before reusing the counters. A missing process, failed read or changed
creation time requires a fresh baseline. Decreasing counters invalidate
that process's interval.

## Home Disk I/O

- `src/backend/dashboard_metrics.rs::DiskUsageMonitor` uses PDH English counters `\PhysicalDisk(_Total)\Disk Read Bytes/sec` and `\PhysicalDisk(_Total)\Disk Write Bytes/sec`. Home reports total physical-disk throughput across all disks. Adaptive Processor Power samples process I/O separately through `IoUsageMonitor`. The Home worker owns and closes the PDH query, primes rate counters, and rejects invalid samples.
- Official references: https://learn.microsoft.com/en-us/windows-server/storage/storage-spaces/performance-history-for-drives and https://learn.microsoft.com/en-us/windows/win32/perfctrs/displaying-performance-data . No undocumented contract.

## Home memory usage

`src/backend/dashboard_metrics.rs::sample_memory_usage` uses [K32GetPerformanceInfo](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getperformanceinfo) once per visible Home sample. Convert `PhysicalTotal` and `PhysicalAvailable` to physical bytes and `CommitTotal` and `CommitLimit` to system committed bytes and its current limit. All four fields count pages. Use checked multiplication by `PageSize` from [PERFORMANCE_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-performance_information). The current commit limit can change as paging files grow. No undocumented contract is used.

## UI animation preference

- `src/platform/windows/appearance.rs::read` reads `UISettings.AnimationsEnabled`
  alongside the accent color. `src/ui/settings_pages.rs` applies the
  saved motion preference to CPUI themes. Follow system disables motion if the
  native read fails. Windows appearance-change notifications refresh it.
- Official reference: https://learn.microsoft.com/en-us/uwp/api/windows.ui.viewmanagement.uisettings.animationsenabled

### Power scheme deletion during cleanup

- `src/platform/windows/power_plan.rs`: `delete_scheme` accepts `ERROR_FILE_NOT_FOUND` only after successful scheme enumeration confirms the target GUID is absent. Enumeration errors and other deletion failures remain errors. Active-plan restoration stays in `src/control/power_plan.rs`.
- Official references: https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerdeletescheme and https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499- . The API documents nonzero failure codes; accepting verified absence is Winderust cleanup policy.

## Resource Thresholds notifications and termination

- `src/backend/tray.rs::show_notification` uses [Shell_NotifyIconW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw) with `NIM_MODIFY` and `NIF_INFO | NIF_SHOWTIP` on the existing `(HWND, uID)` registration. [NOTIFYICONDATAW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw) uses `NIIF_WARNING` for Warning and `NIIF_ERROR` for Critical; these are severity styles, not an alarm or a bypass of Windows notification preferences. Fixed UTF-16 fields stay terminated without splitting surrogate pairs. `NIN_BALLOONUSERCLICK` requests restoration of the workspace. An atomic published tray-host HWND is cleared on invalidation/drop; Shell failure is returned and logged. No undocumented Windows contract is used.
- Resource Thresholds, Instance Limits, and Keep Running share this adapter.
  `src/ui/lifecycle.rs::sync_icon` derives tray registration from saved,
  enabled rules that can send alerts. Each feature checks its rule's notification
  policy before requesting delivery.
- `src/features/watchdog/resource_thresholds.rs` reuses process resource samples and creation timestamps. Resource Thresholds sums eligible instances by executable path and uses observed paths for name rules. CPU uses per-instance deltas. Summed working sets may count shared pages more than once. `src/runtime/automation/runner/resource_thresholds.rs::run_resource_thresholds_update` routes explicitly configured automatic termination for exact-path rules through `src/control/process_termination.rs` and its sole [TerminateProcess](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess) adapter. PID/name/path/creation-time validation, critical/PPL and recovery-helper protection, cross-session settings, and Windows access checks remain authoritative immediately before mutation. Each actionable incident captures a batch of exact matching instances; controller preflight validates every target before any termination. Threshold observation does not authorize a raw process mutation.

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

## Tray restoration

`src/platform/windows/window_dpi.rs::ensure_visible` checks a restored GUI window's physical
screen rectangle with [GetWindowRect](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowrect)
and [MonitorFromRect](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-monitorfromrect)
on Winit's DPI-aware UI thread. A wholly off-screen window is moved to the nearest connected
monitor's work-area origin from [GetMonitorInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getmonitorinfow).
[SetWindowPos](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowpos)
uses `SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE`. Visible placements and window dimensions
remain unchanged. CPUI checks after bringing the existing window back from the tray, once Windows
reports it as restored. Failures are reported. No undocumented Windows contract is used.

`src/backend/tray.rs` owns a hidden native top-level window and message thread independently of
the application window. It registers [TaskbarCreated](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar#taskbar-creation-notification)
and re-adds the notification icon after Explorer restarts. A top-level host is required because
[message-only windows do not receive broadcasts](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#message-only-windows).
[ChangeWindowMessageFilterEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-changewindowmessagefilterex)
allows only that payload-free shell notification through UIPI for elevated execution.
`src/ui/lifecycle.rs` retries failed registration at five-second
intervals, recreates a failed host, and permits closing the workspace to the
tray only while the icon is registered. Tray actions enqueue restore or quit
requests. The tray host stays alive while the workspace is hidden.

`src/backend/tray/system_wide_shortcuts.rs` owns registration for Show Winderust
and feature toggles on that same window thread.
[RegisterHotKey](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerhotkey)
uses `MOD_NOREPEAT`. Save and Import stage new chords with distinct identifiers
and reuse registered chords when an assignment moves between actions.
[WM_HOTKEY](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-hotkey)
must match the active identifier, virtual key, and modifiers before queuing
an action. Only Show Winderust requests a window restore. The app update loop
handles feature toggles even when no window frame is drawn.
[UnregisterHotKey](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-unregisterhotkey)
releases cancelled, replaced, or cleared bindings. The owner releases its
remaining registrations before destroying the tray window. Hiding or restoring
the workspace leaves registration intact. Windows controls foreground activation under
[SetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow).

## Dashboard network rates

`src/backend/dashboard_metrics.rs` keys network baselines by `MIB_IF_ROW2.InterfaceLuid.Value` and sums comparable per-interface `InOctets`/`OutOctets` deltas. Newly observed or reset interfaces establish a baseline; missing interfaces and failed/empty samples discard stale baselines. Loopback, down, and disconnected interfaces remain excluded. The interface index is not used because Windows can change it when an adapter is disabled/re-enabled. Reference: [MIB_IF_ROW2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_if_row2).

[GetIfTable2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getiftable2)
returns an owned [MIB_IF_TABLE2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_if_table2)
allocation. The adapter reads the reported number of rows through the native
flexible array and releases the allocation with
[FreeMibTable](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-freemibtable).

### Single-instance window restoration

The restore listener sends a window-independent event, so duplicate launches also work before
the first application window opens and while the workspace is in the tray.

`src/main.rs` uses `Local\Winderust.SingleInstance` and `Local\Winderust.RestoreWindow` for every build and executable location. The session-local mutex prevents debug, release, and separate portable copies from running automation together; duplicate launches signal the shared restore event. The watchdog bypasses this mutex so it can finish after the app exits. Its separate `Local\Winderust.RecoveryHandoff` mutex protects journal replay and Adaptive plan cleanup from the next startup. Reference: [Kernel object namespaces](https://learn.microsoft.com/en-us/windows/win32/termserv/kernel-object-namespaces).

## Tray UI wakeups

`src/backend/tray.rs` wakes the workspace on tray actions, visibility changes, TaskbarCreated, and WM_POWERBROADCAST/PBT_APMPOWERSTATUSCHANGE. The power-status event refreshes the tray's AC/battery feature profile through GetSystemPowerStatus. Reference: https://learn.microsoft.com/en-us/windows/win32/power/pbt-apmpowerstatuschange . No undocumented contract.

`src/ui/lifecycle.rs` gets the window's HWND from CPUI's `Ui::window_handle`.
Tray and duplicate-launch restore requests signal CPUI's waker. The CPUI update
callback drains the requests while the workspace window is hidden or minimized.
[`AppControl`](https://docs.rs/cpui/0.2.0/cpui/struct.AppControl.html) hides the native
window and restores and focuses the same window. Start minimized verifies the
tray registration before leaving the window hidden.

CPUI delivers Back and Forward input. The owner-thread
[subclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass)
handles [WM_KEYUP](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keyup)
with [VK_APPS](https://learn.microsoft.com/en-us/windows/win32/inputdev/virtual-key-codes)
for the focused Process List menu when the window is in the foreground. It wakes
CPUI, forwards the message through
[DefSubclassProc](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-defsubclassproc),
and removes itself on native window destruction.

The same `src/ui/lifecycle.rs` subclass reads the previous key state in bit 30
of `lParam` on [WM_KEYDOWN](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keydown)
and [WM_SYSKEYDOWN](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-syskeydown).
The workspace uses the first key press for feature shortcuts so a held key
applies one settings change. Both messages continue through DefSubclassProc for
normal CPUI keyboard input.

While Dashboard is visible, `src/backend/dashboard_metrics.rs` uses
`src/backend/power_source.rs` to read `ACLineStatus` and `BatteryFlag` together.
An offline A/C source maps to On Battery. A known system battery with the
`BATTERY_FLAG_CHARGING` bit maps to Charging. An online source maps to Plugged In
when charge activity is unconfirmed, and a missing observation maps to
Unavailable. [GetSystemPowerStatus](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getsystempowerstatus),
[SYSTEM_POWER_STATUS](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-system_power_status).


## Accent color picker

- `src/ui/settings_pages.rs` uses an in-app color picker and hex field.
  The controls edit the settings draft. Save persists the selected accent and
  palette changes.

## Adaptive plan CPU idle states

`src/power/powercfg.rs::duplicate_adaptive_plan` returns the GUID immediately after [PowerDuplicateScheme](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerduplicatescheme). The controller retains cleanup ownership before initialization and retries failed deletion through the existing lifecycle. Freeing the returned GUID allocation does not delete the scheme. The disposable watchdog test also installs its cleanup guard before initialization.

`src/power/powercfg.rs::initialize_adaptive_plan` enables and reads back CPU idle states on both A/C and battery before activating the temporary plan. The source plan remains unchanged. `src/platform/windows/power_plan.rs::PowerSetting::IdleDisable` maps SUB_PROCESSOR / GUID_PROCESSOR_IDLE_DISABLE (5d76a2ca-e8c0-402f-a133-2158492d58ad): 0 enables idle, 1 disables it, confirmed with Windows powercfg /qh metadata. Microsoft documents IdleDisable=1 for specialized real-time workloads: https://learn.microsoft.com/en-us/windows/iot/iot-enterprise/soft-real-time/soft-real-time-device . Existing PowerWriteACValueIndex/PowerWriteDCValueIndex and PowerReadACValueIndex/PowerReadDCValueIndex wrappers perform writes and verification. No undocumented API.

### Dynamic Resource Zones allocation contract

`src/features/cpu_control/adaptive_engine_process.rs` and `src/features/cpu_control/cpu_allocation.rs` compose complementary foreground/background CPU Sets (Soft) through the existing coordinator. Zoning declines topology unless `GetActiveProcessorGroupCount` returns exactly one and native topology discovery succeeds; it does not use fallback topology. Existing baseline restoration preserves an empty process-default list as empty, rather than an explicit All list. No new native setter or undocumented contract is introduced.

`src/platform/windows/cpu_allocation/topology.rs` queries `RelationAll` with a
bounded buffer retry and checks the returned byte count. Unaligned reads are
limited to native structures whose integer fields accept every byte pattern.
The parser advances by each record's declared size, checks variable arrays, and
rejects partial, empty, duplicate, or inconsistent core/group membership. Unknown
relationship records are skipped only after their bounds are verified. Processor
numbers stay group-qualified. Processor Affinity (Hard) and Adaptive Engine mask
consumers receive an explicit group-0 projection.

Cache records supply cache level, byte size, type, and full processor membership.
CPU Sets (Soft) offers complete L3 unified/data cache domains across discovered
groups. Processor Affinity (Hard) offers only fully group-0-representable domains.
Cache sharing does not establish CCD identity. NUMA membership remains a separate
fact, including nodes spanning groups. `RelationAll` avoids the primary-group-only
NUMA view on recent Windows; legacy NUMA zero `GroupCount` uses the documented
single `GroupMask`. The current SDK also overlays cache `GroupMasks` with the
legacy single-mask layout. Winderust interprets cache `GroupCount == 0` as that
single, fully bounds-checked mask. Microsoft's cache member documentation does
not specify this version transition: this is an explicit ABI assumption, not an
inferred multi-group cache or CCD contract. Malformed data is unavailable rather
than a partial successful discovery.

The processor picker shows cache sizes and sharing from those same validated
records. `src/cpu.rs::processor_reported_clocks` reuses the read-only
`ProcessorInformation` query and snapshots `MaxMhz` once for the picker. This
field reports the clock specification Windows exposes. It can match the nominal
base clock even on processors with higher turbo limits. The record carries
only a system processor number, so the picker uses it only for a verified single
group 0 with a complete, unique match to its active processor IDs. Missing or
zero readings and ambiguous group mappings leave the frequency unavailable.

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

## Shared Thread Priority inventory

`src/platform/windows/thread_priority.rs::thread_inventory` captures all threads once and returns a complete PID-indexed map, rejecting partial traversal on error. `src/control/thread_priority.rs::ThreadInventory` scopes lazy discovery to one reconciliation or manual operation. The existing adapter still opens and validates threads and queries their live relative priority; snapshot base priority is not used for mutations or restoration. No new undocumented API.

- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot : TH32CS_SNAPTHREAD is system-wide and ignores the PID parameter.
- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-thread32next : ERROR_NO_MORE_FILES marks successful exhaustion.
- https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-threadentry32 : owner PID and TID are discovery fields; tpBasePri is a kernel base priority.

### Thread operation errors and liveness

`src/platform/windows/thread_priority.rs::denied_thread_is_stale` serves only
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

`src/platform/windows/thread_priority.rs` captures the original native error before checking a retained handle with a zero-timeout wait. Only WAIT_OBJECT_0 establishes termination; timeout or failed liveness checks preserve the original operation failure. Error 87 from timing, owner, priority, set or wait operations is not classified as exit. The existing OpenThread-only interpretation of error 87 for a vanished TID with the fixed valid access mask remains a Windows behavior assumption, not a documented universal error-to-exit contract.

- [GetThreadTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadtimes): a failed query reports GetLastError.
- [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject): signaled, timeout and failure are distinct outcomes.
- [System error codes](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499-): ERROR_INVALID_PARAMETER (87) is an invalid parameter, not generic exit evidence.

## Exact identity and CPU Set observations

`src/platform/windows.rs::ProcessOperationError` preserves invalid-parameter
errors from retained-handle operations as failures. For example,
[SetProcessAffinityMask](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-setprocessaffinitymask)
can report `ERROR_INVALID_PARAMETER` for an unsupported mask or processor-group
layout while the process is alive. This must retain the controller's baseline
and recovery ownership. Missing-PID classification stays at the separate
`OpenProcess` acquisition boundary in `src/platform/windows/process.rs`.

`src/cpu.rs::CpuUsageMonitor` uses [GetActiveProcessorGroupCount](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getactiveprocessorgroupcount) to select its total CPU counter. On one group, [GetSystemTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes) supplies cumulative times with idle included in kernel time. On multiple groups, GetSystemTimes is limited to the primary group on systems with more than 64 logical processors. Winderust uses the [system-wide Processor Information counter](https://learn.microsoft.com/en-us/windows/win32/perfctrs/using-the-perflib-functions-to-consume-counter-data) `\Processor Information(_Total)\% Processor Time` via [PdhAddEnglishCounterW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw). An unknown group count or an unavailable aggregate reports unknown usage. A group count change discards the baseline, and the grouped counter needs [two collections](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhgetformattedcountervalue) after startup or failure. Grouped selection and recovery were verified with simulated groups, and the PDH counter was exercised on a single-group host.

`src/cpu.rs::PerProcessorUsageMonitor` collects valid per-processor deltas into a complete vector or returns unavailable. Its NT collector and processor index domain are unchanged.

- `src/backend/win_util.rs::WinHandle::process_times` returns creation and CPU counters from one [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) call, preserving its native failure code. `src/control/process.rs` treats failed reads as unavailable rather than proof of exit.
- `src/foreground/process_list.rs::query_process_image_path` preserves [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew) errors. Successful path or creation mismatches remain identity failures.
- `src/runtime/observations.rs::foreground_process_group_ids` validates creation times on ancestry edges. Parent PID can identify an exited or reused process: [Win32_Process](https://learn.microsoft.com/en-us/windows/win32/cimwin32prov/win32-process).
- `src/platform/windows/cpu_allocation.rs::cpu_set_inventory` captures [GetSystemCpuSetInformation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemcpusetinformation) with the existing null process argument. `src/control/cpu_allocation.rs::CpuSetInventory` shares one complete group-qualified mapping, including each Set's allocated/unallocated state, or failure per operation. Partial records, duplicate mappings, and incomplete selected membership are rejected. The allocation bit follows the documented [SYSTEM_CPU_SET_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_cpu_set_information) layout; target-specific reservation ownership is not queried. Processor Affinity (Hard) and Adaptive Engine retain group-0 limits. No undocumented API was introduced.

## Mixed-DPI window geometry

`src/platform/windows/window_dpi.rs::install` installs a UI-thread
[SetWindowSubclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass)
callback when `src/ui/lifecycle.rs` acquires its native window. During
[WM_DPICHANGED](https://learn.microsoft.com/en-us/windows/win32/hidpi/wm-dpichanged),
it forwards the message through DefSubclassProc so Winit updates its DPI and
emits events. For a restored window, nested
[WM_WINDOWPOSCHANGING](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-windowposchanging)
messages use the suggested outer dimensions for same-window resizes, including
CPUI's frame adjustment. A resize that also moves the window uses the suggested
position. CPUI handles maximized windows and the taskbar work area. The DPI scope
restores its predecessor after forwarding and WM_NCDESTROY removes the callback.

This application workaround addresses [Winit 0.30.13 mixed-DPI growth issue #4600](https://github.com/rust-windowing/winit/issues/4600). It relies on that version's synchronous SetWindowPos call during DPI processing, including WM_WINDOWPOSCHANGING delivery; it does not access Winit internals or change upstream sources. Reassess the workaround when upgrading Winit. All native APIs are documented; no undocumented Windows contract is introduced.


## Themed window chrome

`src/ui/workspace.rs` uses CPUI 0.2's `Options::decorations(false)` for the
custom title bar. [CPUI's Windows frame](https://github.com/DEEIX-AI/cpui/blob/v0.2.0/crates/cpui/src/platform/windows/frame.rs)
handles the native resize border and uses the current monitor's work area when
maximized. Winderust retains its separate restored-window DPI workaround above.

Winderust uses CPUI's `Ui::maximize_button` for the Windows 11
[Snap Layouts hit target](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/ui/apply-snap-layout-menu).
[CPUI's caption input](https://github.com/DEEIX-AI/cpui/blob/v0.2.0/crates/cpui/src/platform/windows/caption.rs)
returns `HTMAXBUTTON` during
[WM_NCHITTEST](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-nchittest).
The caption's Close button calls `Ui::request_close`, which routes through
CPUI's close callback and Winderust's tray or exit handling. No undocumented
Windows contract.

## Sleep Prevention

`src/platform/windows/sleep_prevention.rs` owns the documented
[`PowerCreateRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powercreaterequest),
[`PowerSetRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powersetrequest),
and [`PowerClearRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powerclearrequest)
boundary. It supplies a caller-localized reason in a
[`REASON_CONTEXT`](https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-reason_context)
simple string, checks the create call's `INVALID_HANDLE_VALUE` failure, and
retains native error codes. The owned request handle uses the existing
`WinHandle` cleanup; it is never inherited or duplicated.

`src/control/sleep_prevention.rs` combines app rules and temporary timers into
one accepted count per required request type. Display also claims System as
required by `PowerSetRequest`. Unchanged reconciliation and display-mode
changes leave the existing System count in place. Shutdown clears accepted
counts and closes the object even when a clear fails. Windows closes
Winderust's handles on process termination. Requests are scoped to the
process lifetime and leave power-plan settings intact.

The temporary actions have independent monotonic `Instant` deadlines and use
the existing runtime worker wait. While either timer is active,
`src/backend/windows_events.rs` registers a dedicated window for
[`RegisterSuspendResumeNotification`](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registersuspendresumenotification)
and
[`WTSRegisterSessionNotification`](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsregistersessionnotification)
for the current session. Suspend/resume, session changes, or loss of the watcher
discard both timers. Stop and expiry remove one timer's claim and preserve
counts still required by another timer or an eligible app.

Accepted calls do not prove effective sleep inhibition. Windows policy and user
actions still govern sleep. User-initiated sleep terminates these requests; on
Modern Standby with battery power, System requests terminate five minutes after
the system sleep timeout. The controller does not query effective inhibition or
periodically renew requests to defeat these limits. No Away Mode or Execution
request, undocumented information class, or persistent timeout change is used.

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

`src/platform/windows/instance_limits.rs` owns the read-only catalog, path, token
and liveness queries. `src/control/instance_limits.rs` applies shared protected-process
checks on the same retained handle. The native result retains exact PID, creation
time, observed image path and observation handle after a final liveness check;
`collect_selector_members` preserves those observations, while
`collect_selectors` projects them to counts per verified image path and releases
the handles. Scope is sampled during acquisition, so retained
membership alone does not authorize a later process mutation. `member_state`
refreshes retained-handle liveness and current SID/session scope for Instance Balancing,
distinguishing confirmed exit from a known scope mismatch or unavailable evidence.
The balancing producer repeats complete catalog/topology/eligibility preparation
before a group plan and rechecks each retained member before the shared mutation
preflight. These sampled reads do not make a native group update atomic. Policy lives in
`src/features/watchdog/instance_limits.rs`; runtime intake and notification
ordering live in `src/runtime/automation/instance_limits.rs`.

- [PROCESSENTRY32W](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/ns-tlhelp32-processentry32w)
  supplies a candidate executable filename. Missing, malformed, unterminated or
  potentially truncated names cannot prove absence. Windows documents this as a
  filename, without a universal alias/rename equivalence guarantee. Negative name
  preselection therefore retains a measured naming assumption; a discovered
  contradiction invalidates the entire pass.
- [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew)
  with flags zero supplies the Win32 full image path, using limited-query access.
  [CompareStringOrdinal](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal)
  compares explicit UTF-16 lengths with ordinal case ignoring; zero is an error.
  Name selectors match the verified image basename. Slash normalization does not
  resolve aliases or identify files.
- [GetFinalPathNameByHandleW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew)
  checks the selected file's normalized DOS path through a read-attributes handle
  shared for read, write and deletion. Only documented extended DOS/UNC prefixes
  are converted for comparison. A different resolved spelling is unavailable,
  rather than silently changing the rule. Hardlink file IDs are never merged.
- [GetTokenInformation](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation)
  reads TokenUser and TokenSessionId with TOKEN_QUERY. Caller and candidate must
  agree on SID and session. No authentication-ID, integrity, elevation, restriction,
  AppContainer or UIAccess equality is required for this read-only count.
- [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject)
  with zero timeout verifies liveness through a SYNCHRONIZE handle. Query-only
  fallback can rule out a known different path or scope, but STILL_ACTIVE cannot
  prove liveness because it is also a possible exit code. Exact PID/creation keys
  and retained handles avoid PID-only joins; the catalog is still non-atomic.

No privilege enabling, process mutation, launch prevention or recovery journal is
involved. Ordinary/elevated local fixtures establish a bounded compatibility claim;
UNC, unusual filesystem naming, process renames and actual PID reuse need separate
controlled evidence.
