# Winderust design spec

Use shared CPUI controls for Windows power users and gamers. State scope and consequences in standard and
administrator sessions. See [page editors](design-settings.md), [ownership](architecture.md),
[behavior](runtime-contracts.md), and [scope](project-scope.md).

- Measured RAM, GPU memory and CPU cache use binary units (B through TiB). Storage, thresholds and throughput use
  decimal units (B through TB). Disk and network rates, including selectors, use bytes/s.
- Recommend CPU Sets (Soft). Describe Processor Affinity (Hard) as strict.
- Use `.tooltip(...)` for icons, clipping and hidden details. Avoid repeating labels. Match opaque dropdown styling
  with 6px corners, 8px padding and 13px secondary text. Preserve chart insets and timestamp/series hierarchy.

## Product feel

- Keep tables dense, chrome neutral and accents restrained. Prioritize common actions in navigation and Search.
  Dashboard shows conditions, editors show rules and live state, Action Log records outcomes.
- Distinguish configured, pending and Windows-verified state. Direct commands act immediately. A persistent
  bottom-center Save / Discard card commits or clears edits.
- Show one dismissible toast per result or recoverable warning above the card. Cap width, wrap enlarged text and
  pause the five-second timeout on hover or focus. Validate inline and explain consequences in confirmations.
- Support keyboard navigation, visible focus and predictable focus return, reduced motion, Windows UI Automation names and states, labeled status and selection, and 4.5:1 normal-text contrast across themes and accents. See [Windows accessibility checklist](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/accessibility-checklist).

## App shell

In compact windows, use Select controls for workspace, page, editor view, and power source as needed.

### Window controls

- The read-only preview uses native chrome. Otherwise center Search between the app icon/name and edge-aligned 40px
  square Minimize, Maximize/Restore and Close targets. Update available opens About from a download badge before
  Minimize. Shrink Search first.
- Support caption drag, double-click maximize/restore, restored edge/corner resize and Snap Layouts on maximize
  hover. Close turns red on hover and darker on press. Respect Windows contrast colors.
