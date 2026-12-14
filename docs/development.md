# Winderust Development Guide

This is the working guide for code changes. Product boundaries live in [Project scope](project-scope.md).

## Project Basics

- Windows-only Rust desktop app.
- Production UI uses CPUI with software rendering.
- Keep the software renderer; do not restore GPUI, WGPU, or vendored renderer code.
- Debug builds optimize dependencies and disable runtime checks in upstream `tiny-skia` pixel loops; application debug checks remain enabled.
- Settings format: TOML through `serde` and `toml`.
- Localization: `rust-i18n` with files in `locales/`.
- Windows integration: direct Win32 APIs through `windows` and `windows-sys`.
- Typed error boilerplate uses `thiserror`; keep conditional Windows status
  formatting explicit when a derive would require extra helpers.

After code or dependency changes, use these checks before handoff:

```powershell
git diff --check
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings -D unsafe-op-in-unsafe-fn
cargo test --locked
.\scripts\check_architecture_ownership.ps1
.\scripts\check_legacy_names.ps1
graphify update .
```

When reviewing or committing an existing index, also run
`git diff --cached --check`.

Run Miri on pure Rust checks when changing unsafe-adjacent data handling or
runtime scheduling. Install Miri on a separate nightly toolchain and keep the
native Windows suite on stable.

```powershell
rustup toolchain install nightly --component miri --component rust-src
cargo +nightly miri test --locked --bin winderust -- runtime::scheduler::tests config::rule_time::tests
```

Select the tests that exercise the changed logic. Use the native Windows
fixtures for Win32 calls.

Keep large unit-test modules in adjacent `<module>/tests.rs` files so production
ownership and failure paths remain easy to read. Preserve module names when
moving tests. Settings load, import, Save, and export share `Settings::validate`;
add persistence constraints there and reuse their limits in editors.

For release builds:

```powershell
.\scripts\build_release.cmd
```

If `target\release\winderust.exe` is locked because the app is running:

```powershell
.\scripts\build_release.cmd -TargetDir target-next
```

## Running the UI

### Interactive workspace

```powershell
cargo run --locked
```

The default executable uses CPUI, including when launched at Windows startup.
Use a separate copy of the executable with its own portable settings when
testing changes to automation.

### Read-only Dashboard

```powershell
cargo run --locked -- --cpui-preview
```

The read-only preview samples live telemetry and reads portable language and
appearance settings. It opens without elevation or automation.

Run the [release smoke checks](release-checklist.md) against the packaged
executable. Keep native captures and measurements under `target/`.

## Recovery subprocess tests

The optional recovery harness launches the actual executable as a fixture parent
and helper. It verifies native Process Priority restoration after pipe EOF or
forced parent termination. It also verifies that the runtime restores Process
Priority before finishing recovery on clean exit, with no helper replay. For the
CPU Sets case, the test driver sets a default CPU Set on its owned child. The
fixture parent clears it under a pending intent. After terminating the parent,
the driver reads back the exact original CPU Set from Windows.

```powershell
cargo test --locked --features recovery-smoke --test recovery_smoke
```

The helper accepts journal entries for the exact identity of a disposable
`System32\ping.exe` process. The priority scenarios admit Normal, Below Normal,
and Idle. The CPU Sets scenario admits a clear from the captured singleton
baseline. The harness exercises the production protocol and replay loop for
committed and pending process intents. Stale Adaptive plan cleanup is a no-op
in the harness. Coverage is limited to process mutations and helper exit.
Fixture modes are available in `recovery-smoke` builds. If a running app locks
the debug executable, add `--target-dir target/recovery-smoke`.

## Priority Control checks

The native handoff check applies Process Priority and Efficiency Mode to one
disposable child. It withdraws the claims in both orders and reads back the
priority class and complete power throttling state after each handoff and
shutdown. Run it on an interactive Windows desktop.

