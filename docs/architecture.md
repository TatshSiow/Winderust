# Architecture

Winderust is a mechanism-centered modular monolith with one application process, one optional automation worker,
and one typed owner for each Windows mechanism. UI and feature code express intent. Controllers and their narrow
Windows adapters own live mutations.

```text
Workspace ------ Application session ------------> RuntimeHandle
    ^                                                   |
    |                                          wake state and scheduler <--- Windows events
    |                                                   |
    +---------- status and command replies -------- RuntimeCore
                                                        |
                                               observations and policy
                                                        |
                                               typed controllers
                                                 /            \
                                        Windows adapters    RecoveryClient
                                                                  |
                                                          separate watchdog
```

## Trace a settings change

1. [Workspace::publish_settings](../src/ui/workspace.rs) calls
   [Session::publish](../src/application/workspace.rs), which asks
   [SettingsEditor](../src/application/settings.rs) for a runtime snapshot.
   Publishing a snapshot and saving the TOML file are separate operations.
2. [RuntimeHandle::replace_settings](../src/runtime/automation.rs) checks the
   runtime revision. An unchanged revision skips policy replacement.
3. Follow the [automation runner](../src/runtime/automation/runner.rs) to the
   relevant [feature policy](runtime-contracts.md). For a Windows change,
   check the [API reference](windows-api-reference.md) for the controller,
   adapter, and limits on what Windows guarantees.

## Responsibilities

| Owner | Responsibility |
| --- | --- |
| CPUI `Workspace` | Navigation, dialogs, composition and local read models |
| `SettingsEditor` | Draft, revision, persistence, import and export |
| Application `Session` | Settings publication, page commands, generation-based status and ordered shutdown |
| `RuntimeHandle` | Worker and event sources, typed commands, status |
| `RuntimeCore` | Reconciliation order, shared observations, controllers and shutdown |
| Feature managers | Rules, targeting, timers, hysteresis, suppression, status and Action Log policy |
| Controllers | Exact identities, claims, baselines, precedence, verification, compensation and restoration |
| `src/platform/windows/` | Raw APIs, handles, buffers and conversions |
| `RecoveryClient` and watchdog | Independent replay after abnormal exit |

