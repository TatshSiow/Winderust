# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com),
and this project adheres to [Semantic Versioning](https://semver.org).

## 0.14.0-alpha - 2026-12-15

### Added

- You can now see each app's current priorities on the **Dashboard**. Open **Process List Settings → Priority Control** to turn on any of the seven new sortable columns.
  - Process Priority, Thread Priority, I/O Priority, GPU Priority, and Memory Priority
  - Dynamic Priority Boost and Efficiency Mode
- If a group shows **Mixed**, expand it to see how the processes differ. **Thread Priority** can also vary within a single process. A dash means Winderust couldn't read the value.

### Changed

- Winderust now shares focus, window, and session checks across automations to reduce CPU usage when you switch apps. It also skips unnecessary timer checks while idle.
- The **Process List** appears while GPU readings are still loading.
- **About** checks **Stable** and **Pre-release** together, so you can switch channels without waiting for another check. You can check again after a minute.
- When you exit, Winderust lets you know if it needs more time to restore your settings or can't confirm they were restored.

### Fixed

- **Efficiency Mode** sometimes stayed on when you switched back to an app. With **Focus App** set to **Disabled**, Winderust now restores the app's previous setting. If the app had already enabled Efficiency Mode, it stays on.
- **Priority Control**, **CPU Sets (Soft)**, **Processor Affinity (Hard)**, **CPU Limiter**, and **Timer Resolution** now respond to app switches even when **Adaptive Engine** is running.
- **Resource Thresholds** resets unfinished timers when your PC wakes up, you switch sessions, or you edit a rule. Before closing an app for a restart, Winderust checks that the rule still applies.
- If the recovery helper stops unexpectedly, Winderust checks whether you or another app changed priorities, Efficiency Mode, CPU placement, or the power plan before restoring them.
- Fixed a bug that could add apps to exclusion lists and fill the **Action Log** with repeated warnings when recovery failed.
- If you change power plans in Windows, **Power Plan Control** refreshes the list when you switch back to Winderust.
- Moving Winderust between monitors with different scaling settings could resize the window incorrectly. The update to [CPUI 0.3.0](https://github.com/DEEIX-AI/cpui) fixes this and restores clicks on menu icons and processor tiles.
- If you keep multiple portable copies of Winderust, turning off **Start Winderust when you sign in** now affects only the copy you're using.

## 0.13.0-alpha - 2026-12-11

### Added

- **Process Priority**, **I/O Priority**, and **Memory Priority** to make process sets the target priority at launch. (Write to registry)
- Extend  **Keyboard Shortcuts** support for switching workspaces and toggling features.
- Unified notification behaviour to **Settings → Notifications** (Keep Running, Resource Thresholds, and Instance Limits)
- All app rules are now searchable.
- CPU Controls now show logical processors as tiles with core type, clock, and cache information when available.
- App Suspension now has 3-level detection like priority settings etc. , Focus/Visible Window/Background.

### Changed

- Winderust now uses [CPUI](https://github.com/DEEIX-AI/cpui).
- Improved most of the UI design and accessibilities.
- Dashboard now shows **Charging Status**, **Current Power Plan**, and **Recent Activity** below the charts.
- All sidebars has been moved into the in-page tab to reduce to clutterness on the UI.
- By CPU Load now has built-in switching stability.
- Improve the accent color selector, color palette now supports both HEX and RGB.
- Update notification is much silent now, no more full screen blocking view.

### Fixed

- Improve overall stability.
- Remove Efficiency mode built-in list, so it now stays the same with the process guard list.
- **Trim now** now works without having to enable Memory Trim.
- CPU Limiter handles exited threads much more reliably.

### Upgrade notes

Back up `settings.toml` beside the executable and any exported presets before updating.

- Older custom Adaptive Engine presets can stop settings from loading. Remove `processor_power_policy_enabled`, `base_processor_policy`, `background_pressure_profile`, and `focus_and_launch_profile` from each `[[adaptive_engine_presets]]` entry, including nested tables for those fields. Keep the preset name and `adaptive_engine_process` tuning.
- Review any **Process Guard** switches you turned off. Those choices now apply to more automatic policies and Process List actions. Existing rules can act on eligible matches as soon as Winderust loads them.
- Your primary Search shortcut carries over. If you used the old alternate shortcut, reassign Search in **Keyboard Shortcuts**.

## 0.12.1-alpha - 2026-12-04

### Added

- Process Guard under **Experimental** in **Settings** gives each built-in exclusion its own switch. All entries start enabled.
- Turning off a guard makes verified executable paths available in rule editors that use Process Guard.

### Changed

- Process features share one built-in exclusion list across both power profiles.
- Explicit Process Priority, Processor Affinity (Hard), and Efficiency Mode rules can target opted-in executable paths where Windows permits. By Running App and Sleep Prevention can match those paths.

## 0.12.0-alpha - 2026-11-27

### Added

- Interrupt Timing captures Windows DPC and ISR activity, displays a timeline and per-CPU totals when available, and exports JSON reports.
- Power Plan Control supports manual plan switching and can match executable names in By Focus and By Running App rules.
- Adaptive Processor Power has an independent switch, presets, energy-performance preference tuning, and optional core-parking floors.
- Added a system-wide Show Winderust shortcut, support for Windows contrast themes, and temporary keep-awake and keep-display-on timers.

### Changed

- Dashboard combines live CPU, memory, disk, and network charts with Process List. The table adds CPU Time, Private Commit, GPU Usage, and dedicated and shared GPU memory columns.
- Search is now an input in the center of the title bar. Workspace navigation replaces breadcrumbs, and the labeled Side panel toggle is at the right of the navigation row.
- Resource Thresholds combines sustained CPU and working-set usage by executable path. It adds name and wildcard alerts, match previews, and a Trim memory response for exact-path working-set rules.
- Adaptive Engine adds placement-only restraint and configurable pressure, timing, and protection settings. CPU Limiter adds affinity limits for sustained CPU load.
- Advanced Power Plan Tuning stages edits, verifies the applied values, and can restore saved values through its review dialog.

### Fixed

- Hardened restoration for managed process settings and temporary power plans. Added readback checks for active-plan changes and tests for interrupted recovery.
- Improved keyboard navigation and focus handling in search, menus, and dialogs.

### Upgrade notes

Back up `settings.toml` beside the executable and any exported presets before updating.

- Recreate Background Efficiency settings and rules in Efficiency Mode on each power profile where you used them.
- Enable Adaptive Processor Power separately if you previously used Adaptive Engine to adjust processor power settings.
- Review notification-only Watchdog rules. Choose **Alert** for Resource Thresholds rules whose response was **No action**.
- Review any On Battery overrides for App Suspension, Memory Trim, and Sleep Prevention. These features now share settings across power sources.

## 0.11.0-alpha - 2026-11-16

### Added

- Sleep Prevention - for selected apps, you can keep the display on (similar to Android Caffeine)
- Keep Running - relaunch selected desktop apps after their last instance closes/exits.
- Instance Limits - monitor selected apps and notify when their process counts exceed user defined value.
- Instance Balancing - distribute whole-core CPU Sets (Soft) preferences across app instances as they start or exit.
- Add Cache Domain presets for CPUs sharing an L3 cache, with cache size and processor-group details.
- Add a shared Restore previous plan option to Power Plan Control, used when no rule selects a plan.
- Improve **By CPU Load** Switching stability, with release thresholds and a minimum hold time.

### Changed

- Rename the **By foreground** power-plan mode to **By Focus**.
- Support CPU selections across processor groups in CPU Sets (Soft).
- Check saved CPU selections against the current CPU layout and require review when it changes.
- Label Target plan and Else plan separately in By CPU Load.
- Report working-set reduction in Memory Trim's Action Log entries.

### Fixed

- Verify the active power plan before reporting a successful switch.
- Keep By CPU Load timers stable across its own plan changes, and refresh readings after sleep or power-source changes.
- Verify Advanced Power Plan Tuning values after applying changes, and show actual values after partial failures when available.
- Reset Memory Trim's idle timer after missing readings or low memory pressure, while preserving protection against repeated trimming.
- Discard stale per-app CPU samples in Adaptive Engine after missing or invalid readings.
- Handle confirmed process exits without leaving stale restoration errors.
- Close power-plan rule dialogs with Escape.

### Upgrade notes

Back up the settings kept beside the executable and any exported presets before updating.

- CPU selection formats have changed. Recreate or update saved CPU related rules.
- Power Plan Control's focus rules now use the `by_focus` settings section.

## 0.10.0-alpha - 2026-11-04

### Added

- Watchdog to monitor CPU and memory use, notify you when thresholds are exceeded, and optionally stop or restart selected apps.
- Home has a new Recent Logs section for recent Action Log entries.
- Advanced Power Plan Tuning now includes Long Running and Short Running thread policies.
- App wide search with customizable keyboard shortcuts.
- AMOLED theme.
- Shows the update status below Update Channel in About.

### Changed

- Home and Search have new layouts. Navigation menus open on hover, and breadcrumbs start at Home.
- Home charts now show 60 seconds of history using actual sample times, preserve gaps when data is unavailable, and show accurate values on hover. RAM Usage shows available memory instead of cached memory.
- Window controls follow the app theme. The side panel docks beside the page, with Info, Status, and, where supported, Presets tabs.
- Light and Dark themes use your chosen accent color more consistently.
- Settings cards, tables, tabs, buttons, and time and color pickers have more consistent styling. Descriptions appear with the settings they explain.
- Action Log uses INFO, WARN, and ERROR consistently, including in CSV exports.
- Memory, storage, and network values now use decimal byte units.
- Navigation and redraws use fewer resources. Closing to the tray also frees window and rendering resources.
- About has simpler credits and an icon for each project link.
- Power Plan Control no longer falls back to By Activity's Active plan when no enabled rule applies.

### Fixed

- Fixed popup and tooltip artifacts and scrollbar alignment at different display scales, along with cases where clicks reached the page behind a dialog.
- Winderust lowers its own power priority only while hidden, keeping the visible window responsive.
- Failed process and thread restorations stay queued for retry, and the original settings are preserved if crash-recovery updates cannot be confirmed.
- By CPU Load resets its sustained-use timer after missing readings or power-profile changes. By Time handles clocks that repeat when daylight saving time ends.
- UI wording is more consistent in English and Traditional Chinese.

### Removed

- Removed Home's pause control and Process List's pause and manual refresh controls. Both pages update automatically.

### Upgrade notes

Back up the settings kept beside the executable and any exported presets before updating.

- Processor masks in CPU Allocation presets and CPU Sets (Soft)/Processor Affinity (Hard) rules now use quoted hexadecimal text: `0x` followed by exactly 16 hexadecimal digits, such as `"0x000000000000000f"`. Update or recreate older numeric entries before loading them.
- App Suspension network thresholds now use byte units only. Change saved bit-unit selections to byte units before loading those settings; keep the stored byte values unchanged.
- Memory Trim now treats 1 MB as 1,000,000 bytes rather than 1,048,576 bytes. Review your working set thresholds if you rely on exact limits.
- Invalid By Time clocks, By CPU Load ranges, or App Suspension durations are now rejected during load, import, save, and export. An On Battery profile also cannot contain another On Battery profile.

## 0.9.1-alpha - 2026-10-02

### Added

- Make the native tray menu follow Windows light and dark themes.

### Changed

- Combine matching Action Log entries across an entire batch into one row with the affected processes.
- Place Plugged In and On Battery controls below the breadcrumb, with Feature info on the right.
- Keep the Exiting modal visible throughout restoration and recovery; send shutdown errors to diagnostic logs.

### Fixed

- Keep the numeric Windows executable version aligned with the prerelease patch version.
- Preserve thread priorities that Windows cannot restore, avoiding invalid-parameter failures.
- Enable the required I/O Priority privilege when Windows permits it and suppress repeated permission failures.
- Adapt the shared layout to window size and DPI, and prevent repeated window enlargement when moving between monitors with different scaling.
- Use the Winderust icon in the title bar and Alt+Tab.
- Make process tooltips reliable during hovering and scrolling, make sidebar tooltips opaque, and label the collapsed side panel.
- Center checkbox ticks and make them easier to see.
- Stop global worker errors from flooding every feature status sidebar while retaining diagnostic logging.

## 0.9.0-alpha - 2026-09-28

### Added

- Add grouped feature toggles to the system tray menu and mouse back/forward navigation.
- Add rotating diagnostic logs beside the executable for panic, startup, shutdown, and recovery failures.
- Add a compact, scrollable Enabled Features list with a count badge on Home.
- Add repeatable ST/MT benchmark tooling using production Adaptive Engine presets and verified restoration.

### Changed

- Rebuild the desktop UI with Iced and the tiny-skia software renderer, using the native Windows frame.
- Standardize feature cards, rule tables, preset editors, dialogs, sidebar headings, accent colors, and status indicators. Allow settings to be edited while a feature is disabled.
- Refine Process List with denser rows, a fixed header, resizable and auto-sized columns, sorting indicators, memory display options, and expanded process context menus.
- Redesign Log with a virtualized table, checkbox filters, grouped process entries, and clearer feature names and reasons.
- Improve scrolling, dropdowns, tab transitions, and expandable controls; retain On, Off, and Follow System animation options.
- Use the native Windows color dialog and provide edit/remove context menus for custom colors.
- Make dashboard and process-population pause controls immediate and temporary until the next launch.
- Separate Dynamic Resource Zones settings from Limit Background Processors, and enable CPU idle states in Adaptive power plans.
- Reduce background overhead through event-driven tray wakeups, shared thread discovery, fewer executable-path queries, and I/O sampling only when it can affect the Adaptive power profile.
- Rename Quit to Exit and show progress during shutdown.

### Fixed

- Fix disk I/O and network-rate reporting, CPU sample validity, and dashboard chart artifacts and hover indicators.
- Preserve custom preset selections, shared preset saves, unsaved editor drafts, and global settings across power profiles. Deduplicate saved custom colors.
- Derive sidebar status from saved settings and runtime activity instead of unsaved toggle changes.
- Fix close requests from the tray, taskbar, and minimized windows; enforce a single instance across debug/release builds and executable locations.
- Handle exited processes and threads during restoration, retain pending cleanup after failures, and protect the recovery helper from process-control actions.
- Bound recovery transport and shutdown waits, preserve recovery ownership and error details, and prevent diagnostic logging from blocking shutdown.
- Harden Adaptive power-plan initialization, partial-write recovery, active-plan verification, and retry handling.
- Correct By Activity input-source handling, By Time updates after clock changes, and automation wakeups across Plugged In and On Battery profiles.
- Prevent automatic settings writes after a configuration-load failure.

### Removed

- Remove the GPUI implementation and vendored framework code, along with the redundant bottom status bar.

### Upgrade notes

- Settings and Adaptive Engine presets from earlier releases are not automatically migrated. Adaptive Engine configuration names changed, and enabled Dynamic Resource Zones now requires its own settings block. Back up existing settings and exported presets before upgrading, and recreate incompatible configurations in the new version.

## 0.8.0-alpha - 2026-09-01

### Added

- Gate and flag risky values.

### Changed

- Share state and cotrols consolidation.
- Core Limiter Changed to CPU Limiter. (CPU Usage supression)
  - This changes previous core limiter to only utilize CPU Affinity, which is more like a duplicated Hard Affinity Control, this differs and does more than that.

### Fixed

- Align priority options with control pages.


## 0.7.0-alpha - 2026-08-23

### Added

- Add Dynamic Resource Zones to Adaptive Engine CPU scheduling.
- Add separate Plugged In and On Battery settings for configurable features.
- Add success and failure toasts for settings import and export.

### Changed

- Force admin permission on launch by default.
- Remove obsolete admin rights modal.

### Fixed

- High idle CPU drain on tray.
- Opens the window when executable launched.



## 0.6.1-alpha - 2026-08-20

### Added

- Add a Freeze/Thaw toggle to App Suspension.

### Changed

- Remove obsolete architecture diagnostic instrumentation and baseline tooling.
- Use the version tag alone as the generated draft release title.

### Fixed

- Restore running-process detection in App Suspension.
- Prevent Status panel cards from shifting when action messages change.
- Remove the redundant E-core no-SMT option.

## 0.6.0-alpha - 2026-08-19

### Added

- Add local executable browsing to custom process-rule pickers. (#17)
- Add custom Adaptive Engine presets alongside read-only built-in presets.
- Add separate A/C and battery presets to Advanced Power Plan Tuning.
- Add editable CPU allocation presets, exact logical-processor selection, and topology presets for all cores, P-cores, E-cores, and no-SMT variants.
- Add least-used processor selection across all processors, P-cores, or E-cores to Adaptive Engine CPU allocation.
- Add standardized feature status side panels with process activity, successful-action, and failed-action details.

### Changed

- Replace Workload Engine with the redesigned CPU Scheduler inside Adaptive Engine.
- Make CPU Pressure Restraint and Limit Background Processors independent.
- Redesign Adaptive Engine settings and presets into focused CPU Behaviour, Processor Power, Priority Control, and Custom Rules tabs.
- Standardize process rules around Focus Process, Visible Window, and Background tiers across priority, efficiency, and CPU controls.
- Redesign CPU Sets (Soft) and Processor Affinity (Hard) rules around shared presets while keeping per-tier processor selection independent.
- Redesign Advanced Power Plan Tuning around expandable A/C and battery cards and the shared save-confirmation flow.
- Unify collapsible navigation and feature side panels with matching slide animations, compact controls, and stable search layout.
- Improve sliders with hover and drag feedback, keyboard controls, and consistent value editing.
- Centralize Windows runtime control and restoration behind typed controllers, and persistent settings behind dedicated application services.

### Fixed

- Preserve Process List rule edits when the rule-details modal loses focus or closes.
- Close Process List overlays consistently when clicking outside them.
- Prevent the local executable browser from crashing the application.
- Prevent an unsuccessful administrator relaunch from silently closing Winderust.
- Revalidate exact process identities for process actions to avoid acting on reused process IDs or stale process-tree links.
- Improve clean-shutdown restoration across process controls, CPU allocation, App Suspension, Timer Resolution, and automatic power-plan switching, while hardening crash recovery for recoverable external state.
- Reduce repeated retries and Action Log spam from inaccessible targets and failed restoration attempts.

## 0.5.0-alpha - 2026-08-06

### Added

- Add crash recovery protection.
- Add collapsible sidebar.
- Add enabled-feature counters in the sidebar.
- Add status indicators to navigation cards.
- Add visible-window detection.

### Changed

- Replace the previous mixed CPU control designs with separate CPU Sets (Soft) and Processor Affinity (Hard).
- Allow each CPU allocation rule to select presets or individual logical processors.
- Improve Process List context menus, grouped-process actions, suspend controls, and process-tree handling.
- Prevent the same application from using CPU Sets (Soft) and Processor Affinity (Hard) simultaneously.
- Update navigation icons for Winderust Features and Adaptive Engine.

### Fixed

- Remove `SeDebugPrivilege` and rely on standard Windows process access checks, prevent false positive Windows Defender blocking.
- Restore all Winderust-managed process states during normal shutdown. (Crash Recovery Protection)
- Protect critical Windows, shell, security, and infrastructure processes from unsafe suspend and stop actions.
- Apply grouped Process List actions to all eligible subprocesses.
- Reduce unnecessary retries against inaccessible or unsupported processes.

### Dependencies

- Update `serde` from 1.0.228 to 1.0.229.
- Update `serde_json` from 1.0.150 to 1.0.151.

## 0.4.0-alpha - 2026-07-31

### Added

- Add process search, grouped-process context menus, and user-session details to Process List
- Add startup update notifications
- Identify process rules by executable path so same-named applications remain distinct

### Changed

- Redesign Process List for better UI/UX
- Improve the process rule to be cross session/user instead of only current user session (changeable in settings)


### Fixed
- Run Workload Engine only when Adaptive Engine is enabled
- Preserve the window size and maximized state when restoring Winderust from the tray (Fixes Issue #11 )
- Stop retry spam for inaccessible or unsupported process-rule targets

## 0.3.0-alpha - 2026-07-24

### Added

- Add clickable Enabled Features entries on Home with feature-section icons.
- Add settings to pause dashboard metrics and process-list population.

### Changed

- Disable all automation rules by default on first run.
- Rename and clarify the Home enabled-features summary.
- Reorder Language and Appearance controls for a clearer setup flow.
- Restructure UI, automation, and feature modules for easier maintenance.

### Fixed

- Preserve the selected Adaptive Engine profile when toggling the feature.
- Harden settings loading, importing, cancellation, and validation behavior.
- Improve power-plan rule timing, selection, cleanup, and process-state restoration.
- Improve startup, input-hook, Windows-event, tray, update-check, and Action Log reliability.
- Complete localization for system dialogs, tray actions, and runtime statuses.


## 0.2.0-alpha - 2026-07-22

### Added

- Add automatic update checks, also able to switch between stable/pre-release channel.
- Add project, documentation, license, GitHub, and Discord links to About Page.

### Changed

- Settings file and log export now stays at the same folder with Winderust executable.
- Home automation rules now with a master switch indicator to improve fool-proof mechanism.
- Power-plan scheduler A/C toggle moved to Power Plan Control page.
- Shortened the README and speed up regular CI runs.

### Fixed

- Adaptive Engine operating-profile text truncation.

## 0.1.1-alpha - 2026-07-21

### Added

- Home and Adaptive Engine screenshots in the README.

### Changed

- Completed Traditional Chinese coverage for current UI locale keys, dynamic
  dashboard values, common runtime statuses, rule controls, and search fields.
- Search and rule-name placeholders now refresh immediately when the language
  changes.

### Fixed

- Home dashboard labels that displayed untranslated locale key names.

## 0.1.0-alpha - 2026-07-20

### Added

- Public contribution, security, and conduct policies.
- Windows continuous integration and draft release automation.
- Portable release build script with Windows SDK shader compiler discovery.

### Changed

- Project license clarified as GPL-3.0-only.
- Personal Graphify and agent tooling excluded from the public repository and
  release artifacts.