```powershell
cargo test --locked --bin winderust priority_control_native:: -- --ignored --nocapture --test-threads=1
```

## Keep Running checks

Run these ignored checks from the ordinary user's interactive Windows desktop.
The platform checks verify native executable identity and the separate paths
for canceling a suspended launch and accepting an exact child. The runtime
check verifies that an enabled rule waits for an absent app. It then watches
a disposable executable copy, verifies a relaunch after its last instance
exits normally, and issues the Process List Stop command. It checks that the
replacement exits and the rule stays paused past its next retry.

```powershell
cargo test --locked --bin winderust platform::windows::keep_running::tests::native_ -- --ignored --nocapture --test-threads=1
cargo test --locked --bin winderust native_keep_running_ -- --ignored --nocapture --test-threads=1
```

The runtime check uses in-memory settings and touches only its own fixture.
A terminal isolated from the Windows shell cannot verify desktop launches.

## Sleep Prevention checks

The ignored native checks verify both independent temporary timers and release
of their Windows system and display requests. The running-app check starts a
hidden, bounded-lifetime `ping.exe` worker to verify matching and release when
the rule is disabled.

```powershell
cargo test --locked sleep_prevention::tests::native_ -- --ignored --nocapture --test-threads=1
cargo test --locked native_temporary_sleep_prevention_accepts_and_releases_both_requests -- --ignored --nocapture --test-threads=1
```

These checks do not suspend Windows or change saved settings or power plans.
They establish accepted requests and clean release, not actual idle sleep,
Modern Standby expiry, lid behavior, or resume after a real sleep transition.

## Process List Memory Trim check

The ignored native check sends the same targeted trim command as Process List.
It reads Windows working-set sizes for two disposable workers, verifies that the
action targets the selected PID, and checks that the selected worker can read its
data again after the working set is reduced.

```powershell
cargo test --locked --bin winderust native_process_list_trim_releases_resident_pages_and_refills -- --ignored --nocapture --test-threads=1
```

The check needs ordinary access to its child processes. Host memory pressure,
automatic trim policy, and workload throughput require separate measurements.

## Energy performance preference check

The ignored native test changes the AC and battery values on a copy of a regular
active plan with readable energy preferences. It verifies exact readback and
restoration, then deletes the copy. It requires permission to create and write
an inactive power plan. The active plan stays in use throughout.

```powershell
cargo test --locked native_energy_preference_round_trip_on_inactive_plan -- --ignored --nocapture
```

The test verifies stored settings. Hardware response requires a workload test.

## Instance Limits checks

The ignored native check exercises the production read-only collector with bounded
owned workers. It checks counts through zero, one, two, one and zero while differently
named and differently located hardlinks remain alive:

```powershell
cargo test --locked control::instance_limits::tests::native_counts_only_the_selected_image_path -- --ignored --nocapture --test-threads=1
```

It changes no process settings, privileges or power plans. It establishes full-path
matching on local files, not atomic process counts or universal filesystem support.

The ignored runtime check enables a limit of one for an exact fixture path and
observes an excess with two workers alive. It then closes one worker and observes
recovery with the surviving worker still running. It uses the production worker
and Windows event watcher with the global notification switch off and both the
feature and rule notification switches on.

```powershell
cargo test --locked --bin winderust native_instance_limits_reports_excess_and_recovery_without_stopping_workers -- --ignored --nocapture --test-threads=1
```

## Instance Balancing checks

The ignored producer smoke uses the production event watcher, direct runtime
ticks and bounded private workers. It checks two, three, then two instances,
empty preferences during qualification, disjoint accepted CPU Set readback,
five-second replan spacing, unchanged affinity and disable restoration:

```powershell
cargo test --locked instance_balancing::native_tests:: -- --ignored --nocapture --test-threads=1
```

