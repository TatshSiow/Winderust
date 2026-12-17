# Priority and efficiency rules

[Runtime contracts](runtime-contracts.md) · [Windows API reference](windows-api-reference.md)

## Priority and efficiency

### At launch priorities and Process Guard

- The shared **At launch** table on Process Priority, I/O Priority, and Memory Priority sets initial values for
  exact executable paths. Each row can manage one or more priorities independently. Save as administrator. Process
  Priority supports Idle through High. High requires **Expose all priority values**. I/O Priority supports Very
  Low, Low, and Normal. Memory Priority supports Very Low, Low, Medium, Below Normal, and Normal. Windows applies
  the saved values to future launches across power sources and sessions, including while Winderust is closed. Live
  Custom Rules can change those values after launch.
- On startup, Save, or Import, Winderust reconciles its machine-wide launch settings with the portable
  configuration. Copy `settings.toml` beside a new executable before starting it to preserve the rules. Starting
  without `settings.toml` withdraws verified Winderust-owned launch settings. Deleting the app alone leaves those
  settings active. A configuration load error skips startup reconciliation.
- **Process Guard** also gates launch rules. For a listed executable, turn off its guard in **Experimental →
  Process Guard** before adding it. Existing rows stay in the table if their guard is turned back on. Applying a
  rule requires **Allow cross-session process control**. Disabling the rule, re-enabling its guard, or turning off
  cross-session control withdraws its Windows settings. Disabling advanced priorities withdraws the High Process
  Priority value while other eligible values on the row still apply. Remove a row and save to forget it. Any
  existing external registry policy takes precedence for that filename. If a registry update fails, the table shows
  the error and offers **Retry saved launch rules**. A previous launch setting can remain active until Windows
  accepts its removal.

### Placement and Process List actions

- CPU Sets (Soft), Processor Affinity (Hard), Efficiency Mode, Thread Priority, Dynamic Priority Boost, and GPU
  Priority use live Custom Rules for newly detected processes. These rules require Winderust to be running and
  Windows to grant access to each target instance. While the active power profile has an applicable per-app tuning
  rule, Winderust checks for new process IDs once per second, including while hidden. The normal feature refresh
  intervals still govern existing processes. A very short-lived process can exit before Winderust detects it.
- **Processor Affinity (Hard)** uses an exact-path live rule for the audio process after its guard is disabled.
  Select the logical processors of the desired physical core. Windows must grant access on each new instance before
  Winderust can capture its mask, apply the rule and later restore it. **Adaptive Engine** skips `audiodg.exe`
  while its guard is on. Add an Adaptive Engine exclusion to keep skipping it after turning the guard off. Saving a
  name or path exclusion needs no process modification access.
- In **Dashboard → Process List Settings → Priority Control**, select Process Priority, Thread Priority, I/O Priority,
  GPU Priority, Memory Priority, Dynamic Priority Boost or Efficiency Mode. Expand a mixed group to compare processes.
  Different thread levels within one process also show **Mixed**. A missing reading in a group gives a dash.
  Readback follows Allow cross-session process control.
  Immediate Action can display Process Priority, Efficiency Mode, group-0 hard affinity, Dynamic Priority Boost,
  Thread Priority, I/O Priority and Memory Priority when Windows grants query access to the identified target. GPU
  Priority readback also requires process control access and an eligible target. Eligible selections with unknown
  Efficiency Mode can still choose Enabled or Disabled.

### Policy precedence and child processes

- The Process Priority Status panel counts processes whose automatic priority claims yielded to Efficiency Mode in
  the latest observed policy pass. The count describes claim precedence. Windows priority readback remains
  separate.
- When both features are due together, the worker selects Process Priority targets before releasing Efficiency
  Mode. If both withdraw the same process instance, including when disabled or paused, the controller removes
  the shadowed claim before restoring the baseline or yielding to a remaining owner. Power throttling restores
  separately. When Efficiency Mode releases a verified claim, including when switched off, the controller
  can apply the current Process Priority target directly and report its result once. This requires an active
  Process Priority schedule. Paused observations, uncertain ownership and pending releases prevent early
  handoff. A stale Process Priority release can suppress another target on the same path, so it also disables
  early handoff. Only the first eligible instance on a path can receive an early replacement.
  If a later instance's priority or preservation rule changed, its old shadow expires immediately.
  The ordered Process Priority pass checks suppression before applying its new rule. If suppressed,
  the controller releases that instance to a remaining owner or its verified baseline. Unchanged
  sibling claims survive.
  A direct handoff supersedes the old shadowed priority even if the replacement fails. The controller
  keeps any unresolved write and its recovery journal separate from policy claims. A release retry
  reconciles remaining claims or restores the baseline after checking identity and ownership. It
  preserves external changes. A failed replacement requires a fresh policy pass subject to session
  checks, process safeguards and failure suppression.
