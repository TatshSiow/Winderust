# Windows API reference

Use this index to find the Windows calls behind each feature. It covers feature-defining and
compatibility-sensitive boundaries; routine window rendering and infrastructure calls are not duplicated here.

## Find a feature

| Guide | Sections |
| --- | --- |
| [Power and sleep APIs](windows-power.md) | [Power plan switching](windows-power.md#power-plan-switching) · [Power scheme deletion during cleanup](windows-power.md#power-scheme-deletion-during-cleanup) · [Advanced Power Plan Tuning](windows-power.md#advanced-power-plan-tuning) · [Adaptive plan CPU idle states](windows-power.md#adaptive-plan-cpu-idle-states) · [Sleep Prevention](windows-power.md#sleep-prevention) |
| [Automation and recovery APIs](windows-automation.md) | [Automation event watcher](windows-automation.md#automation-event-watcher) · [By Time clock invalidation](windows-automation.md#by-time-clock-invalidation) · [Automation input hook](windows-automation.md#automation-input-hook) · [Winderust self-power](windows-automation.md#winderust-self-power) · [Crash recovery watchdog](windows-automation.md#crash-recovery-watchdog) |
| [Priority and efficiency APIs](windows-priority.md) | [Efficiency Mode](windows-priority.md#efficiency-mode) · [Priority Control](windows-priority.md#priority-control) · [Shared Thread Priority inventory](windows-priority.md#shared-thread-priority-inventory) |
| [CPU allocation and timing APIs](windows-cpu.md) | [CPU Sets (Soft) and Processor Affinity (Hard)](windows-cpu.md#cpu-sets-soft-and-processor-affinity-hard) · [Exact identity and CPU Set observations](windows-cpu.md#exact-identity-and-cpu-set-observations) · [Dynamic Resource Zones allocation contract](windows-cpu.md#dynamic-resource-zones-allocation-contract) · [Interrupt Timing](windows-cpu.md#interrupt-timing) · [Timer Resolution](windows-cpu.md#timer-resolution) · [Win32 Priority Separation](windows-cpu.md#win32-priority-separation) |
| [CPU Limiter and App Suspension APIs](windows-suspension.md) | [CPU Limiter duty cycling](windows-suspension.md#cpu-limiter-duty-cycling) · [App Suspension](windows-suspension.md#app-suspension) |
| [Watchdog and process safety APIs](windows-watchdog.md) | [Keep Running](windows-watchdog.md#keep-running) · [Instance Limits](windows-watchdog.md#instance-limits) · [Resource Thresholds notifications and termination](windows-watchdog.md#resource-thresholds-notifications-and-termination) · [Resource Thresholds app restart](windows-watchdog.md#resource-thresholds-app-restart) · [Memory Trim](windows-watchdog.md#memory-trim) · [Service host detection](windows-watchdog.md#service-host-detection) |
| [Process List and Dashboard APIs](windows-metrics.md) | [Process List resource usage](windows-metrics.md#process-list-resource-usage) · [GPU Engine utilization](windows-metrics.md#gpu-engine-utilization) · [Adaptive Processor Power process I/O](windows-metrics.md#adaptive-processor-power-process-io) · [Dashboard disk I/O](windows-metrics.md#dashboard-disk-io) · [Dashboard memory usage](windows-metrics.md#dashboard-memory-usage) · [Dashboard network rates](windows-metrics.md#dashboard-network-rates) · [Process icons](windows-metrics.md#process-icons) · [Process icon extraction](windows-metrics.md#process-icon-extraction) · [Executable properties](windows-metrics.md#executable-properties) |
| [Desktop integration APIs](windows-desktop.md) | [System tray lifecycle](windows-desktop.md#system-tray-lifecycle) · [Tray restoration](windows-desktop.md#tray-restoration) · [Single-instance window restoration](windows-desktop.md#single-instance-window-restoration) · [Tray UI wakeups](windows-desktop.md#tray-ui-wakeups) · [Administrator relaunch and single-instance handoff](windows-desktop.md#administrator-relaunch-and-single-instance-handoff) · [Start with Windows](windows-desktop.md#start-with-windows) · [Update checks](windows-desktop.md#update-checks) · [External web links](windows-desktop.md#external-web-links) · [Appearance change notifications](windows-desktop.md#appearance-change-notifications) · [UI animation preference](windows-desktop.md#ui-animation-preference) · [Accent color picker](windows-desktop.md#accent-color-picker) · [Mixed-DPI window geometry](windows-desktop.md#mixed-dpi-window-geometry) · [Themed window chrome](windows-desktop.md#themed-window-chrome) |

## Read-only CLI

Host [binds one local pipe](../src/cli/pipe.rs) with
[CreateNamedPipeW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipew).
Reject remote clients and name collisions. The [logon DACL](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)
grants specific data, attribute and synchronize rights. Generic write would also
permit creating another instance. Both ends use the kernel-provided peer PID
([client](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-getnamedpipeclientprocessid),
[server](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-getnamedpipeserverprocessid)).
The [identity reader](../src/platform/windows/cli_identity.rs) compares the live image path
and [token information](https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation).
This check does not attest executable contents or authorize mutations.

Each connection permits one 128-byte request and a reply up to 16 KiB, with
a two-second transfer wait budget. There is no application queue. On stop or timeout,
[cancel](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-cancelioex)
the specific operation and drain completion before releasing its buffers.
Cancellation can outlast the transfer budget. Host bounds its own shutdown wait separately.

## Maintenance contract

For the [CPU Sets (Soft) preview and control checks](windows-cpu.md#cpu-sets-soft-and-processor-affinity-hard),
[`cpu_set_inventory.rs`](../src/platform/windows/cpu_set_inventory.rs) calls
[GetSystemCpuSetInformation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemcpusetinformation)
without a target handle. Keep the allocation flag separate from target eligibility.

The [executable identity reader](../src/platform/windows/executable_identity.rs) uses
[CompareStringOrdinal](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal)
for Unicode casing. Preserve the [distinction between name and path checks](windows-priority.md#priority-control)
and [Instance Limits self protection](windows-watchdog.md#instance-limits).

The `windows-sys` bindings expose two Windows flags as bytes. Treat zero as false and any nonzero value as true
for [TCP collection](windows-suspension.md#app-suspension) in `src/platform/windows/tcp_activity.rs`
and daylight saving disablement in `src/platform/windows/local_clock.rs`. Enable `Win32_System_Com` explicitly
for [executable properties](windows-metrics.md#executable-properties) in `src/foreground/process_list.rs`.

For [Process List display, foreground ancestry and the automation catalog](windows-metrics.md#process-list-resource-usage)
and [Instance Limits counts](windows-watchdog.md#instance-limits),
`src/platform/windows/basic_snapshot.rs` uses
[SystemBasicProcessInformation](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#systembasicprocessinformation).
The automation worker creates a [fresh observation pass](../src/runtime/observations.rs).
Its [Windows providers](../src/platform/windows/observation_sources.rs) bind catalog and verified
identity reads from `src/foreground/process_list.rs`, window inspection from `src/foreground/active_window.rs`
and processor counts from `src/cpu.rs`. Keep the Toolhelp fallback for unusable snapshots.
[Window ownership](../src/runtime/observations/window_owners.rs) and [CPU history](../src/runtime/observations/cpu_history.rs)
consume those readings without issuing commands.

[Memory Trim](windows-watchdog.md#memory-trim) reads system pressure through
[`system_memory.rs`](../src/platform/windows/system_memory.rs) using
[GlobalMemoryStatusEx](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-globalmemorystatusex).
The [controller](../src/control/memory_trim.rs) rechecks the working set on the verified handle
immediately before trimming.

[Thread Priority discovery](windows-priority.md#shared-thread-priority-inventory)
in `src/control/thread_priority.rs` can request
[thread-only process snapshots](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/ne-processsnapshot-pss_capture_flags)
through `src/platform/windows/thread_suspension.rs`. The shared inventory uses
[SystemProcessInformation](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#system_process_information)
in `src/platform/windows/process_properties/thread_priority/inventory.rs`. The bounded query buffer
in `src/platform/windows/process_snapshot.rs` is shared code. Each information
class has independent storage and availability.

- Keep each product surface mapped to its current implementation entry point.
- Link directly to Microsoft Learn API pages when they exist; use topic pages only for behavior shared by several
  calls.
- Mark NT, WDK, numeric information-class, or manually declared interfaces explicitly. Do not imply that an
  undocumented structure or value is a stable public SDK contract.
- Update the relevant guide when a Windows API boundary changes. Keep the index in sync with feature names and
  implementation paths.

## Feature API index

The [feature map](features.md) links each page to its implementation and API evidence. The
[source map](architecture.md#source-map) identifies shared controllers. Additional boundaries include

- [Process acquisition](windows-priority.md#process-access-apis) through `src/platform/windows/process.rs`.
  `src/platform/windows/verified_process.rs` checks identity and access for both the
  [property readers](../src/platform/windows/process_properties.rs) and commands from `src/control/process.rs`
  via the [Control adapter](../src/platform/windows/process_command.rs).
- [Stop Process and Stop Process Tree](runtime-contracts.md#cross-session-access-and-process-commands) through
  `src/foreground/process_list.rs`, `src/control/process_termination.rs` and
  `src/platform/windows/process_termination.rs`.
- [Crash recovery](windows-automation.md#crash-recovery-watchdog) through `src/backend/crash_recovery.rs`.
- The [automation event watcher](windows-automation.md#automation-event-watcher) in `src/backend/windows_events.rs`
  uses [GetAncestor](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getancestor) to
  exclude child controls from window creation events.
- [Resource Thresholds session notifications](windows-automation.md#automation-event-watcher) through
  `src/backend/windows_events.rs` and `src/runtime/automation/requirements.rs` using
  [WTSRegisterSessionNotification](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsregistersessionnotification).
  `src/platform/windows/message_loop.rs` uses [MsgWaitForMultipleObjectsEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-msgwaitformultipleobjectsex)
  to keep the watcher responsive while waiting to retry registration. The watcher handles
  [WM_CLOSE](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-close) to preserve its window until cleanup.
- [Start with Windows registration ownership](windows-desktop.md#start-with-windows) through
  `src/backend/startup.rs`. The registry ownership check and removal share a transaction.
- CPUI handles [monitor scaling](windows-desktop.md#mixed-dpi-window-geometry) for
  [WM_DPICHANGED](https://learn.microsoft.com/en-us/windows/win32/hidpi/wm-dpichanged).
  Winderust checks [tray restoration](windows-desktop.md#tray-restoration) in
  `src/ui/lifecycle.rs` and moves offscreen windows through `src/platform/windows/window_dpi.rs`.
