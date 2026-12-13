# Winderust Design Spec

This is the canonical app design guide for UI changes, new pages, and shared
controls. The default CPUI workspace uses a custom title bar. The read-only
preview uses its native Windows title bar.
In CPUI, wide windows use underlined workspace tabs. Compact windows use Select
controls for workspace, page, editor view, and power source as space requires.
CPUI Dashboard puts live status and recent activity under the charts. Feature
editors place live feedback with the relevant control or rule. Action Log records history.
Action Log uses its full editor width, with Log Settings and log actions in
the toolbar above the table.
CPUI Search anchors results below its centered title-bar field. Process List
priority menus open on hover or keyboard activation and keep all three levels
inside the window.
Use [Architecture](architecture.md) for ownership and navigation,
[Runtime contracts](runtime-contracts.md) for behavior, and
[Project scope](project-scope.md) for product boundaries.

The audience is Windows power users and gamers configuring application performance
and efficiency on desktops and laptops, in standard or administrator sessions.
Use calm, direct language that states scope, consequence, and actual applied state.
Use binary units for measured RAM, GPU memory, and CPU cache capacity:
B, KiB, MiB, GiB, and TiB, with each step equal to 1,024 of the preceding unit.
Use decimal units for storage, configured thresholds, and byte rates:
B, KB, MB, GB, and TB, with each step equal to 1,000 of the preceding unit.
Use byte rates such as KB/s and MB/s for both disk and network throughput;
network threshold selectors also offer only byte units.
Present CPU Sets (Soft) as recommended and Processor Affinity (Hard) as strict.
Preserve keyboard reachability, focus, contrast, semantic labels, icon tooltips,
and reduced-motion behavior. Use CPUI's `.tooltip(...)` for icon actions,
clipped data, and information the control cannot show directly. Skip tooltips
that repeat visible labels. Match
dropdown menus with an opaque themed fill, text and border, 6px control corners,
8px padding, and 13px secondary text. Chart tooltips use the same surface while
retaining their inset layout and timestamp/series text hierarchy.

## Product Feel

Winderust is an operational Windows power and process-control utility. The UI should feel calm, scannable, and repeat-use friendly, with the light dashboard reference supplied on 2026-10-30 guiding all pages and navigation. Do not turn it into a marketing page, hero layout, or decorative dashboard.

Prefer visible state, compact controls, and predictable rows. Use neutral chrome, lightly outlined panels, and restrained accent color for interactive states. Preserve dense operational tables.

- Keep the workflow predictable. Dashboard shows current conditions and running
  processes, feature pages show live state and edit rules, and Action Log records
  outcomes.
- Make settings easy to discover through navigation and search. Put common actions
  first and reveal advanced options where users need them.
- Distinguish a switch's configured state, an unsaved edit, and the last verified
  result from Windows. Direct commands apply when invoked. Configuration edits
  use the Save / Discard card floating at the bottom center of the window. Style
  it like a toast with persistent actions. Save commits the draft. Discard clears
  pending edits.
- Show action results and recoverable warnings in a bottom-center toast once per
  event. Stack temporary toasts above Save / Discard while the card is visible.
  Cap the toast width so enlarged text wraps. Let users dismiss it early and
  close it automatically after five seconds. Hover or keyboard focus pauses the
  countdown. Keep field validation beside its inputs and explain consequences
  in their confirmation dialogs.
- Make core tasks keyboard-operable with visible focus and predictable focus return.
  Give controls meaningful Windows UI Automation names and states. Use at least
  4.5:1 contrast for normal text across supported themes and accent choices. Use
  labels alongside color for status and selection. Follow the
  [Windows accessibility checklist](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/accessibility-checklist).

## App Shell

- Use a compact themed title bar with the app icon/name, a centered Search field using the shared text input style, and Minimize, Maximize/Restore, and Close controls. Respect the Windows colors in contrast themes. The workspace row and work area follow the custom title bar.
- The caption supports drag and double-click maximize/restore. Restored windows expose edge and corner resize targets. Both custom and native close requests use the existing tray, unsaved-change, and shutdown handling.
- CPUI aligns 40 px square caption-button targets to the outer edge of the compact title bar. The Maximize/Restore target exposes Windows Snap Layouts on hover. Close fills its target with red on hover and a deeper red when pressed. Windows contrast themes use the contrast palette for caption feedback and keyboard focus.
- A detected release adds an Update available badge with a download icon immediately to the left of Minimize. The badge opens About. Search stays centered wherever it fits and yields space to the badge in compact windows.
- Put text-only workspace tabs in one row under the title bar. Selecting a workspace opens its landing page. Highlight the active workspace on its landing page and on each of its child pages.
- The CPUI workspace row sits directly below the title bar and matches its height. Center the tabs and compact workspace selector vertically within that row.
- Workspaces with child pages show a left page list beside the editor, starting with the landing page. Highlight the current page in the list. Standalone workspaces use the full width of the content canvas.
- When Show enabled feature counts is on in Language and Appearance, show a circled count beside Watchdog, Power Plan Control, Priority Control, and CPU Control when they contain enabled features. Use the same count in the compact workspace selector. Mark enabled features with an accent dot in the left page list. Use the system foreground for the dot in Windows contrast themes.
- Tab moves through the workspace row and page list. Enter or Space opens the focused destination. Use a visible focus outline distinct from the selection tint.
- Search uses one editable field in the title bar. Clicking the field, typing into it, or invoking a Search shortcut opens a panel aligned with the field above a dimmed workspace. Use the shared Select for the category filter and the shared button for Esc. Keep the panel shadow-free for partial repaints. An empty search in All shows just the filter row. Typing or choosing a category shows results with feature names and parent sections. Vertically center icons, labels, and chevrons in each result row and tint the Enter target.
- Enter opens the selected result. Up/Down move the selection and scroll it into view. New queries and filters select the first result. Escape, the Esc button, or clicking the dimmed workspace dismisses Search. In CPUI, clicking the title bar outside the Search field also dismisses it. Search defaults to Ctrl+K within the app window, respecting keys captured by text inputs and menus.
- Center the shared header and content canvas in the available editor area, with
  shared padding and a 1440px width cap. Use one 48px header
  row for the page title on the left and any feature tabs and power-source
  selector on the right. Use a Select for feature tabs below 720px of editor
  width, and for the power-source selector when both groups share that space.
  Start editor content directly below the header on every page.
- CPUI page titles use 18px semibold in the shared header. Section headings use
  the semibold body size across editors and dialog contents.
- Navigation labels and page sections live in `src/application/navigation.rs`.
  Page rendering dispatch stays in `src/ui/workspace.rs`.

## Layout Rules

- Use rows and columns with explicit sizing and constrained widths for flexible children.
- Rows and table headers should have stable heights across state changes.
- Keep table headers and the table frame visible when filters return no results.
  Place the empty-state message inside the table body below the header.
- Rules tables fill the same canvas width as settings cards. Use fixed or computed minimum widths for dense tables and policy columns, with horizontal scrolling when the editor has too little room. Do not let dynamic labels resize the process list.
- CPUI rule tables fill the space below their controls. Long lists scroll under
  a fixed header. At short window heights, the page can scroll to a table that
  shows at least one full rule row.
- Show the executable icon for visible exact-path rules as it becomes available.
  Name selectors and unavailable icons use the standard application glyph.
