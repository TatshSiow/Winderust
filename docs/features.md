# Feature map

Use the visible name or the variant from [Page](../src/application/navigation.rs).
Each row links to a starting point and a test file. In the same file, search for
`#[test]`. For shared behavior, check [Application boundaries](runtime-contracts.md#application-boundaries),
[Restoration and process safety](runtime-contracts.md#restoration-and-process-safety), and
[Failure handling](runtime-contracts.md#failure-handling). A dash means the page
has no separate Windows boundary listed here.

## Dashboard and Action Log

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Dashboard (`Dashboard`) | [Dashboard](../src/ui/dashboard.rs), [Process List](../src/ui/process_list.rs) | [dashboard.rs](../src/ui/dashboard.rs), [process_list.rs](../src/ui/process_list.rs) | [Dashboard](design.md#dashboard), [Process List](design.md#process-list) | [Process List resource usage](windows-metrics.md#process-list-resource-usage) |
| Action Log (`ActionLog`) | [action_log.rs](../src/action_log.rs) | [action_log.rs](../src/ui/action_log.rs) | [Action Log](design.md#action-log) | - |

## Power Plan Control

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Power Plan Control (`PowerPlanControl`) | [power_pages.rs](../src/ui/power_pages.rs) | [tests.rs](../src/ui/power_pages/tests.rs) | [Restore previous plan](runtime-power.md#restore-previous-plan) | [Power plan switching](windows-power.md#power-plan-switching) |
| By Focus (`ByFocus`) | [decision_engine.rs](../src/rules/decision_engine.rs) | [decision_engine.rs](../src/rules/decision_engine.rs) | [By Focus and By Running App](runtime-power.md#by-focus-and-by-running-app) | [Power plan switching](windows-power.md#power-plan-switching) |
| By Running App (`ByRunningApp`) | [by_running_app.rs](../src/features/power_plan_control/by_running_app.rs) | [by_running_app.rs](../src/features/power_plan_control/by_running_app.rs) | [By Focus and By Running App](runtime-power.md#by-focus-and-by-running-app) | [Power plan switching](windows-power.md#power-plan-switching) |
| By Activity (`ByActivity`) | [decision_engine.rs](../src/rules/decision_engine.rs) | [decision_engine.rs](../src/rules/decision_engine.rs) | [By Activity and By Time](runtime-power.md#by-activity-and-by-time) | [Automation input hook](windows-automation.md#automation-input-hook) |
| By Time (`ByTime`) | [by_time.rs](../src/features/power_plan_control/by_time.rs) | [by_time.rs](../src/features/power_plan_control/by_time.rs) | [By Activity and By Time](runtime-power.md#by-activity-and-by-time) | [By Time clock invalidation](windows-automation.md#by-time-clock-invalidation) |
| By CPU Load (`ByCpuLoad`) | [by_cpu_load.rs](../src/features/power_plan_control/by_cpu_load.rs) | [tests.rs](../src/features/power_plan_control/by_cpu_load/tests.rs) | [By CPU Load](runtime-power.md#by-cpu-load) | [Power plan switching](windows-power.md#power-plan-switching) |
| Adaptive Processor Power (`AdaptiveProcessorPower`) | [adaptive_processor_power.rs](../src/ui/adaptive_processor_power.rs) | [adaptive_processor_power.rs](../src/ui/adaptive_processor_power.rs) | [Adaptive Processor Power](runtime-power.md#adaptive-processor-power) | [Adaptive plan CPU idle states](windows-power.md#adaptive-plan-cpu-idle-states) |
| Advanced Power Plan Tuning (`AdvancedPowerPlanTuning`) | [advanced_power_plan_tuning.rs](../src/application/advanced_power_plan_tuning.rs) | [tests.rs](../src/application/advanced_power_plan_tuning/tests.rs) | [Advanced Power Plan Tuning](runtime-power.md#advanced-power-plan-tuning) | [Advanced Power Plan Tuning](windows-power.md#advanced-power-plan-tuning) |

## Watchdog

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Watchdog (`Watchdog`) | [workspace.rs](../src/ui/workspace.rs) | [workspace.rs](../src/ui/workspace.rs) | [Watchdog](design-settings.md#watchdog) | - |
| Resource Thresholds (`ResourceThresholds`) | [Policy](../src/features/watchdog/resource_thresholds.rs) · [Runtime](../src/runtime/automation/resource_thresholds.rs) | [Incidents](../src/features/watchdog/resource_thresholds/tests.rs) · [Sampling](../src/runtime/automation/resource_thresholds/tests.rs) · [Actions](../src/runtime/automation/runner/resource_thresholds/resource_thresholds_action_tests.rs) | [Resource Thresholds](runtime-watchdog.md#resource-thresholds) | [Resource Thresholds notifications and termination](windows-watchdog.md#resource-thresholds-notifications-and-termination) |
| Memory Trim (`MemoryTrim`) | [Policy](../src/features/watchdog/memory_trim.rs) · [Runtime](../src/runtime/automation/memory_trim.rs) · [Controller](../src/control/memory_trim.rs) | [Policy](../src/features/watchdog/memory_trim/tests.rs) · [Runtime](../src/runtime/automation/memory_trim/tests.rs) · [Native](../src/runtime/automation/tests/memory_trim_native.rs) | [Memory Trim](runtime-watchdog.md#memory-trim) | [Memory Trim](windows-watchdog.md#memory-trim) |
| Keep Running (`KeepRunning`) | [keep_running.rs](../src/features/watchdog/keep_running.rs) | [tests.rs](../src/features/watchdog/keep_running/tests.rs) | [Keep Running](runtime-watchdog.md#keep-running) | [Keep Running](windows-watchdog.md#keep-running) |
| Sleep Prevention (`SleepPrevention`) | [Policy](../src/features/watchdog/sleep_prevention.rs) · [Runtime](../src/runtime/automation/sleep_prevention.rs) | [Policy](../src/features/watchdog/sleep_prevention/tests.rs) · [Requests](../src/runtime/automation/sleep_prevention/tests.rs) | [Sleep Prevention](runtime-power.md#sleep-prevention) | [Sleep Prevention](windows-power.md#sleep-prevention) |
| Instance Limits (`InstanceLimits`) | [Status](../src/ui/watchdog/instance_status.rs) · [Policy](../src/features/watchdog/instance_limits.rs) · [Runtime](../src/runtime/automation/instance_limits.rs) · [Controller](../src/control/instance_limits.rs) | [Counts and incidents](../src/features/watchdog/instance_limits/tests.rs) · [Live monitoring](../src/runtime/automation/tests/instance_limits_native.rs) | [Instance Limits](runtime-watchdog.md#instance-limits) | [Instance Limits](windows-watchdog.md#instance-limits) |
| App Suspension (`AppSuspension`) | [Policy](../src/features/watchdog/app_suspension.rs) and [Runtime](../src/runtime/automation/app_suspension.rs) | [Lifecycle](../src/runtime/automation/app_suspension/tests.rs) and [wake sampling](../src/runtime/automation/app_suspension/wake_activity/tests.rs) | [App Suspension and CPU Limiter](runtime-suspension.md#app-suspension-and-cpu-limiter) | [App Suspension](windows-suspension.md#app-suspension) |

## CPU Control

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| CPU Control (`CpuControl`) | [workspace.rs](../src/ui/workspace.rs) | [workspace.rs](../src/ui/workspace.rs) | [Allocation ownership and recovery](runtime-cpu.md#allocation-ownership-and-recovery) | [CPU Allocation APIs](windows-cpu.md#cpu-allocation-apis) |
| Adaptive Engine (`AdaptiveEngine`) | [adaptive_engine_process.rs](../src/features/cpu_control/adaptive_engine_process.rs) | [Runtime tests](../src/runtime/automation/adaptive_engine/tests.rs), [episode tests](../src/features/cpu_control/adaptive_engine_process/episodes.rs) and [Game editor](../src/ui/cpu_pages/adaptive_game.rs) | [Presets](adaptive-engine-implementation.md#presets), [Game profiles](adaptive-engine-implementation.md#game-workload-profiles), [CPU Pressure Restraint](runtime-cpu.md#cpu-pressure-restraint) | [Dynamic Resource Zones allocation contract](windows-cpu.md#dynamic-resource-zones-allocation-contract) |
| CPU Limiter (`CpuLimiter`) | [cpu_limiter.rs](../src/features/cpu_control/cpu_limiter.rs) | [tests.rs](../src/runtime/automation/cpu_limiter/tests.rs) | [CPU Limiter methods](runtime-suspension.md#cpu-limiter-methods) | [CPU Limiter duty cycling](windows-suspension.md#cpu-limiter-duty-cycling) |
| CPU Sets (Soft) (`CpuSetsSoft`) | [Selection](../src/features/cpu_control/cpu_allocation/selection.rs) and [static placement](../src/runtime/automation/static_placement.rs) | [Selection](../src/features/cpu_control/cpu_allocation/selection.rs) and [placement](../src/runtime/automation/tests/cpu_allocation_placement.rs) | [CPU selections and topology](runtime-cpu.md#cpu-selections-and-topology) | [CPU Allocation APIs](windows-cpu.md#cpu-allocation-apis) |
| Processor Affinity (Hard) (`ProcessorAffinityHard`) | [Selection](../src/features/cpu_control/cpu_allocation/selection.rs) and [static placement](../src/runtime/automation/static_placement.rs) | [Selection](../src/features/cpu_control/cpu_allocation/selection.rs) and [placement](../src/runtime/automation/tests/cpu_allocation_placement.rs) | [CPU selections and topology](runtime-cpu.md#cpu-selections-and-topology) | [CPU Allocation APIs](windows-cpu.md#cpu-allocation-apis) |
| Instance Balancing (`InstanceBalancing`) | [instance_balancing.rs](../src/features/cpu_control/instance_balancing.rs) | [tests.rs](../src/features/cpu_control/instance_balancing/tests.rs) | [Instance Balancing eligibility and pools](runtime-cpu.md#instance-balancing-eligibility-and-pools) | [CPU Allocation APIs](windows-cpu.md#cpu-allocation-apis) |
| Processor Groups (`ProcessorGroups`) | [Layout and preset review](../src/ui/cpu_pages/processor_groups.rs) | [Layout](../src/ui/cpu_pages/processor_groups.rs) and [CPU Set mappings](../src/application/cpu_placement_presets.rs) | [Processor group support](runtime-cpu.md#processor-group-support) | [CPU Allocation APIs](windows-cpu.md#cpu-allocation-apis) |

## Priority Control

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Priority Control (`PriorityControl`) | [workspace.rs](../src/ui/workspace.rs) | [workspace.rs](../src/ui/workspace.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |
| Process Priority (`ProcessPriority`) | [process_priority.rs](../src/features/priority_control/process_priority.rs), [manager](../src/runtime/automation/priority_compound/process_priority.rs) | [process_priority.rs](../src/features/priority_control/process_priority.rs), [manager tests](../src/runtime/automation/priority_compound/process_priority.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |
| Thread Priority (`ThreadPriority`) | [thread_priority.rs](../src/features/priority_control/thread_priority.rs), [manager](../src/runtime/automation/thread_priority.rs) | [thread_priority.rs](../src/features/priority_control/thread_priority.rs), [manager tests](../src/runtime/automation/thread_priority.rs) | [Thread Priority discovery](runtime-priority.md#thread-priority-discovery) | [Shared Thread Priority inventory](windows-priority.md#shared-thread-priority-inventory) |
| Efficiency Mode (`EfficiencyMode`) | [efficiency_mode.rs](../src/features/priority_control/efficiency_mode.rs), [manager](../src/runtime/automation/priority_compound/efficiency_mode.rs) | [efficiency_mode.rs](../src/features/priority_control/efficiency_mode.rs), [manager tests](../src/runtime/automation/priority_compound/efficiency_mode.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Efficiency Mode](windows-priority.md#efficiency-mode) |
| Dynamic Priority Boost (`DynamicPriorityBoost`) | [dynamic_priority_boost.rs](../src/features/priority_control/dynamic_priority_boost.rs), [manager](../src/runtime/automation/dynamic_priority_boost.rs) | [dynamic_priority_boost.rs](../src/features/priority_control/dynamic_priority_boost.rs), [manager tests](../src/runtime/automation/dynamic_priority_boost.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |
| I/O Priority (`IoPriority`) | [io_priority.rs](../src/features/priority_control/io_priority.rs), [manager](../src/runtime/automation/io_priority.rs) | [io_priority.rs](../src/features/priority_control/io_priority.rs), [manager tests](../src/runtime/automation/io_priority.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |
| GPU Priority (`GpuPriority`) | [gpu_priority.rs](../src/features/priority_control/gpu_priority.rs), [manager](../src/runtime/automation/gpu_priority.rs) | [gpu_priority.rs](../src/features/priority_control/gpu_priority.rs), [manager tests](../src/runtime/automation/gpu_priority/tests.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |
| Memory Priority (`MemoryPriority`) | [memory_priority.rs](../src/features/priority_control/memory_priority.rs), [manager](../src/runtime/automation/memory_priority.rs) | [memory_priority.rs](../src/features/priority_control/memory_priority.rs), [manager tests](../src/runtime/automation/memory_priority.rs) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) | [Priority Control](windows-priority.md#priority-control) |

## Advanced Controls

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Advanced Controls (`AdvancedControls`) | [workspace.rs](../src/ui/workspace.rs) | [workspace.rs](../src/ui/workspace.rs) | [Navigation](architecture.md#navigation) | - |
| Timer Resolution (`TimerResolution`) | [Policy](../src/features/advanced_controls/timer_resolution.rs), [Runtime](../src/runtime/automation/timer_resolution.rs) | [Bounds and release](../src/features/advanced_controls/timer_resolution.rs), [retry](../src/runtime/automation/refresh_plan/tests.rs) | [Timer Resolution](runtime-suspension.md#timer-resolution) | [Timer Resolution](windows-cpu.md#timer-resolution) |
| Win32 Priority Separation (`Win32PrioritySeparation`) | [win32_priority_separation.rs](../src/application/win32_priority_separation.rs) | [win32_priority_separation.rs](../src/application/win32_priority_separation.rs) | [State classes](architecture.md#state-classes) | [Win32 Priority Separation](windows-cpu.md#win32-priority-separation) |

## Settings and About

| Page | Implementation | Tests | Policy or design | Windows API |
| --- | --- | --- | --- | --- |
| Settings (`SettingsHome`) | [workspace.rs](../src/ui/workspace.rs) | [workspace.rs](../src/ui/workspace.rs) | [Settings](development.md#settings) | - |
| Winderust Behaviour (`WinderustBehaviour`) | [settings_pages.rs](../src/ui/settings_pages.rs) | [tests.rs](../src/application/settings/tests.rs) | [Settings](development.md#settings) | [Start with Windows](windows-desktop.md#start-with-windows) |
| Automation (`Automation`) | [automation.rs](../src/ui/settings_pages/automation.rs) | [automation.rs](../src/ui/settings_pages/automation.rs) | [Automation](design-settings.md#automation) | - |
| Language and Appearance (`LanguageAndAppearance`) | [settings_pages.rs](../src/ui/settings_pages.rs) | [accent_picker.rs](../src/ui/settings_pages/accent_picker.rs) | [Visual language](design.md#visual-language) | [Appearance change notifications](windows-desktop.md#appearance-change-notifications) |
| Keyboard Shortcuts (`KeyboardShortcuts`) | [shortcuts.rs](../src/ui/settings_pages/shortcuts.rs) | [shortcuts.rs](../src/ui/settings_pages/shortcuts.rs) | [Preferences and keyboard shortcuts](design-settings.md#preferences-and-keyboard-shortcuts) | - |
| Notifications (`Notifications`) | [notifications.rs](../src/ui/notifications.rs) | [notifications.rs](../src/ui/notifications.rs) | [Notifications and Keep Running](design-settings.md#notifications-and-keep-running) | [Resource Thresholds notifications and termination](windows-watchdog.md#resource-thresholds-notifications-and-termination) |
| Diagnostics (`Diagnostics`) | [Interrupt Timing](../src/ui/interrupt_timing.rs), [Frame Report](../src/ui/settings_pages/frame_report.rs) | [Navigation](../src/ui/workspace.rs), [Interrupt Timing](../src/ui/interrupt_timing.rs), [Frame Report](../src/application/frame_report/tests.rs) | [Interrupt Timing](runtime-cpu.md#interrupt-timing), [Frame Report](design-settings.md#frame-report) | [Interrupt Timing](windows-cpu.md#interrupt-timing) |
| Experimental (`ExperimentalFeatures`) | [Settings](../src/ui/settings_pages.rs) | [Settings](../src/ui/settings_pages.rs) | [Process Guard](runtime-contracts.md#process-guard-and-priority-restrictions) | [Interrupt Timing](windows-cpu.md#interrupt-timing) |
| About (`About`) | [settings_pages.rs](../src/ui/settings_pages.rs) | [updates.rs](../src/ui/settings_pages/updates.rs) | [Appearance, About, and Adaptive priority details](design-settings.md#appearance-about-and-adaptive-priority-details) | [Update checks](windows-desktop.md#update-checks) |
