# Architecture

Winderust is a mechanism-centered modular monolith with one application process,
one optional automation worker, and one typed owner for each Windows mechanism.
UI and feature code express intent. Controllers and their narrow Windows adapters
own live mutations.

```text
Windows events / UI intent / persisted settings
                    |
                    v
                Workspace
          /         |          \
 SettingsEditor  read models  typed commands
                                |
                                v
                          RuntimeHandle
                                |
                     wake state + scheduler
                                |
                                v
                           RuntimeCore
                  /             |             \
         observations      feature policy    replies
                                |
                                v
                    typed mechanism controllers
                       /                    \
              Windows adapters          RecoveryClient
                                              |
                                              v
                                   independent watchdog
```

## Responsibilities

- The CPUI `Workspace` owns composition, dialogs, navigation, Process List
  presentation, and local read models.
- `SettingsEditor` is the only settings draft, revision, persistence, import, and export boundary.
- `RuntimeHandle` owns worker lifecycle, event sources, typed commands, and published status.
- `RuntimeCore` owns reconciliation order, shared observations, controller composition, and
  shutdown.
- Keep Running has one bounded native-launch worker. In
  `src/runtime/automation/keep_running/`, `observations.rs` verifies retained
  members and checks all rule pairs for file or process conflicts. `launch.rs`
  scans again before preparation and before reserving a launch. The coordinator
  retains unresolved operations even after rule removal. Native calls never
  hold the shared intake lock.
- Instance Limits uses one fresh read-only process catalog per pass, a control-layer
  safety adapter, and a pure incident manager. The collector retains exact observed
  members and their live handles; the count adapter drops them before publishing
  runtime status. Its own one-second scheduler domain
  remains active in the tray; it has no mutation or recovery ownership.
- Feature managers own rules, target selection, timers, hysteresis, suppression, status, and
  Action Log policy.
- Typed controllers own exact identities, claims, baselines, precedence, verification,
  compensation, and restoration.
- `src/platform/windows/` owns raw Win32, NT, and WDK calls, handles, buffers, and native state
  conversion.
- `RecoveryClient` and the watchdog independently replay externally persistent temporary state
  after an abnormal exit.

Closing to the tray hides the CPUI window. Restoring reveals the same window.
The CPUI update callback handles tray commands while the window is hidden.
Navigation, settings drafts, and background owners remain alive. The Dashboard reader and
Process List snapshot are released while hidden and recreated on restore. The
tray owns a separate hidden top-level window and message thread for notifications, menu actions,
Explorer restart recovery, and duplicate-launch restore requests. Explicit
application exit shuts down automation and performs managed-state restoration.

Process enumeration and presentation remain a read-side query. A query result can suggest a
target, but every mutation reopens and revalidates the exact process or thread identity.

## State classes

- Temporary process and thread state belongs to a typed controller with baseline capture, a
  watchdog journal, verification, and reverse clean release.
- Automatic power-plan state belongs to `PowerPlanController`, including the first baseline,
  verified switching, managed-plan cleanup, and watchdog recovery.
- Process-lifetime state belongs to Sleep Prevention, Timer Resolution, or the Winderust self-power controller. It
  has explicit clean release, with process teardown as the forced-exit boundary.
- Persistent configuration belongs to `SettingsEditor` or a typed application service. It uses
  explicit user intent and readback without temporary claims or recovery entries.
- Irreversible commands use typed command controllers with complete safety preflight and
  per-target results, without a fictional baseline.

## Safety invariants

- A reversible mutation requires a captured pre-Winderust value bound to the validated identity.
- Process identity uses PID, creation time, and absolute executable path; thread identity also
  includes thread ID and creation time.
- Cross-session settings govern new acquisition, never release of state Winderust already owns.
- Critical, protected, inaccessible, or unverifiable targets fail closed.
- Temporary externally persistent writes follow Begin, apply, verify, then Commit. Clean release
  runs in reverse application order; the watchdog independently replays committed state after a
  crash or forced termination.
- External changes break Winderust ownership instead of being overwritten during restoration.
- Process List reversible actions use the same RuntimeCore controllers as automatic policy and
  may be superseded by a later automatic reconciliation.
