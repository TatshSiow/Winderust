# Watchdog rules

[Runtime contracts](runtime-contracts.md) · [Windows API reference](windows-api-reference.md)

## Keep Running

- Keep Running is a global, opt-in Watchdog feature. A path rule launches its selected executable. An
  executable-name or wildcard rule watches matching eligible processes and supplies a separate exact Launch path
  that satisfies the selector. Keep Running launches from the resolved executable's folder. Optional literal
  arguments are stored as plain text in the portable settings file. Enabling a rule with no existing eligible app
  never launches it. First observe an ordinary app with the current shell's verified user/logon/session token
  facts, then retain its exact handles. Fresh launches bind to the verified shell desktop; matching token facts do
  not prove the original app's desktop or restore it. Cross-session process-control permission does not widen
  launch eligibility.
- Missing or incomplete enumeration is not exit evidence. Only a signaled retained process handle retires a member.
  After the last confirmed exit, retry after 1, 5, then 30 seconds, with at most three attempts until 60 seconds of
  verified overlapping-cohort runtime or explicit Resume. Unknown intervals earn no stable runtime credit. Disjoint
  replacement cohorts do not inherit it. A failed launch attempt is logged once and remains visible during its
  retry wait. An observation error takes precedence until a complete scan recovers. Keep Running records a
  successful action only after Windows confirms the relaunch. A failed post-launch verification remains in Action
  Log after a healthy member scan. Rule rows show Unknown until the current launch configuration has a matching
  worker status. Editing a rule resets its retry state and preserves the state of unchanged rules. Rapid edits and
  reverts still reset affected rules. Notify edits preserve retry state and status. An opted-in rule may request
  one Windows notification when retries are exhausted. The pending alert is consumed once and checked against the
  saved global and Keep Running notification switches, the saved rule, pending resets, and current Windows context
  before delivery. Manual Resume starts a new retry episode. Alert outcomes go to Action Log.
- This is a fresh launch, not crash diagnosis, saved-session recovery, or the Restart in Resource Thresholds.
  Winderust never reads another app's arguments or copies its environment. Unsupported/elevated/service/restricted
  app contexts pause the rule. File-identity aliases and overlapping live membership pause conflicting rules
  instead of selecting arguments by rule order. A failed file lookup preserves the last verified alias until a
  successful lookup or a rule change supersedes it.
- One bounded worker owns all preparation, resume/acceptance, and disposal calls. The five-second preparation
  deadline bounds acceptance of results, not Windows call duration. A timed-out call or unconfirmed cleanup
  occupies the global slot; disabling, editing, removing, or re-adding a rule cannot discard its ownership. A
  disabled rule keeps its current diagnostic while it still owns pending native work. The Action Log retains
  recorded failures after the diagnostic clears. Shutdown cancels provisional work without joining a blocked
  Windows call. Membership and filesystem queries remain synchronous on RuntimeCore; the preparation deadline is
  not a bound on the entire runtime cycle. When full Windows event coverage is unavailable, discovery pauses while
  pending launch and cleanup results continue to drain.
- Immediately before launch commitment, re-enumerate membership outside the shared intake mutex, then reserve once
  under that mutex. Pending Stop commands, settings edits, suspend/session changes, shutdown, or watcher loss block
  the reservation. Watcher loss pauses pending retries even if coverage returns before the worker processes the
  loss. Native calls run after unlocking. Later intents pause subsequent retries; they cannot roll back a committed
  launch. Manual Stop/Stop Process Tree and eligible Resource Thresholds Terminate or Restart attempts pause
  affected rules before acting, even when the attempt fails. Confirmation of Stop Process Tree submits the captured
  roots for pausing before the fresh tree scan. Verified descendants are paused before termination is attempted.
- Closing to tray retains this owner. Suspend/session changes require Resume; power-source handoff does not reset
  global rules. Disable and Exit never stop an accepted replacement. Fresh launches are not crash-helper recovery
  records.
- Atomic Job List creation protects suspended/provisional roots while the private job's kill-on-close flag remains
  armed. Clearing that flag is irreversible native acceptance, before result publication. Explicit breakaway
  descendants may survive provisional cleanup; this feature does not promise descendant rollback. Nested jobs,
  console apps, custom token changes, and shell replacement remain compatibility constraints, not reasons to bypass
  access checks or enable privileges.

## Instance Limits