It requires one active group 0 with at least three physical cores and reports a
skip otherwise. It changes only its owned workers' CPU Set preferences. Its loop
deadline does not cancel blocking Windows calls. Test recovery transport does not
establish watchdog acknowledgement or crash recovery; direct ticks do not prove
outer scheduler timing, actual thread residency or performance benefits.

## Process Guard and At launch priority checks

The native Process Guard tests start disposable copies of `ping.exe` named
`audiodg.exe`. They read back hard affinity, priority and Efficiency Mode
before and after each guard change, and verify that guarded Memory Trim and
Stop requests are rejected. Run them sequentially.

```powershell
cargo test --locked -- --ignored --nocapture --test-threads=1 native_guarded_ saved_guard_controls_trim_and_termination
```

The At launch registry fixture uses a disposable current-user key to check
ownership, conflicts and updates. The process-creation fixture requires an
administrator token and uses uniquely named disposable executables. It reads
back the launch values for Process Priority, I/O Priority, and Memory Priority
before the initial thread runs. A same-name control verifies exact-path
matching. The test verifies baseline behavior after removing the registry rule.

```powershell
cargo test --locked registry_reconciles_owned_rules_and_preserves_foreign_policies -- --ignored --nocapture
cargo test --locked windows_applies_saved_priorities_only_to_the_selected_paths -- --ignored --nocapture
```

## CPU Allocation checks

The ignored native check applies CPU Sets (Soft) to a bounded, disposable
`ping.exe` worker. It selects a CPU Set in every active processor group, requires the
requested IDs to differ from the worker's initial CPU Sets, and verifies the
applied IDs and exact restoration of the initial IDs through Windows readback.

```powershell
cargo test --locked cpu_allocation_live_apply_and_clean_release -- --ignored --nocapture --test-threads=1
```

The check reports the verified group IDs and whether it exercised Processor
Affinity (Hard) and Adaptive Engine affinity reduction. Those affinity cases
require a single active group 0 and a reducible inherited affinity mask. The
Adaptive Engine case also requires empty initial CPU Sets and a system mask
covering the whole group. Use a host with multiple active processor groups for
cross-group CPU Sets coverage.
Actual thread residency requires a separate workload measurement. The check
changes only the disposable worker's placement and leaves saved settings and
power plans untouched.

## CPU Limiter mechanism comparison

The `runtime-benchmark` feature also provides a disposable-worker comparison of
unrestricted execution, production 50% Allowed CPU Time, and fixed half-pool
Processor Affinity (Hard):

```powershell
cargo build --locked --release --features runtime-benchmark
New-Item -ItemType Directory -Path target/limiter-comparison
Start-Process target/release/winderust.exe -ArgumentList '--cpu-limiter-benchmark', 'target/limiter-comparison' -WindowStyle Hidden -Wait
```

Close Winderust first and use an existing output directory. The comparison needs
one processor group, a reducible inherited affinity mask, no inherited CPU Sets,
and no Winderust Adaptive plan. It does not load settings or change power plans.
Four alternating passes take roughly three minutes. Confirm `finished.txt` is
`ok`, `result.json` has `complete: true`, and all 24 samples verify restoration;
the process exit code alone does not establish success.

The report retains useful-work counts, CPU time, target response latency, exact
placement readback, and counter-capture spans. Half-pool selection keeps eligible
siblings together and halves physical cores within each efficiency class, rounding
up. It limits concurrency rather than CPU time. This synthetic comparison does
not establish foreground-app protection, energy savings, or an automatic policy.

Diagnostics also record CPU time for every owned compute thread and the request
handler, the signed process-minus-known-thread difference, and system-wide
per-processor usage over a separately recorded interval. Missing or mismatched
processor observations stay unavailable. Job queries run inside each worker
before and after applying restraint; they describe only its immediate job and
cannot rule out ancestor-job restrictions. Process and thread CPU counters share
Windows accounting, and per-processor busy time does not identify target residency.
The report also retains initial process priority and Power Throttling masks
through the existing read-only adapters; it never changes them.

