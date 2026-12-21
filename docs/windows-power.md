# Power and sleep APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## Power plan switching

### Implementation paths

- [Selection policy](../src/rules/decision_engine.rs) orders [page-owned selections](runtime-power.md#plan-ownership-and-status).
  [Cached choice policy](../src/rules/power_plan_choice.rs) determines whether a failed read invalidates
  the previous rule context. An unresolved observation alone cannot contradict that choice.
- `src/runtime/automation/runner/power_plan_control.rs` validates installed plans and coordinates switching through
  `src/control/power_plan.rs`.
- `src/power/powercfg.rs` defines typed operations and managed-plan recognition.
  [Windows reads](../src/platform/windows/power_plan_catalog.rs) own scheme enumeration,
  GUID conversion and managed-plan identification. The [writer](../src/platform/windows/power_plan.rs)
  owns mutations, processor settings and effective-mode callbacks. Never invoke the CLI.
- [Host](../src/main.rs) supplies the diagnostic callbacks. Each automation worker takes the
  active-plan read reporter at startup and on restart, including in benchmark and recovery smoke runs.
  If effective-mode unregistration fails, the adapter retains the live context before reporting the error.
  Neither reporter receives a mutation handle or a recovery client.

### Plan discovery and selection

Enumerate names and GUIDs, read active GUID and check managed names and descriptions before manual selection.
Verify manual switches by native readback.

### Rule selection and pause

- Sample total CPU for ordinary switching only when allowed and By CPU Load has a plan. Restart sampling with a
  fresh baseline after all consumers yield.
- By Focus resolves the app with input focus through `src/foreground/active_window.rs` and [GetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getforegroundwindow). A temporarily null window is an unavailable observation. The foreground observation reads the image path and critical state from the same query handle in `src/foreground/process_list.rs`. By Focus and Timer Resolution require a confirmed noncritical process. [QueryFullProcessImageNameW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew), [IsProcessCritical](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-isprocesscritical)
- [Restore previous plan](runtime-power.md#restore-previous-plan) retains the original GUID through all handoffs,
  including CPU Else and Activity Active. Unknown observations defer affected fallthrough. Restore only after every
  rule yields and ownership still matches.

### Plan changes and recovery

- Adaptive Processor Power uses `src/control/power_plan.rs` to create and release the temporary
  `Winderust Adaptive` plan. Startup recovery recognizes the exact current Winderust name and description pair.
- Ordinary automation and the temporary Adaptive plan are mutually exclusive typed controller owners. Window
  visibility changes cadence, not ownership.
- Before each automatic mutation, the controller records a recovery intent, applies and verifies the active GUID,
  then commits the intent. Failed application or verification compensates only while a fresh query still reports
  the attempted target, and confirms the restored GUID before canceling the intent. An observed external selection
  is preserved.
- Uncertain compensation leaves the acknowledged intent pending without holding the recovery mutex. A later
  verified observation must acknowledge its Commit, Cancel, or ownership release before another mutation. A failed
  Commit acknowledgment leaves the verified target in place for the helper; rolling it back could hide an earlier
  restoration baseline behind a committed mismatch. Power-plan retries retain the exact intent ID, so an already
  processed Commit can be acknowledged idempotently before another transition begins.
- If an external actor breaks Winderust's expected GUID chain, the controller requires the live helper to
  acknowledge forgetting committed and pending power-plan edges before relinquishing or rebasing local ownership.
  Failed acknowledgment keeps release pending and blocks further switches. Restoration rechecks the expected
  managed GUID after the helper acknowledges Begin. An unreadable GUID cancels the attempt for retry. An external
  selection cancels the attempt and releases the whole chain, even if it already matches the restoration target.
- If the retained recovery helper has exited, a verified automatic or Adaptive switch can release its captured plan
  through the same active-scheme APIs. The controller checks the Windows GUID before and after the switch. A third
  GUID ends ownership, and an unresolved journal change blocks this fallback.

### Power scheme APIs

| API | Used for | Reference |
| --- | --- | --- |
| `PowerEnumerate` | Enumerates available power schemes using `ACCESS_SCHEME`. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerenumerate |
| `PowerReadFriendlyName` | Reads the display name for a power scheme GUID. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreadfriendlyname |
| `PowerReadDescription` | Reads the description of schemes named `Winderust Adaptive` to identify the temporary managed plan. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerreaddescription |
| `PowerGetActiveScheme` | Reads the currently active power scheme GUID. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powergetactivescheme |
| `PowerSetActiveScheme` | Sets the selected Windows power scheme as active. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powersetactivescheme |
| PowrProf API header | Lists power management functions exposed by `powrprof.h` / `PowrProf.dll`. | https://learn.microsoft.com/en-us/windows/win32/api/powrprof/ |

### Power plan support APIs

| API | Used for | Reference |
| --- | --- | --- |
| `GUID` | Identifies each Windows power scheme. `src/platform/windows/power_plan_catalog.rs` converts them to lowercase settings strings and rejects malformed or non-ASCII input without slicing panics. | https://learn.microsoft.com/en-us/windows/win32/api/guiddef/ns-guiddef-guid |
| `LocalFree` | Frees the GUID pointer returned by `PowerGetActiveScheme`. | https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-localfree |
| System error codes | Power APIs return Win32 error codes such as `ERROR_SUCCESS`, `ERROR_MORE_DATA`, and `ERROR_NO_MORE_ITEMS`. | https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes |
| `PowerRegisterForEffectivePowerModeNotifications` | Registers the callback that keeps the displayed Windows effective power mode current. Only `S_OK` indicates successful registration. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerregisterforeffectivepowermodenotifications |
| `PowerUnregisterFromEffectivePowerModeNotifications` | Unregisters the callback and waits for active callbacks to complete. If it returns failure, Winderust retains the callback context for process lifetime because Windows may still reference it. | https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powerunregisterfromeffectivepowermodenotifications |

`src/backend/power_source.rs` reports an unknown source for a failed read or
an unknown `ACLineStatus`. `src/runtime/automation/requirements.rs` uses that result to defer ordinary plan rules
when their policy depends on the source.
`src/ui/widgets.rs` disables On Battery profile editing when the same read
reports `BATTERY_FLAG_NO_BATTERY`. A failed read or `BATTERY_FLAG_UNKNOWN` keeps both editing profiles available. [GetSystemPowerStatus](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getsystempowerstatus), [SYSTEM_POWER_STATUS](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-system_power_status).

### Power scheme deletion during cleanup

[PowerDeleteScheme](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerdeletescheme) reports any nonzero return as failure. Winderust's `delete_scheme` in
`src/platform/windows/power_plan.rs` accepts
[ERROR_FILE_NOT_FOUND](https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499-) only after successful enumeration confirms the GUID is absent. Propagate enumeration errors and other deletion failures. Active-plan restoration belongs to `src/control/power_plan.rs`.

## Advanced Power Plan Tuning

Winderust can apply separate AC and battery processor-power percentages, energy performance preference, processor
boost modes, and long/short-running thread scheduling policies to a selected Windows power plan. Presets can supply
values for this system-wide tuning.

Implementation paths:

- [Effective Power Mode](../src/platform/windows/effective_power_mode.rs) owns the read-only
  notification registration, callback lifetime and unregister failure reporting.
- `src/ui/advanced_power_plan.rs`: plan selection, presets, separate A/C and battery controls, and apply/reset UI.
- `src/application/advanced_power_plan_tuning.rs`: typed persistent read, staged apply, and mandatory post-attempt
  readback service. [The store contract](../src/power/tuning.rs) describes persistent operations.
  [Control](../src/control/power_plan_tuning.rs) rechecks the selected GUID using
  `src/power/powercfg.rs::validate_tuning_plan` before writing. It rejects managed Adaptive plans identified by
  scheme name and description through the existing [Power scheme APIs](#power-scheme-apis).
- `src/power/powercfg.rs`: typed normalization, ordered stages, active-plan refresh decision, and
  managed/persistent domain semantics.
- `src/platform/windows/power_plan.rs`: raw processor-setting reads and writes, scheme activation and native power policy.

The explicit tuning service writes changed A/C and battery processor percentages first, followed by changed boost
modes and scheduling policies. It compares the requested fields with the verified pre-apply values. Adaptive
Processor Power uses the same stage order to write its full profile. Persistent tuning retains the exact failing
stage and re-reads the selected plan after every attempt, including a partial failure. Success requires readback to
match the requested values on both power sources. Unavailable settings and optional fields omitted from a preset
stay untouched. Unavailable or out-of-range required processor percentages fail the plan read. Persistent tuning
stays outside the automatic power-plan recovery journal and claim ledger.

Adaptive Processor Power applies optional restraint floors in
`src/control/power_plan.rs` on the temporary scheme. The Windows adapter in
`src/platform/windows/power_plan.rs` addresses class 0 through `CPMINCORES`
and class 1 through `CPMINCORES1` (`GUID_PROCESSOR_CORE_PARKING_MIN_CORES_1` in `winnt.h`). The class 1 floor requires a matching processor efficiency class in the Windows topology. The controller retains the normal values for restoration after a partial write and rechecks active-plan ownership before restoring them. A 100% minimum disables parking for that class within each NUMA node. [Microsoft CPMinCores](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/options-for-core-parking-cpmincores) [Microsoft processor power management](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configure-processor-power-management-options)

If the active-plan query or reactivation fails after values were stored, Apply can retry once the full readback matches the reviewed result. The retry checks the stored values again and skips unchanged setting writes. It calls [PowerSetActiveScheme](https://learn.microsoft.com/en-us/windows/win32/api/powersetting/nf-powersetting-powersetactivescheme) only when a fresh query identifies the selected plan as active. After a verified Apply retry, Restore previous values uses the original pre-write snapshot.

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

- `src/power/plan.rs` maps documented indices 0–5 to `ProcessorSchedulingPolicy`. Explicit tuning and preset values
  contain optional scheduling overrides. Adaptive processor profiles supply no scheduling or energy preference
  overrides.
- `src/platform/windows/power_plan.rs` reads SDK `GUID_PROCESSOR_PERFORMANCE_BOOST_MODE`
  (`be337238-0d82-4146-a960-4f3749d470c7`), `GUID_PROCESSOR_THREAD_SCHEDULING_POLICY`
  (`93b8b6dc-0698-4d1c-9ee4-0644e900c85d`) and `GUID_PROCESSOR_SHORT_THREAD_SCHEDULING_POLICY`
  (`bae08b81-2d5e-4688-ad6a-13243356654b`) from the processor subgroup. `src/power/powercfg.rs` classifies each
  optional read independently for AC and battery. `ERROR_FILE_NOT_FOUND` becomes missing, other read failures
  become unreadable, and unrecognized indices retain their raw value for display and stale review checks.
- `src/ui/advanced_power_plan.rs` shows the availability of each control. Presets can only edit controls with
  recognized values. Apply and Restore skip unavailable settings and re-read the plan after an attempted write.
- [SchedulingPolicy](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configuration-for-hetero-power-scheduling-schedulingpolicy): long-running threads, alias `SCHEDPOLICY`, indices 0 All / 1 Performance / 2 Prefer performance / 3 Efficiency / 4 Prefer efficiency / 5 Automatic.
- [ShortSchedulingPolicy](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/configuration-for-hetero-power-scheduling-shortschedulingpolicy): short-running threads, alias `SHORTSCHEDPOLICY`, same six values. Windows determines the short/long threshold; Winderust does not change that threshold.
- [Microsoft SDK declarations](https://github.com/microsoft/win32metadata/blob/main/generation/WinSDK/RecompiledIdlHeaders/um/winnt.h): direct source for the two scheduling GUIDs.

## Adaptive plan CPU idle states

`src/power/powercfg.rs::duplicate_adaptive_plan` returns the GUID immediately after [PowerDuplicateScheme](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-powerduplicatescheme). The controller retains cleanup ownership before initialization and retries failed deletion through the existing lifecycle. Freeing the returned GUID allocation does not delete the scheme. The disposable watchdog test also installs its cleanup guard before initialization.

`src/power/powercfg.rs::initialize_adaptive_plan` enables and reads back CPU idle states on both A/C and battery before activating the temporary plan. The source plan remains unchanged. `src/platform/windows/power_plan.rs::PowerSetting::IdleDisable` maps SUB_PROCESSOR / GUID_PROCESSOR_IDLE_DISABLE (5d76a2ca-e8c0-402f-a133-2158492d58ad): 0 enables idle, 1 disables it, confirmed with Windows powercfg /qh metadata. Microsoft documents IdleDisable=1 for specialized real-time workloads: https://learn.microsoft.com/en-us/windows/iot/iot-enterprise/soft-real-time/soft-real-time-device . Existing PowerWriteACValueIndex/PowerWriteDCValueIndex and PowerReadACValueIndex/PowerReadDCValueIndex wrappers perform writes and verification. No undocumented API.

## Sleep Prevention

`src/platform/windows/sleep_prevention.rs` owns the documented
[`PowerCreateRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powercreaterequest), [`PowerSetRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powersetrequest), and [`PowerClearRequest`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powerclearrequest) boundary. It supplies a caller-localized reason in a [`REASON_CONTEXT`](https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-reason_context) simple string, checks the create call's `INVALID_HANDLE_VALUE` failure, and retains native error codes. The owned request handle uses the existing
`WinHandle` cleanup; it is never inherited or duplicated.

[Policy](../src/features/watchdog/sleep_prevention.rs) combines app and timer claims.
[Control](../src/control/sleep_prevention.rs) owns one accepted count per required request type. Display also claims System as required by `PowerSetRequest`.
Unchanged reconciliation and display-mode changes leave the existing System count in place. Shutdown clears
accepted counts and closes the object even when a clear fails. Windows closes Winderust's handles on process
termination. Requests are scoped to the process lifetime and leave power-plan settings intact.

The temporary actions have independent monotonic `Instant` deadlines and use the existing runtime worker wait.
While either timer is active,
`src/backend/windows_events.rs` registers a dedicated window for
[`RegisterSuspendResumeNotification`](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registersuspendresumenotification) and [`WTSRegisterSessionNotification`](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsregistersessionnotification) for the current session. Suspend/resume, session changes, or loss of the watcher discard both timers. Stop and expiry remove one timer's claim and preserve counts still required by another timer or an eligible app.

Accepted calls do not prove effective sleep inhibition. Windows policy and user actions still govern sleep.
User-initiated sleep terminates these requests; on Modern Standby with battery power, System requests terminate
five minutes after the system sleep timeout. The controller does not query effective inhibition or periodically
renew requests to defeat these limits. No Away Mode or Execution request, undocumented information class, or
persistent timeout change is used.