- CPU allocation has one coordinator with this precedence: CPU Sets (Soft), Processor Affinity
  (Hard), guarded Instance Balancing, CPU Limiter, then Adaptive Engine.
- App Suspension and CPU Limiter's CPU time method share one Job Object suspension controller. Their independent
  claims combine into one effective frozen state, so releasing either feature cannot thaw the
  other feature's claim.
- CPU Limiter keeps that Job Object path primary. Only an incompatible existing-job result selects
  its private exact-thread fallback; App Suspension remains Job-only. The fallback owns one
  suspend-count increment per exact thread and uses the same limiter worker and schedule.
- While a valid CPU Limiter rule is active, target refresh and process appearance discovery remain
  at one second even when Winderust is hidden or Adaptive Engine saver cadence is active.
- Process Priority and Power Throttling share one compound controller so Efficiency Mode cannot
  leave a half-applied state.

## Structural enforcement

`scripts/check_architecture_ownership.ps1` is the executable ownership boundary. It rejects raw
managed mutations outside approved Windows adapters and recovery mirrors, feature- or UI-owned
restoration state, duplicate runtime owners, and persistent or irreversible operations routed
through temporary recovery.

Architecture changes must keep the ownership scan, formatting, strict Clippy, locked tests,
legacy naming scan, and Graphify index green. Migration history and completed phase evidence
remain available in Git history rather than in the active documentation set.

## Source map

- `src/main.rs`: app entry, single-instance guard, elevation, and runtime startup.
- `src/ui/workspace.rs` owns CPUI composition, page dispatch and settings
  publication. `src/ui/workspace/exit.rs` handles Exit confirmation, runs cleanup
  on a worker and keeps the result across redraws. `src/ui/lifecycle.rs` owns native window and
  tray integration. Page editors, telemetry presentation, and the Process List
  live in sibling modules. Runtime work goes through typed commands and services.
- `src/ui/power_pages.rs` and `src/ui/cpu_pages.rs` route their workspace pages
  to feature editors in `power_pages/` and `cpu_pages/`.
- Shared CPUI controls live in `src/ui/widgets.rs` and `inputs.rs`.
  `table.rs` owns table presentation, `rule_picker.rs` owns executable selection,
  `icons.rs` loads icons, and `job.rs` bridges background work to the UI.
- `src/ui/preview.rs`: read-only Dashboard preview. It opens before elevation
  and runtime startup and uses the shared telemetry and presentation helpers.
- `src/application/process_rules.rs`: shared rule-construction helpers.
- `src/application/shutdown.rs` coordinates explicit Exit and cleanup when the
  workspace returns. It drains the runtime before finishing recovery, attempts
  both steps even if the first fails and reports both errors.
- `src/application/navigation.rs` owns pages, section grouping, labels, search,
  and history. Its `feature_toggles!` list maps each switchable page to one
  settings field. Navigation, tray switches, and keyboard shortcuts use the
  generated read and write accessors. Profile selection stays with the caller.
- `src/runtime/benchmark.rs` and `src/runtime/benchmark/`: optional runtime
  measurement and CPU Limiter benchmark entry points.
- `src/config/settings.rs` assembles the persisted settings and their defaults.
  Within `src/config/settings/`, `power_plan_control.rs`, `app_suspension.rs`,
  `memory_trim.rs` and `sleep_prevention.rs` own their feature types and rules.
  `validation.rs` coordinates shared persistence checks and UI limits.
- `src/config/storage.rs`: config path, TOML load/save/import/export.
- `src/application/settings.rs`: `SettingsEditor`, the sole settings draft/revision/persistence and
  startup-intent application boundary. `src/application/win32_priority_separation.rs` and
  `src/application/advanced_power_plan_tuning.rs` own their explicit persistent Windows
  operations and typed staged errors; neither is temporary managed or crash-recovery state.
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
  delay all bound the wait. The worker checks exit eligibility only when no
  scheduled work keeps it alive.