- Efficiency Mode uses the same explicit Foreground Detection and Visible Window Detection layers as Priority
  Control. Foreground Detection defaults on, Visible Window Detection defaults off, and each layer owns an
  Enabled/Disabled Efficiency Mode default. Automatic targeting always uses the shared process exclusions. Custom
  rules use the shared app selectors. A Disabled Focus App policy releases Winderust's automatic claim
  and preserves any pre-existing app-owned state.
  Dashboard and Status distinguish missing observations from a confirmed zero.
  If Windows cannot verify the target, all Priority Control policies skip that write
  and retry on the next eligible pass. This check cannot trigger an automatic exclusion.
  Pending restorations keep their retry deadlines. Confirmed unsupported power throttling
  still suppresses Efficiency Mode for that path.
  Inventory and pending restoration failures surface as errors, with the restoration failure taking precedence
  until retry succeeds. When Windows cannot verify the power source, differing saved Efficiency Mode settings pause
  automatic claims if either profile can apply them. The comparison includes settings that may not affect the
  current processes. The worker releases only its Efficiency Mode claims and rechecks the source while paused, or
  when a dormant profile could become active without power notifications.
- Every Priority Control page uses three ordered default tiers: Focus App, then apps with visible windows, then
  background. Visible Window Detection defaults off and has its own selectable value; custom process rules
  independently override all three tiers. Retired Auto priority values are rejected rather than mapped to current
  defaults.
- All Priority Control defaults require a verified interactive session, a known non-service account, and absence
  from the detected service process list. An unavailable service list also withdraws default claims. Explicit rules
  and Process List actions keep their own eligibility checks. A child process is evaluated by its own session and
  account.
- Process Priority, Efficiency Mode, Thread Priority, Dynamic Priority Boost, I/O Priority, GPU Priority, and
  Memory Priority each configure child process protection independently for each power source. Both switches
  default on and follow the corresponding detection setting. A verified descendant in the Background tier skips the
  Background default or custom rule and releases the feature's existing automatic claim. Direct Focus and Visible
  Window policies and manual Process List changes keep their existing ownership.
- Resolve descendants from the focused PID and actual visible-window owners using the shared process observation.
  Each edge requires creation times and rejects a child older than its parent. Cache the resulting groups within
  the reconciliation pass. A feature with Focus child protection enabled pauses when a required Focus observation
  is unavailable.

### Detection and restoration

- Resolve enabled custom rules in order of specificity. Exact paths win over names, then patterns. The first
  rule wins ties. If an unresolved comparison could change that winner, withhold the target and retry on the
  next observation. A lower-ranked rule, a default or an earlier cached choice cannot authorize a new claim.
  Existing claims still follow verified release. Only a confirmed selection can reuse a live controller check.

- Each enabled Priority Control feature with Foreground Detection or Visible Window Detection requests
  foreground events independently. Switching apps triggers a fresh check even when Adaptive Engine slows polling.
- Features with both detection switches off keep their scheduled checks on a focus change. When Process
  Priority and Efficiency Mode are both active, they run together if either needs the event so they can
  hand back control of the priority class. Process discovery, session changes and recovery still run
  independently of focus.
- On a settings or focus change, Priority Control features due for a check share one foreground observation.
  They collect visible-window owners once if needed. Matching the focused executable can include several
  processes. When the focused process is the only visible window owner, both child protection rules
  can use the same verified descendants. Within a single process snapshot the features also share
  built-in Process Guard name lookups and service eligibility. Each feature still checks its own
  access, session, detection switches, child protection, exclusions and custom rules.
- Visible window owners stay protected by PID even when their executable path is unavailable.
  Within one catalog, each requesting controller retries only unresolved owner paths with a known
  creation time. A recovered path protects sibling instances before the next classification.
  Verified paths remain available until the catalog or visible owners change.