- Place Search rules on the left and Add rule on the right in one toolbar above
  each rule table. Keep the toolbar and table headers visible when empty.
  Disable and clear search when no rules exist, and keep Add rule enabled.
  Show No rules yet or No matching rules in the table body as appropriate.
  Match rule names and executable targets case-insensitively. Start in the
  configured order and let users sort by data columns. Column sorting changes
  display order only. Keep sorted rows in position when a quick edit changes a value
  so keyboard focus stays on the same rule. Click a column header again or
  change which rules match the search to refresh the order. Use the explicit
  move actions to change evaluation order.
- Use the Rules or Exclusions tab label as the heading for a dedicated list.
  Give inline rule lists a Rules heading. Attach behavior help to its setting
  or editor field so the list leads directly into its toolbar and table.
- CPUI Process List, Action Log, rule tables, and Interrupt Timing reports share
  horizontal overflow scrolling. With the table focused, Left and Right reveal
  columns and Up and Down move between rows. Focused controls and open menus
  handle their own keys.
- Keep the last rule reachable at the minimum window size,
  including when both scrollbars are needed. Float the Save card at the bottom
  center with standard-height actions and room for the horizontal scrollbar.
  Move the buttons beneath the title when text size requires more room. The card
  and toasts leave the page height, scroll range, and
  scroll position unchanged. Process List hides the card when its context menu
  or dialog opens and keeps the draft.
- Constrain long process names, labels, and status values so they do not resize adjacent columns.
- Group related settings in one card with shared internal dividers between complete rows. The main toggle card uses its own title. Use Settings for basic behavior and task-specific headings for distinct controls. Keep a heading visually attached to its own group. A tab may serve as the heading for its rule editor. Independent collapsible groups use their own headers. Keep each label, description, and control together.
- Avoid nested cards. Cards are for repeated rows, setting groups, status blocks, popovers, and tool surfaces.
- Centered dialogs, Search, and picker popups are modal: shield background hover,
  pointer/touch actions, scrolling, typing, focus operations, and existing background
  overlays. Outside presses may dismiss a popup but must never activate the content
  behind it. Keep window chrome usable and preserve background scroll/input state.
- Escape discards By Time and By CPU Load rule drafts, including while a text
  field has focus. If a picker is open, Escape closes the picker first.
- Use shared 10px surface and 6px control corner radii consistently. Do not introduce large rounded marketing panels.
- Use the shared scroll settings for both axes. CPUI tables own their
  scrollbars and reserve their gutters. Keep gutters for page and tab scrolling
  even when the thumb is hidden so content stays in place. Use a transparent
  track and a slim rounded neutral thumb with stronger hover and drag contrast.
- Floating menus and hover popups use balanced surface padding. Reserve scrollbar
  space only when popup content overflows, and group each floating surface's repaint
  region so hover changes redraw its background, outline, and contents together.

## Components

- Reuse the shared settings rows, cards, and numeric controls. Use CPUI
  buttons, checkboxes, Select controls, text inputs, and sliders for their
  natural control types.
- Main feature switches use toggle cards labeled with the feature name. Use action labels for settings such as Detect TCP activity. Checkboxes are for rule activation and multi-selection.
- Keep primary settings visible and put related controls in one card. Use
  disclosure for optional detail and settings subordinate to a visible toggle.
  Destination cards share a height and use a right chevron to open a page.
  When Show feature status on cards is on, use an accent badge for Enabled and a neutral badge for Disabled.
  Expandable groups use a down chevron when closed and an up chevron when open.
  Settings rows and collapsed group headers use a 40px minimum content height.
  With 16px insets, standard one-row cards and destination cards are 72px tall.
  Rows grow when localized text wraps or controls need to stack.
- Put app suggestions, rule matches, and validation feedback in the shared
  Add rule dialog. Keep saved rules in their own table surface.
- Action and toggle cards use their full surface, including padding and blank space, as the hit target. Expandable cards toggle only from the full header, including its padding; expanded content never toggles the group. Keep one 16px inset for headers and bodies. Nested controls retain their own actions, cursor, and input handling, and disabled controls stay inactive.
- Collapse expandable cards by default. Keep configuration editable when its main switch is off; read-only presets and invalid operations remain disabled.
- Sliders always reflect their input values, including when disabled. Put units in labels and use plus/minus icons.
- Use the shared numeric setting row. Keep the label and unit on the left and
  the controls on the right. Stack the label above the right-aligned controls
  when the card is narrow.
- Use a slider with minus, plus, and an editable value for percentage settings
  and other ranges users may want to explore. Use a compact stepper for precise
  integers and a numeric input for decimal entries.
  Match the height, neutral fill, and outline of the step buttons and value field.
- Enforce each numeric field's minimum and maximum for typed and pasted values.
  Allow a below-minimum prefix while typing a longer valid number, then enforce
  the minimum on Enter or when focus leaves the field. Keep editable percentages
  at or below 100% and validate relationships between fields separately.
- Reject edits that contain characters outside the field's format. Allow
  incomplete numeric, time, and color values while users type. Preserve
  Unicode and supported wildcards in executable names.
- Group the two endpoints of an editable range and show validation beside the pair.
- Mark tabs that contain invalid fields with a red error icon. Use the same
  marker in compact view selectors and explain the problem beside the field.
- Use dropdowns for bounded option sets.
- Use icon buttons for compact repeated actions; text buttons are fine for clear primary commands such as save/import/export.

## Visual Language

- Reuse shared theme tokens and control styles. Buttons share 6px corners, 14px labels, and stable 1px outlines. Standard text actions and utility icons are 32px high; text actions use 12px horizontal padding through the shared action helper. Primary actions use a solid accent fill; secondary actions use a neutral outline with accent text; tertiary actions use a neutral outline and text. Quiet utilities show hover feedback; destructive actions use danger colors; persistent choices use accent outlines and tint. Preserve explicit dense-row and navigation geometry, native input, disabled states, and theme/accent support. Keep action feedback distinct from persistent selection.
- Use an accent underline for the active workspace and a soft accent fill for the current page in the side navigation. Workspace counts use circled digits and follow the tab label color. Segmented page and dialog tabs and the power-source selector use a 32px height, widths that fit their centered 14px semibold labels, and an accent-tinted selected surface. Segmented labels retain normal theme text colors. Keep the shared controls shadow-free. Weekday selectors retain multiple selection. Place the live-source dot next to the label inside the corresponding Plugged In or On Battery segment or compact Select option. The live source and selected editing profile remain independent.
  When Windows confirms there is no system battery, disable On Battery in both
  controls and select Plugged In for editing. Preserve any saved battery settings
  and keep both choices available when the battery status is unknown.
- Choose toggle knobs and checkmarks for contrast against the accent color.