## PStack verification

Apply the [PStack verification workflow](https://github.com/cursor/plugins/blob/main/pstack/docs/guide/06-verify-and-ship.md)
to each change. Define the observable outcome and its failure case before editing.
Run the smallest reproducible check at the boundary where a user would encounter
the change. Run the required repository checks as well.

- For UI changes, drive the affected workflow in the current Windows build and
  inspect layout and theme at relevant window sizes in both locales. Use native
  input for keyboard, DPI, IME, tray, and accessibility checks. Shared controls
  need coverage at their affected entry points, including cancellation and
  disabled or unavailable states.
- For Windows state changes, use an isolated fixture. Read back the actual effect
  and verify restoration at the Windows boundary. Check settings persistence from
  the isolated executable's settings file when the workflow saves changes.
- Keep evidence under ignored `target/` paths. Report the build or commit checked,
  observed results, and any unverified paths. Keep repeatable checks in the
  applicable test suite when they catch a regression the current checks miss.

## Rendering and performance

- CPUI tables share `src/ui/table.rs`. Keep large lists virtualized
  and avoid per-page animation timers or continuous idle redraws.
- `[profile.dev.package."*"] opt-level = 2` optimizes dependencies for debug use. Release settings are separate; benchmark before changing them.
- Compare the reported interaction before and after a performance change. Scrolling benchmarks do not establish tab-switch or expansion performance. Raster timings exclude layout and event handling.
- Documentation-only changes need link/path, whitespace, and legacy-name checks. Run the Rust checks above after code or dependency changes.

CPUI retains its native window while hidden. Use a release build to
measure working set, private commit, and CPU time in each visibility state.
Use the interactive build to verify tray restore, Start minimized, and the
Show Winderust shortcut. The read-only Dashboard is available for telemetry
and layout checks.

## Research before custom implementation

Prefer `fff` search and `rtk` when available; otherwise use the available shell tools.
Follow the Graphify rules in [AGENTS.md](../AGENTS.md).

- Before implementing a new capability, search existing repository code, the standard library, native Windows APIs, and installed dependencies.
- If those do not cover it, always check crates.io and the candidate crates' official documentation (docs.rs or upstream) before writing a custom implementation. Use current web references; do not rely only on recalled crate names or APIs.
- Prefer an existing solution that reasonably meets the requirement. Check maintenance, license compatibility, Windows and frontend version support, dependency weight, and performance before adding a crate.
- Implement custom code only when existing options do not reasonably fit; briefly record the concrete gap or tradeoff. Finding a crate does not automatically justify adding it.
- Reuse findings while they remain applicable. Routine edits to an established implementation do not require repeating the same crate search.

The native tray integration retains Resource Thresholds balloon notifications and
click-to-restore. The evaluated [`tray-icon` API](https://docs.rs/tray-icon/0.26.1/tray_icon/struct.TrayIcon.html)
does not expose those operations, so adopting it would still require custom
Win32 integration. Keep the current tray owner until a replacement covers these
behaviors and registration failure handling before hiding the window.

## Routine Chores

- Dependabot version updates target `dev`. GitHub reads Dependabot configuration
  from the default branch, so configuration changes must also reach `main` to
  take effect. Security updates retain GitHub's default-branch behavior.
- CI and releases run the shared architecture and legacy-name scripts before Rust checks. CI supports manual runs and cancels superseded runs for the same PR or branch.

For dependency PRs, review each update independently. Check the changed files,
release notes, and whether the version is already required by the UI dependencies
pinned in `Cargo.toml`; do not merge a major-version bump merely because
Dependabot opened it. Run the default checks above, confirm CI passes, then merge
or close the PR. Keep unrelated dependency updates in separate commits so a bad
bump is easy to identify and revert.
Keep the `cpui` and `cpui-render` pins on the same release. The About page uses
the renderer's PNG decoder for its brand icon masks.

For other chores, keep the diff limited to the requested maintenance, reuse the
existing scripts and workflows, and run the same default checks before pushing.
Use `chore(deps): ...` for dependency-only commits and a direct imperative
subject for other maintenance.

Work directly on `dev`. Do not create feature branches or switch to another
branch unless the user explicitly requests it. Keep `main` for releasable code;
promote tested `dev` changes to `main` for an explicitly requested release.
CI runs on pushes to `main`, `dev`, and `cpui-port`, and on every pull request.
Its Windows job checks and tests the default build and the build with both
`runtime-benchmark` and `recovery-smoke` enabled. The tag-only release workflow
verifies that the tagged commit is reachable from freshly fetched `origin/main`
before building. A separate job with release write access creates the draft
from the checked build artifact.

## Rust Engineering Practices

Use type-driven design and idiomatic Rust where they reduce failure paths or
make ownership clearer. See [Parse, don't validate](https://lexi-lambda.github.io/blog/2019/11/05/parse-don-t-validate/)
and the [Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/guidelines/index.html).

- Parse external values into domain types before side effects. Types carrying
  invariants keep their representation private and offer fallible construction,
  including through Serde; downstream code consumes the parsed result.
- Keep incomplete UI text in editor drafts. Handle formatting where the user
  types the value. Preserve selected executable paths and use exact identity
  for saved rules and runtime decisions.
- Preserve typed external failures and test malformed input, unavailable
  observations, ownership changes, and restoration through the existing adapters.
- Apply library-specific or performance advice only where it fits this desktop
  application; measure allocator, CPU-target, and hot-path changes before adopting them.
- Trace every caller before changing a shared helper, enum, setting, or error
  contract. Fix a defect once at the shared boundary when all affected callers
  route through it.
- Keep behavior-preserving refactors mechanical. Move one coherent page or
  helper family at a time, avoid mixing feature work into the split, and verify
  the resulting tree before claiming behavior is unchanged.
- Prefer existing project helpers, the standard library, and native Windows
  facilities before adding abstractions or dependencies.
- Use `Result` and typed errors when callers need to distinguish or report a
  failure. Avoid `unwrap` and `expect` on live process, filesystem, network,
  configuration, and Win32 paths.
- Treat unsupported internal enum variants or impossible UI wiring as invariant
  violations with a clear message; do not silently convert them into a no-op.

### Maintainability Review Workflow

Use this order for simplification and over-engineering reviews:

1. Query Graphify, then read the complete module and trace every caller and
   lifecycle path before proposing a change.
2. Ask whether each type, helper, field, scan, or abstraction needs to exist.
   Reuse an existing project helper, the standard library, or Win32 directly
   before adding code.
3. Separate genuine state ownership from namespacing. Keep stateful managers
   that own timers, resources, restoration, or shutdown; replace stateless
   structs with functions when that makes callers simpler.
4. Remove parallel representations, duplicate scans, unused status fields, and
   one-use wrappers when one source of truth is sufficient. Use the same rule
   list for duplicate checks and editing. Keep retry, wake, and restoration
   logic explicit where the owners, timing, or order differ.
5. Prefer the smallest coherent deletion-first change. Do not perform renames,
   file moves, or abstraction swaps that merely reshuffle working code.
6. Review the exact diff for changed behavior and damaged tests, especially
   after mechanical edits. Preserve runtime safety, failure handling, cleanup,
   and process-state restoration.
7. Compile all targets, run the required checks and tests, then update Graphify.
   If no change clearly reduces maintenance cost, leave the code alone and say
   why.

Use the existing tests to check refactors. Add a regression test when an
important outcome lacks coverage. Check the user-visible result, persisted
value, or restoration effect at the boundary the change affects.

## Releases

Follow the [release checklist](release-checklist.md) for versioning, Windows smoke tests,
CI, promotion to `main`, tagging, and publication.

## Architecture and navigation

Use the [architecture guide](architecture.md) for module ownership, the source map,
and navigation. Keep UI drafts outside `RuntimeCore`; mutations and restoration belong
to typed controllers and their narrow Windows adapters.

## Settings

- Runtime settings live in `Settings`.
- Default only intentionally optional current settings; do not add pre-release migration aliases.
- If a setting is edited through the UI, update the relevant page editor and
  its reset and dispatch paths.
- TOML import/export uses native Windows file dialogs invoked by the workspace.
- Exports cannot replace the active `settings.toml`. Save and Import own settings replacement.
- After a settings load failure, Winderust Behaviour shows `Replace settings…`
  under Settings Files while the fallback draft is clean. Confirmation saves
  through the standard Save path. Cancel leaves the file untouched.
- Save or discard pending settings edits before importing a settings file.
- CPU selections store explicit `{ group, number }` members and a topology
  snapshot. Active-group masks inside that snapshot use quoted `0x` plus 16
  hexadecimal digits; TOML signed integers cannot represent processor 63. Keep
  complete group identities and masks through rule, preset, and power-profile
  round trips.

## Naming

- Start from the English UI label, then keep page variants, settings types/fields, feature modules, backend snapshots, tests, locale keys, scripts, and docs as close to that label as Rust naming permits.
- Current canonical examples: `AdaptiveEngine`, `EfficiencyMode`, `ByRunningApp`, `CpuLimiter`, `CpuSetsSoft`, `ProcessorAffinityHard`, and `DynamicPriorityBoost`.
- Keep Adaptive Engine CPU policy settings and implementation aligned with the visible policy names.
- Do not use retired product or feature identifiers. The naming scan below owns the rejected-name list. `Performance Mode` is valid only for the active state held by By Running App, not as a standalone feature or settings page.
- Native Windows vocabulary is allowed when it describes the implementation rather than the product surface, for example EcoQoS flags, affinity masks, CPU Sets, and `SetProcessPriorityBoost`.

Run this quick compatibility/naming check before handoff:

```powershell
.\scripts\check_legacy_names.ps1
```

## Runtime safety

Read the [runtime contracts](runtime-contracts.md) before changing process policy,
Windows mutations, failure handling, ownership, or restoration. These are product
safety requirements, including for manual Process List commands.

## UI Rules

- Keep controls compact and operational.
- Use CPUI components and shared table and settings helpers before adding UI primitives.
- Keep plan mapping inside the relevant power-plan pages, not in a global settings page.
- Follow [Design](design.md) for current controls, panels, and motion.
- Keep composition and page dispatch in `src/ui/workspace.rs` and native
  window integration in `src/ui/lifecycle.rs`. Put complete page
  editors and views in sibling modules.

## Windows APIs

Prefer native API calls already used in the repo. Do not add command spawning around `powercfg` unless the Win32 path cannot support the needed behavior.

When adding, removing, or changing a feature-defining or
compatibility-sensitive Win32, NT, or WDK boundary, update
[Windows API reference](windows-api-reference.md) in the same change. Link directly to official
Microsoft documentation when it exists and explicitly mark numeric information
classes or manually declared interfaces that are not stable public SDK
contracts.

- Keep the crate-level `clippy::undocumented_unsafe_blocks` and
  `unsafe_op_in_unsafe_fn` warnings enabled.
- Prefer private safe wrappers around Win32 FFI. Required `unsafe extern`
  callbacks must still wrap unsafe operations in explicit blocks.
- Put an immediately preceding `// SAFETY:` comment on each unsafe block that
  states the handle, pointer, buffer, lifetime, ownership, and ABI invariants
  relevant to that call.
- Capture `GetLastError` immediately after the failing Win32 call, before any
  other call can overwrite the thread-local error.
- Put owned Windows handles in the existing RAII wrappers and release each
  resource exactly once.