- Visible Window Detection keeps only a complete previous snapshot and its path matches. A focus-only
  pass captures the current owners and checks direct ownership first. A stable non-owner match survives while
  no previously visible executable path has disappeared. A previous non-match only needs comparison against
  newly visible paths. Reuse requires the same catalog position, process ID, known creation time and exact path.
  A different row, a path recovered on demand or a case alias that required filesystem verification gets a
  fresh comparison. Foreground and child groups still come from the current observations.
- The first pass checks all eligible targets. On subsequent focus-only passes, Dynamic Priority Boost, I/O Priority
  and GPU Priority can reuse a verified decision for the same process ID, creation time, executable path and
  effective policy, including preservation. A tier change triggers policy selection. The complete target list
  still determines which claims to release. Reuse expires one second after the full pass. The first skip
  schedules verification one second later. Further skips cannot delay it. A full check on a subsequent switch
  replaces the scheduled check. An external change can remain until verification.
- Changed settings, manual actions, uncertain observations and pending releases require fresh checks. Adaptive
  Engine I/O claims also prevent reuse for I/O Priority. Thread Priority keeps its own verification schedule.
  Process Priority, Efficiency Mode and Memory Priority retain their existing controller checks.
- Each Priority Control pauses when Windows cannot verify the power source and its effective enablement or saved
  enabled settings differ. It releases its automatic claims through its existing restoration path. A dormant
  profile rechecks the source when full power notifications are unavailable.
- Foreground Detection requires an executable tied to the captured process generation. An unavailable or unverified
  image makes the Focus observation unavailable.
- I/O Priority and Dynamic Priority Boost restoration retries publish their current state and record verified
  baseline writes in Action Log even after the feature is disabled. Retry failures update current status.
  Successful retries clear the resolved restoration error, retain current inventory or application errors, and
  leave the original Action Log failure in history. When focus is unavailable, both features pause if an eligible
  process would receive different Focus App and fallback policies after accounting for custom rules and I/O
  preservation. Existing automatic claims yield through the usual restoration. Verified Process List changes keep
  their manual owner. Dashboard distinguishes paused observations from a confirmed zero. Missing required inventory
  and failed restoration surface as errors.