- The workspace row and page list use edge-aligned chrome with square outer corners and thin dividers. Cards, rules tables, dense table frames, settings groups, and settings dialogs share the surface outline (1px neutral at 75% opacity) and 10px radius. Keep dense table frames outside horizontal scrolling and preserve their borderless tiled interior for partial repaint efficiency.
- Base surfaces, resting borders, and ordinary hover fills use CPUI's neutral palette. Keep internal settings dividers subtler than outer card borders. AMOLED uses a pure-black workspace. Accent color marks primary actions, active navigation, selection, and the keyboard focus outline. Tables use a soft accent selection fill. The Save notice uses the primary button on a neutral surface, and toast icons convey success, warnings, and errors.
- Resolve the Windows or custom accent through the workspace theme. Start from the darker Windows accent shade in Light or the lighter shade in Dark and AMOLED. Adjust for contrast is on by default for custom accents. Turning it off uses the selected hex as the resting accent. Keep text on accent fills readable across resting, hover, and pressed states, and keep a visible keyboard focus outline. [Microsoft Windows theming](https://learn.microsoft.com/en-us/windows/apps/develop/ui/theming)
- Reserve one inline row below the custom swatches for contrast feedback. Show the resulting hex when contrast adjustment changes the accent and flag low contrast when the exact color is in use.
- Use wrapping 32 × 32 accent swatches at standard text size. Keep the color fill visible on hover and press, with an outline for hover, a contrasting check for selection, and the color hex as the accessible name. Use a matching plus tile to open the custom color dialog. Keep hex validation inside that dialog and stage changes on confirmation.
- Keep Edit and Remove in the saved swatch context menu. On a focused swatch, F2 edits the color and Delete removes it from the saved list.
- Show the saturation and brightness area and hue control directly in the custom color dialog. Keep Hex, its leading color preview, and the three bounded RGB fields in sync with the picker. Reserve one validation row and keep the dialog actions visible when the body scrolls.
- Windows contrast themes take priority over the saved theme and accent. Use the Windows window and selection color pairs, restore the saved appearance when contrast is turned off, and retain a separate keyboard focus outline. Keep the unchecked switch track visibly distinct from its white thumb. Use readable text and explicit icons to convey status. [Microsoft contrast themes](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/high-contrast-themes)
- Do not add purple/blue gradients, decorative blobs, glow backgrounds, or one-note palettes.
- Status colors should stay semantic: success for active/applied, warning for caution, danger for destructive or failed actions.
- Text hierarchy is compact: small labels, body rows, muted helper text. Avoid hero-scale text inside panels.

## Icons

- CPUI uses stock icons for navigation, controls, and status indicators. Page
  icons are mapped in `src/ui/icons.rs`.
- About uses outlined buttons with bundled GitHub and Discord bitmap marks.
- Keep action icons at existing sizes, usually 12-18 px depending on row density.

Use the shared accent foreground for primary button text, checkbox marks, and
switch thumbs. Inactive navigation icons and resting control borders use neutral
tones. Keep card outlines stable during hover and press. Background shading
supplies feedback.

## Motion and scrolling

- On / Off / Follow system is owned by Language and Appearance. Use shared
  transitions for small controls, chevrons, hover, and selection.
- Animate expandable card bodies and chevrons together over approximately 167 ms.
  Keep the header controls independent and disable body controls as collapse begins.
  Expand and collapse immediately with motion off.
- Use CPUI's centered dialog fade and short rise at approximately 167 ms,
  matching [Windows fast timing](https://learn.microsoft.com/en-us/windows/apps/design/motion/timing-and-easing).
  Keep a closing dialog visible through its fade and return focus immediately.
  With motion off, show and hide the dialog immediately.
- Fade the Search backdrop in and out using the dialog timing. Keep the title
  bar clear and allow workspace interaction as soon as Search closes.
- Use the same fast timing for the entrance of the floating Save / Discard card,
  function search, and the Process List context menu. Keep Search movement short
  and the menu anchored to the pointer. Slide existing toasts up as a floating
  card enters below them. After Save or Discard, disable both actions immediately
  and fade the card downward over 125 ms.
  After the card clears, slide any visible toasts down to the bottom-center inset.
  Dismiss the card immediately with motion off or when a modal or Search opens.
  Dismiss search and the context menu immediately.
- Keep page, panel, and content-layout changes immediate for the software renderer; do not add large-surface motion without measuring it.
- Use CPUI scroll offsets for horizontal keyboard scrolling in shared tables.
  Keep Process List and Log virtualized and independent of animation
  subscriptions.
- Shared expandable cards group their repaint regions. Preserve this when changing card composition.
- Idle controls must not schedule continuous redraws. Hidden-to-tray mode retains the existing runtime sampling and power-management policy.

## Process List

- Dashboard's Process List uses a dense table. Refresh automatically about once
  per second while Dashboard is visible. In CPUI, show the running-process count
  in the search placeholder and place the labeled Process List Settings button
  at the end of the row.
- Show Process List action results in a bottom-center toast. Name the completed
  action and its value when applicable. Use the same toast in Process Rule Details.
- Page visits and periodic ticks share the same refresh deadline; quick returns
  reuse the current rows. Load the power-plan catalog when the Power plans tab
  first opens in Process Rule Details.
- Copy executable path is available in the context menu and details header when
  the selected path can be represented as text. Copy the path exactly as observed.
- Keep process icon, grouped process row, PID/count, and policy columns visible and stable.
  Populate rows first, then load executable icons for visible rows in batches.
- Reserve the chevron space for every process row so top-level icons and names
  align. Indent expanded group members.
- A grouped CPU or memory total is available only when every displayed member has that measurement.
- Keep the User column at the right edge. Show the exact process token account when available. When Windows denies token access, show `Unavailable · S#` with an explanatory tooltip; identify kernel pseudo-processes as `Windows kernel`.
- Match Process List status labels and icons. Use blue for Active, green for Efficiency Mode, amber for Suspended, red for Access Denied, normal foreground for System Protected, and a quieter neutral for Unavailable. Keep them readable on hovered and selected rows. In Windows contrast themes, use the system foreground for every status.
- Keep Windows-critical processes visible as read-only `Protected system process` rows in Process List, omit them from every Add process picker, and fail closed when criticality cannot be verified.
- For other inaccessible rows, show `Administrator required` before elevation and `Access denied` when Winderust is already elevated.
- When elevated, use normal Windows process permissions for discovery and automation while enforcing the saved Process Guard, identity checks and Windows critical/protected-process checks.
- Show Suspend/Resume in the Process List context menu and process details. Use the disabled style when the selected process cannot be safely suspended. Grouped rows apply the action to every captured process in the group. Keep unavailable App Suspension picker candidates visible, disabled, and explicitly labeled `Unavailable`. App Suspension safety must not disable unrelated process controls.
- Stacked Process List parent rows expose only `Stop process tree`, covering every process in the stack and the union of their descendants; their expanded sub-items expose both stop actions. Non-stacked rows always expose `Stop process` and expose `Stop process tree` only while the selected process has a child in the current process snapshot.
- Offer Trim memory in Process List's context menu. A stacked app row targets
  the eligible processes in that stack. An expanded member targets one process.
- The rows share one Tab stop. Up and Down move through rows, Enter opens details, and Space expands or collapses the focused group.
- Double-click a grouped row to expand or collapse it. In CPUI, double-clicking
  an individual process opens its details.
- Shift+F10 or the Menu key opens the context menu at the focused row. Tab,
  Shift+Tab, and Up and Down move between its actions, Enter activates the focused
  action, and Escape closes the menu and returns focus to the table.
  Give the first enabled item initial focus when opened by keyboard. Right-click
  starts without a focused menu item.
- Use CPUI icons for context menu commands and place submenu chevrons at the
  trailing edge. Tint Suspend amber. Keep a leading checkmark for the current
  Efficiency or Priority choice and leave that space blank for other choices.
  Selecting a checked choice removes its manual Process List override and
  restores the captured value when the override still applies.
  Size menu panels for their localized labels within the window.
- With the rows focused, Delete opens confirmation for the selected process or stack members without descendants. Tree termination remains an explicit context-menu action. Escape or Cancel dismisses confirmation.
- If the focused row moves offscreen, opening its context menu, Enter, Space, or Delete first scrolls it
  into view. Press the key again to act on the visible row.
- Keep Stop process and Stop process tree consistent from their initiating action through the confirmation title and button. Tree confirmations name child processes, and both warnings retain the unsaved-work consequence.
- Report `Efficiency mode` only when the process has both EcoQoS and `IDLE_PRIORITY_CLASS`, matching Task Manager rather than treating EcoQoS alone as full Efficiency mode.
- Process List Settings groups display options, column visibility, and visible
  statuses. Show all columns by default and hide Access denied and Unavailable
  processes. Display choices apply immediately and persist in portable settings.
  Open process rule details from the row's context menu.
- Process Rule Details shows the executable and editing profile above the
  Priority, CPU, Power plans, and Actions tabs. The Actions tab shows live process
  controls and disables the editing profile. Keep Close outside the scrolling
  body and stage rule edits for the workspace Save action.
- Working Set shows resident RAM in MiB or as a percentage of physical RAM. Private Commit shows privately committed memory in MiB. Sort both columns by bytes and keep missing measurements distinct from zero.
- CPU Time shows cumulative user and kernel time as hours, minutes, and seconds. Groups total current members only when every member has a sample. Sort by the full measurement and make unmeasured values visible.
- GPU Usage samples only while enabled on the visible Process List. Show the busiest GPU engine
  for each process as a percentage and sort by the unrounded value. A dash
  indicates an unavailable reading or a grouped parent row.
- Dedicated GPU Memory and Shared GPU Memory have separate column controls.
  Collect readings on the Process List refresh only while at
  least one is visible. Show MiB and sort by bytes. Show a dash for an
  unavailable reading and `0 MiB` for a measured zero. Show readings on individual
  process rows. Leave grouped totals unavailable because Windows can attribute
  the same GPU allocation to multiple processes.
- Open per-process policy choices from the Process List context menu.
- Columns are resizable and initially fit their content. Double-click a divider to auto-fit; the last visible column fills remaining width. Preserve the layout tests.

## Settings Pages

- Settings and its Winderust Behaviour, Language and Appearance, Keyboard
  Shortcuts, Notifications, and Experimental pages keep help inline in the
  editor beside the Settings page list.
- In Keyboard Shortcuts, choose a binding to open the Assign shortcut dialog.
  Display the captured combination and any conflict in the dialog. Assign stages
  the combination. Cancel or Esc closes the dialog. Clear removes a binding.
  Restore defaults stages Ctrl+K for Search, restores numbered workspace
  shortcuts, and clears System-wide assignments.
  Use the shared Save and Discard controls to commit or discard those changes.
- Open Keyboard Shortcuts on the In App tab, with editable bindings for Search
  and each workspace. Default to number keys starting at 1 in visible top
  navigation order. Keep custom bindings tied to their workspaces. Respect the
  focused text field and open dialogs.
- Group Show Winderust and the master toggle in a Winderust card on the
  System-wide tab. Group feature toggles in cards named for their workspaces.
  Show Winderust restores the existing app window. A Toggle action immediately
  changes the corresponding switch for the active power source where
  applicable, including from another app or while Winderust is hidden.
  Keep the assignment requirements in the dialog’s validation feedback.
- Keep Restore defaults available in both tabs and apply it to all shortcuts.
- Experimental keeps Process Guard settings in an expandable card that starts
  collapsed. Its searchable table shows the guard switch, executable name, and
  a description of what each process does. Each column is sortable, and search
  matches executable names and descriptions.
  Keep the guard switch in each row and Reset to defaults beside the search field.
  Its help explains that disabling a guard allows every applicable feature
  and that existing automatic rules can immediately act on that executable after Save.
  Open Interrupt Timing from Diagnostics to run a capture, review
  results, and export a report in a modal.
- The Settings Files card explains each file action before its picker opens. Export includes
  unsaved settings edits. A valid import replaces the active settings immediately and requires
  a clean settings draft.
- Open feature editors on Setup when they have distinct tasks. Use Custom Rules for per-app
  policies in Priority Control, Efficiency Mode, CPU Limiter, Resource Thresholds, Sleep
  Prevention, Instance Limits, and App Suspension. Memory Trim uses Exclusions. Keep manual
  trim and temporary sleep prevention controls in Setup.
  Keep a feature's last selected tab for the session. Opening a feature page or switching
  tabs starts at the top of the selected content and preserves the settings draft and
  power profile.
- Order the common feature tabs as Setup, Presets, Rules or Exclusions, then Status.
  Render the tabs each feature supports. Keep the power-source selector in the header
  across tabs on profiled pages. Dim and disable it on shared tabs and live diagnostics
  that do not use the editing profile. The shared **At launch** tab on Process Priority, I/O
  Priority, and Memory Priority uses the Custom Rules table for enabled state,
  full executable path, and the three independently selected values. The table
  edits one machine-wide set of rules across both power profiles. The At launch
  shortcut in Process Rule Details opens this table with the full executable path.
  Reserve a Status tab for Adaptive Engine diagnostics.
- Power Plan Control puts the current plan and shared switching settings in Setup, ordered
  switching rules in Automation, and the tuning editors in Advanced. Advanced Power Plan
  Tuning uses Setup and Presets with a shared target plan and Plugged In and On Battery
  profiles. Keep the target and both drafts available across those tabs.
- Adaptive Engine opens on Setup. Group the enable switch and CPU preset in one
  card. First enable stages Balanced when the selected source has factory tuning.
  Show a message if the engine is enabled with no CPU policy configured.
- Setup puts collapsible CPU settings below the preset card. The Exclusions tab
  contains Exclude service hosts and per-app exclusions. In short workspaces the
  enable switch and preset picker scroll with the tuning cards. In taller
  workspaces they stay visible above the cards.
- Open the shared preset library and live status from the Presets and Status page tabs.
  Built-in previews describe each preset's practical effect. Add preset copies
  the selected source's tuning into a separate draft. Focus the name field and
  keep optional tuning under Adjust CPU tuning, including Exclude service hosts.
  Preset selection and enablement stage changes for the selected source through
  the shared Save and Discard flow.
- Priority Control Setup shows the Background, Focus, and Visible Window settings
  in open cards. Name each selector for its process context and setting, such as
  Background process I/O priority level. Use the same switch rows for detection,
  priority preservation, and child protection. Turning a row off does not lock
  its configuration. Runtime precedence and protection rules live in
  [Runtime contracts](runtime-contracts.md).
- Place a Protect child processes switch inside each Priority Control feature's
  Foreground Detection and Visible Window Detection cards. Both switches
  default on and use the selected power profile and the standard Save flow.
- Adaptive Processor Power lives under Power Plan Control. Its Plugged In and On Battery
  editors each have an enable switch, off by default, with a Preset dropdown below it. The
  dropdown stages tuning for the selected source. The Presets tab shows the shared library
  and opens a read-only preview of each preset's base policy and demand values. Use preset
  stages the preview, and closing it preserves existing edits. Add preset opens an
  editable copy of the selected source's tuning. Add and Edit use Base Processor Policy
  and Demand Profiles tabs with a shared name field and fixed footer. List edits and
  tuning use the shared Save and Discard flow.
  Configuration remains editable while the feature is off.
- The Base Processor Policy tab groups Idle settings into Core parking, Processor performance, and Processor boost. These values are the baseline inherited by higher-demand profiles. The Demand Profiles tab shows one boost policy and one boost mode each for Background Pressure and Focus and Launch.
- The source profile selected for Adaptive Processor Power can differ from the live
  power source. Power Plan Control shows the active plan. Report Adaptive Processor
  Power failures in a toast.
- The minimum unparked controls for CPU restraint follow the normal core parking control
  in Base Processor Policy. Use separate rows for Windows processor efficiency classes 0
  and 1. Preset previews name the normal policy at 0% and show the configured percentage
  otherwise.
- Prefer one setting per row when possible.
- Give basic behavior its own section when it forms a distinct group. Keep a
  feature switch with its immediate control when they belong together, as with
  Adaptive Engine's preset. Use collapsible groups for longer and
  advanced settings where they help keep frequent controls in view.
- Multi-setting cards use subtle 1px neutral, theme-aware dividers between complete settings, with even inset spacing. Keep labels, descriptions, and associated controls together. Expanded groups separate their header and body with the same divider; single-setting cards have no extra leading/trailing rules. Use shared widgets helpers and preserve dense table styling.
- Use title-only rows for self-explanatory settings. Add a short description beneath the label only when it explains a dependency, scope, or consequence users need before making a choice. Use readable 13px secondary text and align controls on the right. Let rows and group headers grow when text wraps. Use the shared setting-title layout for live pages and preset dialogs. Preserve icon-action and truncated-data tooltips, localization, units, and dense process/log table geometry.
- Settings that affect Windows behavior should show conservative defaults and explicit enable controls.
- Advanced Power Plan Tuning shows Energy performance preference separately
  for each power source. Plan readback controls availability, and applying
  edits goes through the existing review. Built-in presets preserve the plan
  value. Custom presets can leave the field blank to preserve it.

### CPU Allocation

- Keep live state with the relevant setting or rule row. Adaptive Engine keeps a
  dedicated Status tab for process and demand diagnostics.
  Power-plan actions are recorded only after the controller verifies the Windows plan transition.
- The Power Plan Control landing page shows the active Windows plan in a compact
  selector. Show a summary when automation selects, pauses, waits, restores,
  or reports an error. Choosing a different plan requests a
  switch immediately. Keep showing the verified active plan and disable the
  selector until the switch finishes. Unsaved automation settings remain in the
  draft. If a read fails, report it in a bottom-center toast.
  When Adaptive Processor Power owns the active plan, show Winderust Adaptive
  in the disabled selector next to its settings shortcut. Enable manual selection
  after Windows confirms the plan release. Show restoration status with the live automation state.
- Keep the Power Plan Control landing page in one scroll area. Align the active
  plan card, Switching settings group, and Automation and Advanced destination
  cards to the same width.
- Keep the shared A/C pause, Automatic power plan restoration,
  and Fallback polling interval under Switching settings. Windows events and
  scheduled changes can trigger checks sooner than the fallback interval.
  Restoration defaults off and applies to both power profiles. Restore the plan
  captured before automatic switching began once all switching rules yield.
  Explicit Else and Active plans take precedence. Keep external plan changes.
- By Focus, By Running App, and By Time keep their rule editors without separate
  restoration controls. By Focus and By Running App derive the rule name from
  the app target on creation. Their setup shows the target and power plan selector.
  By Time keeps a compact, stable height across the Schedule and Power plan
  tabs. Schedule groups Repeat on weekday toggles, Start time, and End time in
  a shared settings card. Show Ends the next day for overnight ranges. Power
  plan uses a shared settings card for the selector. By CPU Load puts the
  condition, sustained time, Target plan, and optional Else plan in
  Setup. Its separate Switching stability tab exposes release thresholds and
  minimum hold. Stability applies automatically. Enable stays in the rule table.
  By Activity places its enable switch above both selectors under Power plans. The
  Input detection card holds the input switches and the profile-specific Idle
  timeout. Plan selections remain visible independently of the shared restoration switch.
- Explain rule priority under the Automation heading above the five switching
  modes, which appear in priority order. Show the current switching status in
  the current-plan card, including the reason when switching is paused.
- By Focus and By Running App use the shared app target form. By Focus evaluates
  the app with input focus. Process List edits individual path rules.
- By Focus and By Running App put Preview matches beside Add rule in the rules
  toolbar. Their enable cards explain that the first eligible rule wins in
  the configured order.
- In By Focus, Preview matches checks a full executable path against the
  draft rules as the user enters it. It shows the first eligible rule and its
  selected plan, followed by any other eligible matches in rule order.
- In By Running App, Preview matches lists the processes each rule covers,
  same-name copies outside path rules, and processes with unavailable details.
  The list loads on open and refreshes while visible. The
  winner shows its selected plan using the same rule number and name as its card.
  Lower-priority matching cards show their selected plans. Power Plan Control
  decides the active Windows plan.
- CPU Sets (Soft) and Processor Affinity (Hard) use Setup and Presets page tabs.
- Instance Balancing lives under CPU Control and shares one configuration across
  power sources. Use the shared app target form and rule table with activation, edit,
  and delete actions. Keep configuration editable while disabled. The table shows
  each saved rule's latest live result, with details on hover.
  When several cohorts are waiting, prioritize insufficient core capacity,
  then cohort stability, then missing instances. The Action Log records each rule's result.
- CPU Sets (Soft) and Processor Affinity (Hard) include their built-in core presets in the preset table.
  Preview a verified preset with the editor's processor grid and selected count in read-only mode.
  Show the saved processor IDs with a warning if the selection cannot be verified.
  In the editor, keep selection errors and the review action above the grid and
  duplicate-name feedback beside the name.
  Preset creation starts with a freshly verified selection. Show the name, Core
  presets, selected count, and processor grid together in the editor.
- Show logical processors as square, keyboard-selectable tiles ordered by CPU number.
  Use eight tiles per row where space allows, wrap at narrower widths, and keep
  processor groups separate. Place a rocket for performance cores and a leaf for
  efficiency cores above the CPU name. Summarize Windows-reported clocks
  and cache sizes above the grid. Keep each CPU's readings and cache sharing in its
  tooltip and accessible label. Include a core-type legend on hybrid systems.
- On systems with multiple processor groups, CPU Sets (Soft) offers a preset for
  all logical processors in each verified group. Group presets fit the existing
  policy columns and retain the full topology signature.
- Verified, fully representable L3 selections appear as Cache Domain presets
  with group and cache-size labels. Missing cache metadata creates no inferred
  preset. Unsupported saved selections remain visible; selection controls do
  not quietly shrink them to the processors currently available or replace
  their saved topology signature on load, opening an editor, or copying a preset.
  A separate explicit review action confirms the entire selection against the
  current topology. A topology change while editing blocks Save until explicit
  review or replacement; discovery failure disables confirmation.
- Rule tables show activation, app target, Focus, Visible Window, Background, and Actions.
  Each policy cell has an Edit button that opens a processor picker for that tier,
  with Core and custom presets.

### Efficiency Mode

- Place Efficiency Mode after Process Priority under Priority Control.
- Keep the Background default visible in the master card. Show each detection
  switch, tier default, and child protection together in its card.
- Custom rules use the shared app target form. The compact rule table shows the
  target, activation, Focus, Visible Window, Background, and Actions. Each policy column
  selects Default, Enabled, or Disabled. Default inherits the matching page-wide value.
- Save applies the tier defaults and custom rules. Discard restores the saved configuration.

### Priority Control and CPU Limiter

- Priority Control custom rules use the same three policy columns and independently select the
  priority for Focus, Visible Window, and Background.
- CPU Limiter offers CPU time and Load-triggered affinity as per-app methods.
  CPU time rules use Profile Limit, Custom, and No Time Cap in the Focus,
  Visible Window, and Background columns. Profile Limit uses Winderust's configured
  limit for the selected power profile and app state. No Time Cap turns off the cap for
  that state. Open a tier's cell to edit its mode and, for Custom, its cap
  with the 1% to 100% Allowed CPU Time slider. At 100%, Winderust applies no
  CPU time cap.
  CPU Limiter uses Setup and Rules page tabs. Setup shows the CPU Limiter switch
  followed by the selected profile's three default limit cards under CPU time.
  Inactive rules retain their selections.
  Explain both methods beside the selector. The Load-triggered affinity form
  shows the CPU trigger, sustained duration, and selected processor count.
  Open those settings from the Load-triggered affinity cell in the Method column.
  Choose processors opens the verified picker in the same dialog. Its processor
  buttons match the CPU Sets (Soft) preset editor and show group and core labels
  inside the picker alongside cache presets. A live preview describes
  the threshold, duration, and configured selection. An all-processor selection
  explains how to narrow the rule. Only the selected method's controls are actionable.
  CPU Limiter rule status follows the published observation for the selected live power source.
  With the other profile selected or the source unconfirmed, enabled rules show Unknown.
  Keep observed status compact in the editor. The applied rule shows its current duty-cycle
  target and whether it uses an app group, inherits another app group's target, or uses thread
  fallback. The editor indicates when the target or method varies by process.

### Advanced Power Plan Tuning

- Offer saved Windows plans in the Setup target selector and identify a different
  active plan when the target is inactive.
  If the temporary Winderust Adaptive plan is active, show it as the active plan
  while the selected saved plan remains editable.
- In CPUI, put Plugged In and On Battery tabs in the page header and preserve both
  drafts when switching tabs. Each source has a preset selector, processor
  settings, and long- and short-running thread policies. Offer all six
  scheduling choices for recognized policy values. For unavailable controls,
  distinguish missing, unreadable, and unknown values, and show the raw index
  for unknown values.
  Keep the other controls editable. Percentage fields use the shared slider row.
  Give processor minimum and maximum separate rows and report invalid ranges
  beneath them. Require a valid range before opening the apply review.
- Built-in presets keep current scheduling policies; custom presets can capture
  choices or keep current. The Presets tab contains the library. Add, Edit, and
  Preview share Processor settings and Thread scheduling tabs with a fixed footer.
  Add starts from the selected source's tuning. Re-read after every Apply attempt,
  including partial failure. Adaptive Engine does not own these persistent writes.
- Save opens the review for pending tuning edits. Show the target plan, any
  Windows power mode override warning, and only changed values, grouped by
  Plugged In and On Battery. Identify a known active plan when it differs from
  the target. Cancel keeps the tuning
  draft. If a catalog refresh finds the target unavailable, keep the review open
  and show the reason in the target card. Disable confirmation until a refresh
  confirms the target is available.
- Refresh the saved-plan catalog and clean tuning values while the page is open.
  After an external change, rebase pending edits onto the current values and
  require a fresh review before applying them. Put Restore previous tuning
  values with the target selector in Setup when the selected plan can be restored.
  Restore requires a clean editor and confirmation in the current session.

### Watchdog

- Place Watchdog after Dashboard in the workspace row. Show Resource
  Thresholds, Memory Trim, Keep Running, Sleep Prevention, Instance Limits,
  and App Suspension in that order. Reuse the existing landing-page cards and
  link each one to its own editor. Keep feature actions and help in the central
  editor beside the Watchdog page list.
- Each Watchdog feature uses shared settings across power sources and omits the
  Plugged In and On Battery selector.
- Resource Thresholds keeps shared options under Settings below its enable
  switch. Settings remain editable while the feature is off.
- App Suspension Setup puts the Visible Window Suspension and Background
  Suspension switches under Settings with the shared Suspension delay.
  Follow with TCP detection, Audio detection, and Temporary resume
  sections. Group Detect TCP activity and Detect audio playback with their own
  delays. Put Resume periodically, Resume every, and Resume duration together in
  Temporary resume. Keep the timers editable while their switches are off.
  The Custom Rules editor uses the same rows in its Window state tab. Rules use
  Setup defaults until the user turns off Use Setup defaults and sets the
  switches for that rule. Show observed app state in the rules table. Show one
  warning on both page tabs when Windows suspension support is unavailable.
- Memory Trim starts with a Manual trim card above the Memory Trim switch. Trim now
  sits on the right and uses saved settings and exclusions even when the master
  switch or automatic trimming is off.
  Show the running state while a request is pending. Report the outcome in a
  toast with the observed working-set reduction and any partial coverage.
- Put each Memory Trim exclusion switch and threshold in its own card under
  Settings. Exclude focused apps and Exclude apps with visible windows apply
  to automatic trimming and Trim now.
- Place Notify beside Enable in the Resource Thresholds, Instance Limits, and
  Keep Running rule tables. Enable controls whether the rule runs. Notify
  controls Windows alert delivery for that rule. For Keep Running, Notify opts
  the rule into a single alert when retries run out and Resume is needed.
- Put the Windows notifications master switch and the switches for Keep Running,
  Resource Thresholds, and Instance Limits on the Notifications page. Keep the
  feature switches editable while Windows notifications are off. The shared Save
  flow applies the switches to both power sources.
- Put the Keep Running enable switch and Custom Rules on one page. Open the
  shared app target form from Add rule above the table. The Arguments column
  shows the configured arguments and opens an editor for that field. The full
  rule editor shows the target and optional arguments. For a name rule, show
  Launch path and require an exact executable matching the target. A path rule
  uses its selected path for launch.
- Put Temporary keep awake and Temporary keep display on under one Temporary timers
  heading with separate action rows. Show an editable duration and Start when idle, then the end time
  and Stop when active.
- Show active Windows sleep and display requests beside the Sleep Prevention switch.
  Use the observed requests from rules and temporary timers.
- Put Custom Rules directly below the Instance Limits enable switch on one
  page. Keep the table focused on the configured maximum and rule controls, and
  open Maximum processes from its value cell even while the feature is off.
  Report detected incidents and notification outcomes in the Action Log.
- Use shared inline help for the rule picker when its tab already names the task.
- Keep Instance Balancing under CPU Control. Advanced Controls contains Timer
  Resolution and Win32 Priority Separation.

### Resource Thresholds

- Keep Resource Thresholds global across power sources, with the shared app
  picker and rule table. CPU and Memory columns show warning and critical
  thresholds in their configured units. Open an editor from either cell to
  adjust both thresholds together. Off opens the corresponding monitor tab
  in the rule details. The main page owns Sustained time. Rule details show
  the app identity, monitor settings, response actions, and Preview matches
  for existing rules. Confirming an editor stages its changes for the page's
  Save action. Cancel and Escape discard the editor draft, including when a
  numeric field has focus. If a picker is open, Escape closes it first.
- Combine usage by executable path for every selector. Name rules have the same
  response choices as path rules. Offer Trim memory only for Working Set
  warning and critical actions.
- Preview matches reads a fresh process snapshot on tab entry and every three
  seconds while visible. Show each eligible match with its app icon, PID, name,
  and executable path. Keep the current rows visible while the next snapshot loads.
- Each monitor tab shows its toggle followed by separate Warning and Critical
  cards. Both cards stay visible and editable while monitoring is off. Each
  card groups its threshold with its action. The Memory unit selector sits
  above both cards.
  CPU thresholds use percentages. Memory thresholds use Working Set in
  percent of physical RAM or MB. Switching units requires an explicit pair of
  thresholds for the new unit and preserves each unit's inputs while the rule
  dialog is open. The action choices are No action, Alert, Restart, and Terminate,
  with Trim memory available for Working Set.
- Show a specific message beside each invalid threshold. Ask users to enable CPU
  or memory monitoring when both are off.
- Notifications lead with the action result, including cooldown skips, then trigger
  details. Keep the registered tray icon for enabled notifications independently of
  hide-on-close and respect Windows notification suppression. Runtime sequencing
  belongs in the [Resource Thresholds contract](runtime-contracts.md#resource-thresholds).

### Appearance, About, and Adaptive priority details

- Appearance groups Language, Theme, and Animation under Interface, keeps Accent
  independently expandable, and groups navigation and feature-card display settings.
  Use square color swatches and shared select widths. About groups identity and
  updates into separate surfaces.
- When feature-card status is on in Language and Appearance, landing cards backed
  by a feature switch show Enabled or Disabled in the theme's normal text color.
- About shows the author name without inspiration or license prose. Its external-link
  buttons use GitHub and Discord marks, a book for Documentation, and scales for
  License, with icon and label centered within the button. The Updates card retains
  its controls and version rows, with update status immediately below Update channel.
  Changing channels shows the selected result from the same check. Show an empty
  channel separately from Up to date. While Check for updates is disabled after
  a request, explain the one-minute wait below Update channel.
- When a startup or manual check finds an update, show a five-second toast with
  the latest version and keep the title bar badge visible. Place Open release
  page in About's Update Status row when a release is available. A failed check
  clears the previous badge and offers the releases list in the same row.
- By Time uses CPUI's inline 24-hour time input. Type or step the hour and
  minute segments. An incomplete time keeps the rule from being saved.
- Accent palettes wrap to the available width. Color pickers use the shared
  application surface, border, accent colors, and labeled Cancel / OK actions.
  Color selection offers a gradient square, a hue slider, saturation and
  brightness percentage controls, and hex entry with an opaque preview. Picker
  changes apply only on submit. Cancel, Escape, focus loss, and navigation
  discard them. Saved-color
  menus retain Escape/outside-click/focus-loss dismissal and reset with their item.
- Priority Control keeps options visible in their Focus, Visible Window, and
  Background section cards. Process and Memory
  Priority include detection/preservation controls. Detection falls through to the
  next tier without changing CPU restraint's focus protection. Process Priority
  protects existing High/Realtime classes; same-or-higher/lower preservation defaults
  off, Memory preservation defaults on, and both detection layers default on.
  Custom presets capture these options; built-ins restore defaults.

## Localization

- All translatable user-facing strings should use `t!()` and locale files.
- Proper names, language-neutral symbols, and intentional internal table
  abbreviations such as `FG` / `BG` may remain literals. Do not hardcode other
  visible English strings in UI code.

## Safety UX

- Destructive, risky, or system-wide actions need explicit user intent.
- Do not auto-enable broad controls when adding a feature.
- Keep status messages and the action log useful for understanding what changed.
- Auto-exclusion fallback should be visible through existing rule/exclusion UI patterns instead of hidden background behavior only.

## What Not To Add

- No marketing landing pages, hero sections, decorative illustrations, or oversized cards. Keep existing feature-section landing pages.
- No new design framework.
- Use the existing icon set and bundled brand artwork.
- Reuse the existing shared rule-table helpers instead of introducing another table design.
- No UI-only refactor that moves many unrelated pages at once.

## Panels, rules, and dialogs

- Centered dialogs use CPUI?s shared frame and the shared full-width footer.
  Align actions right, with outlined Cancel or Close before the primary action.
  Destructive actions keep the danger treatment. Keep editor actions outside
  the scrolling body so they stay visible when the content changes.
- Log Settings and Process List Settings share section spacing, right-aligned
  selects, and checkbox grids that adapt to text size. Each checkbox group with
  bulk selection keeps Select All and Deselect All on the group heading.

- Keep the title and footer in place when tabs switch, controls expand, or
  live results and validation messages appear. Give changing content a
  scrollable area sized to fit the window. Keep static confirmations compact.
- Use Add rule throughout rule creation, including when a details dialog
  follows the app picker. Use Edit rule for the full editor. Name the field
  in dialogs that edit one setting, such as Edit arguments.
- Use the shared app target form in `src/ui/rule_picker.rs`.
  Show Executable path and Executable name as tabs and default to Executable
  path. Use the same input and footer layout on both tabs. Keep By Time and By
  CPU Load on their schedule and load inputs.
- Load one scrollable app list when the dialog opens. Show each app's icon,
  name, and path. Label the list Suggested apps while filtering partial input.
  Picking a suggestion fills its exact path or filename according to the tab.
  With the input focused, Up and Down move through eligible suggestions, and
  Enter picks the highlighted app. The path tab also accepts full drive and
  network paths and offers Browse local executable.
- Executable name accepts an exact filename or a pattern such as `worker*.exe`.
  Match the whole filename case-insensitively. `*` matches zero or more characters
  and `?` matches one. Explain that a name rule can match current and future
  instances across executable paths.
- Label the same list Matching apps for a wildcard, a filename or path with an
  extension, or an exact known executable. Group running matches by verified
  executable path and let users expand each group to see its PIDs. Keep the
  entered selector when expanding a group.
  Keep Cancel and the primary action below the scrolling area. Use Add rule
  when app selection completes the rule. Use Continue when a details dialog
  follows, then Add rule to stage the new rule. Use Save when editing an
  existing rule. A valid rule can be added with no running matches. Each feature
  owns its eligibility and duplicate checks. Unavailable App Suspension targets
  stay visible and disabled.
- Preserve the exact executable chosen through the running-app picker or Browse.
  Apply input formatting to typed text and finish eligibility checks before
  adding a rule to the settings draft.
- Dropdowns use Select controls with a persistent accent selection marker,
  gentle accent hover, and base option text. Scroll to the selected option on
  opening and retain keyboard and outside-click behavior.
- Removing a rule, exclusion, or custom preset immediately updates the settings draft.
  Save commits and Discard restores; do not add a second removal confirmation.
- Preset libraries use the shared sortable table and a toolbar with Search presets on
  the left and Add preset on the right. Identify built-in and custom presets and keep
  row actions together. Use the shared dialog frame for preview and editing. Page and
  group preset dropdowns stage settings for the current editor. Save or the feature's
  Apply review confirms the change.
- Preset dropdowns list built-in and named saved presets. When current settings
  match no preset, show Custom as the current value outside the options list.
- Put concise explanations in the relevant feature cards and keep extended
  reference in the documentation. When both Status and Presets are available,
  show them in that order and open Status on navigation. Show a single panel
  directly.
- Use the shared rule table surface, row spacing, empty state, and action column.
  Keep Enable first and Notify beside it when offered. Show Status next when it
  reports runtime state or an availability problem. Use the remaining columns
  for the target and settings specific to the rule. Keep square icon-only action
  buttons in fixed slots at the end. Keep toggle controls in the table.
  A clickable value opens a focused quick editor for text, numbers, and
  related choices. Done stages the value for the page's Save action. Cancel,
  Escape, and dismissal discard the quick edit. Use the full editor for app
  targets and settings that need the rest of the rule or the CPU topology.
  Keep rule rows the same height.
  Use Resource Thresholds as the pattern for rule dialogs with separate groups.
  Keep the target or name above the tabs and the right-aligned footer below the
  scrollable body. Preserve draft values across tabs and mark any tab with an
  invalid field. Put per-app match previews in Preview matches where offered.
  Keep a single group on one pane and reuse the path/name picker for target-only rules.
  Cancel discards the dialog input. Add rule or OK stages a draft for the
  page's Save action, after any required rule fields are complete.
- Rule tables show the app target alongside feature-specific columns. Make the
  full path available when a row truncates it. Show the literal filename or
  wildcard pattern and Any path for name rules.
- Keep the page title anchored at the top left. Power-source selectors stay beneath the title.
- Exit confirmation is centered over a dimmed window. With unsaved changes show
  Cancel, Save and exit, and Exit without saving. Otherwise show Cancel and Exit.
  During shutdown, keep the dialog open and change the chosen button to a
  neutral Exiting button with a spinner. Disable the other actions while cleanup runs.

- CPU triggers and recovery groups the monitored CPU readings and thresholds with the
  Busy app threshold, sample interval, and candidate limit. Its App recovery section groups the
  recovery threshold, minimum hold, and recovery duration shared by restraint and
  independent background processor limits. CPU Pressure Restraint groups its
  action and scheduling effects first, then restraint-specific timing and idle
  behavior, then protections. Limit Background Processors and Dynamic Resource
  Zones have separate toggle headers with visible descriptions. Keep disclosure
  state separate for live and preset editors.
  Zoning keeps its 1–99 foreground share and visible throughput warning. The
  limiter percentage refers to background capacity, and its allocation method
  remains editable when zones are enabled. Show verified zoning status and counts.
- In Limit Background Processors, show Only during CPU Pressure Restraint and its
  prerequisite before the allocation method in live and preset editors. Reduce affinity (Hard)
  shows a removal count in place of all fixed processor-selection controls. The two hard methods
  show Preserve custom affinity and Restore affinity before restart inside the same expandable
  card. The restart control describes its scope under Resource Thresholds.
- Restraint action, Restraint I/O priority, and Energy-efficient scheduling sit together in
  CPU Pressure Restraint. Processor placement only shows its allocation method and
  selection through Limit Background Processors and hides the priority adjuncts.
  The same CPU Pressure Restraint card groups the independent protections for the
  focused app, its child processes, and non-Normal priorities for every action.
- Separate foreground CPU threshold is available in the shared detection card when the source
  combines system and foreground CPU. Enabling it reveals separate System CPU threshold and
  Foreground CPU threshold sliders. The foreground help states that its unit is whole-system
  capacity.
  The I/O selector defaults to Unchanged and uses the same Low and Very Low labels as I/O Priority.

## Current reference layout

- The user-approved 2026-10-30 dashboard direction guides the palette, spacing, and metric hierarchy. The App Shell section owns current navigation and window behavior.
- Use 16px standard card padding, 12px card gaps, regular Segoe UI body text at 14px, 13px secondary labels, and semibold headings. Describe text rendering in terms of advanced shaping, system font fallback, and DPI-aware software rendering.
- Show the current page name as an 18px semibold title.
- Dense virtual process and log tables retain borderless tiled backgrounds and existing row geometry.
- Keep System/Light/Dark/AMOLED and custom/system accent behavior. Do not infer new telemetry or optimization guarantees from the reference image.

## Dashboard

- Open Dashboard at startup. Put a compact row of CPU, RAM, Disk I/O, and
  Network I/O charts above Process List. Give the process table the remaining
  height and keep its own scrolling, search, and row actions.
- Give every usage card the same height, with the metric label and live reading
  at consistent positions. Set the unit in smaller text beside the value. On
  wide cards, put a taller sparkline beside the reading and align its scale
  label with the chart's right edge. On narrower cards, put the plot below the
  reading and hide the scale label. Draw only the upper and lower guides and
  tint the area under the primary series.
- Compact charts show 60 seconds of recorded history without axes. Hover shows
  the sample timestamp and named series values in a floating tooltip, with a
  dashed crosshair and point markers on the plot. Keep tooltips within the viewport.
  Show gaps when samples are unavailable or paused, draw isolated readings as
  points, and retain recorded zeros.
  Use decimal byte rates for disk and network. Round their scales up to cover
  the peak combined rate in the displayed history. Plot CPU frequency relative to
  its reference frequency on the shared percentage scale and show the current
  GHz reading separately.
- Tab reaches charts in reading order. Left or Right starts at the newest recorded reading, then moves to older or newer readings and skips gaps. The focused chart displays the selected timestamp and named values in its header without changing card height. The selection stays on the same observation as new samples arrive. Escape restores the current readings, and the header returns to current readings when the selected observation ages out.
- RAM Usage charts physical memory. Show physical memory used and total in the
  live reading. Include physical memory used and available, and system commit
  against the Windows commit limit, in the chart tooltip.
- Position chart samples by elapsed time, retaining fractional seconds. Allow up to 1.5 seconds between consecutive valid observations for one-second sampling with dispatch and worker jitter; larger intervals and explicit unavailable readings break the curves. Hover selects the nearest recorded observation before checking that channel's availability.
- Use the selected accent for the primary series and a shade with distinct lightness for the secondary. Adjust low-contrast colors against the chart surface and use a contrasting neutral when needed.
- Draw the primary series solid and the secondary dashed, with round and square markers in the plots and readouts. Windows contrast themes use the system foreground for both series and leave the plot background clear.
- While a sample is overdue, show Collecting and continue aging the history
  while Dashboard is visible.
- Place separate Charging Status, Current Power Plan, and Recent Activity cards between
  the charts and Process List. Give them a 1:1:2 width ratio on wide windows.
  On compact windows, put Recent Activity below the first two cards. Stack all
  three when space is limited or text grows. Show Charging when Windows reports
  active charging, and use Plugged In or On Battery for a known power source.
  Current Power Plan shows the active Windows plan. Recent Activity shows the
  latest action and a View Log button. Use Process List Settings for filters,
  grouping, columns, and units.
- Action Log uses compact INFO (Applied, Restored, or a confirmed graphics
  restriction), WARN (other skips), and ERROR (Failed) levels. Both kinds
  of skip display Skipped as the result. Level filters, capture
  thresholds, and the CSV level field share the same mapping and short labels
  in both languages.
- In the focused Log table, Left and Right reveal offscreen columns. Page Up,
  Page Down, Home, and End move through the rows.
- In Log, place search on the left and log actions and Log Settings on the
  right. Search by process name or exact PID. Search combines with level and
  feature filters before entries are grouped and returns the list to the first
  row. Indicate active filters on the Log Settings button.
- Adaptive Engine's View Log link selects its Feature Filter, clears search, and shows
  all recorded levels from the first row in the current sort order. The link
  keeps Capture Mode as configured. Dashboard's View Log opens all features.
- In Log Settings, group Level Filter and Feature Filter under Filters. Each
  filter updates the table immediately. Put Capture Mode under Recording and
  apply its changes to new entries after Save.
- Export CSV uses the full recorded snapshot. Clear Log asks for confirmation
  before removing all entries and their summaries.
- Keep category shortcuts in navigation and global search; omit the old dashboard shortcut grid.
- Dashboard sampling and process refresh run only while Dashboard is selected
  and the window is visible. Chart sampling runs independently of process
  enumeration. Background automation retains its independent monitoring.
- After a sampling gap exceeds 1.5 seconds, CPU Usage, Disk I/O, and Network I/O
  start a fresh rate baseline. The first reading shows Collecting until a
  fresh interval supplies a rate.

## Verification

Check the interactive Windows build in both locales, with Light, Dark, and
AMOLED themes, at minimum and desktop window sizes. Exercise empty and
populated rules, collapsed and expanded groups, live and editable or read-only
presets, workspace navigation, feature status, and search. Check that header
controls and expansion each retain their own hit target. Preserve navigation
and collapse state independently in live and preset views.

Follow the [PStack verification workflow](development.md#pstack-verification) for
changed workflows. Review the captures and check the relevant Windows interactions
at the supported window sizes and display scaling. Check keyboard access, readable
focus and contrast, and accessible names where a change affects shared controls.
Do not recreate unmapped historical features or infer telemetry/performance promises
from a reference image. Completed port audits and their old findings remain in Git
history rather than defining current behavior.