- `src/runtime/automation/runner.rs` owns `RuntimeCore` and power-plan policy
  state. `runner/power_plan_control.rs` gathers rule
  inputs, calls the decision engine once and reconciles the result through the
  shared controller. It confirms By CPU Load holds on unchanged plans and
  prepares Action Log details only for switches and failures.
  `runner/priority_control.rs` groups the
  seven automatic Priority Control managers and their update entry points.
  `runner/priority_control/release.rs` coordinates pending releases and reports
  their results. Controllers stay on `RuntimeCore` so automatic updates,
  manual actions, Adaptive Engine, and shutdown share the same owners.
  `runner/resource_thresholds.rs` coordinates Resource Thresholds actions
  within a pass. `wake.rs` handles the shared wait and input hooks,
  `status.rs` publishes status and `requirements.rs` defines feature
  requirements and refresh intervals.
- `src/backend/crash_recovery.rs` owns the watchdog lifecycle and native restoration.
  `src/backend/crash_recovery/transport.rs` handles ordered pipe requests, replies,
  timeout diagnostics and connection blocking. `src/backend/crash_recovery/journal.rs` groups entries
  by target and property, compacts committed changes and determines the baseline
  to restore. Pending intents stay separate until replay.
- `src/foreground/process_list.rs` owns live Process List observations and the
  per-refresh account cache. `src/foreground/process_list/installed_guard_candidates.rs`
  adds installed Process Guard candidates without granting control access.
- `src/application/process_list_values/sampling.rs` combines resource samples
  with requested GPU readings and calculates CPU usage across consecutive
  snapshots. A PID must match the same creation time in both samples.
  The UI reader owns the sampler's lifetime. `src/ui/process_list/live.rs`
  owns row presentation and interaction.
- `src/backend/self_power.rs`: process-lifetime self-power controller and retry
  watcher, independent of the automation worker and GUI lifetime.
- `src/control/power_plan.rs`: sole automatic power-plan mutation owner, including ordinary and temporary Adaptive plan baselines, verification, recovery sequencing, compensation, and release.
- `src/features/priority_control.rs` shares automatic target eligibility across all
  seven Priority Control features. Thread Priority uses the observed session and
  checks access per thread. Process Priority keeps its guarded path check.
  Each controller revalidates identity and permissions before making changes.
  `src/features/priority_control/classification.rs` assigns foreground, visible
  window, and background tiers and applies child protection. An unavailable
  service list blocks defaults while leaving explicit path rules available.
  `src/runtime/observations.rs` shares visible-window membership for the same
  catalog row and image path within a single pass. Paths queried on demand
  bypass the membership cache.
  `src/features/priority_control/reconciliation.rs` selects targets for I/O
  Priority, GPU Priority, and Dynamic Priority Boost. A focus-dependent rule can
  pause the whole pass before any claim changes. Suppressed instances stay in
  the active set while their next attempt is deferred.
  `src/features/priority_control/failures.rs` shares retry suppression and
  failure reporting. Each manager classifies its own controller outcomes.
  `src/features/priority_control/gpu_priority/restrictions.rs` tracks confirmed
  restrictions using the existing process inventory. No process handles are cached.
  `src/features/priority_control/gpu_priority/skip_log.rs` collects GPU Priority
  skip details and reports informational skips separately from warnings.
- `src/control/process.rs`: exact process-instance identity and shared
  process-control safety boundary. `src/control/dynamic_priority_boost.rs`,
  `src/control/thread_priority.rs`, `src/control/io_priority.rs`, and
  `src/control/gpu_priority.rs`, and `src/control/memory_priority.rs` are the
  sole live state, baseline, owner, compensation, and clean-release controllers
  for their properties. Dynamic Priority Boost's query/set calls are isolated in
  `src/platform/windows/dynamic_priority_boost.rs`; its controller still owns the
  complete recovery transaction.
  Memory Priority's raw class conversion and query/set calls are isolated in
  `src/platform/windows/memory_priority.rs`; its controller preserves unknown raw baselines and
  owns the recovery transaction.
  GPU Priority's D3DKMT calls, NTSTATUS classification and read-only graphics
  restriction probe are isolated in `src/platform/windows/gpu_priority.rs`.
  The controller owns live state and recovery.
  I/O Priority's NT declarations, information class, calls, and status classification are isolated
  in `src/platform/windows/io_priority.rs`; its controller preserves unknown raw baselines.
  Thread Priority's enumeration, raw thread handle operations, identity reads, and priority
  query/set calls are isolated in `src/platform/windows/thread_priority.rs`; its controller owns
  exact process/thread identities and the recovery transaction.
  `src/control/priority_efficiency.rs` jointly owns Process Priority and process
  Power Throttling so compound Efficiency Mode transitions share one rollback
  boundary. `src/platform/windows/priority_efficiency.rs` owns their raw priority-class and
  Power Throttling constants, conversion, queries, and writes. Policy remains in the matching
  feature modules. Thread Priority
  keys ownership by exact process identity plus thread ID and thread creation
  time.