- Process Priority, Power Throttling/Efficiency Mode, Dynamic Priority Boost, Thread Priority, I/O Priority, GPU
  Priority, and Memory Priority are complete typed process-control cutovers. Static Priority Control, Efficiency
  Mode, Adaptive Engine/Adaptive Engine policies, and Process List one-shot actions share their `RuntimeCore`
  controllers. Feature code owns policy and the crash helper remains the independent recovery mirror.
  [Windows property readers](../src/platform/windows/process_properties.rs) own queries, raw constants,
  conversions and status classification. The corresponding adapters in `src/platform/windows/` own
  setters. The Dynamic Priority Boost controller owns recovery and restoration. Process Priority and
  Power Throttling share a compound controller for arbitration, recovery transactions, compensation
  and restoration. When a Priority or Efficiency policy yields, restoration also checks
  exact writes retained after an unsuccessful apply. A blocked recovery transport leaves the tracked baseline
  available for recovery and reports the failure. Efficiency Mode counts a process as restored only after its
  pending priority and power changes settle. A retry updates its current failure status and keeps the original
  failure in the Action Log. Memory Priority and I/O Priority controllers preserve unknown raw baselines
  for exact restoration. GPU Priority treats a missing graphics context as temporarily unavailable.
  See the [native API contracts](windows-priority.md) for NT status handling and access rights.
  [Thread Priority discovery](windows-priority.md#shared-thread-priority-inventory) is scoped to one operation.
  During restoration, siblings from one claim can share a verified process handle.
  Check the owner, thread ID and thread creation time for every thread. Do not restore
  feature-owned setters, Process List restore closures, or duplicate Adaptive Engine setters for these properties.
  When focus is unavailable, Process Priority, Thread Priority, GPU Priority, and static Memory Priority pause
  before applying a Visible Window or Background policy that differs from what the same eligible process would
  receive as the Focus App. This comparison covers custom rules and preservation as well as priority values.
  Existing claims yield through the usual owner-aware restoration. Dashboard distinguishes incomplete Process
  Priority and Thread Priority observations from a completed scan with no matches. Show a real restoration error
  ahead of an inventory error. Thread inventory failure still leaves otherwise eligible existing ownership in place
  and stops the pass. Quiet Process Priority and Thread Priority retries update current restoration status and
  record verified baseline writes in Action Log even after the feature is disabled. The original failure stays in
  history, and other current errors stay visible. Process Priority clears its release error after another policy
  resolves the queued change and only credits baseline writes made by its own retries. GPU Priority pauses the
  policy when required focus, session, window or process observations are unavailable. Its Dashboard summary
  distinguishes missing observations from a completed scan. A restoration error takes precedence over a process
  inventory error in runtime status. Quiet GPU restoration retries update that feature's status and record
  confirmed baseline writes in Action Log even when the feature is disabled. The current restoration error clears
  after cleanup while any unrelated application or observation error remains visible.
- Automatic Priority Control and Adaptive Engine skip Winderust and its live
  helpers before building claims. The independent handle acquisition check
  still protects them. Dynamic Priority Boost preserves the denial reason.
- GPU Priority retries unavailable targets without auto-excluding them.
  When an initial automatic GPU priority query returns `STATUS_INVALID_PARAMETER`
  on an unmanaged process, the controller checks the Windows restriction on
  graphics system calls. Only a confirmed restriction on that same process
  instance produces an INFO skip. An unreadable, audit-only or absent restriction
  leaves the original warning and retry behavior in place. The check never
  replaces manual actions, verification, rollback, or restoration.
  Confirmed skips avoid further automatic GPU queries for that PID and creation
  time, including across temporary changes in eligibility. A completed scan
  retires missing and replaced instances. Disabling the policy resets the cache.
  Existing ownership for that PID always takes precedence. Other processes
  sharing the same executable remain eligible. Skips never count as successful
  changes or failures in the Action Log.
- Skip summaries count distinct process instances by PID and creation time,
  once per reporting window. A successful sibling with the same executable
  cannot clear another instance's skip. An observed denial takes precedence
  over unavailability within the same window. INFO and WARN have independent
  30-second summary windows. A single target uses the
  Action Log process name and PID columns. A group lists executable names
  and PIDs in the reason. Details include the process start time in UTC,
  the reported cause and any whole seconds between observation and reporting.
  The first 32 instances retain details. Larger groups show the omitted count.
  The CSV export uses the same rows. Full executable paths stay out of these
  summaries. Clearing the Action Log or disabling capture for a level invalidates
  its queued details without changing live retry or suppression state.
- Memory Priority restoration counts and Action Log entries describe verified baseline writes.

## Thread Priority discovery

- Extra foreground notifications within one second of a complete pass reclassify all current processes.
  A successful check can be reused only for the same PID, creation time, executable path, priority and
  preservation policy. Changed targets and withdrawals run immediately. A path with a recorded failure
  requires its normal retry or suppression decision. Settings, session, process discovery and manual changes
  invalidate the shortcut. No process or thread handle is cached.
- A partial pass schedules full verification at the original one-second deadline. Further switches cannot
  extend it. A new thread or an external priority change in an otherwise unchanged process may wait for
  that pass. Outside a burst the normal scheduling intervals apply.
- When a preservation rule releases a previously managed thread during an update, the controller reuses
  that update's verified process and thread handles. It rechecks the thread identity and priority before
  restoring the baseline. Independent releases, retries and shutdown reopen the target.
- When up to four processes need a Thread Priority update, Winderust can collect their threads directly.
  Each collection is fresh, so a newly created worker can follow its process on the next tier change.
  Larger updates share one lazy system-wide inventory. If a per-process snapshot is unavailable or unusable,
  the current and remaining targets use the shared inventory for that pass.
- Failure of the shared inventory stops the pass without process failure suppression. Process List
  mutations and priority queries keep their own fresh system-wide inventories. A grouped priority query
  shares its inventory across the selected processes. No inventory survives on the controller.
  For a single PID, ownership checks search the ordered range containing all its generations.
  Creation times and normalized paths still distinguish old and current instances.
- Discovery is not mutation authorization: exact process/thread checks, priority readback, preservation, baselines
  and recovery remain controller-owned. Missing entries require exact exit/replacement verification before journal
  removal; live or uncertain identities remain owned. Release and shutdown never require discovery.
