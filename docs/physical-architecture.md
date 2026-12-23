# Physical architecture

**Decision.** Keep the modular monolith, one product package and one executable.
The priority and Efficiency Mode choice view can now compile independently. Its parent menu
still holds application actions and live selection data. Reassess extraction when a separate
package can isolate the command caller as well as the presentation logic.

The [pilot](https://github.com/TatshSiow/Winderust/pull/66) established that display sampling
and action confirmation can change independently. It also exposed code that Rust still permits
inside the product crate. The original trials used the [merged Windows checkpoint](https://github.com/TatshSiow/Winderust/actions/runs/49698703285)
at `dcc764e7`. All invalid calls were compile-only references.

## Desktop compiler trials

Process List sends priority and Efficiency Mode choices through
[Application](../src/application/process_list_values/menu.rs). It checks the offering frame
before requesting targets. Runtime dispatches the command. Immediate Action still reads
current values independently, and Control rechecks the actual target before a write.
A displayed row never authorizes a command.

To repeat W1, use disposable copies of the checkpoint and candidate. Add one function containing
`let _ = path;` to `src/ui.rs` or `src/application.rs`. For the alias case, re-export the item in
Application and reference the alias in Desktop. Run `cargo check --locked --bin winderust`, then
repeat with `--all-features`. Check the diagnostic at the injected reference.

| Product probe | Pilot | Narrowed default build |
| --- | --- | --- |
| Desktop calls App `process_list_values::read_current` | Compiles | Compiles |
| Desktop names `control::process::open_process_for_set_information`, directly or via App | Both compile | E0425 and E0432. The live helper `acquire_set_information` is Control-only, E0603 |
| Desktop names `SuspensionController::<WindowsSuspensionPlatform>::set_cpu_limiter_phase` | Compiles | E0624 |
| Desktop names `windows_sys::Win32::System::Threading::SetPriorityClass` | Compiles | Still compiles |
| App names `ProcessProperties::open` and `current_process_gpu_priority` | Both compile | Both compile |
| App names `verified_process::open_for_action`, `process::open` or `thread_priority::query_thread_for_process` | All compile | All E0603 |
| App names `open_gpu_query`, `open_property_query` or reads `ProcessProperties.handle` | Private | E0603 or E0616 |
| App names the binding for `OpenProcess` | Compiles | Still compiles |

With all features, the benchmark and test opener and its App alias still compile. CI rejects
unauthorized callers, controller exports and managed native calls in every configuration.
Rust visibility cannot give a sibling module exclusive access to a crate-wide item.

**Smallest effective split.** In an offline resolver 2 fixture, Desktop depended on a typed App
query. Host composed Desktop and a stand-in Control. The query compiled both alone and in the
workspace. Direct Control imports failed with E0432, private App aliases with E0603 and the setter
with E0433. Deliberately publishing a public controller through App made the alias compile again.
Moving Control alone leaves both the native binding and any such re-export available to Desktop.

To reproduce the feature test, add `windows-sys = 0.101.0` with `Win32_UI_Shell` to Desktop.
`DefSubclassProc` resolves. The setter fails with E0433 under `cargo check -p desktop`.
Enable `Win32_System_Threading` on the same dependency in Host. The unchanged setter compiles
under both `cargo check -p host` and `cargo check --workspace`. Removing the Desktop dependency
restores E0433 in both scopes. All 19 fixture checks matched the expected outcome.

Keep native shell, window and tray adapters outside that prospective library. Host can supply
App projections and route typed intents back to App. The library must build without Host,
Runtime, Control, Winread, `windows` or `windows-sys`. Allow only required Model values and an
independently buildable App contract, if one is needed. Check CPUI exports as well. Reject public
controller aliases, raw handles and arbitrary operation callbacks. Require a real view, both
locales, permitted and denied probes, and measured product builds before moving more Desktop code.

## Application and Windows reads

[Property queries](../src/platform/windows/process_properties.rs) return typed values or errors.
The query handle is private. The GPU read needs set-information rights, so the Windows reader
checks Process Guard and the full action policy, uses the handle internally and returns the value.
Only [Control](../src/control/process.rs) can construct the command accepted by its
[Windows adapter](../src/platform/windows/process_command.rs). The private field prevents App
construction. The [single verifier](../src/platform/windows/verified_process.rs) pairs each of
eight operations with its existing rights and access check on the same process object.

Keep that verifier together with the native opener. A separate read library is useful only if
its public API can exclude handle extraction and arbitrary native operations while Control still
uses that same verifier. Moving the Windows directory wholesale would expose both sides of the
boundary. CI still checks native acquisitions and writers. Rust crates cannot reduce the Windows
access token or enforce process isolation.

## Model and observation trials

**Model.** The pilot inventory had zero outgoing component references. Its 7,377 incoming uses
in 212 files (673 distinct symbol strings across configurations) measure coupling.
Count public declarations separately. A default build used 625 symbol strings. No direct Windows binding was needed by Model.
Separate storage, power operations and live Action Log ownership from any source selection.
Account for serialization, time and error dependencies and 15 localization calls in four files
that rely on host registration.

A disposable library using the real Process List column types failed with E0116 for the two
[Desktop inherent implementations](../src/ui/process_list/live.rs). The same constraint applies
to [keyboard helpers](../src/application/navigation.rs). The identity provider probe failed with
E0117 when both trait and receiver were foreign to the implementing crate. Local presentation
traits and a provider-owned receiver compiled. Keep identity comparison in the Windows owner.
Review uncertain comparisons separately. Inventory the minimum public surface and resolve
localization and trait ownership before extracting Model.

**Process List only.** The [sampling plan](../src/runtime/observations/process_list.rs) referenced
only Model (17 normal and 33 test uses). One App file supplied all 11 incoming uses. A disposable
split using the real plan, column definitions, guard lookups and a three-input settings projection
required widening five Model items, two guard helpers for tests and eleven observation declarations
(three types, four fields and four methods). The reader trait exposed seven associated items.
Three D1/D2 tests passed in both layouts. Both libraries rejected Control imports and the Windows
setter. The extra API buys little for one consumer while Model is still embedded.

At the Milestone 4 checkpoint the inventory assigned Observe 103 violations to Winread, 28 to
Policy, 13 to Runtime, three to Control and three apparent native uses. The last three came from
local variables named `windows`. Milestone 5 retires these entries. See the [current read boundaries](architecture.md#observations-and-windows-integration).
Dashboard, automation, preview and confirmation retain independent lifetimes.

A zero count alone does not make Observe independently buildable. The Windows module still
implements `Default` for the pass and provider table in this product crate. Before splitting,
replace that convenience with explicit provider construction at the composition sites. Check
trait ownership for executable comparisons and measure the cost of exposing the read contracts.

## Desktop checkpoint after M7

The [disposable M5 experiment](https://github.com/TatshSiow/Winderust/pull/68) now has a
[production counterpart](../src/ui/process_list/presentation.rs). Application supplies
English or Traditional Chinese labels, values and borrowed tickets. The view returns
typed Apply or Restore requests without native bindings, callbacks or process targets.
A ticket cannot outlive its frame. This constraint starts at request construction.
Queued CPUI input before construction requires separate checks.

To repeat the compiler trial, copy that file unchanged to a dependency-free library.
Test both locales and disabled, current and alternate choices. Repeat in a disposable
workspace with inherited lints and the product depending on that library. Replace
`mod presentation;` with `use process_menu as presentation;` and run the rendered menu
tests. Check all targets and features before and after each trial. In both layouts the
library rejected imports of Host, Control, Runtime, Windows readers, Application and CPUI,
plus references to OpenProcess and SetPriorityClass. Require the expected unresolved
name at the injection site. No native operation runs in these probes.

The trial isolates choice presentation only. Also inject a direct import of the
[command interface](../src/application/process_list_values/commands.rs) in both layouts.
The surrounding CPUI menu and the Application selection and submission code still
share a package. Extracting choices alone would leave those callers in the executable.
Keep the package checks and repeat keyboard, pointer, accessibility, layout and cost
comparisons as the boundary grows.
Keep provider construction explicit and review trait ownership before moving Observe.

## Physical organization and capability review

Find the editor and tests in the [feature map](features.md). Use the [source map](architecture.md#source-map)
for the execution path and the [ownership rules](../scripts/architecture/src/policy.rs) for the precise
module or symbol. Directory names alone can mislead.

| M8 source directory | File owners in `sources.tsv`, including tests and optional features |
| --- | --- |
| `src/backend/` | Control 9, Winread 4, Desktop 3, App 2, Host 2, Runtime 2 |
| `src/platform/` | Winread 32, Control 25, Desktop 3, Runtime 1 |

For example, [Interrupt Timing](../src/application/interrupt_timing.rs) receives the result in App.
[Host](../src/main.rs) supplies the launch function. The [Windows supervisor](../src/platform/windows/interrupt_timing.rs)
owns the worker reservation and Control owns trace cleanup. Moving either directory wholesale
would mix these responsibilities.

Across configurations, `modules.tsv` contains 137 directed top-level references, including
18 pairs with references in both directions. Inspect `references.tsv` before inferring a cycle.
All 27 Runtime references into the Application module resolve to two Model contracts,
`RuntimeSettingsSnapshot` and `AutoExclusionPatch`. All eight logical graphs are acyclic.

Keep scheduling order visible in [the automation pass](../src/runtime/automation.rs).
[RuntimeCore](../src/runtime/automation/runner.rs) checks shutdown and refreshes settings
before dispatching each command. Policy decides eligibility and Control verifies native targets.
Split when a responsibility needs separate tests or restricted access.
The [workspace](../src/ui/workspace.rs) includes more test lines than production lines.
Keep [Session](../src/application/workspace.rs) limited to lifecycle and typed access.

### Where compiler isolation helps

The M8 review counted 3,100 explicit `pub(crate)` modifiers across 450 source files under
`src/`, including tests. Parent visibility also limits access. Review handle factories and
re-exports first. The [thread-control opener](../src/control/process.rs) uses the safety-only
[access mask](../src/platform/windows/verified_process.rs). Thread Priority and the
[recovery fixture](../src/backend/crash_recovery/tests.rs) both use it. Narrowing it to
`pub(super)` would block the latter's check without process-set rights. Keep process-set
acquisition private to Control. Do not expand the safety-only opener's rights.

The [menu](../src/ui/process_list/menu.rs) resolves borrowed tickets, while
[Details](../src/ui/process_list/actions.rs) can construct setting requests directly.
Both use [typed submission](../src/application/process_list_values/commands.rs) and require
independent live authorization. A separate choices library would still leave both command
callers in the executable. Reconsider extraction when both can consume typed values and return
requests without native bindings or privileged callbacks. Repeat the
[compiler trials](#desktop-checkpoint-after-m7) and measure the cost before changing packages.

## Placement and enforcement

The [dependency rules](architecture.md#permitted-dependencies) hold regardless of package layout.
All rows currently share the binary build. Retained modules add no Cargo target, worker, polling,
IPC or ownership transfer. Costs of untried splits remain unknown.

| Component | Permitted dependencies | Placement and compiler restriction | CI responsibility and cost to revisit |
| --- | --- | --- | --- |
| Desktop | App, Model | Keep shell adapters in place. Isolate value-only presentation first when feasible | Check imports, aliases and writers. Measure CPUI build and interaction cost |
| App | Model, Observe, Policy, Winread, Runtime | Module with typed requests and private read handles | Reject Control and raw opens. Check request latency and cancellation |
| Winread | Model, Observe | Module with Windows-private acquisition | Track native entry points. Preserve query counts and lazy inventory |
| Model | None | Leaf candidate after coherence and API review | Enforce zero outward edges and OS access restrictions. Measure rebuild fan-out |
| Observe | Model | Private plan and scoped caches | Preserve one-way reads. Measure sampling and invalidation |
| Policy | Model, Observe | Keep feature decisions local over supplied observations | Reject effects and scheduling. Measure decision cost with real inputs |
| Control | Model, Winread | Keep command construction, writers and restoration under one owner | Enforce sole writers and recovery ownership. Check apply and rollback cost |
| Runtime | Model, Observe, Policy, Winread, Control | Keep dispatch and lifecycle together | Enforce direction and scheduling. Measure idle wakes and shutdown |
| Host | Model, Desktop, App, Runtime, Control, Winread | Binary owns mode selection and wiring | Check release selection, helpers, startup and tray timing |

[Member fixtures](../scripts/architecture/src/packages/tests.rs) exercise a legal query and
forbidden imports, aliases and native symbols inside a disposable library. Register every future
member and repeat those probes there. [Source and package checks](development.md#architecture-checks)
cover member roots, declared and resolved edges, features and inherited lints. The package check
also rejects unregistered local library names and Cargo aliases such as `win` for `windows-sys`.
Native writer scans include `crates/`. The syntax checker cannot prove arbitrary macro expansion, generated code or
all alias resolution. Review public exports and rerun compiler probes on each proposed layout.

## Costs and verification limits

For each proposed split, compare build time, binary size and hot-path allocations, calls
and synchronization on both sides under the [same workload](performance.md#measurements).
Record the compiler restriction gained and which CI rules must remain. A build-time
improvement alone gives no evidence of lower runtime cost.

Windows x64 MSVC, Rust and Cargo 1.99.1. The Desktop fixture used two jobs and fresh targets.
First check and median of three unchanged checks in milliseconds were 959/55 for App-only Desktop
and 1,242/85 for its workspace. With shell bindings they were 2,717/65 and 1,960/63 respectively.
These are small library builds without CPUI.

| Disposable Process List trial | One package | App, Observe and Model |
| --- | ---: | ---: |
| Cold check / release build, one sample in seconds | 5.554 / 6.068 | 5.293 / 6.306 |
| Release executable bytes | 141,824 | 145,920 |
| Warm check, unchanged / App edit / plan edit, median of five in ms | 79.7 / 161.5 / 164.9 | 81.0 / 162.2 / 199.5 |
| Synthetic plan loop, median ns per row over eleven runs | 4.004 | 3.978 |

Each warmed loop processed 500,000 rows with 2.5 million property callbacks and the same checksum.
It measures neither Windows latency nor full product costs. The pilot's paired full-column CPU
measurement was 16.28 ms per refresh on both sides.

In five alternating debug pairs for this change, median full-column latency was 36.82 ms before
and 35.07 ms after. The respective p95 values were 42.83 and 43.41 ms. Hidden columns requested
zero readings across 240 warm refreshes.

In a separate 12-pair debug run, median CPU per full-column refresh went from 33.53 to 31.25 ms.
Each batch used process CPU deltas over 24 warm refreshes. Median returned values stayed at 995.
These timings include test overhead and cannot predict release performance. Keep the same seven
readings, no extra hidden requests, shared verified property handle, reused Efficiency Mode sample
and lazy thread inventory.

Before closing performance verification, repeat idle runs, count wakes and timer activity, capture
energy traces and time interactive tray operations. Keep the existing recovery, admission,
cross-session and release smoke checks. No broad extraction or privilege change is authorized by
these trials.
