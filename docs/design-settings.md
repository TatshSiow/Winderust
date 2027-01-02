# Settings and feature editors

Use the [design spec](design.md) for shared controls, layout, and verification.

## Settings pages

### Automation

Settings → Automation edits the shared Winderust master switch through Save and Discard.
Tray and system-wide toggles still apply immediately. The preview includes enabled
switches even when their pages are hidden. Hiding Advanced Controls leaves Timer Resolution
configured. The preview groups shared, Plugged In and On Battery settings and shows the saved value beside
any changed list. If loading fails, warn before replacement and leave saved values
unavailable. Rules, eligibility and live ownership are evaluated separately.
The command examples are selectable text. Viewing them never starts a listener or runs a command.

### Preferences and keyboard shortcuts

- Keep help beside the Settings page list. Keyboard Shortcuts opens on In App. Default Search to Ctrl+K and
  workspace bindings to 1 onward in visible order. Bind custom keys to workspaces. Respect focused fields and
  dialogs.
- System-wide groups Show Winderust (restore existing window) and master toggle separately from workspace feature
  cards. Toggles immediately change the active source where applicable, even from other apps or the tray.
- Assign shortcut displays capture, requirements and conflicts. Assign stages, Clear removes, Cancel/Esc closes.
  Restore defaults on either tab resets all bindings and clears System-wide. Use Save/Discard.

### Process Guard and settings files

- Experimental starts Process Guard collapsed. Sort by switch, executable or description. Search both text fields.
  Place Reset to defaults beside search. Explain that after Save, disabling protection allows all applicable
  features, including immediate action by existing rules.
- Settings → Diagnostics opens the existing Interrupt Timing and Frame Report dialogs. The same
  tools remain accessible under Experimental. Opening either page starts no capture or import.
- Explain file operations before opening pickers. Export includes drafts. Import requires a clean draft and
  immediately replaces active settings on success.

### Frame Report