- [Policy](../src/features/watchdog/instance_limits.rs) selects enabled rules, maps counts to their configured
  indices and owns per-path qualification, reset intents and notification eligibility.
  [Runtime](../src/runtime/automation/instance_limits.rs) requests a fresh sample, checks that settings and
  watcher coverage are still current, then delivers accepted events. Only
  [count values](../src/process_values/instance_limits.rs) and observed paths reach the policy.
- Instance Limits is disabled by default and shares one configuration across power sources. Rules count process
  objects for the current user SID and Windows session. Each verified full Win32 image path has its own count,
  qualification, and recovery, including under a rule that matches multiple installations. Queryable elevated or
  restricted apps are included. Logon authentication IDs do not partition the count. The feature neither prevents
  launches nor stops, suspends, relaunches, or places processes.
- Native selector paths compare by Windows ordinal-ignore-case after slash normalization. Different hardlink names and directories
  remain separate targets. Normal drive-rooted and UNC syntax is accepted; relative/device paths, dot components,
  ambiguous trailing dots/spaces, invalid characters and duplicate rules are rejected. For an exact path rule, each
  pass verifies the selected file's final path spelling. Missing, inaccessible or differently resolved
  short/reparse aliases produce Unknown. The collector compares case variants as ordinal equivalents.
  Name rules use the [installation path reader](windows-watchdog.md#instance-limits) for grouping and
  incident continuity. Join case variants only after a confirmed match. If either or both lookups fail,
  keep the spellings separate. Their individual lower bounds can prove excess but cannot prove recovery.
  An unresolved spelling change preserves an active incident and its notification attempt until the paths
  can be distinguished again. A confirmed match carries the original attempt forward once. Confirmed
  separate installations qualify and recover independently. Case-sensitive directories and native UNC
  behavior still lack controlled compatibility evidence.
- One fresh catalog serves all rules. Read-only counts use the basic process snapshot when available and fall back
  to Toolhelp if the snapshot is invalid or incomplete. Instance Balancing keeps its own fresh Toolhelp catalog.
  Only a complete usable executable basename may exclude a different
  name; positive counts require a retained live process handle, creation time, full image path and SID/session
  checks. Query-only access may exclude a known different path/scope, but cannot prove liveness. The collector
  returns exact PID/creation/path members with retained observation handles, rechecking liveness before returning
  them. Instance Limits counts those observations and releases the handles after collecting the sample. Retained
  observation is not mutation authority: placement still needs fresh scope, safety, identity and settings
  preflight. A discovered catalog/image-name contradiction invalidates the pass. Basename agreement was measured on
  ordinary and elevated fixtures, not established for every rename or filesystem behavior.
- Overlapping selectors assign each verified path to the most specific rule. Exact paths take priority over exact
  names, then wildcards. Rules of equal specificity use configured order. Equivalent targets encountered during
  collection report a conflict.
- Counts are sampled and non-atomic: short-lived processes may be missed. Incomplete counts provide a verified
  lower bound to the incident policy. A missing event watcher pauses sampling until coverage returns. Native
  queries and filesystem comparisons against prior incidents finish before Runtime locks the shared intake,
  rechecks settings and watcher coverage, and accepts the sample. The one-second visible and tray interval
  sets the sampling cadence. Windows calls can take longer.
- Excess and recovery each need two fresh qualifying samples at least one second apart. A lower bound above the
  maximum proves excess; only complete within-limit counts prove recovery. Uncertainty and gaps longer than three
  seconds restart qualification while preserving an unresolved incident. Each incident allows one notification
  attempt, including failures. Acceptance confirms delivery to Windows.
- Rule edits reset only that rule, while feature/master disable clears all state. Notify-only edits and
  power-source changes preserve incidents. Delivery requires the global and feature-wide notification switches and
  the rule's Notify setting. Turning on delivery requires fresh excess evidence before an unattempted notification,
  including when the setting is turned off and on between worker snapshots. Notification outcomes are recorded in
  the Action Log. Pending reset intents survive rapid edits and toggles between worker snapshots. Suspend/session
  events discard continuity and stale results while preserving attempted incidents. Results are accepted under the
  intake mutex before notification delivery outside it; a later intent cannot retract an already reserved
  notification attempt.
- Action Log records excess as monitoring-only Skipped, complete recovery, changed observation failures and
  notification results. It contains no raw SID or logon keys.
- While Status is open, the worker projects the next accepted batch and notification results into a read-only
  snapshot. The view shows up to 128 rows with an omitted count. It measures age from the start of collection,
  marks samples older than three seconds stale and distinguishes current from last verified installations.
  A watcher gap, suspend, session change or settings update invalidates the view. Closing it or parking in the
  tray stops projection. Opening Status never triggers a scan, a worker start or a change in sampling cadence.

### Instance Limits preview

- Each rule stores `preview_grace_seconds` from 1 through 3,600, defaulting to 10. Changing only the
  duration does not reset an incident or change notification timing. The usual settings revision check
  still ends an active simulation on Save.
- In Status, **Preview only** selects one installation. The duration comes from the accepted sample
  unless **Override saved grace for this dialog** is on. Grace starts at the next complete qualifying
  sample. Starting, stopping and overriding in Status neither save settings nor request a scan.
- The existing count pass supplies up to 128 exact PID and creation-time pairs for that path. When a
  single verified installation exceeds this capacity, Status shows the exact count and the preview limit.
  Preview clears grace and selects no PID. Counting and notifications continue independently. Control releases
  handles as usual. [Preview policy](../src/features/watchdog/instance_limits/preview.rs) requires an exact count
  above the limit, identical membership and a unique newest member. Incomplete or ambiguous evidence, a path
  spelling difference, a foreground or unknown target, competing ownership, or a gap over three seconds clears
  grace. A foreground change or queued command during publication keeps the selected installation
  and restarts qualification. Instance Limits records a focus change during the pass even when
  no other feature needs a wake. The next scheduled sample starts fresh without an extra scan.
  A fresh sample must begin after the deadline.
- The foreground PID comes from the same automation cycle. Only the newest instance is considered. No older
  process substitutes for it. Keep Running, Instance Balancing, pending or active controls and unavailable
  suspension ownership conservatively block preview even when the managed process may be unrelated. The
  preview also stops on watcher loss, suspend, session changes, settings revision changes or parking.
- A displayed PID describes a past observation. No command, access right, recovery entry or process change
  follows from it. This simulation cannot establish present liveness or predict Windows write access.

## Resource Thresholds

### Sampling and threshold qualification

- Resource sampling in `src/foreground/process_list.rs` reads CPU and verifies creation time for Resource
  Thresholds. Memory rules use the working set from the existing memory query. Process List uses both working set
  and private commit from that query. Group totals require a known value for every displayed process. Process List
  requests Efficiency Mode and queries priority class only when EcoQoS is enabled.

- [Policy](../src/features/watchdog/resource_thresholds.rs) selects candidates, qualifies sustained incidents,
  escalates and rearms. [Runtime](../src/runtime/automation/resource_thresholds.rs) uses the worker's current
  catalog, requests one resource batch and reads total physical memory only for percentage rules with samples.
  CPU deltas share a processor count acquired on first use. An unavailable catalog interrupts qualification.
  [Action policy](../src/features/watchdog/resource_thresholds/actions.rs) orders responses and checks
  generation overlap, cooldowns and exclusions. Runtime rechecks current settings before dispatch.
- Rules are global across power sources. Sustained time (1–3,600 seconds) applies to every rule,
  monitor, and severity. Notification settings apply to both monitors. Delivery requires both the feature-wide
  switch and the rule's Notify setting. Sampling runs once a second in visible and tray modes. Portable settings
  use the existing `watchdog` TOML key for these rules. The parser rejects rules with removed comparison, scope,
  duration override, or Private Commit options before a policy can run. Working Set units use
  `memory_unit = "percent"` or `memory_unit = "megabytes"`.
- Each rule selects an absolute `executable_path`, an exact `executable_name`, or an `executable_name_pattern`.
  Name and pattern matching use the full executable basename, case-insensitively. Patterns share the Adaptive
  Engine `*` and `?` matcher. Name rules use known absolute image paths from current observations. The scoped
  catalog includes enabled selector candidates and prior incident PIDs for exact identity verification. Each
  executable path has its own combined usage total and incident. A failed sample or replaced process cannot carry
  qualification into a later instance. Enabled rules evaluate independently if their selectors overlap. Terminate,
  Restart, and Trim memory use verified process targets at that matching path for every selector. Trim memory is
  available for memory thresholds.
- Each pass groups verified rows before requesting one resource batch. Exact path rules share a lazy
  image lookup for each generation, including a failed lookup. Name rules still require a catalog image.
  A possible member with an uncertain comparison blocks the affected total. A gap interrupts qualification
  and preserves a fired incident while the same generation may survive. A confirmed mismatch, exit or
  replacement removes that member. A joining member needs its own CPU baseline before the group can qualify.
- CPU deltas are calculated per exact instance and summed against total processor capacity (capped at 100%).
  Working Set uses a percentage of physical RAM or decimal MB. Summed working sets may count shared pages more than
  once. Each response uses the eligible processes at the matching executable path.
- Each monitor qualifies at or above its threshold, requires a positive warning below critical, and rearms below
  95% of the threshold. Percentage thresholds accept up to 100 and MB thresholds accept up to 1,000,000.

### Actions and target validation

- Warning action and Critical action default to Alert in new rules. Alert records the threshold event in Action Log
  and can send a Windows notification. No action suppresses the response. The feature defaults off. Editing the
  notification settings preserves sustained samples, incident state, and actions. Windows delivery checks the saved
  global, feature-wide, and rule notification settings. When both response levels are enabled, a critical response
  subsumes a simultaneous warning for the same resource. Each response fires once per incident. Missing samples
  break only the affected resource's sustained interval. Collection gaps, complete app-instance replacement,
  shared-setting or rule changes, and disable clear stale sustained timers. Published policy changes reset incident
  state even when another edit restores the previous settings before the next worker pass. Membership changes keep
  the app incident while any exact instance survives. Within a matched group, unavailable protection or resource
  data breaks the affected sustained intervals. A prior PID with an unreadable path or creation time keeps its
  group incomplete while it may still belong. Unverified members supply no samples or action targets. Already-fired
  responses stay latched through gaps when the next sample confirms an exact member survives. New or unsampled
  members require a fresh CPU baseline. Power-source changes leave Resource Thresholds rules and incident state
  unchanged.
- Suspend, resume, session changes, and loss of the Windows event watcher clear unfinished sustained intervals and
  CPU baselines. The first fresh sample confirms membership before a latched response can carry forward. Resource
  Thresholds alone requests suspend, resume and current-session notifications without global window hooks.
  If session registration fails, suspend and resume remain active during [automatic retries](windows-automation.md#automation-event-watcher).
  Successful registration clears unfinished intervals and CPU baselines. While notifications are unavailable,
  the sampling gap limit cannot detect a session change during uninterrupted sampling.
- Before each automatic process action, the runtime checks the latest Resource Thresholds settings, automation
  enablement, and cross-session policy. A changed policy or pending shutdown, suspend/resume, or session change
  cancels that incident's response before Keep Running is paused or a restart cooldown starts. Restart repeats the
  check after preparing the suspended replacement, before committing to stop any original processes. A cancellation
  leaves the originals running and skips the Keep Running pause. A verified cancellation skips the restart
  cooldown. Restoring the old policy during preparation still invalidates the in-flight decision. The committed
  batch finishes under its captured authorization.
- Trim memory works through the same working-set controller as Memory Trim. The action skips the focused
  executable, already-stopped instances, and the shared saved Memory Trim exclusions. The runtime spaces threshold
  trim attempts for the same executable path at least 60 seconds apart. Action Log and notifications report the
  result. Resource Thresholds owns qualification, independently of the Memory Trim toggle and its pressure and idle
  thresholds.

### Restart and recovery

- Before Restart reserves a cooldown or pauses Keep Running, it checks each exact target against jobs App
  Suspension has frozen, including jobs awaiting a thaw retry. This covers descendants that inherited membership. A
  match records a skipped Restart. An unavailable identity or membership check records a failure. Action Log and
  notifications report the reason when their settings allow it. An independently configured Terminate response can
  still run.
- `RuntimeCore` executes automatic termination through `ProcessTerminationController`, preserving exact identity,
  protected-process and helper exclusions, current cross-session policy, and Windows access checks. The controller
  preflights captured identities and records partial failures. Accepted requests are deduplicated by PID and
  creation time across simultaneous CPU and memory events. Action Log and notifications count the requests accepted
  for that action. Failures are recorded in Action Log and runtime status. Termination has no baseline, recovery
  entry, or restore path.
- Restart validates every captured exact instance, requires a non-service app in Winderust's Windows session,
  rejects mixed Windows logons, and prepares one suspended replacement with the oldest captured instance as its
  explicit parent. Windows inherits that parent's token, affinity, priority, and job. Before requesting
  termination, require a distinct replacement primary token and copy the original token object's DACL and mandatory
  label to it. An elevated caller otherwise passes its own security to the new token object. Use the token user's
  environment and the executable's parent directory. Previous arguments are omitted.
- `src/control/process_restart.rs` and `src/platform/windows/process_restart.rs` share a two-second wait budget
  across exact original handles and resume the prepared primary thread once after confirming every exit. Failed
  preflight leaves the originals running. A stop or wait failure cancels the suspended replacement and reports the
  number of confirmed exits. Simultaneous CPU and memory restarts deduplicate by captured PID and creation-time
  set, including failures. Restart events run before simultaneous termination events and share accepted termination
  requests and confirmed exits with them for deduplication. Restart is irreversible and has no recovery or restore
  path.

### Affinity restoration and notifications

- Restore affinity before restart runs after restart preflight validates all exact targets and before the
  replacement is prepared. It restores only a confirmed hard-affinity assignment owned by Adaptive Engine on the
  selected parent. A restoration failure stops the restart before any original is terminated.
- Resource Thresholds starts a 60-second cooldown per exact executable path when a Restart attempt begins,
  including attempts that fail. The cooldown survives PID changes within the same automation worker. A Restart
  suppressed by the cooldown counts as that incident's response. The Skipped result follows the Action Log
  recording level, and enabled notifications include the reason. Restart becomes eligible on a new incident after
  the cooldown expires. Independently configured Terminate actions can still run during the cooldown.
- Windows notifications use the existing registered tray icon. With the saved global switch on, enabled features
  and rules that can send alerts keep the icon available independently of hide-on-close. Resource Thresholds
  notification text leads with the actual action outcome. Windows accepts the request and applies its own display
  and quiet-time settings. Settings stay portable and Action Log entries stay in memory.

## Memory Trim

- Bulk Memory Trim and Resource Thresholds use the same saved exclusion decision.
  Only enabled selectors are compared, in order, until a match or an unavailable comparison.
  An unavailable comparison skips trimming and window checks for this pass. Bulk Trim
  retains the failure history for retry. Paths that cannot be represented as text bypass
  saved selectors and retain their native identity for verification.
  Bulk Trim retains failure history for apps temporarily excluded by focus or visibility.
  A saved exclusion skips window matching and drops the path from failure tracking.
  Losing eligibility interrupts idle qualification without rearming a trimmed episode.
- Trim now runs with the Winderust master switch or the Memory Trim switch off. It uses saved exclusions and
  protected-process checks. Once the worker processes a bulk Trim now command, it skips any automatic
  trim due in that pass, even if the command reports an error.
- Automatic trimming and bulk Trim now skip detected service processes and require a verified interactive session
  and a known non-service account. When service enumeration fails, the bulk pass reports an error and breaks idle
  qualification. Exact-target trim actions retain their own eligibility checks.
- Automatic trimming and Trim now honor Exclude focused apps and Exclude apps with visible windows on either power
  source. Focus exclusion is on by default and requires an observed foreground executable path for the catalog
  process generation. Visible-window exclusion is opt-in and uses the same top-level window detection as Process
  Priority. Both exclusions skip window owners and other instances of their executables. An unavailable required
  observation pauses trimming and breaks idle qualification without rearming already-trimmed processes.
  With both exclusions off, switching apps leaves the scheduled trim check unchanged.
- Automatic trimming requires current pressure, working-set size, and sustained observed CPU idleness.
  Missing/invalid samples, low pressure, and a working set below the size threshold break idle qualification
  without rearming a process already trimmed during that idle episode. Observed activity or a new exact process
  identity may rearm it; explicitly disabling automation clears tracking.
- The controller checks the working-set threshold on the verified process handle immediately before either
  automatic or manual trimming. A working set below the minimum returns to waiting and clears idle qualification.
- Automatic trim attempts for the same process are spaced at least 60 seconds apart based on CPU sample time,
  including after an error or drop in memory pressure. Trim now remains available during the cooldown.
- An automatic pass attempts up to four trims, counting failures toward the limit. If eligible processes remain,
  the worker schedules another pass in three seconds. Each pass checks current pressure and eligibility, and starts
  after the last attempted PID before wrapping to lower PIDs. Trim now can attempt all eligible processes in one
  pass.
- The manual reply includes the trim outcome. The toast reports skipped commands, failed attempts, or the observed
  working-set reduction and any partial measurement coverage.
- Process List's Trim memory targets the selected exact process or the eligible processes in the selected stack.
  The controller revalidates identity and protection on each working-set handle and logs each result in Action Log.
  The command is independent of the automation features' settings.
- Failure suppression is tracked by executable path. Native paths that cannot be represented in settings keep
  runtime suppression and an Action Log entry. Saved exclusions and auto-exclusions require a representable path. A
  successful trim clears prior failures after the pass if no attempt for the same path failed, was deferred, or was
  eligible but cooling down. Waiting for pressure, observing idleness, or temporarily excluding a focused or
  visible-window app keeps its failure count.
- Before/after working-set reduction is not measured system RAM reclaimed. Unavailable readback remains unknown;
  trimming cannot restore discarded pages.