- `src/control/cpu_allocation.rs`: sole live CPU Sets and process-affinity baseline, claim
  arbitration, compensation, and clean-release boundary for CPU Sets (Soft), Processor Affinity
  (Hard), guarded Instance Balancing, load-triggered affinity, and Adaptive Engine CPU allocation.
  Its precedence is CPU Sets (Soft) > Processor Affinity (Hard) > Instance Balancing > CPU Limiter > Adaptive Engine.
  Adjacent `instance_balancing.rs` and `eligibility.rs` enforce the guarded backend contract.
  `src/features/cpu_control/instance_balancing/` owns deterministic whole-core planning
  and stable-cohort qualification. `src/runtime/automation/instance_balancing.rs`
  connects retained exact membership, fresh eligibility and group application on a
  dedicated one-second visible/tray cadence. Its global configuration defaults off;
  `src/ui/cpu_pages/instance_balancing.rs` edits shared executable-path rules under CPU Control.
  `src/platform/windows/cpu_allocation.rs` owns the raw affinity/CPU Set query and write calls plus
  packed system CPU Set topology conversion.
- `src/cpu_topology.rs`: validated, canonical read-only processor-group, core,
  efficiency, NUMA, and cache facts with exact group-qualified selection resolution
  and checked group-0 projection for Processor Affinity (Hard) and Adaptive Engine.
  Saved selections retain group-qualified members and an exact validated topology signature.
  `src/platform/windows/cpu_allocation/topology.rs` owns native topology capture
  and packed-record validation; topology discovery grants no mutation authority.
- `src/control/memory_trim.rs` and `src/control/process_termination.rs`: sole
  irreversible working-set trim and process-termination adapters. They use the
  bounded runtime command queue, exact process-instance validation, current
  cross-session policy, and typed completion results; they intentionally have
  no recovery or restoration ownership. Stop Tree keeps its captured exact
  roots through confirmation, aborts if a root instance changes, and accepts a
  numeric parent edge only when both creation times are known and the child is
  not older than the parent.
- `src/control/timer_resolution.rs`: sole WinMM capability/query and process-lifetime request
  boundary. It owns the active period, exact begin/end pairing, switching, explicit shutdown, and
  Drop backstop; foreground matching and Action Log policy stay in the Timer Resolution feature.
- `src/features/watchdog/app_suspension/targets.rs` matches verified process
  observations to rules and applies the focus and window policy. The chosen
  rule supplies the wake settings for that pass. `wake_activity.rs` samples
  audio and network activity. `app_suspension.rs` coordinates grace periods,
  temporary resumes, suspension requests and reporting.
- `src/control/suspension.rs`: shared App Suspension and CPU Limiter process/job handle,
  freeze/thaw transaction, retry, owner-phase arbitration, and clean-release boundary. Automatic rules,
  App-page Suspend, and Process List Suspend/Resume share its typed RuntimeCore
  routes. Pending compensation and journal cleanup reconcile on later feature
  passes; feature records retain exact creation time and are pruned when the
  controller no longer owns a frozen exact instance. The feature manager owns
  rule/grace/wake/reporting policy only. The CPU time method uses immediate rule matching, while
  `src/control/cpu_limiter.rs` owns its single duty-cycle worker. `src/platform/windows/job.rs`
  owns shared Job Object creation, assignment, and membership; `src/platform/windows/suspension.rs`
  owns freeze/thaw and the compatibility-sensitive layout; `src/platform/windows/cpu_limiter.rs`
  owns the high-resolution waitable timer and command event.