[Keep Running](runtime-watchdog.md#keep-running) retains unfinished launches across rule removal. Its bounded
worker calls Windows outside the intake lock. [Instance Limits](runtime-watchdog.md#instance-limits) samples
read-only counts every second, even hidden, releasing handles before publication.

Tray close hides the window and releases Dashboard and Process List readers. Keep navigation, drafts, background
owners and tray callback alive. Restore readers on return. The
[tray host](windows-desktop.md#system-tray-lifecycle) handles shell messages. Explicit exit restores managed state.

## State classes

- Temporary process and thread state belongs to a typed controller with baseline capture, a watchdog journal,
  verification, and reverse clean release.
- Automatic power-plan state belongs to `PowerPlanController`, including the first baseline, verified switching,
  managed-plan cleanup, and watchdog recovery.
- Process-lifetime state belongs to Sleep Prevention, Timer Resolution, or the Winderust self-power controller. It
  has explicit clean release, with process teardown as the forced-exit boundary.
- Persistent configuration belongs to `SettingsEditor` or a typed application service. It uses explicit user intent
  and readback without temporary claims or recovery entries.
- Irreversible commands use typed command controllers with complete safety preflight and per-target results,
  without a fictional baseline.

## Safety invariants

- A reversible mutation requires a captured pre-Winderust value bound to the validated identity.
- Process identity uses PID, creation time, and absolute executable path; thread identity also includes thread ID
  and creation time.
- Cross-session settings govern new acquisition, never release of state Winderust already owns.
- Critical, protected, inaccessible, or unverifiable targets fail closed.
- If Windows cannot verify creation time, the executable path or a required Windows session,
  the shared acquisition step withholds the handle. The [process errors](../src/process_values.rs)
  preserve that uncertainty through cleanup and reporting. Missing evidence leaves the failure count unchanged.
  No automatic exclusion may be saved from that evidence. A confirmed mismatch, an access denial,
  an unsupported operation and a recovery failure each retain their own handling.
- Temporary externally persistent writes follow Begin, apply, verify, then Commit. Clean release runs in reverse
  application order; the watchdog independently replays committed state after a crash or forced termination.
- External changes break Winderust ownership instead of being overwritten during restoration.
- Process List reversible actions use the same RuntimeCore controllers as automatic policy and may be superseded by
  a later automatic reconciliation.
- CPU allocation has one coordinator with this precedence: CPU Sets (Soft), Processor Affinity (Hard), guarded
  Instance Balancing, CPU Limiter, then Adaptive Engine.
- App Suspension and CPU Limiter's CPU time method share one Job Object suspension controller. Their independent
  claims combine into one effective frozen state, so releasing either feature cannot thaw the other feature's
  claim.
- CPU Limiter keeps that Job Object path primary. Only an incompatible existing-job result selects its private
  exact-thread fallback; App Suspension remains Job-only. The fallback owns one suspend-count increment per exact
  thread and uses the same limiter worker and schedule.
- While a valid CPU Limiter rule is active, target refresh and process appearance discovery remain at one second
  even when Winderust is hidden or Adaptive Engine saver cadence is active.
- Process Priority and Power Throttling share one compound controller so Efficiency Mode cannot leave a
  half-applied state.

## Component dependencies

Winderust is a modular monolith. These rules apply to features, fixes, tests and optional builds, including
components that share one Rust crate. The table specifies the permitted direction of internal imports.
Several existing modules still mix responsibilities. The [source map](#source-map) describes their current locations.

The model defines [settings revisions](../src/config/revision.rs) and the
[failure suppression threshold](../src/config/settings.rs). The [settings editor](../src/application/settings.rs)
advances revisions. The [failure tracker](../src/rules/execution_failure.rs) owns the live threshold and
per-process counters. It normalizes path separators while preserving case and installation identity.
For Power Plan Control, Policy supplies the normalized limit with each
decision. The controller counts failed switches per normalized plan GUID. A failed
restoration counts toward later switches but never blocks another restoration.

The model owns [power-plan values](../src/power/plan.rs) and [ordinary decision values](../src/power/decision.rs).
Keep Windows operations in
[`power::powercfg`](../src/power/powercfg.rs) under Control. [Action Log](../src/action_log.rs) entries
and levels are values. Runtime owns the bounded history and its [stateful tests](../src/runtime/action_log_tests.rs).

See the [physical boundary evaluation](physical-architecture.md) for the Process List compiler trials,
proposed placement and conditions for extraction.

### Executable identity

The model checks [selector syntax](../src/config/executable_selector.rs), [path structure](../src/config/executable_validation.rs)
and rule order. Comparisons require an explicit [identity input](../src/config/executable_identity.rs).
The [Windows reader](../src/platform/windows/executable_identity.rs) supplies ordinal comparisons, filesystem
evidence and the current executable. Only request evidence after the corresponding rule's preconditions pass.

- Policy requests name and path comparisons through [ExecutableObservations](../src/runtime/observations.rs).
  The Windows reader implements this contract. [Instance Limits](windows-watchdog.md#instance-limits)
  uses its stricter installation path comparison. Neither retains path results across calls.
- The [editor](../src/application/settings.rs) and [storage](../src/config/storage.rs) supply the full verifier
  to `Settings::validate`. Desktop rule editors obtain it through [application rules](../src/application/process_rules.rs).
- Preserve the separate [At launch](windows-priority.md#priority-control) and
  [Instance Limits](windows-watchdog.md#instance-limits) self checks. A failed lookup must stop validation.

### Permitted dependencies

| Component | May depend directly on | Responsibility |
| --- | --- | --- |
| Model | None | Settings schema, units, identities and value contracts |
| Observe | Model | Requested facts, validity, snapshots, history and pass-local caches |
| Policy | Model, Observe | Rules, eligibility and proposed changes |
| Winread | Model, Observe | Read-only Windows queries and verification |
| Control | Model, Winread | Authorization, writes, ownership, restoration and recovery |
| Runtime | Model, Observe, Policy, Winread, Control | Scheduling, observation providers, dispatch, replies and cleanup |
| App | Model, Observe, Policy, Winread, Runtime | Editing, persistence, commands and read models |
| Desktop | Model, App | CPUI, localized presentation and shell integration |
| Host | Model, Desktop, App, Runtime, Control, Winread | Startup modes, lifetime and composition |

### Adding a feature

1. Request facts through the existing observation scope. Specify how the policy handles missing evidence and
   what work stops when disabled.
2. Put feature decisions in Policy. Given the same settings, observed facts and prior state,
   a policy test must reproduce the decision without a worker, native handle or Windows lookup.
   Keep the treatment of missing facts, temporary exclusions and eligibility changes there too.
   Runtime acquires requested facts lazily, routes the result and records the outcome. Check
   both the call sites and the inventory when moving a manager. A clean dependency graph
   alone cannot show whether the scheduler still interprets feature settings.
   The controller owns fresh authorization, writes, conflicts, withdrawal and recovery.
3. Keep feature families independent. Extend shared contracts only when necessary and test existing consumers.
   A display-only Process List column, for example, should reuse the sampler and require no controller changes.
4. Check both allowed and forbidden uses. Prefer private modules and narrow Rust visibility. Extract a crate
   when a concrete forbidden call or independently testable dependency boundary justifies it. Record the evidence
   and costs in the change review. The architecture imposes no fixed crate count.
5. Apply the [runtime cost review](performance.md#design-review). Identify how often the path
   runs, which observations it can reuse and what it retains after withdrawal.

Review behavioral corrections independently of moves. Keep every supported configuration
free of forbidden dependencies, component cycles and duplicate resource owners.

## Structural enforcement

The root `winderust` package hosts all components. Its binary, build script and recovery smoke
test share one [entry point list](../scripts/architecture/src/source.rs). The
[package map](../scripts/architecture/src/packages.rs) checks local dependencies against the
same owner rules. Package access never grants a component extra permissions.

The [ownership check](../scripts/check_architecture_ownership.ps1) restricts native writers and recovery mirrors,
checks product entry points and runs the [component rules](../scripts/architecture/src/policy.rs). The checker
rejects any forbidden reference, mutual reachability or misplaced or duplicate declaration
of a tracked owner. This includes cycles formed from otherwise permitted edges. Local and CI
checks also compare the candidate with the historical ceiling and selected checkpoints.
An older comparison cannot grant an exception.

See [architecture checks](development.md#architecture-checks) for the generated inventory, test fixtures
and limits of source analysis.

## Source map

### Startup and UI

- `src/main.rs`: app entry, single-instance guard, elevation, and runtime startup.
- Host handles [offline CLI queries](development.md#offline-cli) in [cli.rs](../src/cli.rs)
  before helper dispatch. Responses describe this executable. They require no
  Application session, portable settings, recovery client or background worker.
- Only an explicitly opted-in workspace starts the Host [read-only listener](../src/cli/resident.rs).
  One thread waits for a local client or shutdown. Runtime [projects published evidence](../src/runtime/automation/reports.rs)
  under a nonblocking lock. Host handles authorization, parsing and serialization
  outside that lock. Queries never enter command intake or wake automation.
- Host supplies tray and diagnostic callbacks when starting Runtime. The tray owns
  visibility and localized notification delivery. Runtime unregisters its own listener
  before joining the worker. Input hooks and Windows event watchers report errors on
  their existing threads through the same diagnostic callbacks.
- Host retains the single-instance event and supplies a one-shot listener installer at
  workspace startup. Desktop uses [Application diagnostics](../src/application/diagnostics.rs)
  for events, errors and the write warning. Host owns the bounded writer, panic hook and flush.
  Missing initial GPU rows are a typed sampling error. The UI reader reports it and continues
  with the same empty fallback.
- [Process List menu choices](../src/ui/process_list/presentation.rs) consume localized
  values and return typed Apply or Restore requests. [Application](../src/application/process_list_values/menu.rs)
  checks the offering frame, permission and requested operation. Immediate Action still
  confirms the live selection and Control verifies identity before a write.
- With `runtime-benchmark`, Host dispatches the headless Adaptive Engine and CPU Limiter
  modes in `src/benchmark.rs` and `src/benchmark/cpu_limiter.rs` before UI startup.
  They use the production runtime, controllers and recovery client. Runtime records
  optional pressure events in `src/runtime/pressure_trace.rs`.
- `src/ui/workspace.rs` owns CPUI composition, page dispatch and settings
  publication. `src/ui/workspace/exit.rs` handles Exit confirmation, runs cleanup
  on a worker and keeps the result across redraws. `src/ui/lifecycle.rs` owns native window and tray integration.
  Page editors, telemetry presentation, and the Process List live in sibling modules. Runtime work goes through typed commands and services.
- `src/ui/power_pages.rs` and `src/ui/cpu_pages.rs` route their workspace pages to feature editors in
  `power_pages/` and `cpu_pages/`.
- Shared CPUI controls live in `src/ui/widgets.rs` and `inputs.rs`. `table.rs` owns table presentation,
  `rule_picker.rs` owns executable selection, `icons.rs` loads icons, and `job.rs` bridges background work to the
  UI.
- `src/ui/preview.rs`: read-only Dashboard preview. It opens before elevation and runtime startup and uses the
  shared telemetry and presentation helpers.

### Application and configuration

- [Session](../src/application/workspace.rs) gives the active page its commands. On a
  generation change it moves the existing shared status segments into one `WorkspaceStatus`.
  The reader checks a weak generation source. It cannot submit commands or keep a
  retiring session alive. A pending auto-exclusion patch returns to Runtime if saving fails.
- [Tray messages](../src/application/tray_messages.rs) bind the tray owner and its
  caller to one stop event. Desktop owns the hidden window, cancels a nested popup
  and waits for the thread. A timeout still means shutdown is unconfirmed.
- `src/application/process_rules.rs` owns shared rule construction. Its
  [picker](../src/application/process_rules/picker.rs) filters candidates and checks
  each preview against a fresh catalog. A preview grants no authority to mutate a process.
- `src/application/shutdown.rs` coordinates explicit Exit and cleanup when the
  workspace returns. It drains the runtime before finishing recovery, attempts
  both steps even if the first fails and reports both errors. Host supplies the
  same recovery finalizer for the exit worker and the fallback after the UI returns.
- `src/application/navigation.rs` owns pages, section grouping, labels, search,
  and history. Its `feature_toggles!` list maps each switchable page to one
  settings field. Navigation, tray switches, and keyboard shortcuts use the
  generated read and write accessors. Profile selection stays with the caller.
- `src/config/settings.rs` assembles the persisted settings and their defaults.
  Within `src/config/settings/`, `power_plan_control.rs`, `app_suspension.rs`,
  `memory_trim.rs` and `sleep_prevention.rs` own their feature types and rules.
  `validation.rs` coordinates shared persistence checks and UI limits.
- `src/config/storage.rs`: config path, TOML load/save/import/export.
- [SettingsEditor](../src/application/settings.rs) owns the draft, revision, persistence and startup intent.
  [Host](../src/windows_settings.rs) binds its two Windows actions to
  [startup registration](../src/backend/startup.rs) and [launch priority](../src/control/process_priority_at_launch.rs).
- Host constructs separate Win32 Priority Separation and Advanced Power Plan Tuning services
  for the two editors. Application owns confirmation, transaction order and readback.
  [Registry writes](../src/control/win32_priority_separation.rs) and
  [staged power writes](../src/control/power_plan_tuning.rs) stay in Control. Both persist
  independently of temporary automation and crash recovery.

### Runtime and priority controllers

- `src/runtime/automation.rs` owns `RuntimeHandle`, event sources, dispatch order
  and the final generation checks before sleep and exit. Within `automation/`,
  `wake_schedule.rs` classifies queued commands and applies event invalidations.
  `source_policy.rs` and `priority_plan.rs` handle power-source uncertainty and
  fallback checks. `priority_dispatch.rs` runs Efficiency Mode and Process
  Priority before Adaptive Engine, then the remaining Priority Control updates
  after Bottleneck Classifier and before manual commands. Both stages use the
  same observations and pass timestamp.
  `refresh_plan.rs` selects the features and intervals for a pass.
  It checks pending work again after dispatch so one-time events can finish
  without leaving an idle polling loop.
- `src/runtime/scheduler.rs` keeps a deadline for each feature in `RefreshScheduler`.
  The pass-local `RefreshSchedule` shares interval caps between dispatch and sleep.
  The earliest active deadline, shortest interval cap and Power Plan Control
  delay all bound the wait. A feature waiting for an event contributes neither
  a deadline nor an interval cap until an event schedules it again. The worker checks exit eligibility only when no
  scheduled work keeps it alive.
- `src/runtime/automation/runner.rs` owns `RuntimeCore` and the last power-plan rule
  context. `runner/power_plan_control.rs` gathers rule
  inputs, calls the decision engine once and reconciles the result through the
  shared controller. It confirms By CPU Load holds on unchanged plans and
  prepares Action Log details only for switches and failures.
  `runner/priority_control.rs` groups the seven automatic Priority Control
  managers. `priority_compound/` coordinates Process Priority and Efficiency
  Mode. It turns selections into claims, passes completed handoffs to Process
  Priority once and records outcomes. The controller owns both properties,
  their baselines and recovery. At launch settings stay outside these claims.
  `runner/priority_control/release.rs` coordinates pending releases and reports
  their results. Controllers stay on `RuntimeCore` so automatic updates,
  manual actions, Adaptive Engine, and shutdown share the same owners.
  `runner/resource_thresholds.rs` coordinates Resource Thresholds actions
  within a pass. `wake.rs` handles the shared wait and input hooks,
  `status.rs` publishes status and `requirements.rs` defines feature
  requirements and refresh intervals.
- Host selects the recovery modes before normal startup. With `recovery-smoke`, the
  [scenario driver](../src/recovery_smoke_driver.rs) dispatches verified fixture requests
  and coordinates the Runtime command and App shutdown sequence. [Fixture operations](../src/backend/crash_recovery/smoke.rs)
  stay in Control, including target verification, helper operations and process placement.
  The [subprocess tests](../tests/recovery_smoke.rs) choose failure order, manage their own
  parent process through the standard child API and verify the result.
  Their [test-only Control adapter](../tests/fixture_control/mod.rs) seeds CPU Sets on its own
  disposable child and checks the helper's path and creation time before retaining a termination
  handle. Neither operation accepts a caller-supplied process handle.
- `src/backend/crash_recovery.rs` owns the watchdog lifecycle and native restoration.
  The active mode creates one client. The production controllers share its protected state.
  Host supplies a diagnostic callback at startup and owns logger initialization and flushing.
  The callback carries events only. It grants no access to the pipe, native handles or journal.
  `src/backend/crash_recovery/transport.rs` handles ordered pipe requests, replies,
  timeout diagnostics and connection blocking. `src/backend/crash_recovery/journal.rs` groups entries
  by target and property, compacts committed changes and determines the baseline
  to restore. Pending intents stay separate until replay.
  Only Control may record, settle or forget recovery entries. The architecture checker rejects
  direct and aliased journal mutations from Runtime and Host, even though both may use other
  Control interfaces for status or lifecycle management.
- `src/foreground/process_list.rs` owns live Process List observations and the
  per-refresh account cache. Display refreshes share the basic snapshot reader
  in `src/platform/windows/basic_snapshot.rs` with foreground ancestry and
  Instance Limits counts. Each caller applies its own name handling to raw records.
  Confirmed tree actions and Instance Balancing take fresh Toolhelp snapshots.
  `src/foreground/process_list/installed_guard_candidates.rs`
  adds installed Process Guard candidates without granting control access.
- `src/application/process_list_values/sampling.rs` combines resource samples
  with requested GPU readings and calculates CPU usage across consecutive
  snapshots. A PID must match the same creation time in both samples.
  The UI reader owns the sampler's lifetime. On the first GPU-enabled read
  it can deliver rows before the counters finish opening. One request remains
  outstanding until the GPU Memory response arrives, even when empty.
  `src/ui/process_list/live.rs` owns row presentation and interaction.
- [Application](../src/application/process_list_values/commands.rs) refreshes selections
  by PID and creation time, checks action eligibility and prepares typed requests.
  The menu borrows suspension status for the selected generation. Desktop confirms
  Stop and Stop Tree and uses the existing action job for dispatch and replies.
  Validate every selected root before recording Stop Tree intent. Then take a fresh
  tree snapshot. Runtime and Control still verify targets independently of the display.
- The [plan catalog](../src/platform/windows/power_plan_catalog.rs) reads scheme identity
  and managed-plan markers. Application supplies rule editors with user plans only.
  Enumeration grants no authority to activate, tune, restore or delete a plan.
- The [priority request](../src/application/process_list_values/priorities.rs) binds
  the saved column selection and access settings to a generation. The
  [observation plan](../src/runtime/observations/process_list.rs) filters rows by
  session and creation time and requests typed values through `PriorityReader`.
  A refresh owns its [Windows property reader](../src/platform/windows/process_properties.rs)
  and lazy thread inventory. Only values reach the UI. Immediate Action calls
  `read_current` separately, and a controller checks each target again before a write.
- `src/features/priority_control.rs` shares automatic target eligibility across all
  seven Priority Control features. Thread Priority uses the observed session and
  checks access per thread. Process Priority keeps its guarded path check.
  Each controller revalidates identity and permissions before making changes.
  Policy chooses eligible targets and preservation from the pass observations.
  A pause discards the whole selection before any new claim is dispatched.
  The [compound managers](../src/runtime/automation/priority_compound.rs)
  coordinate Process Priority and Efficiency Mode. Policy selects handoff
  candidates and the scope of access denials. Audio evidence stays lazy until
  after suppression checks. The [historical replay](../scripts/architecture/compare_priority_efficiency.ps1)
  compares the original migration at `7fe6ddff` with its predecessor, before the
  later withdrawal and verification fixes.
  `src/features/priority_control/classification.rs` assigns foreground, visible
  window, and background tiers and applies child protection. An unavailable
  service list blocks defaults while leaving explicit path rules available.
  `src/runtime/observations.rs` shares foreground and visible-window matches
  across Priority Control, CPU Sets (Soft), Processor Affinity (Hard), CPU Limiter
  and Memory Trim within a pass. Reuse requires the same fully enriched catalog row and
  exact image path. Partial catalogs and paths queried on demand bypass the
  cache. The focused app's row number is a hint. Each lookup checks the PID
  and resolves the path from the current row. The worker reads its own Windows session ID once when needed and
  retries an unknown session on the next pass. Target checks remain independent.
- [Shared selection](../src/features/priority_control/reconciliation.rs) decides
  which I/O Priority, GPU Priority and Dynamic Priority Boost checks can be reused.
  [Runtime](../src/runtime/automation/priority_reconciliation.rs) retains active keys
  before suppressing retries so an existing claim keeps its recovery record.
  Memory Priority carries the chosen preservation rule into dispatch. Thread
  Priority selects the processes that need discovery before the controller
  opens its lazy inventory. [Failure reporting](../src/runtime/automation/priority_failures.rs)
  records each result without treating missing identity evidence as a failed write.
  [The five-policy replay](../scripts/architecture/compare_priority_selection.ps1)
  compares ordered claims, snapshots and verification deadlines without issuing writes.
  [GPU restrictions](../src/features/priority_control/gpu_priority/restrictions.rs)
  follow confirmed live instances. [Skip logging](../src/runtime/automation/gpu_priority/skip_log.rs)
  separates informational results from warnings.
  `src/platform/windows/process_properties/gpu_priority.rs` owns the D3DKMT getter
  and status classification. `src/platform/windows/gpu_priority.rs` owns the setter
  and the graphics restriction probe.
  The controller owns live state and recovery.
- `src/control/power_plan.rs`: sole automatic power-plan mutation owner, including ordinary and temporary Adaptive
  plan baselines, verification, recovery sequencing, compensation, and release.
- `src/control/process.rs` constructs the operation-specific `ProcessCommand`.
  Its Control adapter in `src/platform/windows/process_command.rs` enters the same
  `src/platform/windows/verified_process.rs` verifier used for reads. It checks identity and access
  on the acquired handle.
  [Priority controllers](windows-priority.md) own claims, baselines, rollback and release.
  Each file below pairs a controller in `src/control/` with a writer in
  `src/platform/windows/` and a reader in `src/platform/windows/process_properties/`.

| File | Ownership boundary |
| --- | --- |
| [`priority_efficiency.rs`](../src/control/priority_efficiency.rs) | Roll back Process Priority and Power Throttling together for Efficiency Mode. |
| [`dynamic_priority_boost.rs`](../src/control/dynamic_priority_boost.rs) | Keep boost queries and writes in the adapter. |
| [`thread_priority.rs`](../src/control/thread_priority.rs) | Key claims by process identity, thread ID, and thread creation time. The adapter enumerates threads and owns native handles. |
| [`memory_priority.rs`](../src/control/memory_priority.rs) | Preserve unknown raw baselines across class conversion. |
| [`io_priority.rs`](../src/control/io_priority.rs) | Preserve unknown raw baselines. The adapter owns NT declarations, information classes, and status handling. |
| [`gpu_priority.rs`](../src/control/gpu_priority.rs) | Keep D3DKMT calls and NTSTATUS classification in the adapter. |

### Processor placement and topology

- [Static placement](../src/runtime/automation/static_placement.rs) runs CPU Sets (Soft) and Processor
  Affinity (Hard) with separate owner state. [Selection](../src/features/cpu_control/cpu_allocation/selection.rs)
  chooses targets from the current observations. Runtime requests topology only for selected targets or
  outstanding work. [CPU Allocation](../src/features/cpu_control/cpu_allocation.rs) filters Hard rules
  against Soft reservations and identifies explicit rules across power profiles.
- [Generation policy](../src/features/cpu_control/cpu_allocation/generation.rs) orders background, foreground
  and fallback targets. It computes the exact keys to retain from confirmed results, pending cleanup and
  inventory failures. Each owner has separate retry history. [Runtime](../src/runtime/automation/placement_generation.rs)
  supplies the clock, shares one CPU Set inventory across the generation and sends claims and withdrawals
  to the same coordinator. A changed zone generation or explicit invalidation cancels the three-second backoff.
- `src/control/cpu_allocation.rs` arbitrates all [placement claims](#safety-invariants).
  [`instance_balancing.rs`](../src/control/cpu_allocation/instance_balancing.rs) and `eligibility.rs` guard
  [Instance Balancing](runtime-cpu.md#instance-balancing-eligibility-and-pools).
  [Runtime](../src/runtime/automation/instance_balancing.rs) checks retained membership and eligibility
  every second, including in the tray. [Policy](../src/features/cpu_control/instance_balancing.rs)
  qualifies cohorts and assigns whole cores by [process key](../src/process_values.rs). The key identifies
  a process generation for comparison. Runtime checks the fresh cohort and live member before asking
  the coordinator to apply a share. Global path rules default off in `src/ui/cpu_pages/instance_balancing.rs`.
- `src/platform/windows/process_properties/affinity.rs` reads affinity.
  `src/platform/windows/cpu_allocation.rs` writes affinity and manages process CPU Sets.
  [Windows Reads](../src/platform/windows/cpu_set_inventory.rs) validates system CPU Set mappings
  for independent preview and control requests. `cpu_allocation/topology.rs` validates
  packed native records. `src/cpu_topology.rs` exposes read-only group, core, efficiency, NUMA and cache facts,
  validated saved signatures and checked group-0 projections.

### Process actions, timers, and suspension

- [Memory Trim policy](../src/features/watchdog/memory_trim.rs) evaluates saved selector matches,
  focus and visibility, pressure, idle time, cooldown and the attempt limit.
  [Runtime](../src/runtime/automation/memory_trim.rs)
  gathers evidence, submits eligible targets to the controller and records outcomes in Action Log.
  [Model](../src/memory_trim_values.rs) defines the process sample, status, readback and snapshot values.
- `src/control/memory_trim.rs` and `src/control/process_termination.rs` validate irreversible queued commands and
  return typed results. Stop Tree preserves captured roots through confirmation. Abort on changed roots. Accept
  parent edges only with known creation times and children no older than parents.
- `src/control/timer_resolution.rs` owns WinMM capabilities, period changes, exact begin/end pairing, shutdown and
  Drop cleanup. [Timer Resolution policy](../src/features/advanced_controls/timer_resolution.rs) selects
  the period and release reason. [Runtime](../src/runtime/automation/timer_resolution.rs) sequences capability
  reads, release and acquisition and records confirmed transitions.
- [Instance Limits](../src/features/watchdog/instance_limits.rs) selects enabled rules, groups counts
  per installation and qualifies incidents. [Runtime](../src/runtime/automation/instance_limits.rs)
  coordinates the worker and rejects stale batches. [Control](../src/control/instance_limits.rs)
  keeps the verified handles, exposing only counts and paths for this pass. Instance Balancing still
  acquires its own placement evidence. [Model](../src/process_values/instance_limits.rs) carries counts.
- [Resource Thresholds](../src/features/watchdog/resource_thresholds.rs) selects the observation scope and
  owns incident continuity, responses and [action eligibility](../src/features/watchdog/resource_thresholds/actions.rs).
  [Runtime](../src/runtime/automation/resource_thresholds.rs) supplies one pass of observations and
  [dispatches](../src/runtime/automation/runner/resource_thresholds.rs) intents after checking current settings.
  A captured target identifies a generation. Only the existing controllers authorize and perform changes.
- [Sleep Prevention policy](../src/features/watchdog/sleep_prevention.rs) matches eligible generations,
  retains or withdraws accepted claims on incomplete evidence, and combines temporary deadlines with app rules.
  [Runtime](../src/runtime/automation/sleep_prevention.rs) coordinates catalog enrichment, suspension evidence,
  event coverage and logging. [Control](../src/control/sleep_prevention.rs) owns the single Windows request
  object. The editor receives [status and timer values](../src/process_values/sleep_prevention.rs).
  [Application](../src/application/sleep_prevention.rs) supplies a narrow temporary request interface and
  converts the deadline to local time for display. Its [command reply](../src/application/command_reply.rs)
  converts Runtime errors inside the existing UI job, including a disconnected worker.
- [App Suspension policy](../src/features/watchdog/app_suspension.rs) decides
  [eligibility](../src/features/watchdog/app_suspension/targets.rs), grace,
  thaw deadlines and [wake thresholds](../src/features/watchdog/app_suspension/wake.rs).
  [Runtime](../src/runtime/automation/app_suspension.rs) supplies one pass timestamp,
  coordinates [target evidence](../src/runtime/automation/app_suspension/targets.rs)
  and [wake sampling](../src/runtime/automation/app_suspension/wake_activity.rs),
  and reports [status](../src/process_values/app_suspension.rs). [Observe](../src/runtime/observations/tcp_activity.rs)
  compares per-connection counters. [Windows reads and enrollment](windows-suspension.md#app-suspension-implementation)
  have separate owners.
- [CPU Limiter policy](../src/features/cpu_control/cpu_limiter.rs) resolves per-tier caps,
  rule specificity, power-profile equivalence and verified ancestry. Its [affinity policy](../src/features/cpu_control/cpu_limiter/affinity.rs)
  evaluates eligibility, qualification, confirmed holds and cooldown. [Runtime](../src/runtime/automation/cpu_limiter.rs)
  obtains evidence, dispatches duty targets and coordinates [affinity claims](../src/runtime/automation/cpu_limiter/affinity.rs)
  through CPU Allocation. [Status values](../src/process_values/cpu_limiter.rs) are shared with the editor.
- `src/control/suspension.rs` arbitrates [shared freeze transactions](windows-suspension.md#freeze-and-release).
  Feature managers handle rules, grace, wake and reporting. CPU time matches immediately.
  `src/control/cpu_limiter.rs` owns one duty-cycle worker. Host supplies the suspension
  cleanup reporter at construction. Reports never release ownership or authorize a retry.
- Under `src/platform/windows/`, `job.rs` manages creation, assignment and membership, `suspension.rs` owns the
  freeze layout and writer, and `cpu_limiter.rs` owns timer and command event.

### Background services and feature policy

- In
  `src/runtime/automation/keep_running/`, `observations.rs` verifies retained
  members and checks all rule pairs for file or process conflicts. `launch.rs`
  scans again before preparation and before reserving a launch. The coordinator
  retains unresolved operations even after rule removal. Native calls never
  hold the shared intake lock.
- `src/backend/self_power.rs` verifies, compensates and restores process-lifetime tray priority and throttling
  independently of UI and automation. Only `src/platform/windows/self_power.rs` accesses native self-power state.
  No crash journal.
- `src/backend/update_checker.rs` fetches and validates the two-channel GitHub Pages
  manifest. `src/ui/settings_pages/updates.rs` owns the shared result, worker and
  manual cooldown. The separate [manifest generator](../.github/update-manifest/src/main.rs)
  runs only in the [publication workflow](../.github/workflows/updates.yml).
- [Power Plan Control input requirements](../src/rules/power_plan_inputs.rs) determine
  which ordinary rules need observations. Runtime schedules the reads. The
  [decision engine](../src/rules/decision_engine.rs) uses the same executable comparison
  as By Focus preview, then orders qualified choices and determines when missing input
  blocks a handoff. A missing clock can defer a pass before reconciliation.
  [Control](../src/control/power_plan.rs) applies a hold to the temporary owner confirmed
  by readback. Resolving a pending switch can change that owner.
- On an active-plan read error, [cached choice policy](../src/rules/power_plan_choice.rs)
  tests the selected rule against available evidence and edited settings. Runtime
  supplies the effective profiles, time, activity and lazy access to the cached
  foreground path and Running App result. It clears invalid context and logs the error.
- [By Running App](../src/features/power_plan_control/by_running_app.rs) asks Observe
  for session and verified image evidence only for plausible candidates. The
  [Windows providers](../src/platform/windows/observation_sources.rs) retain creation-time
  checks. Preview uses a separate pass. Never substitute a cached image for a fresh read.
- Keep CPU Sets (Soft) and Processor Affinity (Hard) distinct throughout settings, status and logging. CPU Limiter
  uses shared suspension for CPU time and allocation for load-triggered affinity.
- [Adaptive Engine policy](../src/features/cpu_control/adaptive_engine_process.rs) ranks candidates, applies
  pressure thresholds and selects processor masks. [Episode decisions](../src/features/cpu_control/adaptive_engine_process/episodes.rs)
  distinguish restarting qualification from discarding a verified hold. [Runtime](../src/runtime/automation/adaptive_engine.rs)
  samples the current workload and coordinates priority and placement. Its `restraint.rs` checks pending cleanup
  before replacement and returns the coordinator's exact-instance confirmation to Policy.

### Observations and Windows integration

- [Process values](../src/process_values.rs) hold a catalog row, foreground identity and timed
  resource samples. These are shared Model values. Existing imports from `foreground` and `cpu`
  refer to the same definitions. A PID or a sampled capability never grants permission to act.
- [Windows read providers](../src/platform/windows/observation_sources.rs) bind the functions for
  each new pass. Construction takes no sample. `src/foreground/process_list.rs` owns catalog,
  ancestry and verified path reads. `src/foreground/active_window.rs` inspects windows.
  `src/cpu.rs` reads system counters and processor counts.
- [CycleObservations](../src/runtime/observations.rs) caches requested facts and failures for
  one pass. [Catalog facts](../src/runtime/observations/catalog_facts.rs) cache built-in names
  and interactive status only for exact, enriched rows. Policy decides what those facts permit.
- [Window ownership](../src/runtime/observations/window_owners.rs) protects owner PIDs and
  verified sibling paths. [Priority visibility](../src/runtime/observations/priority_windows.rs)
  carries only complete history into a focus change. App Suspension and Adaptive Engine can
  take separate snapshots without reading or replacing that history.
- [CPU history](../src/runtime/observations/cpu_history.rs) requires consecutive observations
  of the same process generations. Missing samples clear continuity. Each consumer keeps its
  own history. Normalization requests the processor count only for a matching pair.
- [Metric values](../src/metric_values.rs) belong to Model. Dashboard, preview and automation
  share the snapshot types and gap limit. Each reader owns its sampling history.
- Observe computes [CPU intervals and frequencies](../src/runtime/observations/cpu_samples.rs)
  and [Dashboard and process I/O rates](../src/runtime/observations/dashboard_samples.rs)
  from supplied counters, identities and timestamps. It also checks page arithmetic,
  maps charging status and decides when a gap invalidates a sample.
- Winread owns the [processor queries](../src/cpu.rs) and
  [Dashboard providers](../src/backend/dashboard_metrics.rs). It validates the processor
  index domain and network interface flags and manages native counters, handles and tables.
  A processor group change resets both the active query and its history. A process entry
  keeps its I/O history with the optional handle so eviction removes both together. Reopening
  the handle requires a matching creation time to reuse the counters.
- The [reader](../src/ui.rs) uses one [DashboardMetrics](../src/application/dashboard_values.rs)
  per reader lifetime. Application composes the providers and resets their baselines
  after a gap. The [processor grid](../src/ui/cpu_pages/processor_grid.rs) still
  requests live clocks directly. Review inferred method calls as well as constructors.
- [Input tracking](../src/activity/input_tracker.rs) owns the event values and timestamps.
  [Activity observation](../src/runtime/observations/activity.rs) classifies supplied idle
  duration against the timeout and preserves unavailable input.
  Runtime owns [hook lifetime](../src/activity/input_hook.rs). [Runtime tests](../src/runtime/observation_tests.rs)
  exercise managers, native reads and the live profiler without importing them into Observe.
- `src/backend/tray.rs`: native tray behavior.
- [Advanced controls](../src/ui/advanced_controls.rs) renders the registry values and sends explicit
  user requests to [Win32 Priority Separation](../src/application/win32_priority_separation.rs).

## Navigation

`PAGE_SECTIONS` in `src/application/navigation.rs` defines the workspaces in the top navigation row.
Selecting a workspace opens its landing page. Workspaces with child pages show their destinations in a contextual
list to the left of the editor. Editor tabs show views within the selected page.

Dashboard opens at startup. See [PAGE_SECTIONS](../src/application/navigation.rs) for the current workspace order
and child pages. Settings → Diagnostics and the Experimental shortcuts share Interrupt Timing and the offline
[Frame Report](design-settings.md#frame-report). Its [importer](../src/application/frame_report.rs)
feeds separate timelines to [Policy](../src/features/frame_report.rs). The
[report values](../src/metric_values/frame_report.rs) carry no process authority.

Keyboard Shortcuts separates in-app Search and numbered workspace bindings from system-wide actions. Show Winderust
and the master toggle have their own group. Feature shortcuts and tray switches save only the targeted flag for its
scope, preserving unrelated drafts. Notifications contains the Windows master switch and per-feature switches.

Keep navigation changes in `Page`, `PAGE_SECTIONS`, labels, locale files, and the page dispatch in
`src/ui/workspace.rs` together.
