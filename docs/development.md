# Winderust development guide

This is the working guide for code changes. Product boundaries live in [Project scope](project-scope.md).

## Branch workflow

`dev` is the validated integration branch. All changes enter through pull requests.
Reserve `main` for [explicitly authorized releases](release-checklist.md) promoted from validated `dev`.
Start each fix, behavior change or feature on a separate branch from `dev` and review it independently.

Keep `restruct` dedicated to the modular monolith migration throughout the roadmap.

1. Open one PR from `restruct` into `dev` at a time. Limit it to a milestone or independently
   reviewable part. Describe the boundary, tests and rollback. While the PR is open, push only
   review corrections and integration updates to `restruct`.
2. Run the [development checks](#project-basics) and verify affected behavior on Windows.
   Require successful Windows CI on the migration push and proposed merge before integrating.
3. Keep `restruct` after merging. Verify CI on the merged `dev` commit. Each merge must leave
   `dev` buildable and functional.
   Roll back a regression through a focused PR and repeat validation. If a direct revert would
   restore a [retired violation](#architecture-checks), restore the behavior within the current boundaries.
4. After each approved merge and whenever relevant changes reach `dev`, fetch `origin`.
   On `restruct`, fast-forward to `origin/dev` when possible or merge it if the branches diverged.
   Push the synchronized branch and check Windows CI. Preserve published history and never force-push.

## Project basics

- Windows-only Rust desktop app.
- Production UI uses CPUI with software rendering.
- Keep the software renderer; do not restore GPUI, WGPU, or vendored renderer code.
- Debug builds optimize dependencies and disable runtime checks in upstream `tiny-skia` pixel loops; application
  debug checks remain enabled.
- Settings format: TOML through `serde` and `toml`.
- Localization: `rust-i18n` with files in `locales/`.
- Windows integration: direct Win32 APIs through `windows` and `windows-sys`.
- Typed error boilerplate uses `thiserror`; keep conditional Windows status formatting explicit when a derive would
  require extra helpers.

For documentation changes, run `git diff --check`, `.\scripts\check_legacy_names.ps1`, and
`.\scripts\check_documentation.ps1`. The documentation check covers local Markdown links, heading anchors, source
paths, and [feature map](features.md) coverage against `Page`. Review the linked sections for relevance when moving
code.

After code or dependency changes, run all checks before handoff.

```powershell
git diff --check
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings -D unsafe-op-in-unsafe-fn
cargo test --workspace --locked
.\scripts\check_release_package.ps1
.\scripts\check_architecture_ownership.ps1
.\scripts\check_documentation.ps1
.\scripts\check_legacy_names.ps1
graphify update .
```

When reviewing or committing an existing index, also run
`git diff --cached --check`.

Run Miri on pure Rust checks when changing unsafe-adjacent data handling or runtime scheduling. Install Miri on a
separate nightly toolchain and keep the native Windows suite on stable.

```powershell
rustup toolchain install nightly --component miri --component rust-src
cargo +nightly miri test --locked --bin winderust -- runtime::scheduler::tests config::rule_time::tests
```

Select the tests that exercise the changed logic. Use the native Windows fixtures for Win32 calls.

Keep large unit-test modules in adjacent `<module>/tests.rs` files so production ownership and failure paths remain
easy to read. Preserve module names when moving tests. Settings load, import, Save, and export share
`Settings::validate`; add persistence constraints there and reuse their limits in editors.

The root `winderust` package inherits its version and lints from the Cargo workspace. The
[architecture checker](../scripts/architecture/Cargo.toml) and [update tool](../.github/update-manifest/Cargo.toml)
have independent workspaces and lockfiles. The [release selector](../scripts/release_package.ps1)
requires the root manifest, workspace membership and the `winderust` binary at `src/main.rs`.

For changes to packaging or optional features, repeat workspace Clippy and tests with
`--all-features`. Check the two features separately as CI does.

```powershell
cargo check --locked -p winderust --features runtime-benchmark
cargo test --locked -p winderust --features recovery-smoke --test recovery_smoke
```

Build the release executable without fixture features.

```powershell
.\scripts\build_release.cmd
```

If `target\release\winderust.exe` is locked because the app is running:

```powershell
.\scripts\build_release.cmd -TargetDir target-next
```

## Offline CLI

From the executable directory, pipe output so PowerShell waits for the Windows
GUI executable and captures its UTF-8 reply.

```powershell
$reply = & .\winderust.exe cli capabilities --json | Out-String
if ($LASTEXITCODE -ne 0) { throw "Winderust returned $LASTEXITCODE" }
$reply | ConvertFrom-Json
```

The first argument must be `cli` (case insensitive). All remaining arguments are
exact. Use `cli help` for syntax or `cli version` for the product version. These
commands return plain text. `cli capabilities --json` reports supported syntax
and limits without probing for a listener. These three commands work without a
running workspace, elevation or settings. Protocol 1 accepts one request with
ID 1 per invocation.

Exit 0 means success. Invalid input returns 2 with `invalid_input` on stderr.
Missing or unwritable stdout returns 7 with `output_failed` when stderr is
available. Discard partial output on failure.

### Read-only runtime queries

In **Settings → Automation → Command line**, select
the PowerShell text to copy it. Enter a PID from 1 to 4294967295 using
up to ten ASCII digits to preview `explain`. The preview never runs a
command, checks the listener or saves the PID.

Start the workspace with `winderust.exe --enable-read-only-cli` to allow queries
for that run. A second launch cannot enable the listener on an existing instance.
Use the same executable from the same Windows account, logon, session and
integrity level. The normal workspace is elevated. A query never requests
elevation or starts the workspace.

```powershell
& .\winderust.exe cli status --json | Out-String
& .\winderust.exe cli explain --pid 1234 --json | Out-String
```

For a batch caller, run these lines in a `.cmd` file from the Winderust
directory. Redirect the batch file's stdout and stderr separately.

```bat
@echo off
.\winderust.exe cli status --json
exit /b %errorlevel%
```

- `status` returns selected automation counts, pause reasons and cleanup flags.
  Pending worker errors stay available to the workspace.
- `explain` checks published App Suspension claims and Adaptive Engine restraint
  evidence. The creation time is a decimal string in 100 ns units. Conflicting
  generations are ambiguous. An absent PID or more than 256 restraint rows
  leaves the result unknown. Other controllers and rule names are outside this view.
- `generation` identifies the published feature snapshot. Read the current
  `worker_accepting_work`, `automation_enabled` and `worker_error_pending` flags
  on each reply. They can change without a new snapshot. A null `observed_age_ms`
  means the observations have no common timestamp. The process may already
  have exited. Neither query samples Windows process state or authorizes an action.
- Intake checks each query when it reads the snapshot. After closure, a new
  read cannot obtain evidence, even on an existing connection. A reply already
  in flight can still arrive. Cancellation or timeout can leave stdout empty.
  The CLI rejects a mismatched PID or a failure carrying unrelated evidence
  before writing JSON.

Inspect the exit code before using a result. Codes 3, 4, 5 and 6 mean unavailable,
denied, conflicting evidence and busy or timed out respectively. Errors before
the server replies can leave stdout empty. No command changes settings or
Windows state.

Run `cargo test --locked local_reader_connects_across_processes -- --nocapture`
to check the bound pipe's logon ACL, both image checks, lower-integrity denial,
same-image reads and cancellation. A disposable child lowers its own integrity
after connecting but before requesting status. The server must withhold the reply.
A fresh connection must also be denied. The `cli-native` line records actual token elevation. An unelevated
run leaves elevated coverage open. The fixture uses a test pipe and an idle
  runtime. The [hosted session check](../scripts/check_cli_session.ps1) uses
  a disposable, already elevated Windows runner. A separate test runs the
  real automation worker with a test journal. It suspends only its own child
  and checks that the private test listener reports the same PID and creation
  time, then withdraws the evidence after resume. The script also queries the
  default application binary in a fresh directory. It runs all five Automation examples through
PowerShell and checks output and exit codes 0, 2 and 3. The batch caller checks
redirected status with and without a listener. The fixture also checks offline
capabilities before launch, invalid and unknown PIDs, denial from another
image path and idle status before and after the queries. The check verifies
that the same helper stays attached and that both queries are unavailable
after parent loss and helper exit. It then restarts the same image without opt-in
and verifies that both queries remain unavailable, even after a second launch
with the switch. Each workspace requires a new completion record for its own
helper. The check never runs against an existing workspace.
It does not exercise interactive UAC, another Windows logon or a clean GUI exit.

## Running the UI

### Interactive workspace

```powershell
cargo run --locked
```

The default executable uses CPUI, including when launched at Windows startup. Use a separate copy of the executable
with its own portable settings when testing changes to automation.

### Read-only Dashboard

```powershell
cargo run --locked -- --cpui-preview
```

The read-only preview samples live telemetry and reads portable language and appearance settings. It opens without
elevation or automation.

Run the [release smoke checks](release-checklist.md) against the packaged executable. Keep native captures and
measurements under `target/`.

## Recovery subprocess tests

The optional recovery harness launches the actual executable as a fixture parent and helper.
The [Host driver](../src/recovery_smoke_driver.rs) dispatches the scenario before normal startup.
The [Control fixtures](../src/backend/crash_recovery/smoke.rs) retain target verification and native operations.
The harness verifies native
Process Priority restoration after pipe EOF or forced parent termination. It also verifies that the runtime
restores Process Priority before finishing recovery on clean exit, with no helper replay. For the CPU Sets case,
the test driver sets a default CPU Set on its owned child. The fixture parent clears it under a pending intent.
After terminating the parent, the driver reads back the exact original CPU Set from Windows.

```powershell
cargo test --locked --features recovery-smoke --test recovery_smoke
```

Check the `recovery-native` lines in both Windows test runs. Each names the scenario,
exit mode and native result. `Verified` means the final readback matched the expected
outcome. For `KillBoth`, that outcome is the surviving target retaining its changed
state. `SkippedUnsupported` means the target lacks a usable CPU Set or affinity
configuration. One test can run multiple scenarios, so test totals alone do not
establish native coverage. For certification, set `$env:WINDERUST_REQUIRE_NATIVE_RECOVERY = '1'`
in the test shell to fail on any such skip. Use `-- --show-output` and verify all
16 distinct scenario and exit combinations in each Windows suite. A missing
marker means that native case has no confirmed result.

Check the two additional `recovery-soft-pair` lines separately, one for `KillParent`
and one for `KillHelper`. To rerun just these checks, use
`cargo test --locked --features recovery-smoke --test recovery_smoke owned_cpu_set_pair -- --show-output`.
Each case selects two unallocated CPU Sets different from the starting list and
prefers processors in different groups. `VerifiedDistinctGroups` proves two groups
were represented in the requested and observed process defaults. `VerifiedSingleGroup`
proves a pair within one group only. `SkippedUnsupported` means no changed pair was
available and also fails strict certification. Require both distinct-group results
on suitable hardware before crediting cross-group recovery. These checks do not
measure where individual threads actually ran.

The helper accepts journal entries for the exact identity of a disposable
`System32\ping.exe` process. The priority scenarios admit Normal, Below Normal,
and Idle. The CPU Sets scenario admits a clear from the captured singleton baseline.
Runtime CPU Set and affinity scenarios also cover parent, helper and dual-owner
loss. The harness exercises the production protocol and replay loop for committed and pending process intents. Stale Adaptive plan cleanup is a
no-op in the harness. Coverage is limited to process mutations and helper exit. Fixture modes are available in
`recovery-smoke` builds. If a running app locks the debug executable, add `--target-dir target/recovery-smoke`.

Run these tests where no other process manager, including another Winderust instance, adjusts the disposable
child. A separate build directory avoids executable locks but does not isolate process policies. If the target
leaves Normal priority before helper startup, check for an external priority change. The recovery helper has
not run yet.

## Priority Control checks

Run `.\scripts\architecture\compare_priority_selection.ps1 -Candidate HEAD` on
a trusted commit to compare the five non-compound Priority Control managers
with their pre-migration revision. It builds two disposable archives offline,
substitutes typed controller results and compares 70 passes. Review the TSVs
under `target/m6c/selection/` if the digests differ. The replay covers dispatch
and retry decisions. Native readback and restoration still require live tests.

The [optimized catalog comparison](restructuring-report.md#matched-synthetic-catalogs)
covers supplied Thread Priority and CPU Limiter inputs. Native and mixed-rule
validation remains open. Compare the same process catalog
with custom rules disabled and with exact aliases, Unicode names and wildcard
rules enabled. Measure steady and focus-only passes. Record CPU time, sampling
latency, allocations and bytes for temporary Thread Priority paths, including
the owned executable path and path conversion for a new claim. Count live
reads separately from reused checks. Small debug fixtures do not establish
release performance.

The native handoff check applies Process Priority and Efficiency Mode to one
disposable child starting at Normal. It withdraws the claims in both orders and
checks the priority class and complete power throttling state. When both rules
request Idle, withdrawing Efficiency Mode must restore the power state while
Process Priority keeps Idle until shutdown. Run on an interactive Windows desktop
without competing background policies for the child.

```powershell
cargo test --locked --bin winderust priority_control_native:: -- --ignored --nocapture --test-threads=1
```

## Keep Running checks

Run these ignored checks from the ordinary user's interactive Windows desktop. The platform checks verify native
executable identity and the separate paths for canceling a suspended launch and accepting an exact child. The
runtime check verifies that an enabled rule waits for an absent app. It then watches a disposable executable copy,
verifies a relaunch after its last instance exits normally, and issues the Process List Stop command. It checks
that the replacement exits and the rule stays paused past its next retry.

```powershell
cargo test --locked --bin winderust platform::windows::keep_running::tests::native_ -- --ignored --nocapture --test-threads=1
cargo test --locked --bin winderust native_keep_running_ -- --ignored --nocapture --test-threads=1
```

The runtime check uses in-memory settings and touches only its own fixture. A terminal isolated from the Windows
shell cannot verify desktop launches.

## Sleep Prevention checks

The ignored native checks verify both independent temporary timers and release of their Windows system and display
requests. The running-app check starts a hidden, bounded-lifetime `ping.exe` worker to verify matching and release
when the rule is disabled.

```powershell
cargo test --locked sleep_prevention::tests::native_ -- --ignored --nocapture --test-threads=1
cargo test --locked native_temporary_sleep_prevention_accepts_and_releases_both_requests -- --ignored --nocapture --test-threads=1
```

These checks do not suspend Windows or change saved settings or power plans. They establish accepted requests and
clean release, not actual idle sleep, Modern Standby expiry, lid behavior, or resume after a real sleep transition.

## Process List Memory Trim check

Run both ignored Windows checks in a desktop session with ordinary access to child processes.
The Process List check trims one of two disposable workers. It verifies that only the selected
worker loses resident pages, then rechecks its data after refill. The bulk check supplies a catalog
containing only its verified child. It makes an automatic deadline due, runs a manual trim and
checks for one reply, one applied action and no second automatic dispatch.

```powershell
cargo test --locked --bin winderust memory_trim_native::native_ -- --ignored --nocapture --test-threads=1
```

The checks exercise isolated targets. Host memory pressure and workload throughput require separate measurements.

## Energy performance preference check

The ignored native test changes the AC and battery values on a copy of a regular active plan with readable energy
preferences. It verifies exact readback and restoration, then deletes the copy. It requires permission to create
and write an inactive power plan. The active plan stays in use throughout.

```powershell
cargo test --locked native_energy_preference_round_trip_on_inactive_plan -- --ignored --nocapture
```

The test verifies stored settings. Hardware response requires a workload test.

## Instance Limits checks

The ignored native check exercises the production read-only collector with bounded owned workers. It checks counts
through zero, one, two, one and zero while differently named and differently located hardlinks remain alive:

```powershell
cargo test --locked control::instance_limits::tests::native_counts_only_the_selected_image_path -- --ignored --nocapture --test-threads=1
```

It changes no process settings, privileges or power plans. It establishes full-path matching on local files, not
atomic process counts or universal filesystem support.

The ignored runtime check enables a limit of one for an exact fixture path and observes an excess with two workers
alive. It then closes one worker and observes recovery with the surviving worker still running. It uses the
production worker and Windows event watcher with the global notification switch off and both the feature and rule
notification switches on.

```powershell
cargo test --locked --bin winderust native_instance_limits_reports_excess_and_recovery_without_stopping_workers -- --ignored --nocapture --test-threads=1
```

## Instance Balancing checks

The ignored producer smoke uses the production event watcher, direct runtime ticks and bounded private workers. It
checks two, three, then two instances, empty preferences during qualification, disjoint accepted CPU Set readback,
five-second replan spacing, unchanged affinity and disable restoration:

```powershell
cargo test --locked instance_balancing::native_tests:: -- --ignored --nocapture --test-threads=1
```

It requires one active group 0 with at least three physical cores and reports a skip otherwise. It changes only its
owned workers' CPU Set preferences. Its loop deadline does not cancel blocking Windows calls. Test recovery
transport does not establish watchdog acknowledgement or crash recovery; direct ticks do not prove outer scheduler
timing, actual thread residency or performance benefits.

## Process Guard and At launch priority checks

The native Process Guard tests start disposable copies of `ping.exe` named
`audiodg.exe`. They read back hard affinity, priority and Efficiency Mode
before and after each guard change, and verify that guarded Memory Trim and Stop requests are rejected. Run them
sequentially.

```powershell
cargo test --locked -- --ignored --nocapture --test-threads=1 native_guarded_ saved_guard_controls_trim_and_termination
```

The At launch registry fixture uses a disposable current-user key to check ownership, conflicts and updates. The
process-creation fixture requires an administrator token and uses uniquely named disposable executables. It reads
back the launch values for Process Priority, I/O Priority, and Memory Priority before the initial thread runs. A
same-name control verifies exact-path matching. The test verifies baseline behavior after removing the registry
rule.

```powershell
cargo test --locked registry_reconciles_owned_rules_and_preserves_foreign_policies -- --ignored --nocapture
cargo test --locked windows_applies_saved_priorities_only_to_the_selected_paths -- --ignored --nocapture
```

## CPU Allocation checks

The ignored native check applies CPU Sets (Soft) to a bounded, disposable
`ping.exe` worker. It selects a CPU Set in every active processor group, requires the
requested IDs to differ from the worker's initial CPU Sets, and verifies the applied IDs and exact restoration of
the initial IDs through Windows readback.

```powershell
cargo test --locked cpu_allocation_live_apply_and_clean_release -- --ignored --nocapture --test-threads=1
```

The check reports the verified group IDs and whether it exercised Processor Affinity (Hard) and Adaptive Engine
affinity reduction. Those affinity cases require a single active group 0 and a reducible inherited affinity mask.
The Adaptive Engine case also requires empty initial CPU Sets and a system mask covering the whole group. Use a
host with multiple active processor groups for cross-group CPU Sets coverage. Actual thread residency requires a
separate workload measurement. The check changes only the disposable worker's placement and leaves saved settings
and power plans untouched.

## CPU Limiter mechanism comparison

The `runtime-benchmark` feature also provides a disposable-worker comparison of unrestricted execution, production
50% Allowed CPU Time, and fixed half-pool Processor Affinity (Hard):

```powershell
cargo build --locked --release --features runtime-benchmark
New-Item -ItemType Directory -Path target/limiter-comparison
Start-Process target/release/winderust.exe -ArgumentList '--cpu-limiter-benchmark', 'target/limiter-comparison' -WindowStyle Hidden -Wait
```

Close Winderust first and use an existing output directory. The comparison needs one processor group, a reducible
inherited affinity mask, no inherited CPU Sets, and no Winderust Adaptive plan. It does not load settings or change
power plans. Four alternating passes take roughly three minutes. Confirm `finished.txt` is
`ok`, `result.json` has `complete: true`, and all 24 samples verify restoration;
the process exit code alone does not establish success.

The report retains useful-work counts, CPU time, target response latency, exact placement readback, and
counter-capture spans. Half-pool selection keeps eligible siblings together and halves physical cores within each
efficiency class, rounding up. It limits concurrency rather than CPU time. This synthetic comparison does not
establish foreground-app protection, energy savings, or an automatic policy.

Diagnostics also record CPU time for every owned compute thread and the request handler, the signed
process-minus-known-thread difference, and system-wide per-processor usage over a separately recorded interval.
Missing or mismatched processor observations stay unavailable. Job queries run inside each worker before and after
applying restraint; they describe only its immediate job and cannot rule out ancestor-job restrictions. Process and
thread CPU counters share Windows accounting, and per-processor busy time does not identify target residency. The
report also retains initial process priority and Power Throttling masks through the existing read-only adapters; it
never changes them.

## PStack verification

For every change, apply the [PStack verification workflow](https://github.com/cursor/plugins/blob/main/pstack/docs/guide/06-verify-and-ship.md). Define success and failure before editing. Test the smallest reproducible user-visible boundary alongside [repository checks](#project-basics).

- Exercise affected UI paths in both locales, themes and relevant window sizes on Windows. Use native input for
  keyboard, DPI, IME, tray and accessibility. Cover shared entry points, cancellation and unavailable states.
- Isolate Windows mutations. Verify both effect and restoration by native readback. Check persisted settings beside
  the isolated executable when saving.
- Store evidence under ignored `target/`. Report build or commit, results and unverified paths. Add repeatable
  missing regression coverage.

## Rendering and performance

Use the [performance contract](performance.md) for runtime and UI changes. Select
applicable cases before editing and include baseline, candidate and unresolved
measurements in the review. Keep profiling and optimizations independently reviewable.

- CPUI tables share `src/ui/table.rs`. Keep large lists virtualized and avoid per-page animation timers or
  continuous idle redraws.
- `[profile.dev.package."*"] opt-level = 2` optimizes dependencies for debug use. Release settings are separate;
  benchmark before changing them.
- Compare the reported interaction before and after a performance change. Scrolling benchmarks do not establish
  tab-switch or expansion performance. Raster timings exclude layout and event handling.

CPUI retains its native window while hidden. Use a release build to measure working set, private commit, and CPU
time in each visibility state. Use the interactive build to verify tray restore, Start minimized, and the Show
Winderust shortcut. The read-only Dashboard is available for telemetry and layout checks.

## Research before custom implementation

Follow [Graphify rules](../AGENTS.md). Prefer `fff` and `rtk` when available. Search the project, standard library,
Windows APIs and installed dependencies first. For uncovered capabilities, check crates.io and current upstream
documentation before writing custom code. Evaluate maintenance, licensing, version support, weight and performance.
Record concrete gaps. Reuse applicable findings for routine edits.

Keep native tray ownership until a replacement handles Resource Thresholds balloons, click-to-restore and registration failure before hiding. The evaluated [`tray-icon` API](https://docs.rs/tray-icon/0.26.1/tray_icon/struct.TrayIcon.html) lacked the first two.

## Migration evidence

For each architecture PR, identify the milestone, verified base, candidate and CI
artifacts. Describe what moved, the owner of each effect, new work per pass,
regression results, remaining checks, next slice and rollback within retired boundaries.

Report original, before, after and change for distinct violations (original 3,072),
locations (3,497), forbidden component directions (32) and mutually reachable pairs
(36). Count locations within a violation separately. Report remaining totals by milestone,
new violation keys and duplicate resource owners. Both additions must stay at zero.
Eliminated = 3,072 minus remaining. Cleanup percentage = eliminated × 100 / 3,072.
Use that fixed denominator even as CI tightens the retirement limit. Keep timing,
resource costs and outstanding behavioral checks separate from this percentage.

### Migration checkpoints

All dependency inventories are clear. For M9 L2, distinguish [M8 elevated results](restructuring-report.md#elevated-windows-evidence-at-130)
from simulated faults. Verify [Interrupt Timing](runtime-cpu.md#interrupt-timing)
during a real session end on an isolated Windows desktop. Confirm that an
unconfirmed result reaches durable storage before diagnostics shut down.
Run `cargo test --locked --bin winderust diagnostics::critical_tests` for the Host delivery checks.
Repeat with an exclusive lock on `winderust-diagnostics.log`. Inspect the sibling
`winderust-diagnostics.shutdown.log` after exit. Lock both files and check for an
unconfirmed exit. The automated delivery tests do not exercise real Windows sign-out.
Cancel a live capture, force helper timeout, exit
during capture and restart with a pending lease. Confirm child exit and match both
session name and logger GUID before stopping a session. Leave mismatches untouched.
Fail a cleanup retry and check the visible error, retained lease and prior report.
Block a second capture until the single owner completes cleanup. Simulated capture
tests and the journal subprocess suite cannot certify this native sequence.

Run `cargo test --locked --bin winderust host_tray_visibility_pauses_and_resumes_one_worker`
for the M7 Host integration check. The isolated child uses one Runtime. It crosses a full
classifier interval in the tray, resumes visible sampling and checks stale callbacks,
worker retirement and listener removal. The child may adjust its own power mode.
The wake generation counts submitted changes. Measure OS wakeups and interactive tray
behavior separately. Review worker admission, ordering, cancellation, stalled watchers,
panic recovery, callbacks during shutdown and confirmed joins independently. A replacement
waits for confirmed completion.

The M8 starting inventory had 504 findings. The counts group callers once, including
tests. The 168 Desktop-to-Runtime calls were included in these totals.

| Review scope | Desktop | Application | Host | Boundary to prove |
| --- | ---: | ---: | ---: | --- |
| Process List | 70 | 1 | 0 | Pass typed values to the bilingual view and return typed requests. Recheck identity and authorization at confirmation. Repeat the [compiler probes](physical-architecture.md) and hidden-column tests. |
| Workspace and tray | 111 | 32 | 0 | Move status and shutdown behind narrow queries and commands. Preserve Dashboard parking, lifecycle, native window handling, Action Log identity, deduplication and explicit export. |
| Privileged controls | 11 | 34 | 0 | Separate Interrupt Timing, priority separation and at-launch commands. Keep registry access, capture leases and live checks with their owners. |
| Power pages and editors | 79 | 44 | 0 | Supply plan values through Application. Separate persistent tuning from temporary ownership, restoration and managed plans. |
| Watchdog, CPU, selectors and settings | 97 | 18 | 0 | Retire direct policy and reader calls. Use typed rejection reasons before translation and a shared test storage fixture without production bypasses. |
| Host composition and smoke fixtures | 0 | 0 | 7 | Remove two policy re-exports. Return five test-only native references to fixture owners. Replay startup mode order, recovery and packaging checks. |

The first M8 slice retired 39 Host references and four Process List calls into Runtime.
Each of the eight configurations reached zero mutually reachable component pairs. Treat
any returning pair as a regression against the verified integration baseline.

The next slice retired the other 66 Process List findings and 24 related uses of shared
values and power queries. That left 371 findings and seven forbidden directions.

The Workspace, tray and reader slice retired 200 findings, including the last Desktop
references to Runtime and Observe. The remaining steps were verified independently.

| Integration | Remaining | Change |
| --- | ---: | --- |
| [#120](https://github.com/TatshSiow/Winderust/pull/120) | 171 | Five forbidden component directions remained |
| [#125](https://github.com/TatshSiow/Winderust/pull/125) | 62 | Removed all 106 Application references to Control and three Desktop references to Control |
| [#130 at f38dac22ef](https://github.com/TatshSiow/Winderust/commit/f38dac22ef961bc287bccca9f6e698221a09e055) | 0 | Removed 45 production and 17 test findings across Desktop and Host |

The final M8 tree has nine logical owners, 25 permitted directions in use and no component
cycles in any of the eight checked configurations. The original 3,072 findings remain the
historical denominator in the [integration report](restructuring-report.md). See the [acceptance register](restructuring-acceptance.md) for
behavioral evidence and [performance certification](performance.md) for runtime criteria.

## Architecture checks

Run `.\scripts\check_architecture_ownership.ps1` from the repository root with full Git history.
Local and CI runs require zero violations, zero component cycles and exactly one declaration
in the correct module for each tracked resource owner. The checker applies this rule even
if the selected Git revision predates M8 or its CI run is unavailable. An older checkpoint
cannot grant permission to reintroduce a dependency.

Every run also compares with the [reviewed source](../scripts/architecture/reviewed-base.txt).
Use `-BaseCommit` with the last successful target revision to include its graph in the
comparison report. Keep the historical reference intact.

CI checks the proposed merge against the PR target. [Baseline selection](../scripts/architecture/baseline.ps1)
walks the target's first-parent history. A checkpoint requires a successful `ci.yml` push attempt
for the exact revision and branch. Release tags use `main`. The artifact records the verified
checkpoint in `base.commit` and the ordered comparison revisions in `comparisons.txt`.

For `restruct`, CI requires the latest verified `dev` checkpoint in the migration history,
including through a merge's second parent. It enforces that integration baseline, the approved
release ceiling and any further removals on `restruct`. If CI cannot verify a successful `dev`
push, the check fails. Fetch and integrate missing changes before rerunning it.

- A failed, cancelled or pending rerun cannot erase a previous success. CI checks earlier
  [run attempts](https://docs.github.com/en/rest/actions/workflow-runs#get-a-workflow-run-attempt).
  A run with no successful attempt grants no exceptions.
- An empty run list can mean that a record expired or the commit was part of a larger push.
  CI checks that Git tree as an additional limit alongside the verified checkpoint and reviewed
  source. The candidate must satisfy all three. A removal in an intermediate commit can therefore
  block a later reversal even if the intermediate commit never ran separately.
- Missing reviewed history, unreadable trees, API errors and incomplete records stop the check.
  Inspect the reported commit and restore access or request architectural review before changing
  the checkpoint. Never select an older revision just to clear a failure.

The checker is an independent Cargo tool under `scripts/architecture/`. It parses both trees without
executing the base. Its [owner map](../scripts/architecture/src/policy.rs) assigns mixed files by module
and selected symbol. Follow the [component rules](architecture.md#component-dependencies) when adding
a source root or changing responsibility. Review map changes explicitly because the same map applies
to both trees. Retain the negative fixtures when a boundary changes.

Inspect `target/architecture/base/` and `target/architecture/current/`. CI also publishes these as the
`architecture` artifact. Each directory contains tab-separated reports.

| Report | Contents |
| --- | --- |
| `sources.tsv`, `modules.tsv` | Scanned files, primary owners and dependencies between top-level Rust modules |
| `components.tsv`, `builds.tsv` | Resolved component references and the graph for each build and test configuration |
| `cycles.tsv` | Pairs of components that can each reach the other, including indirect paths |
| `violations.tsv` | Configuration, responsible owner, target, caller, symbol, locations and removal milestone |
| `references.tsv` | Individual cross-component uses and checked native or UI dependencies |

At the artifact root, `packages.tsv` reports the locked Cargo resolutions for default, benchmark,
smoke and combined features. The [package check](../scripts/architecture/src/packages.rs) matches
local manifests and target kinds to the [scanned entry points](../scripts/architecture/src/source.rs).
Every product member must inherit the workspace version and lints. An excluded or unlisted local
dependency fails even when its feature is off.

The checker applies the component rules to declared paths and resolved package IDs across dependency
kinds and targets. It rejects package cycles, including reverse development dependencies. The
[offline fixtures](../scripts/architecture/src/packages/tests.rs) use disposable workspaces and
verify that an undocumented unsafe block fails Clippy in an inheriting member.

Before extracting a member, register its manifest under `crates/`, logical owner and every target root
in `PRODUCTS`. Match the resolved library binding to its registered module. Keep the standard Rust
names for Windows bindings and UI dependencies. The package check rejects Cargo renames that
would hide these imports. Name Windows imports explicitly. The checker rejects native wildcard
imports, including those through module aliases, because it cannot enumerate external symbols.
The scanner walks member sources and resolves member-local `crate::` paths.
The native writer check covers the entire `crates/` tree.
Add an allowed use and forbidden imports, aliases and native calls **inside the member**. Test the
member alone and the full workspace with normal and combined features. Shared dependency features
can change what compiles. See [compiler trials](physical-architecture.md#desktop-compiler-trials).

The artifact also includes the checker test log. Run `.\scripts\architecture\observations.ps1` to
capture the session recovery, visibility and parking diagnostics in `observation-traces.txt`.
These tests log disputed outcomes so the traces can be compared after a separately reviewed correction.

The historical reports identify each forbidden caller, symbol and use count. Any such use in
the candidate fails. Keep policy, native writer and duplicate-owner tests active even when
Cargo reports a single product package.

Direct OS access from the model fails even if the same call exists in a baseline. The
[targeted checks](../scripts/architecture/src/policy.rs) include environment, filesystem, process and
clock access. They recognize filesystem methods on resolved `Path` and `PathBuf` receivers,
including `base.join(name).exists()`. Joining paths and extracting filenames are valid.
Keep model tests deterministic with supplied identity evidence and exercise
[native comparisons](../src/platform/windows/executable_identity.rs)
separately. Check `references.tsv` for outgoing model references and review indirect calls manually.

The graph follows imports, aliases, qualified paths, ordinary macro arguments and calls through typed
fields and parameters. It tracks simple borrows, clones, `Some` bindings, matching tuple patterns and
`Weak::upgrade` on known handles. Conditional bindings, expressions and match guards retain their
build configuration. A conditional local shadows the previous receiver only where the binding exists.

The checker does not expand macros or infer arbitrary return types, closure arguments in chained
combinators, complex patterns, trait dispatch or runtime ownership. Review those paths explicitly.
Use Rust visibility for boundaries within a module tree. For example, only Control can access
the process property ownership state, restoration without a journal and the restart handle opener
in [process control](../src/control/process.rs). Rust still allows some sibling modules to use the
same crate-visible controllers. Keep the source checks and behavioral tests for those paths.

## Routine chores

- Dependabot version updates target `dev`. GitHub reads Dependabot configuration from the default branch, so
  configuration changes must also reach `main` to take effect. Security updates retain GitHub's default-branch
  behavior.
- CI and releases check architecture, legacy names, and documentation before Rust checks. CI supports manual runs
  and cancels superseded runs for the same PR or branch.

Review dependency PRs individually against release notes and diffs. Keep `cpui-test` on the same version as
`cpui` so interaction tests exercise the production widgets. Verify locally and in CI before merging. Separate
unrelated updates. Use `chore(deps): ...` for dependencies and imperative subjects otherwise.

Windows CI runs automatically on PRs and pushes to `restruct`, `dev`, `main` and `cpui-port`.
It checks the default build and the combined `runtime-benchmark` and `recovery-smoke` build.
Tag builds verify reachability from freshly fetched
`origin/main`. A separate write-enabled job drafts the release from the checked artifact.

## Rust engineering practices

Use type-driven design and idiomatic Rust where they reduce failure paths or make ownership clearer. See [Parse, don't validate](https://lexi-lambda.github.io/blog/2019/11/05/parse-don-t-validate/) and the [Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/guidelines/index.html).

- Parse external data, including Serde inputs, through fallible constructors before side effects. Keep
  invariant-bearing fields private. Format incomplete text in UI drafts. Preserve selected paths and verify exact
  identities.
- Use typed `Result` errors for distinguishable failures. Avoid `unwrap` and `expect` on live I/O, configuration,
  process and Windows paths. Report impossible variants or UI wiring explicitly.
- Measure allocator, CPU-target and hot-path changes on this application.

### Maintainability review workflow

1. Query Graphify, read the module and trace callers, lifecycle and contracts. Fix shared defects at their common
   boundary.
2. Retain owners of timers, resources, restoration and shutdown. Prefer functions for stateless operations. Remove
   redundant wrappers, scans, status fields and parallel rule lists. Preserve distinct retries, wake timing and
   cleanup order.
3. Refactor one coherent unit mechanically, apart from feature work. Skip changes without clear maintenance
   benefits and explain why.
4. Inspect diffs and tests. Verify malformed input, missing observations, ownership changes, persistence and
   restoration through existing adapters. Run [all checks](#project-basics).

## Related guides

- [Release checklist](release-checklist.md) covers packaging, promotion, and publication.
- [Architecture](architecture.md) defines module ownership and navigation. Keep UI drafts outside `RuntimeCore` and
  restoration in typed controllers.

## Settings

- Runtime settings live in `Settings`.
- Default only intentionally optional current settings; do not add pre-release migration aliases.
- If a setting is edited through the UI, update the relevant page editor and its reset and dispatch paths.
- TOML import/export uses native Windows file dialogs invoked by the workspace.
- Exports cannot replace the active `settings.toml`. Save and Import own settings replacement.
- After a settings load failure, Winderust Behaviour shows `Replace settings…` under Settings Files while the
  fallback draft is clean. Confirmation saves through the standard Save path. Cancel leaves the file untouched.
- Save or discard pending settings edits before importing a settings file.
- CPU selections store explicit `{ group, number }` members and a topology snapshot. Active-group masks inside that
  snapshot use quoted `0x` plus 16 hexadecimal digits; TOML signed integers cannot represent processor 63. Keep
  complete group identities and masks through rule, preset, and power-profile round trips.

## Naming

Follow the [product contract](../AGENTS.md) for UI names and Windows terminology. Use the English label across
code, locales, tests, scripts, and docs. For example, By Running App maps to `ByRunningApp`. Only its active state
is called Performance Mode. The [legacy-name scan](../scripts/check_legacy_names.ps1) runs as part of the
[development checks](#project-basics).

## Runtime safety

Read the [Runtime contracts](runtime-contracts.md) before changing process policy, Windows mutations, failure
handling, ownership, or restoration. These are product safety requirements, including for manual Process List
commands.

## UI rules

- Keep controls compact and operational.
- Use CPUI components and shared table and settings helpers before adding UI primitives.
- Keep plan mapping inside the relevant power-plan pages, not in a global settings page.
- Follow [Design](design.md) for current controls, panels, and motion.
- Keep composition and page dispatch in `src/ui/workspace.rs` and native window integration in
  `src/ui/lifecycle.rs`. Put complete page editors and views in sibling modules.

## Windows APIs

Prefer native API calls already used in the repo. Do not add command spawning around `powercfg` unless the Win32
path cannot support the needed behavior.

When adding, removing, or changing a feature-defining or compatibility-sensitive Win32, NT, or WDK boundary, update
[Windows API reference](windows-api-reference.md) in the same change. Link directly to official Microsoft
documentation when it exists and explicitly mark numeric information classes or manually declared interfaces that
are not stable public SDK contracts.

- Keep the crate-level `clippy::undocumented_unsafe_blocks` and `unsafe_op_in_unsafe_fn` warnings enabled.
- Prefer private safe wrappers around Win32 FFI. Required `unsafe extern` callbacks must still wrap unsafe
  operations in explicit blocks.
- Put an immediately preceding `// SAFETY:` comment on each unsafe block that states the handle, pointer, buffer,
  lifetime, ownership, and ABI invariants relevant to that call.
- Capture `GetLastError` immediately after the failing Win32 call, before any other call can overwrite the
  thread-local error.
- Put owned Windows handles in the existing RAII wrappers and release each resource exactly once.
