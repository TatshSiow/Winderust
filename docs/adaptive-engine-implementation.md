# Adaptive Engine implementation

CPU Control owns Adaptive Engine. Power Plan Control owns Adaptive Processor Power. Both consume foreground demand
from `src/runtime/automation/runner.rs`.

## Components

- `src/application/adaptive_presets.rs` supplies the editor and benchmark. Processor power presets live in
  `src/application/adaptive_processor_power_presets.rs`.
- [Policy](../src/features/cpu_control/adaptive_engine_process.rs) ranks candidates and checks pressure,
  recovery and selection deadlines. Its `placement.rs` validates topology before the optional processor usage
  sample and resolves both masks from that observation. Its `episodes.rs` distinguishes changes that invalidate
  a placement from changes that only restart restraint qualification.
- [Runtime](../src/runtime/automation/adaptive_engine.rs) gathers foreground and background evidence, checks
  role protections and verifies the generation of each CPU sample. Its `restraint.rs` releases obsolete claims
  before replacement. A placement-only hold starts at the sample time only after the shared coordinator verifies
  that exact placement. Losing it requires fresh qualification. Pending restoration can still occupy a slot.
- Follow the [feature map](features.md#cpu-control) for policies and the
  [source map](architecture.md#runtime-and-priority-controllers) for controllers. `src/backend/audio_activity.rs`
  provides the active-audio guard.
- System Bottleneck reports total CPU, busiest logical processor and busiest GPU engine. It pauses in the tray and
  restarts on restore. Policy sampling remains independent.

## Presets

First enable with factory tuning stages Balanced. Save applies changes to the selected source. Built-ins are read-only.
Custom presets capture the three policy switches, both allocation configurations and Exclude service hosts.
Disabled policies remain editable. Matching and application ignore nested Priority Control settings, the master
switch, per-app exclusions and Adaptive Processor Power.

| Preset | Pressure source and threshold | Sample interval | Minimum hot duration | CPU policy |
| --- | --- | ---: | ---: | --- |
| Power Save | System only, 85% | 2.5 s | 2.5 s | Temporary Below Normal and energy-efficient scheduling, up to 4 apps |
| Balanced | System only, 75% | 1.5 s | 1.5 s | Temporary Below Normal with unrestricted placement, up to 4 apps |
| Performance | System or foreground, 60% | 750 ms | First hot sample | 75% foreground zone and an independent 90% background placement fallback, up to 8 candidates |
| Speed | System only, 35% | 500 ms | 500 ms | Temporary Below Normal and an 85% background placement limit during verified restraint, up to 12 apps |

Both placement presets use CPU Sets (Soft). Percentages refer to each eligible app's available pool. Power Save
trades background completion time for efficiency. Performance disables CPU Pressure Restraint and enables
independent zoning. Speed leaves the foreground unrestricted and energy-efficient scheduling off.

| Preset | Hot / recovery (% of one logical processor) | Cooling after minimum hold |
| --- | --- | --- |
| Power Save and Balanced | 10 / 5 | 3 s |
| Performance | 8 / 4 | Release independent placement on recovery |
| Speed | 8 / 7 | 4 s |

See [placement rules](runtime-cpu.md#adaptive-engine-placement-rules) for limiter scope, launch grace and child
affinity, [CPU Pressure Restraint](runtime-cpu.md#cpu-pressure-restraint) for protection and priority, and
[exclusions](runtime-cpu.md#policy-pauses-exclusions-and-status) for selector matching. Process Details shows name
coverage. Edit exclusions on the Exclusions tab. Resource Thresholds can
[restore affinity before restart](runtime-watchdog.md#affinity-restoration-and-notifications).

### Trigger and recovery calculations

- Compare system and foreground demand against machine capacity. With System only below threshold and pressure
  inactive, skip the foreground scan except for zoning, recovery, the first pass after pressure falls or
  independent processor-power demand.
- While pressure and eligibility persist, honor the minimum hold (milliseconds, zero disables). Use the lower of
  recovery and app trigger as cutoff. At the trigger the app stays hot. Independent placement releases at cooling
  onset. Continue tracking through CPU recovery time before releasing priority restraint.
- Each policy ranks eligible candidates independently.
  Both policies add five percentage points to the CPU score for an existing
  selection and break ties by lower process ID. Independent placement
  filters candidates before applying the cap. CPU Pressure Restraint checks
  each ranked target with the controller so a rejected target leaves a slot
  for the next app. Processor placement only applies its cap in the shared
  CPU allocation coordinator.
  Filter explicit placements and apps receiving neither
  placement before capping candidates. Higher-ranked candidates can displace incumbents. Excluded, protected,
  unavailable, overridden or suppressed targets cannot establish competition.
- Follow [Dynamic Resource Zones](runtime-cpu.md#dynamic-resource-zones) for precedence, failures and topology.
  Least Used (All) assigns `ceil(N * (100 - foreground_share_percent) / 100)` background processors and the rest to
  foreground. P/E strategies apply shares within their pools. CPU Sets reserve no cores and can reduce multithread
  throughput. Status reports eligibility, effective counts and incomplete recovery.

### Independent zone settings

`processor_limit_percent`, `background_processor_selection`, `specific_processors`, and
`cpu_allocation_method` belong only to the background limiter. Zoning uses:

```toml
[adaptive_engine_process.dynamic_resource_zone_settings]
foreground_share_percent = 75
background_processor_selection = "least_used"
specific_processors = { processors = [] }
```

Use 1 to 99%. See [zone validation](runtime-cpu.md#dynamic-resource-zones). A load failure preserves the file and
blocks automatic saving. Disable zoning or supply the intended block explicitly.

## Runtime behavior

### Game workload profiles

Open **CPU Control → Adaptive Engine → Game profiles** or search for **Game profiles**.
Search opens the same tab and keeps the selected power source and staged changes.
Choose Plugged In or On Battery and select **Add rule**. Name the profile and enter
or browse to the game's exact executable.
A launcher needs its own entry. New rules start disabled and copy the selected source's
Busy app and App recovery thresholds. Adjust the percentages and check **Enable** to opt in.
**Done** stages the rule. **Save** publishes all staged settings. Cancel leaves the original rule intact.

The editor previews the selected source's base thresholds and the pair that would apply for
a verified foreground match. It explains when the profile has no effect. This preview uses
draft settings and does not query foreground apps, verify a live target or apply changes.

**Status** distinguishes a pass with no background scan from a scan with no Game override.
When a profile matched, Status shows the foreground PID and selected thresholds.
It identifies Process Priority or Efficiency Mode when those claims took precedence
over restraint for a background candidate. Other candidates can still qualify.
If Winderust cannot verify the foreground identity, Status explains why evaluation
paused. Sampling can also pause when audio activity is unavailable.
Check the process rows for verified changes and pending restoration.
The status view reuses the evaluation result and never queries the game.

To check Game priority restoration on Windows, run
`cargo test --locked --bin winderust native_game_profile_withdraws_and_restores_the_owned_worker -- --ignored --show-output`.
The test changes only its disposable child. It supplies focus, process grouping,
CPU samples and power-source observations. It reads the child's actual priority
through repeated loss of power-source evidence, fresh qualification, changes in
focus and a competing claim. A manual Process List priority change must survive
disabling the Game profile. Restore must reject the old restraint value and restore
the original baseline only when the manual value still matches.
Session zero also needs simulated foreground
session evidence. A real game session is still required to measure responsiveness.

For file-based editing, close Winderust before editing `settings.toml` beside the executable,
or edit an exported settings file and import it. Replace the example path with the game's actual path.

```toml
[[adaptive_game_profiles]]
name = "Example game"
enabled = true
executable_path = 'C:\Games\Example\play.exe'
background_app_cpu_threshold_percent = 20
cpu_recovery_threshold_percent = 5
```

Use `[[on_battery.adaptive_game_profiles]]` for an existing separate Battery profile.
Without a Battery settings section both sources use the root settings. Omitting `enabled`
disables an entry. Remove the table or set `enabled = false` to stop using it.
Each source allows one entry per normalized absolute drive or UNC executable path.
Both percentages are required, from 1 to 100, with recovery below the background threshold.
Adaptive Engine presets leave the list intact.

Automation, Adaptive Engine and a CPU process policy must already be enabled. Only
the two thresholds change. The shared Windows watcher handles foreground changes
when an enabled entry differs from saved tuning. Pressure evaluation keeps its
existing cadence. Only a pressure pass with a matching foreground basename requests
the generation-checked path, at most once across all Game entries. A missing
generation, uncertain path or unverified session pauses affected process policies.
Unknown power also pauses them when effective source settings differ.

When By Running App is enabled, a newly matched profile waits for a fresh
selection from the same process list before sampling candidates. This protects
an app that started after the last selection, even if it has no visible window.
Profile changes restart unfinished qualification. Eligible active restraints
keep their original minimum and maximum deadlines. Independent placement holds
and cooling deadlines also survive. Existing protections, launch grace, competition
requirements, explicit placement precedence and controller restoration still apply.
There is no automatic boost, new polling interval or change to processor power tuning.

### Power and process policies

- [Adaptive Processor Power](runtime-power.md#adaptive-processor-power) uses the current source's Base Processor
  Policy on the temporary plan. CPU, foreground, launch and I/O demand select Idle, Responsive, Background Pressure
  or Focus and Launch. Delay downward transitions.
- Power Save, Balanced and Performance replace that source's base policy and reset Background Pressure and Focus
  and Launch boosts. Balanced caps Processor max at 100% plugged in and 95% on battery. Custom tuning transfers
  between sources. Preserve switches and the other source.
- Winderust uses EcoQoS on its low-power path. Check pressure at the configured interval, reconcile even on quiet
  passes and release obsolete roles on foreground or lifecycle wakes. Verify foreground identity. Match candidate
  creation time to the catalog. Without path exclusions, read missing image and counters together, reuse the
  verified path and recheck both identity fields before writing.
- Sampling and Busy time before restraint default independently to one second. Below Normal is the default action.
  Idle can propagate to children. Placement only leaves priorities, hints and parking floors unchanged.
- Pause when idle defaults off. On timeout or unknown session input, release restraint and requalify on resume.
  Independent placement continues. Losing pressure, protection eligibility or required observations withdraws
  priority. Maximum duration expires at the next evaluation and requires fresh qualification without dropping
  restoration retries.
- I/O defaults to Unchanged. Preserve lower baselines and release on restraint end or Unchanged. Energy-efficient
  scheduling defaults off. See [assist precedence](runtime-cpu.md#cpu-pressure-restraint) and
  [unparked floors](runtime-power.md#adaptive-processor-power).

### Demand and placement

- Missing per-process samples or invalid CPU deltas discard that target's old baseline and restraint/recovery
  episode. Re-entry requires a fresh valid interval; skipped/excluded targets cannot retain stale candidate
  tracking.
- Adaptive Engine resets its pressure observations on a delivered Windows suspend/resume event.
- Least-used selection samples its configured All, P-core, or E-core pool. When placement is scoped to CPU Pressure
  Restraint, a load-driven change requires at least three seconds since the current mask was selected and a
  reduction of at least 15 percentage points in average CPU load. Independent placement and Dynamic Resource Zones
  can rebalance when either condition is met. Fixed topology and custom selections do not rebalance. Least-used
  selection requires a fresh load interval after sampling pauses.
- Reduce affinity (Hard) requires one active processor group and uses a stable per-process choice from its captured
  original mask. It leaves at least one logical processor and respects custom default CPU Sets. Both hard methods
  can also preserve an already narrowed affinity. The coordinator restores the original mask and does not overwrite
  an external change during release.

### Exclusions and restoration

- Exclude service hosts reads the local service inventory only when a policy is about to act. If Windows cannot
  read that inventory, Adaptive Engine releases its claims and pauses. Windows can omit services whose status the
  caller lacks permission to read.
- Existing priority, CPU Set, affinity, and power-plan state is restored when its claim is released or Winderust
  shuts down. The watchdog independently restores committed externally persistent state after an abnormal exit.
- Adaptive Processor Power samples foreground workload, aggregate CPU use and per-processor load at its own 500 ms
  cadence, including when all Adaptive Engine CPU policies are off. It reuses the foreground process generations
  and counters when both consumers run in the same cycle. A known foreground workload below 25% and system usage at
  or above 75% select Background Pressure outside Focus and Launch. CPU Pressure Restraint tuning controls priority
  claims.

## Ownership and recovery

See [plan ownership](runtime-power.md#plan-ownership-and-status) and
[managed plan recovery](runtime-power.md#manual-selection-and-managed-plan-recovery). Recover only the current
`Winderust Adaptive` name and description.

## Validation

Run [development checks](development.md#project-basics) and the
[benchmark matrix](adaptive-engine-benchmark.md#validation-hierarchy). Unit tests establish safety. Measure
foreground-only and mixed workloads on target hardware before claiming gains. Package watts alone cannot establish
battery life.

## Deferred

- Thread-level power throttling remains out of scope without a safe owned-thread classifier.
- Job Object CPU caps remain out of scope because of compatibility and nested-job risks.
- Broader media classification should be added only if active-audio protection proves insufficient in real usage.