- Keep the current page, navigation history, Search query and settings drafts across Hide to tray. Restore the
  previous window size, position and maximized state within the running session. Recreating the window resets
  transient view state such as scroll offsets. Follow the [tray safeguards](runtime-contracts.md#application-boundaries).

### Workspace navigation

- Center text tabs or compact Select below the title bar at matching height. Open the landing page first. Keep the
  workspace highlighted on child pages. Show a left list with landing page first and current page selected.
  Standalone pages fill the canvas.
- Show enabled feature counts adds nonzero circled counts to Watchdog, Power Plan Control, Priority Control and CPU
  Control in both navigation modes. Mark enabled pages with accent dots (system foreground in contrast themes).
- Tab traverses navigation. Enter or Space opens the focused page. Distinguish focus from selection.

### Search and page headers

- Click, type or use Search (default Ctrl+K) unless inputs or menus capture the shortcut. Align a shadow-free modal
  panel under the shared title-bar input. Empty All shows only the Select filter and Esc button. Results show
  feature and parent, vertically centered icons, labels and chevrons, and a tinted Enter target.
- Query/filter changes select the first result. Up/Down scroll the selection into view. Enter opens it. Escape, Esc
  button or clicking outside (including the title bar) dismisses Search.
- Center editors with shared padding and a 1440px cap. A 48px header places the title left, tabs and power source
  right. Below 720px editor width, use Select for tabs and any accompanying source selector. Start content
  immediately below.
- Define labels and sections in `src/application/navigation.rs`, dispatch in `src/ui/workspace.rs`.

## Layout rules

### Rows and tables

- Constrain flexible columns and long values. Keep row and header heights stable. Rule tables match card width and
  fill remaining height. Scroll beneath fixed headers. At minimum size, allow page scrolling, show a full row and
  keep the last row reachable with both scrollbars.
- Use executable icons for visible path rules when available, otherwise the application glyph.
- Dedicated Rules or Exclusions tabs supply their heading. Label inline lists Rules. Attach help to fields. Keep
  Search rules left and Add rule right above the framed table, even when empty.

### Search and table sizing

- Match rule names and targets case-insensitively. Show No matching rules for filtered results. With no rules,
  clear and disable Search, show No rules yet and keep Add rule enabled.
- Start in evaluation order. Only move actions reorder evaluation. Keep rows and focus stable during quick edits
  until a header click or a change in search matches. When switching power profiles, reapply the current search
  and column sort to the new profile's rules.
- Give dense columns minimum widths. Process List, Action Log, rules and Interrupt Timing share horizontal
  scrolling. Left/Right reveal columns, Up/Down select rows. Focused controls and menus take precedence.
- Float Save and toasts without changing viewport, range or scroll position. Clear the horizontal scrollbar. Stack
  standard actions below the title for large text. Process List menus and dialogs hide Save but retain drafts.

### Cards and dialogs

- Group complete label, description and control rows with dividers. Avoid nested cards. Keep Settings or task
  headings attached to their groups. Give independent collapsible groups separate headers.
- Dialogs, Search and pickers block background input, focus, scrolling and overlays. Preserve underlying state and
  usable window chrome. Consume dismissal clicks. Escape closes a picker first, then discards By Time or By CPU
  Load drafts even in focused fields.

### Scrolling and overlays

- Share settings across axes. Reserve table, page and tab gutters even without a visible thumb. Use transparent
  tracks and slim rounded neutral thumbs with stronger hover and drag contrast.
- Pad floating surfaces evenly. Reserve gutters only on overflow. Repaint background, outline and contents
  together.

## Components

### Shared controls and switches

- Reuse CPUI controls and shared rows. Name main toggle cards after features, settings after actions. Use
  checkboxes for activation and multiple selection. Keep settings editable with features off. Disable invalid
  operations and read-only presets. Expose visible switch help as its accessibility description.
- Keep primary settings visible. Collapse optional groups by default. Destination cards use right chevrons and
  optional accent Enabled or neutral Disabled badges. Expanders point down when closed and up when open.
- Allow 40px minimum content plus 16px insets (72px standard card). Match destination heights. Grow rows for
  wrapping and stacking. Action and toggle cards respond across their surface. Expanders respond only across the
  header including padding. Preserve nested control actions, cursors and disabled states.
- Show suggestions, matches and validation in Add rule. Keep saved rules in their table.

### Numeric inputs

- Put labels and units left, controls right. Stack labels above controls when narrow. Use sliders with minus/plus
  icons and editable values for percentages and exploratory ranges, steppers for integers and numeric fields for
  decimals. Match button and field heights, neutral fills and outlines. Reflect disabled values.
- Expose steppers as spin buttons. Up, Down and accessibility actions use the same increments as the buttons.
  Keep incomplete drafts intact when stepping with the keyboard.
- Enforce bounds on typing and paste, including the 100% ceiling. Allow incomplete numeric, time and color values
  and below-minimum prefixes until Enter or blur. Reject invalid characters while preserving Unicode and supported
  executable wildcards. Group endpoints and validate relationships beside the pair.

### Tabs, dropdowns, and icons

- Mark invalid tabs and compact options with a red error icon and explain inline.
- Use dropdowns for bounded choices, icons for repeated actions and text for primary commands.

## Visual language

### Control states and navigation

- Use shared tokens, 6px button corners, 14px labels and stable 1px outlines. Standard actions and utility icons
  are 32px tall. Use 12px horizontal text padding. Preserve dense overrides, native input and disabled states.
- Primary buttons use accent fill. Secondary and tertiary actions use neutral outlines with accent and neutral text
  respectively. Show hover on quiet utilities, danger on destructive actions, and accent outlines and tint on
  persistent choices. Contrast knobs and checks against fills.
- Underline active workspace tabs. Match circled counts to labels. Tint selected pages. Keep navigation edges
  square with thin dividers. Use 10px surfaces with 1px neutral outlines at 75% opacity. Frame horizontally
  scrolling tables outside their borderless tiled interiors.
- Size shadow-free segmented controls to centered 14px semibold labels at 32px height. Tint selected backgrounds
  only. Allow multiple weekdays. Keep live power dots beside labels in both layouts independently of the editing
  source.
- Confirmed absence of a battery disables On Battery and selects Plugged In without losing saved settings. Unknown
  status keeps both choices.

### Surfaces and accent colors

- Use neutral CPUI surfaces, borders and hover fills, subtler internal dividers and pure-black AMOLED workspaces.
  Accent actions, navigation, focus and selection. Tint selected rows lightly. Use a neutral Save card with a
  primary button.
- Resolve accents through the theme. Use darker Windows shades in Light and lighter shades in Dark/AMOLED. Default custom colors to Adjust for contrast. Disabling it preserves the resting hex. Reserve a row for adjusted hex or low-contrast warnings. Maintain legibility on hover and press. See [Microsoft Windows theming](https://learn.microsoft.com/en-us/windows/apps/develop/ui/theming).
- Wrap 32px square swatches. Keep fills visible, outline on hover, check selections with contrasting marks and
  expose hex names. Offer Edit (F2) and Remove (Delete) on saved swatches.
- The plus tile opens a dialog with synchronized saturation/brightness, hue, Hex preview and bounded RGB inputs.
  Reserve a validation row, keep actions visible while scrolling and stage on confirmation.

### Contrast and typography

- [Microsoft contrast themes](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/high-contrast-themes) override saved colors temporarily. Use Windows window and selection pairs, distinct focus outlines and an unchecked track distinguishable from the white thumb.
- Pair status and toast icons with success for applied states, warning for caution and danger for failures or
  destruction. Use small labels, body rows and muted help. Avoid oversized text, purple/blue gradients, blobs and
  glow.

## Icons

- CPUI uses stock icons for navigation, controls, and status indicators. Page icons are mapped in
  `src/ui/icons.rs`.
- About uses outlined buttons with bundled GitHub and Discord bitmap marks.
- Keep action icons at existing sizes, usually 12-18 px depending on row density.

Use the shared accent foreground for primary button text, checkbox marks, and switch thumbs. Inactive navigation
icons and resting control borders use neutral tones. Keep card outlines stable during hover and press. Background
shading supplies feedback.

## Motion and scrolling

- Language and Appearance controls On / Off / Follow system. Share transitions for small controls, chevrons, hover
  and selection. Motion off makes changes immediate.
- Use [Windows fast timing](https://learn.microsoft.com/en-us/windows/apps/design/motion/timing-and-easing) (roughly 167 ms) for expanders (body and chevron together), centered dialog fade/rise, Search backdrop, Save card entrance and pointer-anchored Process List menu. Disable body controls at collapse start. Keep headers independent.
- Return focus when dialog fade-out starts. Keep Search motion short and title bar clear. Dismiss Search and
  context menus immediately, releasing workspace input.
- Slide toasts above Save. After Save or Discard disable actions immediately, fade downward for 125 ms, then return
  toasts to their inset. Hide the card immediately for Search or modals. Keep dialog footer actions clear of toasts.
- Keep layout changes immediate. Measure before animating large surfaces. Group expander repaints. Use CPUI scroll
  offsets. Virtualize Process List and Log independently of animation. Avoid idle redraws and preserve tray
  automation.

## Process List

Open priority menus on hover or keyboard activation. Keep all three levels inside the window.

### Rows and refresh

- Refresh visible Dashboard rows about once per second. Share deadlines across visits. Show running count in the
  search placeholder and Process List Settings at row end.
- Toast completed actions and values in the list and details. Offer Copy executable path in menus and details
  headers for text paths, preserving exact spelling.

### Grouping and columns

- Reserve chevron, icon, name, PID/count and policy positions. Indent members. Load visible icons in batches after
  rows. Initially fit resizable columns to content. Double-click dividers to refit. Fill remaining width with the
  last column. Preserve layout tests.
- Keep User last. Show token account, `Windows kernel` for pseudo-processes or `Unavailable ? S#` with explanation
  on token denial.
- Pair icons and labels. Active uses blue, Efficiency Mode green, Suspended amber, Access Denied red, System
  Protected normal foreground and Unavailable muted neutral. Preserve hover/selection legibility. Use system
  foreground in contrast themes.

### Access and available actions

- Show critical processes read-only as Protected system process. Omit them from pickers. Fail closed on unknown
  criticality. For other inaccessible rows show Administrator required before elevation and Access denied
  afterward. Elevation preserves [process safeguards](runtime-contracts.md#restoration-and-process-safety).
- Offer Suspend/Resume in menus and details for all captured group members. Disable unsafe suspension
  independently. Label unavailable picker candidates `Unavailable` and disable them.
- Stacked parents offer only Stop process tree, covering every member and descendant. Expanded members offer both
  stop actions. Ungrouped rows offer Stop process and add tree termination only with a current child.
- Trim memory targets eligible stack members or the selected individual.

### Keyboard and context menus

- One Tab stop covers rows. Up/Down navigate, Enter opens details, Space toggles groups. Double-click toggles
  groups or opens individual details. For offscreen focus, the first menu, Enter, Space or Delete command scrolls
  into view. Repeat to act.
- Shift+F10 or Menu opens at the row and focuses the first enabled action. Right-click leaves focus unset. Tab,
  Shift+Tab and Up/Down traverse actions. Enter activates. Escape restores table focus.
- Fit localized panels inside the window. Use CPUI icons, trailing submenu chevrons, amber Suspend and reserved
  leading checks for current Efficiency or Priority choices. Reselecting removes the manual override and restores
  its still-owned baseline.

### Confirmation and status

- Delete confirms termination of the selection without descendants. Require explicit tree action. Match
  confirmation title and button to the command, identify children for tree actions and warn about unsaved work.
  Escape or Cancel dismisses.
- Efficiency mode requires both EcoQoS and `IDLE_PRIORITY_CLASS`.
- Process List Settings shows standard columns by default and hides Access denied and Unavailable processes.
  Choose optional columns under Priority Control. Apply immediately and persist portably.

### Rule details and resource columns

Context menus expose policies and Process Rule Details. Show executable and editing profile above Priority, CPU,
Power plans and Actions. Load plans on first tab visit. Disable profile selection for live Actions. Keep Close
outside scrolling. Stage rule edits for workspace Save.

| Column | Display and sorting |
| --- | --- |
| Working Set / Private Commit | Resident MiB or physical RAM percentage / private MiB. Sort by bytes. |
| CPU Time | Cumulative user and kernel time in hours, minutes and seconds. Sort at full precision. |
| GPU Usage | Busiest engine percentage. Sort unrounded. |
| Dedicated / Shared GPU Memory | Independent visibility. Collect both when either is visible. Show MiB and sort by bytes. |
| Priority Control | Show current Windows values. Sort by level or disabled/enabled. Show Mixed for differing readings and a dash for missing readings. |

Keep missing values distinct from zero. Total CPU and memory only for fully sampled groups. Sample GPU on visible
enabled columns during refresh. Show dashes for unavailable and grouped GPU values because allocations can overlap.
Display measured zero as `0 MiB`.

## Settings pages

Use [Settings and feature editors](design-settings.md) or [find a page](features.md).

## Localization

Use `t!()` and locale files except for proper names, neutral symbols and intentional abbreviations such as `FG` and
`BG`.

## Safety UX

Require explicit intent for destructive, risky or system-wide actions. Default broad controls off. Explain changes
in status and Action Log. Surface auto-exclusions in rule or exclusion editors.

## What not to add

Keep feature landing pages, shared tables, framework, icons and bundled artwork. Avoid marketing layouts,
decorative graphics, oversized cards and unrelated page moves.

## Panels, rules, and dialogs

### Dialog layout

- Center shared CPUI frames. Fix title and full-width footer around a scrollable body. Right-align outlined
  Cancel/Close before primary or danger actions. Keep static confirmations compact.
- Match Log Settings and Process List Settings spacing, right-aligned selects and responsive checkbox grids. Put
  Select All and Deselect All on group headings.

### Rule creation and app selection

- Use Add rule throughout creation, Edit rule for full editing and field-specific titles such as Edit arguments.
  Use `src/ui/rule_picker.rs` except for schedule/load inputs.
- Default to Executable path with drive/network paths and Browse local executable. Executable name matches entire
  filenames case-insensitively across directories and future instances. Explain `*` (zero or more characters) and
  `?` (one). Match tab layouts.
- Load one scrolling list of icons, names and paths. Filter Suggested apps by partial input. While typing, Up/Down
  navigate eligible suggestions and Enter fills the exact path or filename. Format typed input only.
- Switch to Matching apps for wildcards, extensions or known executables. Group by verified path. Expanding PIDs
  preserves input. Allow valid rules without running matches. Apply feature-specific eligibility and duplicate
  checks before staging.
- Keep Cancel and primary action below the list. Continue opens details. Add rule stages creation. Save stages
  edits.

### Dropdowns and presets

- Select scrolls to the marked option on open. Use accent markers, gentle hover tint and base text. Preserve
  keyboard and outside dismissal.
- Remove rules, exclusions and custom presets directly from drafts. Save commits and Discard restores without
  another confirmation.
- Use sortable tables with Search presets left, Add preset right, grouped row actions and shared preview/edit
  dialogs. Identify built-ins and custom entries. List built-ins and saved names only. Show unmatched Custom
  outside options. Stage selections for Save or Apply review.
- Keep help local and brief. Open Status before Presets when both exist. Show lone panels directly.

### Rule tables and confirmation

- Use shared fixed-height rows. Order Enable, optional Notify, runtime/availability Status, target, settings and
  fixed square action slots. Reveal truncated paths. Pair literal names or patterns with Any path.
- Keep toggles inline. Click values to edit text, numbers or related choices. Done stages changes. Cancel, Escape
  or dismissal discards them. Use full editors for targets, interdependent fields and topology.
- Follow Resource Thresholds for grouped dialogs. Keep target/name above tabs, preserve drafts and mark invalid
  tabs. Use Preview matches when available. Single groups use one pane, target-only rules the picker. Cancel
  discards. Add rule or OK stages complete input for Save.
- Center exit confirmation over dimmed content. Offer Cancel and Exit, replacing Exit with Save and exit and Exit
  without saving for pending drafts. During cleanup keep the dialog open, show a neutral Exiting spinner on the
  chosen action and disable alternatives.

### CPU triggers and restraint controls

- Group readings, thresholds, Busy app threshold, interval and candidate limit. Combined sources may expose
  separate system and foreground sliders. Explain foreground as whole-system capacity. App recovery groups
  threshold, hold and duration for restraint and independent limits.
- Group restraint action, I/O (Unchanged by default, Low or Very Low) and Energy-efficient scheduling before
  timing, idle and independent focus, child and priority protections. Placement only hides priority adjuncts and
  delegates allocation to Limit Background Processors.
- Give limits and zones descriptive toggle headers. Separate live and preset disclosure. Keep the 1 to 99%
  foreground share, throughput warning, verified status and counts. Background capacity and method remain editable
  during zoning.
- Show Only during CPU Pressure Restraint and its prerequisite before method. Reduce affinity (Hard) replaces fixed
  selection with removal count. Both hard methods group Preserve custom affinity and Restore affinity before
  restart with Resource Thresholds scope.

## Standard layout

- Use 16px card padding and 12px gaps. Set Segoe UI body text at 14px, secondary labels at 13px, and page titles at
  18px. Use semibold headings.
- Preserve advanced shaping, system font fallback, and DPI-aware software rendering.
- Keep virtual process and log tables borderless with tiled backgrounds and stable row heights.

## Dashboard

Place live status and recent activity below the charts. Give Action Log its full editor width.

### Chart layout and navigation

- Start on Dashboard. Place equal-height CPU, RAM, Disk I/O and Network I/O cards above status and Process List.
  Give the independently scrolling table remaining height.
- Align metric labels and readings with smaller units. Wide layouts place taller plots beside values with
  right-aligned scales. Narrow layouts stack plots and hide scales. Show 60 seconds without axes, upper/lower
  guides and primary fill.
- Hover the nearest observation before checking channel availability. Show a dashed crosshair, markers and
  viewport-contained tooltip with timestamp and named values.
- Tab follows reading order. Left/Right start at newest and skip gaps. Pin the observation in the fixed-height
  header until Escape or expiry.
- Round disk/network scales up to the peak combined byte rate. Plot CPU frequency relative to reference and display
  GHz separately. Show physical RAM used/total, with used, available and commit/limit in tooltips.

### Chart rendering and status cards

- Position by fractional elapsed seconds. Break curves on missing samples or gaps over 1.5 seconds. Keep zeros and
  isolated points.
- Use solid accent with circles and dashed secondary with squares across plots and readouts. Vary lightness and
  substitute contrasting neutrals when needed. Contrast themes use system foreground without fill.
- Allocate Charging Status, Current Power Plan and Recent Activity widths 1:1:2. Wrap activity first, then stack
  for narrow layouts or enlarged text. Show Charging when active, otherwise known Plugged In or On Battery, the
  active Windows plan and latest action with View Log.

### Action Log

- Separate Result from Level. Use INFO for Applied, Restored and confirmed graphics restrictions, WARN for other
  skips and ERROR for Failed. Both skip levels show Skipped across locales, filters, capture and CSV.
- Page Up/Down and Home/End navigate rows. Search left by name or exact PID. Put actions and Log Settings right,
  marking active filters. Combine search and immediate Level/Feature filters before grouping. Reset to first row.
- Adaptive Engine View Log clears search, selects that feature and all recorded levels, preserves sort and Capture
  Mode and starts at row one. Dashboard opens all features.
- Virtualize long Affected processes lists and keep Close visible while scrolling.
- Group filters under Filters. Recording applies saved Capture Mode to future entries. Export CSV includes the
  whole snapshot. Confirm Clear Log before removing entries and summaries. Keep shortcuts in navigation and Search.

### Dashboard sampling

Sample charts and processes independently only on visible Dashboard. Automation continues separately. Age history
while overdue and show Collecting. After gaps over 1.5 seconds reset CPU, disk and network baselines and wait for a
fresh interval.

## Verification

Check the interactive Windows build in both locales, with Light, Dark, and AMOLED themes, at minimum and desktop
window sizes. Exercise empty and populated rules, collapsed and expanded groups, live and editable or read-only
presets, workspace navigation, feature status, and search. Check that header controls and expansion each retain
their own hit target. Preserve navigation and collapse state independently in live and preset views.

Follow the [PStack verification workflow](development.md#pstack-verification) for changed workflows. Review the
captures and check the relevant Windows interactions at the supported window sizes and display scaling. Check
keyboard access, readable focus and contrast, and accessible names where a change affects shared controls. Do not
infer features, telemetry, or performance guarantees from reference images.