- `src/backend/self_power.rs`: instance-owned composition, verification, compensation, retry, and
  restoration of Winderust's hidden-to-tray process priority and Power Throttling state.
  `src/platform/windows/self_power.rs` is the sole raw current-process query/set adapter; this
  process-lifetime state intentionally has no crash-recovery journal.
- `src/backend/update_checker.rs` fetches and validates the two-channel GitHub Pages
  manifest. `src/ui/settings_pages/updates.rs` owns the shared result, worker and
  manual cooldown. The separate [manifest generator](../.github/update-manifest/src/main.rs)
  runs only in the [publication workflow](../.github/workflows/updates.yml).
- `src/rules/decision_engine.rs`: power-plan decision priority.
- Feature backends use the UI names. CPU Sets (Soft) and Processor Affinity
  (Hard) retain separate settings, pages, rules, status, and Action Log labels;
  `src/features/cpu_control/cpu_allocation.rs` owns their discovery, topology,
  tier selection, and reporting policy, while the typed controller owns the shared
  Windows mechanism and restoration state. CPU Limiter uses shared Job Object freeze/thaw for CPU
  time and the CPU allocation coordinator for load-triggered affinity. Adaptive Engine retains
  pressure, selection, and tuning only.
  Adaptive Engine process sampling and identity helpers live in
  `adaptive_engine_process/process_control.rs`; its Process Priority, Power Throttling,
  and Memory Priority mutations route through typed controllers.
  Within `adaptive_engine_process/`, `observations.rs` gathers pressure and
  foreground data. `eligibility.rs` filters process candidates for each role
  and `sampling.rs` checks CPU samples against process identities.
  `policy.rs` ranks eligible apps and `placement.rs` selects processor limits
  and zones. `restraint.rs` coordinates preflight, release of previous claims
  and verification of new restraint episodes through the shared controllers.

- `src/foreground/`: foreground tracking and read-only process enumeration.
- `src/activity/`: idle detection and input hooks.
- `src/backend/tray.rs`: native tray behavior.
- `src/ui/advanced_controls.rs` and `src/backend/win_registry.rs`: priority-separation
  page/value helpers and registry access, coordinated by the typed application service.

## Navigation

`PAGE_SECTIONS` in `src/application/navigation.rs` defines the workspaces in the top navigation row.
Selecting a workspace opens its landing page. Workspaces with child pages show
their destinations in a contextual list to the left of the editor. Editor tabs
show views within the selected page.

- Dashboard opens at startup and shows system telemetry, the process table,
  and per-process policy controls.
- Watchdog includes Resource Thresholds, Memory Trim, Keep Running, Sleep
  Prevention, Instance Limits, and App Suspension.
- Power Plan Control includes By Focus, By Running App, By CPU Load, By Activity, By Time, Adaptive Processor Power, and Advanced Power Plan Tuning.
- Priority Control includes Process Priority, Efficiency Mode, Thread Priority,
  Dynamic Priority Boost, I/O Priority, GPU Priority, and Memory Priority.
- CPU Control: Adaptive Engine, CPU Limiter, CPU Sets (Soft), Processor Affinity (Hard), Instance Balancing.
- Advanced Controls includes Timer Resolution and Win32 Priority Separation.
- Action Log.
- Settings includes Winderust Behaviour, Language and Appearance, Keyboard
  Shortcuts, Notifications, and Experimental. Keyboard Shortcuts has In App
  Search and editable workspace shortcuts that default to number keys.
  System-wide groups Show Winderust and the master toggle separately from the
  workspace feature toggles. Feature shortcuts use the same settings patch as tray
  switches. The patch saves the targeted flag for its scope and preserves
  unrelated settings drafts. Notifications holds the Windows master switch and
  feature notification switches. Open the Interrupt Timing modal from
  Diagnostics on the Experimental page.
- About.

Keep navigation changes in `Page`, `PAGE_SECTIONS`, labels, locale files, and
the page dispatch in `src/ui/workspace.rs` together.
