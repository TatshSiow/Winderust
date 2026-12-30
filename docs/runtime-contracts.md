# Runtime contracts

Read the relevant section before changing feature policy, ownership, restoration, or backend boundaries. API
evidence lives in [Windows API reference](windows-api-reference.md); UI presentation lives in [Design](design.md).

## Find a feature

| Guide | Sections |
| --- | --- |
| [Watchdog rules](runtime-watchdog.md) | [Keep Running](runtime-watchdog.md#keep-running) · [Instance Limits](runtime-watchdog.md#instance-limits) · [Resource Thresholds](runtime-watchdog.md#resource-thresholds) · [Memory Trim](runtime-watchdog.md#memory-trim) |
| [Power Plan Control and Sleep Prevention](runtime-power.md) | [Power plans](runtime-power.md#power-plans) · [Sleep Prevention](runtime-power.md#sleep-prevention) |
| [CPU allocation and monitoring](runtime-cpu.md) | [CPU allocation and Adaptive Engine](runtime-cpu.md#cpu-allocation-and-adaptive-engine) · [Dynamic Resource Zones](runtime-cpu.md#dynamic-resource-zones) · [Interrupt Timing](runtime-cpu.md#interrupt-timing) |
| [Priority and efficiency rules](runtime-priority.md) | [Priority and efficiency](runtime-priority.md#priority-and-efficiency) · [Thread Priority discovery](runtime-priority.md#thread-priority-discovery) |
| [Suspension and timing rules](runtime-suspension.md) | [App Suspension and CPU Limiter](runtime-suspension.md#app-suspension-and-cpu-limiter) · [Timer Resolution](runtime-suspension.md#timer-resolution) |

## Application boundaries

- Start automation if either power profile needs it. Apply only the active profile. If only the other profile needs
  automation, wait for events.
- Resource Thresholds, app rule previews, and Sleep Prevention use one Toolhelp snapshot per pass. Filter by
  selector or prior PID before reading metadata. Cache each row's first attempt, including its generation. A full
  catalog request fills only missing rows from that snapshot. For new rows, share one query handle across metadata,
  image path, and service-account checks. Reuse the completed catalog within the pass. Always verify exact paths,
  identities, and protection before acting.
- Action Log entries and summaries remain in memory across automation worker restarts. The worker publishes its
  cleanup entries as it returns the log. The saved Capture Mode controls which new entries are recorded. Clear
  resets both entries and summaries without reusing sequence numbers.
- Settings contain Plugged In policies and at most one On Battery profile. Nested On Battery profiles fail load,
  import, save, and export before normalization or writing can discard their settings.
- About checks for updates manually or once at startup when enabled. One HTTPS
  request fetches both channels from [updates.json](https://tatshsiow.github.io/Winderust/updates.json).
  Changing channels reads the same in-memory result. Checks cannot overlap and
  the manual button waits one minute from the last request. There is no periodic
  polling, automatic retry, credential, disk cache or automatic installation.
- Stable includes published full releases. Pre-release also includes published
  previews. Compare SemVer precedence without build metadata. An empty channel
  and a failed check have separate states. Release links always open Winderust
  on GitHub, with the tag derived from a validated version.
- `SettingsEditor` is the application settings boundary. It privately owns draft/revision state,
  save/cancel/import/export/auto-patch merge, runtime publication, and persisted startup intent. Win32 Priority
  Separation and Advanced Power Plan Tuning use typed application services; they are explicit persistent
  operations, not temporary managed state or crash-recovery owners.
- Runtime feature status is one semantically stable `Arc<RuntimeFeatureStatus>` segment. Process catalog/list,
  dashboard history, update state, and shell navigation remain plain UI read models. Process queries, icons,
  monitors, runtime status subscriptions, tray, dialogs, and focus remain at the UI composition boundary.
- Hide to tray requires a registered tray icon. Only a foreground Dashboard with restorable state may release
  the window and renderer. Keep other pages hidden so CPUI retains rule filters, sort order, scrolling and
  undo history. Also retain the view on placement failure, open Search, a dialog, pending edits, active IME
  composition or retained input history. Both paths preserve the workspace, Action Log and background owners.
  Discard live process data when parked. Reapply Process List offsets once fresh rows arrive, bounded by
  the new table dimensions. A restored position never identifies a process or authorizes an action.
  Registration loss requests [tray restoration](windows-desktop.md#tray-restoration). Explicit Exit still
  runs managed-state restoration.
- Show Winderust and feature toggles are opt-in, system-wide keyboard shortcuts shared by both power profiles. Show
  Winderust uses the tray restore path independently of the master automation switch. Toggles use the tray switch
  settings patch for the active power source where applicable and preserve window visibility and unrelated drafts.
  Save and Import reserve changed bindings before writing settings and release staged registrations on failure. At
  startup, a binding conflict leaves other saved registrations available. The tray host releases its registrations
  on exit.

## App rule targets

- An app rule saves one absolute `executable_path`, an exact `executable_name`, or an `executable_name_pattern`. An
  exact path targets one location. An executable name or pattern matches the whole basename case-insensitively and
  can cover multiple installations and future processes. In a pattern, `*` matches zero or more characters and `?`
  matches one.
- Observed basenames can narrow the catalog before reading image paths. A matching selector does not replace the
  feature's verified image, PID and creation time, session, access, or process protection checks. Automatic actions
  operate on eligible process identities. Name rules never select a relaunch executable from the pattern text.
- Priority Control, Efficiency Mode, and Timer Resolution prefer the most specific enabled match. Exact paths take
  priority over exact names, then wildcards. Rules of equal specificity use configured order. Power Plan Control
  keeps its configured rule order within By Focus and By Running App. Threshold rules evaluate independently, and
  exclusions match any enabled rule.

## Restoration and process safety

### Process Guard and priority restrictions

- **Experimental → Process Guard** lists protected executable names and describes what each process does. All
  guards start on. **Reset to defaults** restores them all. The switches are shared across power profiles. A change
  takes effect when settings are saved or imported.
- Turning off one guard makes every matching instance eligible for the normal controls of each feature, including
  Process List actions, priority and CPU rules, Adaptive Engine, power-plan triggers, and Watchdog actions.
  Existing matching rules and automatic defaults can act immediately, including suspending, stopping or restarting
  a process. Independent feature exclusions still apply.
- Turning a guard back on prevents new actions and releases reversible changes Winderust still owns. A completed
  Stop, Restart or Memory Trim cannot be undone. Winderust can still observe and display an identified process and
  users can keep independent exclusion rules for it.
- The named switch applies across executable locations. Before a live mutation, Winderust verifies the PID,
  creation time and actual image path on the opened handle. Windows must grant the required access. Critical and
  Windows-protected processes, Winderust, and its recovery helper remain ineligible. Each feature also enforces its
  session, service-account and other eligibility checks. The picker can show installed Windows executables before
  they are running. System and Registry have no executable path to select.
- App Suspension, CPU Limiter, and Memory Trim compare ordinary slash separators as interchangeable across saved
  power profiles. Verbatim Windows paths retain their exact saved spelling for this comparison.
- High and Realtime priority require explicit configuration. App Suspension uses opt-in rules. Restore owned state
  on disable, rule mismatch, observed exit, or shutdown without bypassing identity and external-state checks.

### Shutdown and recovery ordering

- Before reversible process/thread, suspension, or automatic power-plan mutations, synchronously journal the
  original and expected state to the crash helper and wait for acknowledgment. If the helper is unavailable, block
  the mutation.
- Clean shutdown stops new work before reversing applied changes. `RuntimeCore` and `PowerPlanController` own
  automatic restoration order; `RuntimeHandle` restores Winderust self-power. Manual reversible Process List
  actions remain owned by `RuntimeCore`.
- Shutdown closes admission and rejects queued commands before waiting for the automation owner, outside the
  admission lock. The owner finishes any policy pass it has already taken. Commands recheck admission before
  dispatch. A watcher or hook that misses its startup or stop deadline is treated as unavailable. The next
  reconciliation retires that instance before starting a replacement. The Exit confirmation reports a delay after
  five seconds and reports unconfirmed cleanup if the worker returns an error or disconnects
  before reporting a result. Once the dialog receives success, later render
  passes keep requesting exit without polling the completed worker again.
  Recovery stays available while the runtime drains.
- A confirmed Windows session end follows the same cleanup path without the Exit confirmation. The native message
  closes automation admission and wakes the owner and UI. A canceled session end leaves automation running. Windows
  may end the session before cleanup finishes.
- A panic in the automation owner, a poisoned intake state, or failed cleanup during worker retirement stops
  automation for the session. Intake rejects new commands and discards pending commands. A replacement worker
  cannot adopt uncertain ownership. The recovery helper retains its journal through Exit.

### Manual changes and identity checks

- Re-selecting a checked priority or Efficiency Mode setting in the Process List restores its controller-owned
  baseline for matching manual overrides. The worker rechecks identity, the expected value, and ownership. Group
  actions restore each eligible process or thread to its own baseline and preserve external changes.

- Thread Priority, I/O Priority, GPU Priority, Memory Priority, and Dynamic Priority Boost retain exact identities
  for failed automatic releases and retry once per second while the recovery journal accepts commands,
  even with the feature disabled. Repeated release requests preserve the earliest pending deadline. Cancel cleanup only when that exact target accepts replacement
  ownership or completes restoration/relinquishment; failed or uncertain replacements retain unresolved cleanup.
  Memory Priority retries reconcile surviving claims before restoring a baseline.
- Failed process identity reads preserve restoration ownership unless a query on the same handle positively
  confirms exit; verified identity mismatch also relinquishes it. An unavailable termination query retains the
  original error.
- Retained-handle operation errors preserve their native failure code. In particular, `ERROR_INVALID_PARAMETER`
  from a setter is not process-exit evidence and must not discard restoration state.

### Watchdog lifetime and journal replay

- The live recovery helper PID is protected at the shared process-control acquisition boundary, including manual
  actions, priority changes, CPU allocation, suspension, termination, and trimming. The PID is published when the
  helper starts and read without the recovery-journal mutex; acquiring protection must not deadlock a caller
  holding a recovery intent. Keep this protection through shutdown, including unconfirmed helper completion.
  Restoration and helper-owned recovery remain independent of new-mutation eligibility.
- At watchdog EOF, unresolved intents remain separate from committed transitions. Recovery unwinds an expected
  value, or skips an unapplied pending edge only when the current value equals its original value. Committed
  mismatches and unrelated external values stop the chain; never compact pending intents into committed baselines.
- The watchdog owns the replay journal. Controllers keep their restoration baselines, and deferred commands
  retain the acknowledged intent ID until resolution succeeds. The watchdog groups committed entries by numeric
  process or thread ID to narrow searches. Only exact keys can compact or remove entries. A compacted chain
  retains its first commit position. At EOF the watchdog restores global commit order before appending pending intents.
- The journal is in memory. If both Winderust and its helper terminate before restoration, changes can remain on
  surviving targets. A later start can still clean up a temporary plan identified as `Winderust Adaptive`. The
  original GUID of an ordinary power-plan switch and process baselines are session data.
  Never replay historical process settings on startup. Even an identical live generation and
  value cannot prove uninterrupted ownership or rule out intervening external changes. Stronger
  guarantees require a separate durable recovery design and review.
- If the retained helper process has exited, Process Priority can release a verified override on the exact live
  process, after checking its expected priority and reading back the restored baseline. An observed third priority
  ends ownership, even if the former managed priority returns. New changes still require the helper. A pipe failure
  or timeout cannot prove helper exit.
- I/O Priority, GPU Priority, Memory Priority, and Dynamic Priority Boost use the same release-only check after
  confirmed helper exit. A failed readback after a successful setter leaves restoration pending until a later
  observation.
- A recovery retry reopens only journal keys whose restore failed. Completed restores and keys relinquished to
  external changes remain resolved while other keys or Adaptive plan cleanup retry. A Power Plan key stays closed
  if the post-write read observes a third plan, including when a later read sees the former managed GUID again.
- The watchdog owns the session-local `Local\Winderust.RecoveryHandoff` mutex before its first acknowledgment and
  through journal replay and Adaptive plan cleanup. A new instance waits up to five seconds before startup cleanup,
  then releases the mutex before spawning its own watchdog. If the wait fails, Winderust reports the error and
  exits before starting automation.

### Controller retries and delayed failures

- Watchdog pipe I/O runs on one dedicated transport thread. Recovery callers wait at most two seconds for a reply;
  uncertain delivery/acknowledgment disables further commands on that connection, while an ordinary explicit
  rejection preserves protocol synchronization. Generic Commit failures also block the connection: they must not
  permit a later mutation to overtake an unresolved transition. Power-plan Commit retries retain the exact intent
  ID and require acknowledgment before reuse. Keep the connection and helper journal alive until runtime shutdown
  so a late reply cannot trigger premature recovery or acknowledge another command. Shutdown waits at most five
  seconds and reports unconfirmed recovery without killing the helper. A stalled I/O thread is not joined; parent
  process exit closes its remaining pipe handles. This bounds caller/shutdown waits, not recovery completion by a
  hung helper.
- If a reply times out, diagnostics record the operation, numeric identifier when
  available, last observed transport stage and reply deadline. The stage helps
  locate waits but is never evidence that a mutation succeeded. A late result
  cannot unblock the connection. Subsequent requests share one blocked reason
  so shutdown reports can count them without repeating the initial error for
  every target.
- Process-property controllers retain a verified target and its restoration baseline when Commit acknowledgment
  fails. Rolling back to an intermediate value could hide the original baseline behind an already compacted journal
  entry. Uncertain compensation keeps its acknowledged Begin pending and blocks further journal commands until
  helper recovery; it must not become a committed edge while its actual outcome is unknown.
- A confirmed process or thread exit during a journaled write, readback, or
  rollback cancels only that change's Begin. Stop writing to the departed
  target. Keep earlier recovery records until exact-identity cleanup succeeds.
  An access denial, ambiguous exit code or failed liveness check alone cannot
  establish exit.
- If Windows denies reopening a managed thread during restoration, a query-only
  check can establish exit, a different owner or a different creation time.
  When the query fails, only a complete fresh thread snapshot that positively
  identifies a different owner can retire the old thread. Missing rows and
  uncertain identity leave the denial and pending restoration intact.
- When rollback remains uncertain, diagnostics retain the first intent ID,
  property, PID, thread ID where applicable, and both failure reasons. While a
  recovery block is visible in the Action Log, keep one representative row
  per feature and count every failed attempt in its summary. Keep distinct
  failures such as access denials visible. Shutdown reports group identical
  blocks per controller and still attempt each cleanup.
- Once recovery commands are blocked, pause periodic Priority Control scans
  and ordinary priority release retries. Settings and power-source changes
  can still withdraw claims. A blocked journal must not cause automatic app
  exclusions. Independent power-plan cleanup keeps its own deadline. Check
  for helper exit at most once a second while a verified Process Priority
  baseline with no competing claim awaits release. Only after confirmed
  helper exit may this retry restore the baseline, subject to the same
  identity and expected-value checks. An observed external priority change
  revokes local retry authority even if forgetting the journal entry fails.
  A helper that never receives the request to forget still has its prior
  journal and checks the expected value independently during recovery.
- Quiet Memory Priority retries record verified baseline restorations in the initiating feature's Action Log when
  exactly one owner requested reconciliation for that process. Shared release attempts, active policy handoffs,
  departed processes and external overrides do not create restoration entries.
- A delayed failure that belongs only to static Memory Priority updates that feature's current status, preserving
  other diagnostics. Shared and Adaptive Engine release errors retain their existing worker error reporting.
- Failed Process Priority and Efficiency policy releases remain queued independently of active claims.
  While the journal accepts commands, retry once per second even with the feature or master switch off.
  Recheck identity and current claims before restoring a baseline so a new owner keeps control.

### Restoration before new work

- Runtime restoration is a product safety barrier: every reversible runtime change owned by Winderust must capture
  its pre-Winderust value and restore it in reverse application order. If the original state cannot be captured,
  Winderust must not make that reversible change.
- The barrier covers automation managers, Process List quick actions, and automatic power-plan switches. Clean
  shutdown restores through feature ownership; crash or forced-termination recovery is handed to Winderust's
  external watchdog before each mutation. Manual and automatic process termination, memory trimming, Windows
  shutdown, and power loss remain outside this guarantee.

### Cross-session access and process commands

- Cross-session process control is owned by Winderust Behaviour and defaults on. Disabling it restores
  same-session-only acquisition/targeting; it never blocks restoration of exact state Winderust already owns.
  Windows access checks and existing protected-process safeguards always remain active for new mutations.
- `src/control/process.rs` owns typed command targets and stable identity keys. Only this module can construct
  the command consumed by `src/platform/windows/process_command.rs`.
  `src/platform/windows/verified_process.rs` checks the identity on each newly acquired handle.
  `src/platform/windows/process.rs` alone translates operation-specific minimal access into `OpenProcess` and
  preserves App Suspension's synchronize-first fallback. Platform acquisition does not import feature, foreground,
  rule, UI, or controller policy. Controllers reopen and revalidate selected targets.
  Neither a displayed value nor a previous confirmation grants permission to write.
- Memory Trim and Stop Process / Stop Process Tree are typed, result-bearing runtime commands.
  `src/control/memory_trim.rs` and `src/control/process_termination.rs` own command semantics; their raw calls live
  only in the matching `src/platform/windows/` adapters. Both revalidate exact process identity, protection,
  access, and the current cross-session setting on the runtime worker. They are irreversible and must never acquire
  a baseline, recovery entry, managed claim, or shutdown restore path. Stop Tree retains exact root identities
  across its confirmation prompt and rejects reused roots or known-stale numeric parent links before submitting the
  command.

## Failure handling

- CPU allocation application errors distinguish shared discovery failure from target failure in their return type.
  A cached discovery error cannot reclassify a later acquisition, affinity, mutation or recovery failure.
- Repeated process failure suppression uses `ExecutionFailureTracker` in `src/rules/execution_failure.rs`; the
  threshold comes from `settings.advanced.execution_failure_suppression_threshold`.
- Auto-exclusion fallback is shared through `PendingAutoExclusions` in `src/runtime/automation.rs`.
- On newly suppressed process failures, features emit `auto_excluded_processes`. The workspace passes the pending
  patch to `SettingsEditor` to persist it in each feature's existing exclusion or rule list.
- A failed write or uncertain validation retries after five seconds, then doubles the delay up to five minutes.
  A failed settings load, stale patch or serialization error waits for the next persisted settings revision.
  New paths join the pending batch. The existing automation worker wakes the parked workspace once per
  deadline and waits for the save result without another policy pass. Success resets the delay. Shutdown
  cancels the wait. No timer runs while repair is required.
- Rule-only fallbacks use disabled rules: CPU Sets (Soft), Processor Affinity (Hard), CPU Limiter, App Suspension.
- Exclusion-list features append enabled exact path rules. Adaptive Engine keeps user-created executable-name rules
  separate from these automatic exclusions.

## Runtime observations

Share evidence only within its documented generation, freshness and authorization scope.
Name the invalidating event and the safe action for unavailable or stale evidence.
Dashboard, preview, automation and command confirmation have independent lifetimes.
[Measure acquisition and evaluation separately](performance.md#measurements).

- Per-processor placement samples are complete-or-unavailable: invalid intervals never become zero load or shift
  processor indices. Counter regression, overflow, inconsistent idle deltas and zero-length intervals are
  unavailable; failed/empty captures clear the baseline and domain-size changes re-prime it.

- Adaptive process policies and Adaptive Processor Power share a generation-checked foreground descendant workload
  and CPU counter sample per observation cycle. Processor Power keeps its own CPU baseline and sampling schedule,
  including with every process policy off. It re-primes after power-source and session changes, suspend/resume, or
  disable. Standalone priority rules retain executable-path matching.
- Foreground CPU deltas require complete samples of the same exact process generations; missing members and counter
  regression discard the baseline.
- CPU Set discovery is lazy and operation-local, including failure caching. Existing explicit and Adaptive claims
  preserve assignments on discovery failure without suppressing applications; pending handoffs retry on the
  existing cleanup interval. Guarded Instance Balancing claims withdraw instead.
- Process enrichment cannot replace the identity generation captured by the cycle. Newly available or changed
  generations are deferred (non-actionable) until a fresh cycle, preserving consistency with cached Adaptive
  membership and earlier consumers. Catalog path matching requires that captured creation time and an absolute
  image. When the catalog lacks an image, Winderust checks the creation time on the same handle used to read the
  path.