In **Settings → Diagnostics**, choose **View FPS and frame times** and
**Import CSV**. Use a UTF-8 [PresentMon 2.6.1 console CSV](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/README-ConsoleApplication.md#csv-columns)
with default v3 metrics and one record per line. Quote the entire field if it
contains a comma or quotation mark. Double any quotation marks inside it.
Malformed quoting rejects the whole import. Keep dropped rows and enable
`--track_frame_type` where possible. Choose one process lifetime per file. The CSV
cannot prove creation time, event loss or comparable workloads.

- Select the application, PID and swap chain when multiple streams exist. A change in
  application or runtime for a PID and chain makes the capture ambiguous. Rows with
  zero PID or chain or a blank app name are counted separately. A blank name
  interrupts both timelines for the matching PID and swap chain.
- `TimeInMs` and `MsBetweenPresents` define continuity. Alternate clocks are rejected.
  Display changes use `MsBetweenDisplayChange` when present. Invalid deltas, clock
  resets and explicit generated or unknown frames split the timeline. The first
  timestamp anchors a span. A missing display interval cannot anchor display timing.
  Unlabeled data can include generated frames. Neither cadence measures input latency.
- Choose a continuous span. Mean FPS divides 1,000 times its interval count by
  elapsed milliseconds. P50, P95 and P99 use nearest rank. Low FPS divides
  1,000 by the mean of the slowest 1% or 0.1% of intervals, rounding the count
  up. These require 100 and 1,000 samples respectively. Long frames strictly
  exceed the selected budget of 1,000 divided by target FPS in milliseconds.
- The timeline shows the selected span in interval order, from left to right.
  Each bar shows the longest frame time in a consecutive group. Up to 120 bars
  are shown. The last group can be shorter. The dashed line marks the selected
  frame budget. Counts and percentiles use every valid interval, including those
  below the peak in each group.
- **Pin as baseline** keeps one span summary and its source in memory until cleared or exit.
  The pinned span keeps its short-sample warning, capture identity gaps, stream
  exclusions and cadence interruptions when you select another span or replace the file.
  Each successful import gets its own number, even for the same filename. Choose a
  second span or import another CSV, then select **Compare selected spans**. Check
  both PIDs, swap chains and workloads. Winderust cannot establish that separate
  captures represent the same process lifetime or workload.
- Use the same cadence, application name and presentation runtime. Two unlabeled
  spans compare mixed cadence only. Different label coverage or unknown identity
  permits side-by-side values only. Change is selected minus baseline. Relative
  change divides that difference by the baseline and is unavailable at zero.
  Each span shows intervals over budget out of its total. Changing the budget
  updates both counts. Compare the shares in percentage points. Missing lows
  stay unavailable. No baseline or frame data goes into settings or Action Log.
- **Copy span as JSON** copies only the selected span, even during a comparison.
  It includes the current FPS budget, counts, timings and quality counters.
  Unavailable lows and unrecorded counters are null. Import, stream and span
  numbers are local to the session. Filenames, executable names, process IDs,
  swap-chain addresses and individual frames stay out of the clipboard.
- Only an explicit file choice starts one read job. Cancel, close or a failed
  import preserves the previous report. The importer rejects files above 128 MiB,
  lines above 64 KiB, more than 250,001 data rows, 128 streams or 256 spans per
  cadence. Only summaries and bounded chart peaks stay in memory after import.

### Feature tabs and navigation

- Order supported tabs Setup, Presets, Rules or Exclusions, Status. Start on Setup and remember tabs for the
  session. Open at top, preserving draft and source. Disable and dim the source selector on shared tabs and live
  diagnostics.
- Use Custom Rules for per-app policies, Exclusions for Memory Trim. Keep manual trim and temporary sleep actions
  in Setup.
- Process, I/O and Memory Priority share one machine-wide At launch table. Show Enable, full path and independent
  values. Process Rule Details opens it with the path.

### Power Plan Control and Adaptive Engine setup

- Power Plan Control separates current plan and switching settings (Setup), ordered rules (Automation) and tuning
  (Advanced).
- Adaptive Engine pins enable and preset together above collapsible tuning unless height requires scrolling. Stage
  Balanced on first enable with factory tuning. Warn if enabled without policies. Exclusions contains service hosts
  and app rules.
- [Game profiles](adaptive-engine-implementation.md#game-workload-profiles) keeps exact executable rules per
  power source. Stage activation, path and both thresholds independently of presets. In the editor, show
  base and conditional thresholds for the selected source and explain inactive overrides.
- Use Presets for practical previews and Status for diagnostics. Add preset copies selected-source tuning into a
  separate draft. Focus the name and group options including Exclude service hosts under Adjust CPU tuning.
  Save/Discard applies to the selected source.

### Priority Control setup

Keep Background, Focus and Visible Window cards open and editable. Name selectors by context and property. Use
shared detection, preservation and protection rows. Both detection cards default Protect child processes on for the
editing profile. See [priority policy](runtime-priority.md).

### Adaptive Processor Power

- Each power source defaults off. Keep the preset selector below enable. Preserve editing while off and distinguish
  live and editing sources. Show active plan in Power Plan Control and failures in toasts.
- Presets opens read-only previews. Use preset stages values. Closing preserves edits. Add copies current source
  tuning. Add/Edit share name, fixed footer and two tabs.
- Base Processor Policy groups Idle settings by Core parking, Processor performance and Processor boost. Higher
  profiles inherit these values. Follow parking with separate restraint floors for efficiency classes 0 and 1.
  Preview 0% as normal policy.
- Demand Profiles pairs boost policy and mode for Background Pressure and Focus and Launch.

### Settings rows and help

Prefer one setting per row. Group basic behavior, pair switches with immediate controls and collapse advanced
details. Use shared titles in dialogs and live editors. Add 13px help only for dependencies, scope or consequences.
Right-align controls, wrap labels and grow headers. Use inset 1px neutral dividers between rows and expanded
headers/bodies. Require explicit enablement and conservative defaults for Windows changes.

### Live status

- Keep live state with the relevant setting or rule row. Adaptive Engine keeps a dedicated Status tab for process
  and demand diagnostics. Power-plan actions are recorded only after the controller verifies the Windows plan
  transition.

### Power Plan Control

- Align active plan, Switching settings and Automation/Advanced cards in one scrolling column. Show switching
  state, pause reasons, restoration and errors. Order the five modes by priority and explain precedence above them.
- Manual selection switches immediately, preserving drafts. Disable selection and retain the verified plan until
  completion. Toast read failures. While managed, show disabled Winderust Adaptive beside its shortcut until
  Windows confirms release.
- Group A/C pause, [Automatic power plan restoration](runtime-power.md#restore-previous-plan) and Fallback polling
  interval centrally. Events and schedules can wake earlier. Keep all plan choices visible regardless of
  restoration.

#### Switching rules and previews

- By Focus and By Running App derive names from targets. Pair the shared target form and plan selector. Explain
  first eligible match on enable cards. Process List edits individual path rules.
- Place Preview matches beside Add rule. By Focus tracks input focus and previews typed paths against draft rules,
  listing winner and plan before remaining eligible matches.
- By Running App refreshes while open. Show the winner's number, name and plan first in a virtualized list.
  Include each rule's matches, same-name copies outside paths, unavailable details and lower matches' plans.
  Keep Done outside the list. Power Plan Control chooses the active plan.
- By Time keeps equal-height Schedule and Power plan tabs. Group Repeat on weekdays and editable 24-hour Start/End
  segments. Allow typing or stepping. Block incomplete times and mark overnight intervals Ends the next day.
- By CPU Load groups condition, sustained time, Target plan and optional Else plan in Setup. Switching stability
  controls automatic release thresholds and minimum hold. Enable stays in the table.
- By Activity places enable above both Power plans selectors. Input detection groups sources with profile-specific
  Idle timeout.

### CPU Allocation

- CPU Sets (Soft) and Processor Affinity (Hard) use Setup and Presets. Offer built-in Core and custom presets. Each
  Focus, Visible Window and Background cell opens its own picker beside activation, target and actions.
- Create from freshly verified selections. Pair name, Core presets, count and grid. Show duplicate names inline and
  errors/review above the grid. Preview verified selections read-only, otherwise warn and list saved IDs.
- Order square keyboard tiles by CPU, eight per row where possible, wrapping within groups. Mark performance cores
  with rockets and efficiency cores with leaves above names. Add hybrid legends, clock/cache summaries and per-CPU
  readings and cache sharing in tooltips and accessible labels.
- Multi-group CPU Sets offer complete verified groups. Offer only representable verified L3 Cache Domain presets
  labeled by group and size. Never infer cache data, shrink unsupported selections or replace signatures during
  load, edit or copy. Topology changes block Save until explicit full review or replacement. Discovery failures
  disable confirmation.
- Show saved group and processor numbers even if discovery fails. On a verified layout distinguish missing
  members from present members outside group 0. Explain [group restrictions](runtime-cpu.md#processor-group-support)
  in the picker without treating editor eligibility as a live Windows assignment.
- Instance Balancing shares path rules across sources. Keep activation, editing and deletion available while off.
  Show latest results with hover details and log each rule. Prioritize capacity shortages over unstable cohorts and
  missing instances.

### Efficiency Mode

Place after Process Priority. Show Background in the master card. Group detection, tier default and child
protection. Each custom rule selects Enabled, Disabled or inherited Default independently for Focus, Visible Window
and Background.

### Priority Control and CPU Limiter

- Priority Control selects each tier independently. CPU Limiter Setup shows enable and three profile defaults.
  Rules retain inactive values. Explain both methods and enable only the selected one.
- CPU time cells select Profile Limit (source and tier), Custom (Allowed CPU Time slider, 1 to 100%) or No Time
  Cap. 100% removes the cap.
- Load-triggered affinity opens from Method. Preview CPU threshold, duration and processor count. Explain narrowing
  when all are selected. Choose processors opens the verified inline picker with group/core labels, CPU Sets
  styling and cache presets.
- Use published live-source status. Enabled rules show Unknown for other or unconfirmed sources. Show duty-cycle
  target, app group, inherited target or thread fallback, flagging per-process differences.

### Advanced Power Plan Tuning

- Select a saved plan in Setup. Identify any differing active plan, including temporary Winderust Adaptive.
  Preserve target and both source drafts across Setup, Presets and header profile tabs.
- Offer six scheduling choices for recognized long/short thread values. Distinguish absent, unreadable and unknown
  controls, including unknown raw indices. Leave other controls editable. Separate percentage sliders for processor
  minimum/maximum. Flag invalid ranges below and block review.
- Read Energy performance preference availability per source. Built-ins preserve it and scheduling policies. Custom
  presets may override or preserve them. Add copies selected tuning. Add/Edit/Preview use Processor settings and
  Thread scheduling tabs with fixed footer.
- Save reviews target, differing active plan, power mode override warning and changes by source. Cancel retains
  drafts. Keep unavailable targets in review with reason and confirmation disabled until verified. Reread after
  every Apply including partial failure.
- Refresh the catalog and clean values in the background while open. Ignore late reads after edits, plan changes,
  Apply or Discard. Rebase drafts on external changes and require renewed review. Offer
  Restore previous tuning values beside eligible targets only with clean editor and current-session confirmation.
  These writes are independent of Adaptive Engine.

### Watchdog

Place after Dashboard. Link landing cards in [navigation order](../src/application/navigation.rs). Keep actions and
help beside navigation. Omit power selectors for shared settings.

#### App Suspension and Memory Trim

- App Suspension groups Visible Window Suspension and Background Suspension with Suspension delay. Pair TCP and
  audio detection with individual delays. Temporary resume groups Resume periodically, Resume every and Resume
  duration. Timers stay editable while off.
- Custom Rules inherits Setup until Use Setup defaults is cleared. Reuse rows in Window state. Show observed state
  in the table and one unsupported-Windows warning on both tabs.
- Place Manual trim above enable. Right-align Trim now. Apply saved settings and exclusions even with master or
  automation off. Show pending state then toast observed reduction and partial coverage. Give each exclusion and
  threshold a card. Focus and visibility exclusions apply to both paths.

#### Notifications and Keep Running

- Resource Thresholds, Instance Limits and Keep Running put Notify beside Enable. Notify controls Windows alerts
  independently of rule execution. Keep Running alerts once on exhausted retries requiring Resume.
- Notifications groups Windows master and always-editable feature switches. Save covers both sources.
- Keep Running groups enable and Custom Rules. Add rule opens the shared picker. Edit arguments by cell or with
  target in the full editor. Name rules require a matching exact Launch path. Path rules launch their selected
  executable.

#### Sleep Prevention and Instance Limits

- Sleep Prevention shows observed rule and timer requests beside enable. Under Temporary timers, separate Temporary
  keep awake and Temporary keep display on. Switch from duration and Start to end time and Stop while active.
- Instance Limits places Custom Rules below enable. Edit Maximum processes by cell even while off. Keep picker
  help inline. Status opens a read-only view of the last accepted sample. Show each rule and verified installation,
  user/session scope, limit, count or lower bound, age, watcher coverage, qualification and notification outcome.
  Label historical paths and stale samples. Keep incidents and notification outcomes in the Action Log.
  Set the preview grace period in the rule editor. Save the rule, then choose **Preview only** for one
  verified installation in Status. Status shows the saved duration beside each eligible installation.
  Override it for the current dialog to try a different value without editing the rule. Close Status to
  discard the override and stop the simulation.

### Resource Thresholds

- Put shared Settings below enable, including Sustained time. Retain editing while off. CPU and Memory cells
  display warning/critical pairs with units. Edit both together. Off opens the monitor tab.
- Group usage by executable path for all selectors. Show target, monitors and actions in details. For saved rules,
  Preview matches refreshes on entry and every three visible seconds. Retain previous rows while loading icon, PID,
  name and path.
- Each monitor keeps editable Warning and Critical cards below its toggle. Pair thresholds and actions. CPU uses
  percentages. Above memory cards select Working Set in physical RAM percent or MB. Require separate pairs and
  preserve both during editing.
- Offer No action, Alert, Restart and Terminate for all targets, plus Trim memory for Working Set. Flag each
  invalid field and require at least one monitor. Confirm stages edits. Cancel or Escape discards even from numeric
  inputs, closing open pickers first.
- Lead notifications with result including cooldown skips, then trigger. Retain registered tray icon independently
  of hide-on-close and honor Windows suppression. See
  [runtime sequencing](runtime-watchdog.md#resource-thresholds).

### Appearance, About, and Adaptive priority details

- Appearance groups Language, Theme, and Animation under Interface, keeps Accent independently expandable, and
  groups navigation and feature-card display settings. Use square color swatches and shared select widths. About
  groups identity and updates into separate surfaces.
- When feature-card status is on in Language and Appearance, landing cards backed by a feature switch show Enabled
  or Disabled in the theme's normal text color.
- About shows the author name without inspiration or license prose. Its external-link buttons use GitHub and
  Discord marks, a book for Documentation, and scales for License, with icon and label centered within the button.
  The Updates card retains its controls and version rows, with update status immediately below Update channel. The
  Changing channels shows the selected result from the same check. Show an empty
  channel separately from Up to date. While Check for updates is disabled after
  a request, explain the one-minute wait below Update channel.
- Show a five-second toast for a new version and keep the title bar badge visible. Place Open release
  page in About's Update Status row when a release is available. A failed check
  clears the previous badge and offers the releases list in the same row.
- Accent palettes wrap to the available width. Color pickers use the shared application surface, border, accent
  colors, and labeled Cancel / OK actions. Color selection offers a gradient square, a hue slider, saturation and
  brightness percentage controls, and hex entry with an opaque preview. Picker changes apply only on submit.
  Cancel, Escape, focus loss, and navigation discard them. Saved-color menus retain Escape/outside-click/focus-loss
  dismissal and reset with their item.
- Priority Control keeps options visible in their Focus, Visible Window, and Background section cards. Process and
  Memory Priority include detection/preservation controls. Detection falls through to the next tier without
  changing CPU restraint's focus protection. Process Priority protects existing High/Realtime classes;
  same-or-higher/lower preservation defaults off, Memory preservation defaults on, and both detection layers
  default on. Custom presets capture these options; built-ins restore defaults.
