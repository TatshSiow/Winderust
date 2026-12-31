# Restructuring and M9 certification review

## Decision

The approved M8 integration retired all tracked dependency findings. Keep one Windows
executable with nine logical owners. A clean inventory establishes the dependency checkpoint.
Behavioral, recovery and performance certification remain separate release decisions.

**Hold release promotion.** [Integrated dev at 46fa691266](https://github.com/TatshSiow/Winderust/commit/46fa69126601d430f5f026d178fdd8e577d83a5e)
includes the critical shutdown diagnostic fix. Of 24 scenarios, 23 pass at their
stated scope. R2 records the limit of single-owner recovery. L2 still requires
verification during a real elevated session end. See the
[acceptance register](restructuring-acceptance.md). Keep CPUI and cpui-test on 0.3.0
for the performance comparison.

| Checkpoint | Distinct | Locations | Forbidden directions | Mutually reachable pairs | Retired |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Approved source](../scripts/architecture/reviewed-base.txt) | 3,072 | 3,497 | 32 | 36 | 0% |
| [Workspace, #120](https://github.com/TatshSiow/Winderust/pull/120) | 171 | 198 | 5 | 0 | 94.43% |
| [Privileged commands, #125](https://github.com/TatshSiow/Winderust/commit/1a421b500bf78a157e8d7cd74a9ea13db2de40c4) | 62 | 68 | 4 | 0 | 97.98% |
| [M8, #130](https://github.com/TatshSiow/Winderust/commit/f38dac22ef961bc287bccca9f6e698221a09e055) | 0 | 0 | 0 | 0 | 100% |

## Actual logical graph

The union across the eight Windows configurations contains 25 distinct component edges.
Each row lists the destinations referenced by its source. Read top to bottom for one
topological order. See the [physical review](physical-architecture.md) for mixed directories,
visibility limits and the distinction between physical imports and logical cycles.

| Source | Direct destinations |
| --- | --- |
| Host | Desktop, App, Runtime, Control, Winread, Model |
| Desktop | App, Model |
| App | Runtime, Policy, Winread, Observe, Model |
| Runtime | Control, Policy, Winread, Observe, Model |
| Control | Winread, Model |
| Winread | Observe, Model |
| Policy | Observe, Model |
| Observe | Model |
| Model | None |

[Development checks](development.md#architecture-checks) compare every candidate with zero,
the original ceiling and verified CI checkpoints. Keep feature-conditional code, tests,
re-exports and native writers inside their ownership boundaries. The checkpoint applies
to rollback too. Repair behavior through the current owner and repeat the affected cases.
Preserve the original approved source and progress denominator.

## Integration and behavioral evidence

Each PR was refreshed against its predecessor. Both recovery subprocess suites,
the three session and visibility traces, package and ownership checks passed in each run.
The comparison used separate Cargo targets for the independent and combined builds.

| PR | Integrated dev | Default | All features | Checker | Evidence |
| --- | --- | ---: | ---: | ---: | --- |
| [#126](https://github.com/TatshSiow/Winderust/pull/126) | [1963986dfd](https://github.com/TatshSiow/Winderust/commit/1963986dfd04722bd9b7b13990669c49334073aa) | 2038 | 2052 | 31 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50728316749) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50728316749/artifacts/17407787942) |
| [#127](https://github.com/TatshSiow/Winderust/pull/127) | [d9f81c9074](https://github.com/TatshSiow/Winderust/commit/d9f81c907468d08f9bb80ca433c85fc132bc22e8) | 2042 | 2056 | 31 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50729833995) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50729833995/artifacts/17408069221) |
| [#128](https://github.com/TatshSiow/Winderust/pull/128) | [8d1e462811](https://github.com/TatshSiow/Winderust/commit/8d1e46281193c0e210dad01c3ef65e1b5feacd0a) | 2046 | 2060 | 31 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50731363606) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50731363606/artifacts/17408778439) |
| [#129](https://github.com/TatshSiow/Winderust/pull/129) | [59a790266d](https://github.com/TatshSiow/Winderust/commit/59a790266dbd49a3b461fc15279b24b0dffaebb1) | 2048 | 2062 | 31 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50732852018) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50732852018/artifacts/17408499911) |
| [#130](https://github.com/TatshSiow/Winderust/pull/130) | [f38dac22ef](https://github.com/TatshSiow/Winderust/commit/f38dac22ef961bc287bccca9f6e698221a09e055) | 2050 | 2064 | 32 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50735831203) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50735831203/artifacts/17410992045) |
| [#131](https://github.com/TatshSiow/Winderust/pull/131) | [76b493829a](https://github.com/TatshSiow/Winderust/commit/76b493829a2437b1a6d7f3c4f65abdfe1418a435) | 2051 | 2065 | 32 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50760857782) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50760857782/artifacts/17421565570) |
| [#132](https://github.com/TatshSiow/Winderust/pull/132) | [bf2c6cb2fe](https://github.com/TatshSiow/Winderust/commit/bf2c6cb2fec4fcec7fb2b730328bb9b7494775ec) | 2053 | 2067 | 32 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/50764344745) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/50764344745/artifacts/17423030825) |
| [#138](https://github.com/TatshSiow/Winderust/pull/138) | [0d4bacea66](https://github.com/TatshSiow/Winderust/commit/0d4bacea66a0f70246daa5c7dc755a7265e2b148) | 2054 | 2068 | 32 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51214578454) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51214578454/artifacts/17613469865) |
| [#139](https://github.com/TatshSiow/Winderust/pull/139) | [1eea91bdf0](https://github.com/TatshSiow/Winderust/commit/1eea91bdf0313bf4b9b65e1c83d68acb65e6c8d4) | 2054 | 2068 | 32 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51218569235) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51218569235/artifacts/17615197972) |
| [#136](https://github.com/TatshSiow/Winderust/pull/136) | [9dbf2a2f15](https://github.com/TatshSiow/Winderust/commit/9dbf2a2f15c6e9037ad936bd937e54b803a13484) | 2054 | 2068 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51222999850) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51222999850/artifacts/17616088981) |
| [#133](https://github.com/TatshSiow/Winderust/pull/133) | [0dbae42e58](https://github.com/TatshSiow/Winderust/commit/0dbae42e5880b93b84107c91118c2372627de23b) | 2054 | 2068 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51227857098) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51227857098/artifacts/17618543816) |
| [#140](https://github.com/TatshSiow/Winderust/pull/140) | [e0350d946c](https://github.com/TatshSiow/Winderust/commit/e0350d946cfc9156a52a93b188b6c7968567303c) | 2054 | 2068 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51231989992) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51231989992/artifacts/17619324790) |
| [#141](https://github.com/TatshSiow/Winderust/pull/141) | [c5cabce6e7](https://github.com/TatshSiow/Winderust/commit/c5cabce6e727d37db673f00e12ccb316a6c6fcc9) | 2054 | 2068 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51301812849) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51301812849/artifacts/17650306684) |
| [#142](https://github.com/TatshSiow/Winderust/pull/142) | [4328f01259](https://github.com/TatshSiow/Winderust/commit/4328f0125934e93f76c737bf37c88b586534e394) | 2060 | 2074 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51480375670) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51480375670/artifacts/17726125516) |
| [#143](https://github.com/TatshSiow/Winderust/pull/143) | [43262356b1](https://github.com/TatshSiow/Winderust/commit/43262356b1e4efed24bca7b0a39b7e57c9ccff9c) | 2060 | 2074 | 33 | [Windows](https://github.com/TatshSiow/Winderust/actions/runs/51484584712) · [inventory](https://github.com/TatshSiow/Winderust/actions/runs/51484584712/artifacts/17727990289) |

The recovery suites ran 15 cases each through #131 and 16 each from #132.
From #139, both suites emitted all 16 distinct native verification markers.
No unsupported case counted as executed. Each integrated inventory matched
all 21 local tables across the current, preceding and original checkpoints.
The zero gate is mandatory. The workflow pin in #133 only affects manifest
publication. No Pages deployment or release ran as part of this review.

The reviewed #130 head and integrated dev share Git tree `2d732ff2c398b1847d776649bde784bf916b30fa`.
All seven inventory tables matched the local run for each of the current, previous and
approved sources. The checker reported no duplicate tracked owners. The default local
check and the explicit comparison against #125 both rejected two reinstated Host imports
in a disposable copy with the permanent gate. Removing them restored a clean run.

The [synchronized branch](https://github.com/TatshSiow/Winderust/actions/runs/50737371646) passed on the identical source tree.
For the results and limits of each scenario see the [24-case register](restructuring-acceptance.md).
The compiler isolation trial only covers the Process List choices. Raw Windows references can
still compile within the single package. Keep CI, live authorization and mutation ownership
checks in place.

### Scope of the behavioral checks

- [Integrated #138](https://github.com/TatshSiow/Winderust/actions/runs/51214578454)
  and [integrated #139](https://github.com/TatshSiow/Winderust/actions/runs/51218569235)
  repeated the Windows suites. On `0d4bacea66` the active-worker case also passed
  13 local all-feature runs. On a clean export of `e0350d946c` all six tests
  passed in each of 12 runs with four test threads. Use the all-feature binary
  with filters `active_passes_order_observations`, `shutdown_during_sampling`
  and `recovery_client_finish_`. The local L1 and L2 runs used separate Cargo
  targets with the wildcard dependency optimization level set to zero.
  Both shutdown callers agreed after closing intake, draining queued commands
  and returning the action log. The test exercises active
  scans and an injected failure. It does not order every wake under contention.

- The M8 tree at #130 passed the local all-feature run and a focused rerun of 212 tests
  covering both languages, input, lifecycle and command boundaries. Four ignored tests in
  the focused filter were outside its automatic count. On disposable Windows children the
  seven requested readings matched separate Immediate Action checks with uniform and mixed
  thread priorities. Both priority withdrawal orders, the sibling handoff, bulk trim and
  Stop Tree with due and pending deadlines passed. These checks do not authorize mutations
  from display data.
- The compiler trials at `08791224` had 14 positive runs and 18 intentional compiler
  errors. The choice view, command boundary, dependency declarations and tested labels
  match the integrated tree. The W3 temporary bilingual column touched six files and
  performed one open and one read only when shown. P1 compared 518,400 decisions against
  `1c7a7b89b78d77314d99bbc5e11c1b6ac1b2adec`. The integrated W3 trial passed 48 focused tests
  including English and repeated the extension check in Traditional Chinese. P1's trace
  matched the reference byte for byte (SHA-256 prefix `86214e795862`). Each used an
  isolated test target, with dependency optimization disabled for the functional replay.
- In a disposable instrumented copy, both runs of
  `shutdown_during_sampling_rejects_late_callbacks_and_taken_command` recorded 46 markers.
  Shutdown arrived during bottleneck sampling. The taken command was rejected. The worker
  reached the placement check, observation updates, release retries, publication and wait
  before shutdown cleanup. With an unavailable session and a configured By Running App
  rule, the power check replaced the ordinary decision clear. The other markers kept their
  order. These are entry markers, including paths for disabled features. They do not show
  that every feature was active or that Windows calls completed.
- [#131](https://github.com/TatshSiow/Winderust/pull/131) corrected a missing report
  during simulated session end. After handoff, the worker retains cleanup
  ownership while Host reports uncertainty before flushing diagnostics.
  The subsequent [L2 checks](#l2-shutdown-evidence)
  distinguish reporting, storage acknowledgement and capture cleanup.
- [#132](https://github.com/TatshSiow/Winderust/pull/132) includes the second committed
  transition back to the original plan during an outage. It injects a broken acknowledgement
  after the watchdog accepts Begin or Commit on a real pipe. Both cases blocked further
  commands and retained a journal obligation. With a failed Begin reply the child stayed
  at baseline. With a failed Commit reply the verified change was recovered.
- All 16 expanded subprocess cases ran on the local machine without unsupported skips.
  Single-owner loss restored the original CPU Set selection (none) and affinity `0xff`.
  With the parent blocked, killing the helper and then the parent left CPU Set 256 or
  affinity `0x1` in the surviving child. The priority case retained Idle. This deliberately
  removes both opportunities for recovery. It does not simulate exact simultaneous timing.

### L2 shutdown evidence

Before #142, ten simulated session ends on `e0350d946c` logged the warning
before completion on writable storage. An exclusive file lock lost both
records in all five trials despite a completed flush.
[#142](https://github.com/TatshSiow/Winderust/pull/142) requires a receipt
for the individual warning after write and sync. Ordinary submission remains
nonblocking. Verify three distinct outcomes.

1. **Shipping binary.** Run the unmodified `4328f01259` release in recovery
   mode. On a system without another instance or a managed plan, keep one
   disposable helper on an empty pipe. Let four isolated copies time out
   waiting for the recovery handoff. Check `recovery.watchdog.failed` after
   each exits. With writable logs the primary held one record. With only
   `winderust-recovery.log` locked, `winderust-recovery.shutdown.log` held
   one record in both trials. With both locked, neither retained a record.
   All four returned 2 after 5.09–5.14 s including the 5 s handoff wait.
   This fatal path always exits 2, regardless of delivery.
2. **Host exit status.** Two unoptimized test exports of `c81eb3eb4c`
   (same tree as `4328f01259`) kept the exit decision in `main()`. One
   replaced startup with a warning sequence. The other exercised the
   offscreen handoff and session-end callback with simulated capture and
   recovery. Another process locked the files and checked them after exit.
   Across five repetitions of 14 cases, all 40 expected successes returned
   0 and all 30 unconfirmed deliveries returned 1. A locked primary sent
   warnings to the fallback. After unlocking both files, a later successful
   write did not clear the earlier failure.
3. **Native cleanup.** The desktop executable still needs the same lock
   trials during real elevated session termination in an isolated session.
   Verify cancellation, ETW session and lease identity, helper exit, failed
   stop or clear, mismatched ownership, restart and competing capture.
   Inspect the logs after termination. A persisted warning can report
   unconfirmed cleanup. A successful cleanup cannot prove delivery.

Use three consecutive warnings for unconfirmed capture, unconfirmed exit
and failed recovery, then a separate final queue flush. Times below sum
the measured calls, excluding fixture coordination, in five processes per
condition. Storage stalls are injected. Locks are real.

| Condition | Median ms | Range ms | Exit |
| --- | ---: | ---: | ---: |
| Writable | 3.95 | 3.42–4.55 | 0 |
| Primary locked | 4.30 | 3.96–4.78 | 0 |
| Both locked | 1.27 | 1.18–1.36 | 1 |
| Both locked until third warning | 2.35 | 2.28–3.17 | 1 |
| Primary stalled for 20 s | 541.43 | 530.32–632.17 | 0 |
| Both stalled for 20 s | 817.43 | 812.96–825.75 | 1 |

With both sinks stalled, the median sum for warnings alone was 614.23 ms.
Individual calls took 200.40–214.09 ms. The 200 ms wait budget is per
warning and excludes scheduling overhead. The final flush took a median
202.50 ms. External time from the test gate to exit was 826.87–838.26 ms.
Ordinary submission during the dual stall took 8–22 µs. These timings
exclude forced termination and power loss.

**Integrated recheck at [453936f0](https://github.com/TatshSiow/Winderust/actions/runs/52759069681).**
Both Windows suites verified that losing the handoff receiver after worker
startup keeps the capture with the editor until cancellation or an already
queued cleanup failure arrives. The previous report survived both paths.
The two unoptimized Host fixtures above repeated all 14 cases five times
on Windows 11 x64 on AC. All 40 confirmed deliveries exited 0 and all 30
unconfirmed deliveries exited 1, including after storage recovered. With
both writers stalled, three warnings plus the flush took a median 826.80 ms
(818.91–840.91 ms). File locks and process exits were real. Session end,
capture and recovery were simulated. Native L2 remains open.

Two further runs on c52cf9eb, which shares its product sources with 46fa691266,
each reproduced all 70 outcomes. The quiet run took a median 824.53 ms with
both writers stalled. Two earlier attempts exposed separate timing limits.
The fixture now waits for the delayed producer to return before checking
its receipt. A queue flush alone could race that check. Under contention
the fallback also wrote records without confirming delivery in time.
That result remained unconfirmed. The interrupted trial recorded no exit code.

### Recovery after owner loss

On #132, standalone and all-feature subprocess runs used `--show-output`. Each
reported three CPU Set and three affinity readbacks, with no unsupported messages.
A green test total alone can hide unsupported native operations. The integrated
[#139 fixture](https://github.com/TatshSiow/Winderust/pull/139) labels each operation
and exit combination. Both [integrated suites](https://github.com/TatshSiow/Winderust/actions/runs/51231989992)
verified all 16 combinations. A single-processor control exercised both a completely
skipped operation and a mixed result within one test. Strict mode rejected both.
Require all 16 distinct scenario and exit markers per suite. A strict failure can
end a test before its next subcase. Count missing markers as unexecuted.

When both owners die, the in-memory journal and original values disappear with them.
Leave surviving processes untouched on the next launch. Even if PID, creation time
and executable match, a value equal to the old request may reflect an intervening
external change. A safe redesign would need a protected durable record of the original
value, intended write and acknowledgement state, one recovery owner, stale-record
rejection and independent live authorization. Refuse replay when ownership or later
changes cannot be established. This decision adds no service or permanent watchdog.
Existing managed-plan cleanup retains its own identification and safety rules.

### Elevated Windows evidence at #130

The disposable native probes used `f38dac22ef` with test-only instrumentation.
The capture fixture directed the supervisor to the unmodified release executable. Probe
results describe this Windows 11 machine only.

| Fixture | Observed result | Limit |
| --- | --- | --- |
| TCP and audio | Both IPv4 and IPv6 loopback recorded 16,384 bytes in and out. Silent playback read inactive, active, inactive. | Local connections and one audio session |
| Executable identity | Case variants of one file matched locally and via the localhost administrative share. The same spellings in an NTFS case-sensitive directory with distinct files compared unequal. | No remote server, share outage or cross-domain access |
| Inactive tuning | The energy preference round trip passed. The active plan and plan list matched afterward. | One disposable plan |
| Launch priority | The first attempt stopped before registration because the fixture directory was missing. With a private target directory, the selected path, same-name control and removal checks passed. No new fixture keys remained. | Disposable executables only |
| Interrupt Timing | Cancelled at 1,330 ms. The shortened two-second deadline timed out at 2,244 ms. Restart completed at 5,319 ms. A competing lease was refused in each run. The lease cleared and no trace remained. | A separate worker ran live. Failed stop, failed clear and lease mismatch used simulated faults. |

## Measurement boundaries

Use the [performance contract](performance.md) and retain the 5% investigation threshold.
The comparison revision `1a421b500bf78a157e8d7cd74a9ea13db2de40c4` predates the final five
M8 merges. The earlier application and settings comparisons below have different
references. Use only the three checkpoints in the next section for the M9 comparison.

### Three M9 checkpoints

Use the [integrated benchmark tools](../benchmark/README.md). The original
18-case measurements used [bd60a7c102](https://github.com/TatshSiow/Winderust/tree/bd60a7c1021a6098e700c4d41127ffda8d16d851/benchmark).
The integrated build is the candidate under review. Repeat affected measurements if
the final product sources or dependencies change. All three builds used CPUI 0.3.0,
Rust 1.99.1 x64 MSVC and separate targets on Windows 11 Home 10.0.26300, Intel Core
5 210H, Balanced, AC unless specified. Use `cargo build --release --locked -p winderust --bin winderust`
for the application. Hashes below identify the local binaries.

| Checkpoint | Git revision | Application SHA-256 prefix |
| --- | --- | --- |
| Original | `070f534031b329ceec1c1e00f72d4f590b7866c3` | `0947a99f5a43` |
| Intermediate | `e4c1f818f38ef2a000da74a4a5eb0722b015c568` | `516753744adc` |
| Earlier integrated control | `bf2c6cb2fec4fcec7fb2b730328bb9b7494775ec` | `d62694034bbc` |
| Earlier dev, #140 | `e0350d946cfc9156a52a93b188b6c7968567303c` | `1b50d0b3caf6` |
| Integrated helper, #142 | `4328f0125934e93f76c737bf37c88b586534e394` | `669a239c7913` |

The full application measurements below refer to #140 as verified dev.
#141 and #143 changed documentation only. #142 changed shutdown diagnostics.
The preview and first synthetic comparisons use the earlier integrated control.
Between that build and #140, product changes were confined to `#[cfg(test)]`.
Keep their binary hashes and benchmark exports separate.

#### Full application and helper on verified dev

Use a separate copy of each locked release image and settings beside it. Check the
binary and settings hashes before and after each run. Start minimized, leave
updates and startup registration off and use direct Exit confirmation. The
disabled profile has master automation off. The active profile enables master
automation and one read-only Instance Limits rule for an absent executable with
notifications off. It exercises scanning without an eligible mutation. Both
supplies used the same profiles with hashes starting `414acb9df11e` and
`9cfb857e9d29` respectively.

On AC run the active profile in verified dev, original, intermediate order.
Reverse the order for the disabled profile. On battery reverse the build order
within each profile relative to AC. Measure 30 seconds parked with each profile,
then 45 seconds on the restored Dashboard with automation off. Wait six seconds
before collecting endpoint counters. Sample the app and its verified helper
every 15 seconds. Check the workspace title and PID. An auxiliary window can appear visible
while the main workspace is hidden. Only use complete, single-generation windows.
The table shows one window per build and condition. Values within each cell follow
original, intermediate, verified dev order. Cycles are in millions.

| Supply | Window | App CPU ms | App cycles | Helper cycles | Matched app thread switches |
| --- | --- | --- | --- | --- | --- |
| AC | Tray, off | 15.6 / 0 / 0 | 14.38 / 3.35 / 3.30 | 1.22 / 1.18 / 1.13 | 517 / 96 / 124 |
| AC | Tray, Instance Limits | 15.6 / 15.6 / 0 | 45.15 / 49.38 / 38.59 | 1.36 / 1.45 / 1.19 | 276 / 294 / 69 |
| AC | Visible Dashboard | 921.9 / 1,046.9 / 859.4 | 2,356 / 2,395 / 2,290 | 0.48 / 0.38 / 0.50 | 8,200 / 9,099 / 8,420 |
| Battery | Tray, off | 0 / 0 / 0 | 1.30 / 0.83 / 1.22 | 3.42 / 1.60 / 2.28 | 3 / 1 / 2 |
| Battery | Tray, Instance Limits | 31.25 / 31.25 / 0 | 74.33 / 61.54 / 83.20 | 1.62 / 1.61 / 1.48 | 195 / 159 / 239 |
| Battery | Visible Dashboard | 1,968.75 / 1,250 / 2,406.25 | 5,611 / 3,660 / 5,945 | 0 / 0 / 0 | 12,161 / 10,161 / 11,517 |

AC had 324–333 processes at the end of each phase. All 12 Dashboard samples were
visible in the background. Dashboard private bytes changed +1.01 / −0.30 /
−0.09 MiB and handles changed 0 / −4 / 0. GDI and USER counts at both endpoints matched
for every app window. Helper handles held steady during Dashboard sampling.
Earlier 45-second AC controls on `bf2c6cb2fe` gained 0.57 and 0.81 MiB.
Short periods cannot establish stability.
The helper and application both accumulated cycles during periods with zero
reported CPU time. Switch counts use separate CIM reads around the sampler.
They span a longer interval and include only matching thread IDs. They cannot
establish wake counts or causes.

Each of the twelve parked helpers accumulated cycles in only one of its two
15-second intervals. Each helper gained one handle during that interval.
Two new thread IDs appeared and two or three disappeared. It was the first
interval in all six battery runs and one AC run. Aligning samples by helper
creation time shows that all twelve intervals included process age 30 seconds.
These samples cannot locate the exact event or establish a repeating timer.

Battery windows ended with 328–336 processes. Only the intermediate Dashboard
was in the foreground at all four of its samples. The original and verified
dev were in the background at all eight samples. Exclude the intermediate
from matched Dashboard comparisons. Private bytes rose 0.71 / 1.29 / 0.69 MiB.
Working sets rose 0.62 / 0.80 / 0.28 MiB. Each Dashboard lost two handles. GDI and
USER counts were unchanged at the endpoints.

On battery, verified dev used 22.22% more Dashboard CPU time and 5.94% more
cycles than the original. Active tray cycles rose 11.94%. The corresponding
AC changes were −6.78%, −2.82% and −14.54%. Repeat the battery measurements
under the 5% investigation rule. With one window per condition, different
process populations and opposite results across supplies, the direction of
any sustained change remains unknown.

Rechecking those same windows, the combined app and helper cycle rates in millions
per second were as follows. Sum the rates measured on each process's own clock.
Only one helper accrued a measurable CPU-time tick, 15.625 ms in the AC integrated
tray with automation off. Keep the cycle measurements even when CPU time reads zero.

| Window | AC original / intermediate / integrated | Battery original / intermediate / integrated |
| --- | --- | --- |
| Tray, off | 0.520 / 0.151 / 0.147 | 0.157 / 0.081 / 0.116 |
| Tray, Instance Limits | 1.550 / 1.694 / 1.326 | 2.531 / 2.105 / 2.822 |
| Dashboard | 52.36 / 53.21 / 50.88 | 124.68 / 81.32 / 132.08 |

For a joint comparison require the same foreground state at every sample and
a process population span of at most ten across the six windows. Only the disabled
tray qualifies. Active tray endpoints span 324–335 and Dashboard focus differs.
One block cannot estimate variation. For the repeat, rotate each build through
all three positions and reverse those orders across six blocks per supply. Keep
the power plan, profiles and warmups fixed. Record populations at both endpoints,
verify process identities every five seconds and report individual pairs, median,
interquartile range and direction counts. Keep these repeats separate from the
15-second sampling series.

All twelve app and helper pairs exited with code zero. Times below are ranges
in milliseconds. First restore measures window visibility. A separate startup
probe identified an enabled Search field but could not reliably identify the
first populated percentage cell.

| Supply | Tray host detected | First restore | Final Exit invocation to process exit | Logged exit request to completion |
| --- | ---: | ---: | ---: | ---: |
| AC | 131–217 | 18–40 | 2,041–2,048 | 16.2–18.3 |
| Battery | 224–529 | 29–85 | 57–83 | 30.5–43.4 |

Keep the roughly two-second AC interaction delay separate from restoration.
On battery, the verified dev trial with automation off first restored in 56 ms.
UI Automation later found no matching Exit control. The harness requested
another restore and retried the prompt. The full interval from the first close
attempt to confirmed pair exit was 6.57 seconds including harness waits.
The final invocation alone took 83 ms.

The package meter ranged from 35.02 to 36.79 W on AC and 8.60 to 11.32 W on
battery. The 60-second controls without Winderust before and after each series
measured 35.50 / 36.14 W on AC and 11.31 / 9.22 W on battery. Battery charge
fell from 100% to 89% over the entire mixed run. These readings include other
activity and the observer. Neither isolates Winderust energy consumption.

Exclude the earlier master-disabled Instance Limits fixture from active comparisons.
Two exploratory runs lost the Exit accessibility target after minimization and
needed manual confirmation. Both logs confirmed cleanup. Treat this as an open
interaction observation. The direct Exit runs avoided the minimize step.

The #76 probe on `460c6bbe10` lacked foreground at 1,120 pixels and failed to
open Search. Two AC attempts on verified dev timed out waiting for foreground
after 30 and 90 seconds, before either width could be sampled. Both pairs
exited cleanly. Exclude all three attempts from foreground comparisons.

Two separate offscreen runs of the production `TabLayout` and `TabStrip`
code passed nine tests each on CPUI 0.3.0. Exercise both languages, line
and nested tabs, eight labels in a 320-pixel strip and motion at 0, 0.12
and 1. Home, End and arrow keys revealed the selection. Scrolling to
either edge preserved it. With a simulated Search field over disabled tabs,
Tab skipped the list and AccessKit focus and click left Search focused.
Fresh input worked after closing it. At default motion the covered fixture
reached four consecutive single-pass frames without immediate repaint within
11 simulated 16 ms frames. Repeat on an unlocked desktop with the real overlay,
native wheel, screen reader and focus transitions before closing #76.

#### Recovery helper at 30 seconds

In a separate AC experiment on `5edb43ac33`, stagger three non-elevated
test children by 1.75 seconds. Compare a blocking pipe alone, the production
watchdog loop and the loop with diagnostics. Supply no commands, reject any
unexpected request, replace cleanup with an empty-journal assertion and close
stdin for orderly exit. Measure from age 5 to 39 seconds, sampling about
every 50 ms around age 30. Repeat with per-thread tracking. The values below
are total observed process cycles during those 34 seconds.

| Fixture | Process counters only | With thread tracking |
| --- | ---: | ---: |
| Pipe | 1,063,373 | 886,235 |
| Watchdog loop | 752,102 | 1,128,960 |
| Loop with diagnostics | 788,389 | 673,345 |

Each child recorded one interval of activity near 30 seconds, a zero CPU
clock delta and no handle change. In each profiled child, three threads
with entry addresses in `ntdll.dll` accounted for the entire cycle delta.
They started 3.15–4.22 ms after launch and exited at age 30.006–30.017 s.
Neither the loop nor the diagnostic writer accrued observed cycles.
Build monitoring missed part of the second block before the pulse. The
test harness also showed this activity without the watchdog. It did not
reproduce the extra handle or the two new thread IDs in production.
Trace the real pair before attributing those differences to any component.

#### Isolated production recovery helpers

Use the original, intermediate and #142 release images on AC. Check for
other instances and managed plans first. Start each isolated copy with
`--winderust-recovery-watchdog` and an empty command pipe. Sample from
age 5 s, then close the pipe and verify clean exit and unchanged plans.
Repeat with thread counters and Windows process snapshots. Each cycle
count below represents one launch. #143 has the same product sources as #142.

| Image | Process only to 43 s | Snapshots to 43 s | Snapshots to 130 s | Handles |
| --- | ---: | ---: | ---: | ---: |
| Original | 1,517,913 | 2,768,908 | 2,570,537 | 207 → 208 |
| Intermediate | 2,332,108 | 2,065,459 | 1,612,803 | 207 → 208 |
| #142 | 2,506,290 | 2,365,977 | 2,164,377 | 207 → 208 |

Every launch gained one handle near 30 s and recorded measurable cycles
despite a zero CPU time delta. In all profiled runs one ALPC port disappeared
and a manual-reset event and a handle to a new thread appeared. Three
startup threads exited and two started. Threads with entry points in
`ntdll.dll` accounted for the cycle deltas. Entry addresses cannot identify
the caller.

Repeat for 130 s in intermediate, #142, original order without competing
builds. Handles stayed at 208 after the transition. A fourth thread retired near
67 s on the original and #142, using 842,957 and 741,081 cycles respectively.
It remained alive on the intermediate build. A separate #142 pilot also
observed this exit at 67 s. Compilation overlapped the pilot and some
short trials. Trace the full application and helper together to assess
sustained growth, CPU cost and energy.

#### Read-only Dashboard and Process List

The same `--cpui-preview` entry point on all three revisions opens a 1,040 by 700
window with two live readers. It bypasses the full shell, tray, automation and helper.
Use isolated copies with the same English system-theme settings (`b764391ba4cc`).
The desktop was locked. Windows reported a visible, non-minimized background window.
These conditions cannot verify foreground responsiveness or tray behavior.

Run all six permutations of the three builds once each. Check binary and settings
hashes before every launch. Detect the process's CPUI window by polling every
10 ms. Wait six seconds, sample at 0, 10, 20 and 30 seconds, then request close
and wait for exit. Leave two seconds between runs. All 18 exited with code zero.
Window time measures warm window detection, without testing usable data or input.
The table gives medians and ranges over six launches per build. Memory is the
change during the 30-second observation.

| Build | Window ms | Exit ms | CPU ms | Million cycles | Private MiB | Working set MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original | 59.6 (54.1–66.7) | 15.9 (15.5–17.4) | 273 (78–359) | 670 (655–685) | +0.64 | +0.65 |
| Intermediate | 64.2 (58.3–67.8) | 15.9 (14.5–17.4) | 227 (156–422) | 675 (671–679) | +0.62 | +0.68 |
| Integrated | 63.3 (55.6–70.0) | 16.3 (15.0–19.2) | 219 (63–422) | 691 (675–692) | +0.67 | +0.57 |

The integrated build used more cycles in every paired run. The median paired
increase was 2.66% over the original and 1.87% over the intermediate. Individual
CPU-time changes against the original ranged from −83% to +440%. Keep CPU
efficiency open. Window detection against the original (+9.91% paired) and
exit against the intermediate (+6.76%) warrant a finer timing probe. The
window median difference was smaller than one poll interval. All six original
and integrated periods gained two handles. No GDI or USER endpoint count grew.

After six seconds of warmup, sample one integrated process every 30 seconds.
All 121 samples arrived within 17 ms of schedule. Each row shows the endpoint
and CPU time and cycles since the preceding row. Memory is in MiB.

| Minutes | Private | Working set | Handles | Threads | CPU seconds | Billion cycles |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 12.86 | 33.86 | 383 | 17 | — | — |
| 15 | 15.27 | 36.96 | 371 | 10 | 8.250 | 22.685 |
| 30 | 15.34 | 36.99 | 371 | 10 | 8.297 | 21.806 |
| 45 | 15.79 | 37.29 | 371 | 10 | 7.875 | 21.304 |
| 60 | 15.87 | 37.44 | 371 | 10 | 7.844 | 20.997 |

Private memory rose 3.01 MiB. The first 15 minutes accounted for 2.41 MiB.
The next quarter looked flat, then memory rose again. The last half hour
added 0.53 MiB. Sampled handles ranged from 371 to 385, with 371 at every
sample from minute eight onward. Threads ranged from 9 to 17, GDI objects
held at 16 and USER objects varied between 21 and 22. The process exited
cleanly. Compiles and worker tests overlapped part of the hour. This result
establishes neither a leak nor a lasting plateau. Repeat through four and
eight hours with the full application and its helper.

The six integrated preview runs still used more cycles after normalizing for
elapsed time. All six ended before the first minute of chart history filled.
In the one-hour run, private memory was flat in 67 of the last 100 intervals.
It increased 512 KiB from 35:00 to 37:30, then fell 24 KiB through minute 60.
Three persistent threads accounted for 99.76% of the one-hour CPU delta after warmup.
The preview entry point, table rendering, chart drawing, Toolhelp scan and
reader scheduling excerpts matched across revisions. Compare reader wake timing,
heap and render costs separately
with fixed and changing catalogs. No cause or sustained leak is established.

#### Automation and storage failures

The [idle worker sampler](../benchmark/README.md#idle-worker-overhead) measured
six AC launches of a release test binary built from 7341a31e, with identical
product and test sources to 46fa691266. Each measured 5.5 seconds disabled,
then 5.5 seconds with one absent-target Instance Limits rule after warmup.
Disabled windows admitted no worker. Each enabled window added one thread,
three handles and five deadline passes. Median process cycles rose from
567,571 to 5,567,117. The worker used a median 1,021,090 cycles per pass
and recorded five or six context switches per window. Separate attribution
runs counted five basic process queries, six with a synthetic session change
and none disabled. No shared process open occurred. These tests supplied
power and watcher state. Full-shell costs, OS wakeups and battery use
require separate measurements.

In a disposable #132 test build, set both visibility callbacks in `idle_profile.rs`
to hidden and extend both 5,500 ms intervals to 1,800,000 ms. Keep the supplied AC
observation and watcher coverage. After warmup, the disabled case admitted no worker
and recorded zero passes, wakes or scans. One read-only Instance Limits rule for an
absent executable produced 1,782 passes, 1,815 wakes and 1,782 scans in 30 minutes.
Both lifecycle checks passed. The cases ran concurrently in a test process
with the retry fixture. These counts cover the automation loop only.

In `parked_exclusion_save_backs_off_on_one_worker_and_recovers`, replace the test
clock advance with a wait for the worker callback, bounded by the interval plus
ten seconds. Keep the injected save denial for 15 attempts. One worker delivered
the callbacks after 5, 10, 20, 40, 80 and 160 seconds and nine more at the
300-second cap. The last callback arrived 3,015.112 seconds after the start.
No deadline fired early. Observed lateness ranged from 0 to 13 ms. After the
denial cleared the editor persisted both exclusions to a temporary file, retired
the retry and shut down cleanly. This measures real deadlines under simulated
denial. It cannot establish the cost of native filesystem failure in the tray.

#### Matched synthetic catalogs

**All CPU Limiter numbers in this section measure controlled dispatch failure.**
The controller stub returns `benchmark stop` on entry, before mutation. The timing
and heap measurements cover that failure path. Successful application, retention
and withdrawal use the [separate reconciliation fixture](#successful-cpu-limiter-reconciliation).

The release test harness disabled LTO and used 16 codegen units. Run `catalog.py`
with `070f534031`, `e4c1f818f3` and `bf2c6cb2fe` in that order and `--check` first.
For each revision the 18 cases with three untimed passes yielded 22,424 identical ordered controller
requests (SHA-256 `2fc7c26d53b021e7801f891720bf7d3e11750dfcf94b6f1aed7b5db795b5cd32`).
Each request matched the expected PID, creation time, operation and value. Supply
session IDs, use name rules and disable visibility checks. The original export
lacks the later path callbacks. This covers neither path fallback nor live writes.

Reuse timing binaries `f9947fdfa71c`, `3650e85f4165` and `7b3671f54157` in table
order, without allocation or telemetry instrumentation. Rotate through all six
launch orders. For the first series use `--rounds 12 --warmups 20 --passes 200
--order alternate`. For the repeat use `--rounds 6 --warmups 40 --passes 400
--order shuffle --seed 139`. Each series includes 129,600 passes across 100,
500 and 1,000 rows. Compare whole launches with the same case order. Use mean
process CPU and thread cycles per pass and nearest-rank elapsed percentiles
per launch. The controller stops before native mutation.

The table shows the 1,000-row, 16-rule cases. Times are in milliseconds.
The three absolute P95 columns are medians across launches. Percentages are
medians of paired changes from the original to the integrated build. Negative
values mean less work or lower latency within that workload.

| Order | Workload | Original P95 | Intermediate P95 | Integrated P95 | CPU | Cycles | P95 | P99 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Alternating | Thread Priority | 2.340 | 2.302 | 2.209 | −3.33% | −4.63% | −5.31% | −6.81% |
| Alternating | Focus change | 3.769 | 3.299 | 2.887 | −21.28% | −20.82% | −16.14% | −17.95% |
| Alternating | CPU Limiter failure | 6.271 | 6.596 | 6.042 | −2.74% | −3.30% | −3.84% | −4.02% |
| Shuffled | Thread Priority | 4.885 | 4.970 | 4.710 | −5.99% | −5.89% | −4.19% | −4.45% |
| Shuffled | Focus change | 5.073 | 4.456 | 4.252 | −16.77% | −17.53% | −17.10% | −18.06% |
| Shuffled | CPU Limiter failure | 8.297 | 9.024 | 7.961 | −2.88% | −2.95% | −2.98% | −4.51% |

None of the 18 paired case medians crossed +5% for CPU or P95 against either
reference. CPU time did not advance on 118,405 and 117,352 individual passes
respectively. All case totals registered CPU time. At 100 rows with 16 rules,
Thread Priority P95 changed by +0.07% in the first series, with five of 12 pairs
above +5% and an interquartile range of −5.04% to +6.82%. The repeat gave −2.10%,
with one of six above +5%.

Absolute tails remain sensitive to the workload. In the alternating series, the
candidate's 500-row, 16-rule focus pass had a P95 of 1.02–1.05 ms in five of six
runs starting before 1.5 seconds, with one at 2.78 ms. The six runs starting after 3.5
seconds gave 2.13–2.62 ms. Times are relative to the start of the catalog loop.
The repeat changes both order and duration. It cannot isolate scheduling,
frequency, elapsed time or the application as the cause. Keep the 5% threshold
and repeat with controlled Windows traces and untraced launches.

#### Catalog allocations

Rebuild separately with `--heap --rounds 6 --warmups 20 --passes 20 --order alternate`.
The three binaries were `c421ad702131`, `da4010a7a542` and `2b5fea13be97`. Each
case has 120 measured passes per revision. The table gives the 1,000-row,
16-rule cases. Each cell lists original / intermediate / integrated. Count
successful Rust allocations and resizes during dispatch. A resize counts its
new size. Peak live bytes include existing allocations across the test process.
The fixture constructs the supplied catalog outside the dispatch interval.

| Workload | Requests per pass | Cumulative requested bytes per pass | Peak live requested bytes |
| --- | ---: | ---: | ---: |
| Thread Priority | 6,441 / 7,377 / 6,377 | 885,924 / 1,077,332 / 1,033,332 | 1,276,969 / 1,072,593 / 1,072,601 |
| Focus change | 6,441 / 5,381 / 4,381 | 885,924 / 1,020,446 / 976,446 | 1,276,969 / 1,072,593 / 1,072,601 |
| CPU Limiter failure | 13,432 / 13,432 / 11,432 | 1,206,486 / 1,206,486 / 1,118,486 | 1,384,391 / 1,384,423 / 1,384,431 |

The table uses the highest observed peak. Reversing case order lowered the
integrated CPU Limiter peak to 1,183,077 bytes with identical request counts
and cumulative bytes. Thread Priority and focus changes used 16.00% fewer peak
live bytes than the original, yet requested 16.64% and 10.22% more cumulative
bytes respectively. This increase was present at all three sizes. CPU Limiter
requested 7.29% fewer bytes at 1,000 rows on controlled dispatch failure.

#### Thread Priority allocation attribution

Separate release exports of `070f534031` and `bf2c6cb2fe` counted requested bytes
by construction stage, charging a reallocation at its full new size. Both launch
orders used 20 warmups and 20 recorded passes for each size, full or focus-only,
with zero or 16 nonmatching rules. All 960 passes matched the independent heap
controls. The 1,000-row changes per pass were as follows.

| Stage | Full pass, bytes | Focus only, bytes |
| --- | ---: | ---: |
| Candidate vector growth, nine requests from 256 to 65,536 bytes | +130,816 | +130,816 |
| Ordered map construction, 167 requests down to 94 | +16,592 | +16,592 |
| Temporary candidate paths and in-place key folding | +44,000 − 44,000 | +44,000 − 44,000 |
| Avoided claim copies for unchanged rows | 0 | −56,886 |
| Total | +147,408 | +90,522 |

Vector growth accounted for 88.74% of the full-pass increase. UTF-8 checks
allocated nothing. Request counts fell by 64 and 2,060 respectively.

#### Thread Priority storage experiment

Keep the production vector. In a disposable export of `5edb43ac33` (same tree
as #141), compare normal growth with reserving one slot per observed row and
with draining a reusable vector into the ordered map. Use 16 nonmatching rules,
alternate focus between two generations and exclude 0%, 90% or 100% of rows
before selection. Run 100, 500 and 1,000 rows. Each strategy produced the same
15,408 ordered requests and passed 96 active-key checks including PID reuse
and withdrawal. Replay denial, same-path suppression, external changes and
restoration retries separately against the fake platform.

Use separate optimized builds for replay, requested heap and timing. For heap,
run two opposite launch orders with one cold pass, then 20 warmups and 20 passes.
These are cumulative requested bytes per warm pass at 1,000 observed rows.

| Selected | Pass | Growth | Reserve all | Reuse |
| ---: | --- | ---: | ---: | ---: |
| 1,000 | Full | 1,033,332 | 966,516 | 902,516 |
| 1,000 | Focus | 976,446 | 909,630 | 845,630 |
| 100 | Full | 284,636 | 332,508 | 268,508 |
| 100 | Focus | 279,050 | 326,922 | 262,922 |
| 0 | Either | 112,056 | 176,056 | 112,056 |

Reuse saved nothing on first dense admission. It retained 65,536 bytes even
after 20 empty passes following dense selection. Full dense peak live requested
heap rose from 1,072,903 to 1,138,439 bytes. Reservation cost 47,872 extra
bytes on sparse full passes and 64,000 on empty passes.

On Balanced AC use all six strategy orders, 20 warmups and 200 measured passes
per case, 64,800 passes total. The table gives median paired changes against
growth at 1,000 dense rows. Quantiles are nearest ranks within launches.

| Pass | Strategy | CPU time | Thread cycles | P95 | P99 |
| --- | --- | ---: | ---: | ---: | ---: |
| Full | Reserve all | +1.67% | +0.78% | +1.13% | +1.00% |
| Full | Reuse | +1.67% | +1.50% | +1.75% | +3.84% |
| Focus | Reserve all | +3.45% | +0.76% | +1.30% | +3.60% |
| Focus | Reuse | +1.85% | +0.78% | −0.15% | +4.78% |

Empty full-pass reservation increased cycles by 10.79%, 11.42% and 7.01%
as catalog size rose. At 1,000 rows its P99 rose 27.37% and reuse P95 rose
30.99% on a roughly 10 µs median pass. Each crossed 5% in four of six blocks.
Sparse full-pass reuse P95 changed by +9.11% at 500 rows and −6.63% at 1,000.
Repeat longer isolated cases before reconsidering either strategy. The fixture
excludes acquisition, native setters, UI and energy costs.

#### Successful CPU Limiter reconciliation

The new [catalog replay](../benchmark/README.md#cpu-limiter-reconciliation)
intercepts target operations. The controller uses a simulated job platform and
no duty worker. Its local event still uses Windows. The untimed debug run covered
24 cases at each of the original, intermediate and earlier integrated revisions.
All 44,830 ordered records per revision matched SHA-256
`c72b7e3226c38e5601eda0f4b51efd728bf53002b1ba7506dda80c78add507ac`.
Both ownership maps matched after admission, retention and generation replacement.
The six success cases verified 3,206 assignments, 6,394 retained jobs, six old
generation releases and 3,200 final shutdown releases. No native targets were
opened or changed. Live duty cycling, fallback and recovery need separate tests.

Run the same three optimized exports with LTO off, 16 codegen units, no counters
for allocation or request recording, `--mode limiter-success --mode limiter
--rounds 6 --warmups 0 --passes 300 --order alternate`. This includes initial
admission and one generation change every third pass. Shutdown is outside timing.
All six launch orders covered 100, 500 and 1,000 rows with one and 16 rules.
The table reports launch medians at 1,000 rows and 16 rules. Each percentage is
the median of paired changes versus the original.

| Outcome | Metric | Original | Intermediate | Integrated | Paired change |
| --- | --- | ---: | ---: | ---: | ---: |
| Success | Mean CPU ms | 24.271 | 24.896 | 24.063 | −0.56% |
| Success | Million thread cycles | 64.73 | 66.32 | 64.27 | −1.02% |
| Success | Elapsed P95 ms | 29.846 | 30.540 | 30.132 | −0.85% |
| Success | Elapsed P99 ms | 34.706 | 39.690 | 37.413 | +4.25% |
| Controlled dispatch failure | Mean CPU ms | 5.000 | 4.766 | 4.896 | −1.53% |
| Controlled dispatch failure | Elapsed P95 ms | 7.914 | 7.166 | 7.352 | −6.25% |

Of 64,800 passes, 45,003 returned a zero CPU-time delta at timer granularity.
Evaluate means over launches alongside cycles. Keep the 5% investigation threshold.
With one rule at 1,000 rows, success P99 rose 8.42% against the original
(interquartile range −18.19% to +28.50%, three of six pairs above 5%). At
500 rows and 16 rules the failure P95 rose 5.80% against the intermediate.
Neither comparison establishes a sustained shift. These measurements exclude
the earlier failure fixture's worker creation.

#### CPU Limiter admission and steady state after #141

Repeat the two flagged cases in separate processes with the original,
intermediate and `c5cabce6e7` builds. The untimed check matched all 32,006
ordered records per build across 12 cases, including generation, ownership and
shutdown releases. Use the [catalog runner](../benchmark/catalog.py) with
release LTO off, 16 codegen units and independent targets. Reuse the verified
exports with `--built` and run each of these cases on AC.

```text
--mode limiter-success --size 1000 --rules 1 --rounds 6 --warmups 0 --passes 621
--mode limiter --size 500 --rules 16 --rounds 6 --warmups 0 --passes 621
```

The 36 launches covered all six revision orders and 22,356 passes. Separate
first dispatch, discard the next 20 passes and measure 600 warm passes per
launch. Successful reconciliation retained all generations 400 times and
replaced the lowest PID's generation 200 times. The failure fixture rejects
dispatch at the controller. Neither case times native throttling or cleanup.
Values are launch medians in ms and medians of paired changes with interquartile
ranges against the reference that previously crossed 5%.

| Case | Phase | Original | Intermediate | #141 | Paired change [IQR] |
| --- | --- | ---: | ---: | ---: | ---: |
| Success vs original | First dispatch | 20.009 | 19.969 | 19.753 | −1.65% [−1.98, −0.58] |
| Success vs original | Warm P99 | 42.979 | 43.665 | 42.138 | −1.39% [−1.61, −0.85] |
| Failure vs intermediate | First dispatch | 2.480 | 2.424 | 2.486 | +3.93% [−3.53, +4.49] |
| Failure vs intermediate | Warm P95 | 2.127 | 2.096 | 2.200 | +4.96% [+4.45, +6.82] |
| Failure vs intermediate | Warm P99 | 2.279 | 2.183 | 2.324 | +6.47% [+6.15, +7.56] |

With O for original, I for intermediate and C for #141, the launch orders
were OIC, CIO, ICO, OCI, COI and IOC. Warm success P99 changes in that order
were −3.94%, −0.52%, −1.23%, −0.85%,
−1.55% and −1.61%. The earlier increase did not repeat. Both retention
(−0.94%) and generation replacement (−2.11%) had lower paired P99. Absolute
tails increased across builds relative to the shorter mixed series.

Failure P95 changes in the same order were +5.35%, +4.15%, +4.45%, +4.56%,
+15.21% and +6.82%. Including first dispatch and warmup gave +5.19%. Warm
CPU time rose 4.91% and cycles rose 5.48%. All six warm P99 pairs exceeded
+5% against the intermediate. Against the original, warm P95 and P99 rose
2.90% and 4.07% in the first six pairs. Both figures also hold across all
12 pairs. For P99 the middle two changes in both sets were +3.76582% and
+4.36863%. The reversed six alone gave +4.31669% against the original.

Reverse each launch order and repeat failure alone with the same binaries.
The next six warm P95 changes against I were +1.77%, +5.84%, +7.65%,
+3.83%, +1.74% and +5.53%. P99 changes were +3.73%, +5.93%, +10.51%,
+4.29%, +2.42% and +6.04%. Weight each of the 12 blocks equally.

| Warm failure vs intermediate | Paired change | Interquartile range |
| --- | ---: | ---: |
| CPU time | +4.36% | +1.20% to +4.94% |
| Thread cycles | +4.86% | +2.49% to +5.54% |
| P95 | +4.96% | +3.83% to +5.84% |
| P99 | +6.10% | +4.29% to +6.79% |

All 12 pairs increased for cycles, P95 and P99. Nine P99 pairs crossed
5%. Median P99 rose 6.47% when C preceded I and 5.61% in the opposite
order. Keep this investigation open. These orders share one machine and
do not establish a general Windows regression.

Compare successive 99-pass windows at indices 21–119 and 522–620, each
with 33 replacements on success. Every success launch took over 20% longer
per pass in the late window. Median late-to-early latency ratios were
1.340 / 1.449 / 1.257 in source order, with cycle ratios of 1.339 / 1.446 /
1.256. All controlled failures finished within 1.41 seconds of their catalog
epoch, before the earlier three-second transition. That epoch excludes startup.

#### CPU Limiter controlled failure after #142

Repeat the 500-row, 16-rule failure command above. C now denotes #142,
which has the same product sources as integrated #143. Each row misses
15 names and matches the wildcard. Dispatch fails before classification,
suspension, job work or journal updates. In separate untimed runs, six
exports agreed on 1,500 ordered 50% requests across three passes, including
PID, generation and path. Each pass returned 500 failed paths, zero
admissions and no automatic exclusions.

The table shows paired changes for uninstrumented release test binaries
with the full test list. Average process CPU time and thread cycles within
each launch. Take elapsed P95 and P99 at ranks 570 and 594 of its 600 warm
passes. Compute each paired change before taking the median.

| Order | CPU vs O | Cycles vs O | P95 vs O | P99 vs O | CPU vs I | Cycles vs I | P95 vs I | P99 vs I |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| OIC | +7.14% | +7.08% | +19.63% | +28.59% | +7.14% | +6.68% | +17.40% | +17.78% |
| CIO | +2.41% | +3.21% | +2.40% | −11.70% | +3.66% | +2.89% | +1.30% | +5.77% |
| ICO | −8.60% | −4.01% | −15.08% | −22.07% | 0.00% | +1.59% | +7.65% | +5.49% |
| OCI | +6.10% | +3.67% | +7.86% | +10.40% | +2.35% | +4.07% | +3.78% | +4.49% |
| COI | −4.55% | −4.22% | −6.48% | −12.02% | −1.18% | −2.07% | +1.89% | −2.41% |
| IOC | −5.32% | −6.11% | −43.99% | −55.52% | −4.30% | −1.70% | −4.96% | −9.58% |
| Median | −1.07% | −0.40% | −2.04% | −11.86% | +1.18% | +2.24% | +2.84% | +4.99% |

Against I, two P95 pairs and three P99 pairs exceeded +5%. The P95
interquartile range was +1.30% to +7.65%. Against O, one P99 of 6.842 ms
contributed to a wide spread. Keep the 5% CPU and P95 investigation
threshold and report P99 separately.

The second series paired I and C alone, with each harness first in
three of six blocks. Each block used two control and two instrumented
launches. Keep the original test lists in both builds (1,996 for I and
2,135 for C). Removing unrelated test registrations in an exploratory
build shifted mean elapsed time by 15–24%. The full controls reused the
same binaries as the first series. First dispatch medians were 2.58 ms
for I and 2.61 ms for C. The following changes compare C with I after
warmup. Only the last two columns include stage clocks.

| Block | CPU | Cycles | P95 | P99 | Probe P95 | Probe P99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 IC | −1.20% | −0.65% | +0.23% | +2.71% | −4.57% | −12.64% |
| 2 CI | 0.00% | +2.00% | +3.97% | +10.12% | +2.46% | +10.01% |
| 3 CI | +2.41% | +2.28% | +4.43% | +15.99% | +1.32% | −5.43% |
| 4 IC | −2.35% | −2.92% | −6.20% | −12.68% | −4.77% | +1.59% |
| 5 IC | +1.19% | 0.00% | +1.54% | +2.80% | −4.24% | −12.98% |
| 6 CI | −2.27% | −1.02% | −1.12% | +2.63% | −5.71% | −6.25% |
| Median | −0.60% | −0.32% | +0.88% | +2.76% | −4.40% | −5.84% |

No uninstrumented CPU or P95 pair in this repeat exceeded +5%. Two
P99 pairs did. Retain the 9.079 ms maximum in the last C launch.
That pass used 5.945 million thread cycles. Its elapsed time alone
cannot distinguish scheduling delay from computation.

In disposable exports, take 2,008 monotonic timestamps per pass, sum
disjoint intervals and write the counters outside the measured operation.
Check the ordered requests separately. Means below are across 3,600 warm
passes per revision in microseconds. The last column compares the mean
contributions on each launch's six slowest **whole passes**. Individual
stage percentiles can occur on different passes.

| Stage | Mean I | Mean C | Paired P95 | Paired P99 | Slowest passes Δ µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rule selection and filter | 1,158.1 | 1,138.3 | +1.86% | −1.25% | +61.48 |
| Path and candidate preparation | 644.5 | 567.9 | −11.42% | −5.73% | −87.23 |
| Ordered target insertion | 90.9 | 89.1 | −8.33% | +6.49% | +20.87 |
| Copy targets for dispatch | 67.4 | 71.9 | +8.22% | −3.32% | −7.08 |
| Collect failed paths | 28.5 | 27.6 | −0.45% | −5.18% | +6.07 |
| Sort and deduplicate failures | 3.88 | 3.92 | +4.04% | −0.68% | +0.16 |
| Build status snapshot | 0.13 | 0.19 | Clock limited | Clock limited | +0.61 |

Candidate preparation includes path conversion, key construction,
eligibility, suppression and ancestor checks. Lookup and loop bookkeeping
added 31.39 µs on the slowest passes and the remaining time increased by
47.88 µs. Snapshot construction measured zero in 1,720 of 7,200 samples.

Instrumentation shifted whole-pass P99 by +5.67% on I and −1.85% on C.
It reversed the comparison between revisions. Target insertion and
copying merit follow-up, but these probes cannot assign the control
tail to either stage. Keep production behavior unchanged.

#### Allocation costs of the same failed dispatch

Use separate optimized exports with the [allocation counter](../benchmark/catalog_heap.rs)
and unrelated tests omitted. For each revision, verify all 1,500 ordered
requests and the failed paths in a separate process. Alternate I and C
over six pairs. Discard 20 passes per launch and measure 20 more. All 120
warm passes per revision agreed across 25 allocation categories.

| Per pass | Intermediate | #142 |
| --- | ---: | ---: |
| Rust allocation requests | 6,717 | 5,717 |
| Cumulative requested bytes | 599,562 | 555,562 |
| Peak live requested bytes across the test process | 603,516 | 603,532 |

[#96](https://github.com/TatshSiow/Winderust/pull/96) folds ASCII case
in place for two identity keys per row. That accounts for all 1,000 fewer
requests and 44,000 fewer cumulative bytes. The peaks include existing
test data. They give no evidence of a working-set reduction.

Cached lookup, UTF-8 decoding and rule selection allocated nothing in this
fixture. Each normalized key, owned candidate path, failure key, target
path and failed-path copy cost 22,000 bytes across 500 rows in both builds.
The selected map requested 182,768 bytes in 82 allocations. Control clones
requested 28,500 bytes plus 56,000 for their vector. The failure vector
requested 12,000 bytes in addition to its path copies. These accounting
runs provide no latency evidence.

### Uninstrumented Windows application

The locked default release binaries had SHA-256 prefixes `9fd84dcbd0bb` (before, #125)
and `0786f28fe14d` (after, #130). The portable settings fixture `b764391ba4cc`
used English, the system theme, tray support and disabled automation, startup registration
and update checks. Only the start-minimized flag varied. Windows 11 Home 10.0.26300,
Intel Core 5 210H, Balanced and Rust 1.99.1 x64 MSVC were common to both builds.

For each power source, take a 60-second control with neither process running. Launch
before, after, after, before twice. Start the first two short trials in the tray and the
next two visible. Start each long trial in the tray, sample after eight seconds, restore
via the tray callback and repeat for Dashboard. Confirm Exit through UI Automation.
Wait for the application and its recovery helper to exit. Finish with a second control.
A preliminary AC sequence lost foreground before a hide request. Exclude that partial
sequence and use start-to-tray in both completed series.

Startup and shutdown times are milliseconds. Report median (range) for three startup-to-tray
observations, three tray restores and four exits per build per source. Each initially visible
launch has one observation. Startup ends at the tray host window or visible main window.
Restore ends at visibility and exit at application termination after confirmation. Window
polling uses 25 ms steps. File hashes were read before launch. These are warm launches.
Cold startup, first usable data and input latency require other probes.

| Supply | Build | Tray host | Initially visible | Restore | Exit |
| --- | --- | ---: | ---: | ---: | ---: |
| AC | before | 118.7 (65.4–121.8) | 102.7 | 46.1 (33.4–102.5) | 32.1 (30.4–53.1) |
| AC | after | 100.4 (68.2–105.2) | 128.5 | 32.3 (30.6–38.4) | 32.1 (31.3–56.1) |
| Battery | before | 156.6 (112.6–205.1) | 138.6 | 59.3 (46.9–61.1) | 70.7 (62.5–73.9) |
| Battery | after | 155.3 (123.1–158.2) | 188.4 | 33.1 (32.6–42.4) | 55.1 (54.1–55.5) |

Each pair below gives both 150-second periods in launch order. Sample every 15 seconds
including both endpoints. CPU and cycles are application process deltas. Memory is net
change in MiB. Context switches per second include only thread IDs observed at both ends.
They omit retired and new threads. FG counts foreground observations out of 11. Package
watts use the change in the Windows RAPL package energy counter divided by its own elapsed
time. Package load includes other processes, drivers and the sampler. CI status checks also
ran during part of the AC series.

| Supply | Build | Phase | CPU ms | M cycles | Δ Private | Δ Working set | Δ Handles | Switches/s | Package W | FG |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| AC | before | tray | 0.0 / 0.0 | 3.88 / 3.60 | -0.26 / -0.27 | -0.11 / -0.12 | -12 / -12 | 0.0 / 0.0 | 37.01 / 39.71 | 0 / 0 |
| AC | before | dashboard | 2734.4 / 3359.4 | 7518.57 / 8940.58 | 1.72 / 2.67 | 2.30 / 2.95 | 4 / 4 | 161.3 / 168.3 | 37.40 / 39.35 | 11 / 11 |
| AC | after | tray | 0.0 / 0.0 | 3.83 / 4.50 | -0.25 / -0.26 | -0.12 / -0.12 | -12 / -12 | 0.0 / 0.0 | 37.12 / 37.94 | 0 / 0 |
| AC | after | dashboard | 3109.4 / 3140.6 | 8244.53 / 8445.09 | 2.54 / 1.86 | 3.04 / 2.90 | 4 / 4 | 173.1 / 189.9 | 38.32 / 39.59 | 0 / 4 |
| Battery | before | tray | 0.0 / 0.0 | 8.23 / 7.06 | -0.26 / -0.26 | -0.11 / -0.11 | -12 / -12 | 0.0 / 0.0 | 9.49 / 8.76 | 0 / 0 |
| Battery | before | dashboard | 4375.0 / 6593.8 | 12530.66 / 17557.84 | 3.16 / 2.04 | 3.67 / 2.72 | 2 / 4 | 182.9 / 235.1 | 10.71 / 10.96 | 10 / 0 |
| Battery | after | tray | 0.0 / 0.0 | 8.35 / 6.36 | -0.26 / -0.25 | -0.12 / -0.11 | -12 / -12 | 0.0 / 0.0 | 14.81 / 8.13 | 0 / 0 |
| Battery | after | dashboard | 4312.5 / 4453.1 | 11915.88 / 12301.45 | 2.39 / 2.34 | 3.00 / 2.79 | 4 / 4 | 174.2 / 191.6 | 9.68 / 8.28 | 11 / 11 |

All 16 application exits and 16 helper exits returned zero. A reported zero CPU delta
in the tray is below the process-time counter's resolution. Each interval still accumulated
3.60–8.35 million cycles. Twelve threads persisted per tray sample pair and eight retired.
The endpoint comparison omits transient threads. It cannot certify zero wakes or draws.
The recovery helper accumulated 1.13–10.29 million cycles per period. It recorded 31.25 ms
of CPU in one candidate tray period on each supply and zero measured milliseconds elsewhere.
Trace that activity before drawing conclusions about idle cost.

An isolated non-elevated helper from the #132 test branch (`ab06d380fc` with
test-only support markers) received no commands. Its production pipe loop ran for
560 seconds after initialization. The test omitted the diagnostics writer and plan
cleanup. On AC, the four successive intervals of 155.0, 169.5, 168.5 and 67.0 seconds
accumulated 2.54, 4.35, 1.63 and 0 million cycles. Only the second interval advanced
the CPU clock, by 15.625 ms. Eight transient threads accounted for all 8,512,624
cycles. Two appeared near process age 300 seconds and exited near 402 seconds. The
two persistent threads showed no additional cycles or observed switch delta. The
process ended with two threads and 203 handles, down from six and 204.

Other builds were running. The switch snapshots missed one intermediate sample
and cannot count every short-lived thread. The helper blocks on pipe input while
idle. Check thread creation stacks and retirement in a production trace before
attributing the work to a specific library, Windows or a periodic timer.

Visible private memory grew by 1.72–3.16 MiB over each period. All visible endpoints gained
two to four handles. After integration, private memory ended at 18.10–18.33 MiB, working set at 43.49–43.62 MiB
and handles at 436–439. The last memory sample was at or near the maximum. Follow up with longer
continuous runs in one process and repeated transitions. AC Dashboard median CPU changed
from 3,047 to 3,125 ms over 150 seconds. On battery one comparison window remained out of
the foreground and consumed 6,594 ms. Foreground residency differed, including on AC.
Two periods per build cannot establish a regression, improvement or sustained plateau.

With both processes absent, initial and final package power was 37.28 and 38.80 W on AC and
13.71 and 8.16 W on battery. Windows battery capacity fell from 56,617 to 41,647 reported
units during the battery run (100% to 74%). Capacity deltas ranged from 851 to 1,942
per 150-second period. The capacity unit flag could not be verified, so keep those values
in device units. Controls drifted and package power overlapped. Neither measure isolates
the energy attributable to Winderust.

### Tuning and registry latency

The [earlier settings comparison](https://github.com/TatshSiow/Winderust/pull/130) used two counterbalanced series with 192 matched child pairs after warmup on AC, with affinity mask `0x40` and fixed binaries `8a21928b17cf` and `1d0e879e6a62`. Each child contributed 100 timed windows per suite, each averaging 500 iterations. Pooled P99 ranks all 19,200 window averages per revision. The paired statistic gives equal weight to each pair's percentage change in its own P99. For CPU and cycles each child contributes one lifetime total, so pooled P99 is the second largest value.

| Metric | Pooled P99 change | 95% paired bootstrap interval | Median paired change | Reference first / candidate first, pooled P99 |
|---|---:|---:|---:|---:|
| Tuning | +19.35% | +6.68 to +34.88% | +3.18% | +26.22 / +15.20% |
| Registry | +10.20% | −0.68 to +36.11% | +0.83% | +16.27 / +7.09% |
| Child cycles | +5.37% | +0.92 to +7.07% | +2.00% | +5.37 / +3.99% |
| Child CPU time | +4.35% | −4.17 to +9.09% | 0.00% | +4.35 / −4.17% |

Three pairs with the highest maximum child elapsed time contained 41 of the slowest 192 candidate tuning windows and 61 of the slowest 192 registry windows. Excluding those pairs on both sides for sensitivity alone leaves +12.45% tuning, +1.28% registry and +1.94% cycles. All headline estimates include every pair. Cycles rose in 169 pairs, exceeding 5% in 11.

Tuning remains the main concern. Its P99 increase was +6.00% in series one and +23.57% in series two. Skipping the first ten windows per launch still leaves +17.03%. Measure per-stage elapsed time, thread cycles and scheduling in separate attribution runs with uninstrumented controls. Retain the 5% threshold. These synthetic results leave cause, production performance and energy open.

The stored binaries came from `f77de2fce1618c44557bac632e1a0478ea0a91ce` and
`4d894e05e33e855c43fd472711822fc4482d809a`. After removing the timing functions,
all 561 and 568 source blobs respectively matched those revisions. These are
earlier test builds. Each window repeats three fake-store cases 500 times.
Native power-plan and registry calls are outside that workload.

Tuning P50 rose 2.32% and P95 rose 4.39%. At the original P99 cutoff of 2,968.5 µs
per window, 192 of 19,200 reference windows exceeded it across 92 launches. The
candidate had 301 across 104. Dividing each window by its launch median left
pooled P99 up 13.58% (paired bootstrap interval +3.26% to +23.81%). The median
paired change in each launch's P99-to-median ratio was +0.62%. Slow windows
cluster across launches and within them. Normalization alone cannot explain
the tail. Separate setup and assertions from service calls, reverse suite order
and include repeat builds of identical source to check sensitivity to code layout.

The intervals use 5,000 whole-pair bootstrap draws stratified by series, half and launch
order. Four-pair blocks preserving order give +8.47% to +31.89% for tuning. The two series
share one machine. Extreme ranks for lifetime CPU and cycles are sensitive to single launches.
The earlier Dashboard first-row P99 increase did not repeat with matched catalogs. Keep
production reader scheduling unchanged while investigating total readiness.

### Resource Thresholds catalog

Use the [threshold workload](../benchmark/README.md) on AC with the two integrated
sources above. Keep separate release test targets, LTO off and 16 codegen units.
Use the same two verified binaries for timing runs (SHA-256 prefixes `8929d5d6160f`
and `71d102a46785`). No heap or attribution counters ran. Check the ordered transcript
outside timing. Native opens and actions are disabled. Filesystem aliases use disposable
files. Treat these as selection and sampling costs for a synthetic catalog.

Each workload and size has two series of eight pairs. Swap the starting revision between
series, alternate launch order within a series and reverse catalog order every two pairs.
Use 40 warmups and 1,000 passes for cached paths. For the other cases use 12 and 200.
That gives 384 launches and 153,600 timed passes. For each pair compare the mean CPU time,
mean thread cycles and within-launch latency percentiles. Values below are the medians
of 16 paired percentage changes. Positive means more work or higher latency after #130.

| Evidence | Rows | CPU % | Cycles % | P50 % | P95 % | P99 % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| cached | 100 | +0.00 | +0.64 | +1.23 | -2.99 | -1.40 |
| cached | 500 | -0.88 | -0.86 | -0.74 | -3.77 | -1.91 |
| cached | 1000 | +0.43 | -0.18 | +0.69 | +0.17 | -1.33 |
| fallback | 100 | +0.00 | +0.29 | -0.14 | +1.01 | -0.43 |
| fallback | 500 | +0.00 | +1.04 | +0.64 | +3.02 | +6.31 |
| fallback | 1000 | +0.00 | +0.33 | +0.35 | +0.06 | +1.03 |
| mixed | 100 | +5.56 | +0.83 | +0.61 | +4.16 | -2.11 |
| mixed | 500 | +0.00 | +0.03 | +0.10 | -0.53 | +0.95 |
| mixed | 1000 | +1.67 | +0.53 | +0.44 | +0.47 | +0.91 |
| unavailable | 100 | +0.00 | +0.26 | +0.62 | +0.62 | -2.83 |
| unavailable | 500 | +0.00 | -0.99 | -0.31 | -2.66 | -4.19 |
| unavailable | 1000 | +0.00 | -1.08 | -0.19 | -0.22 | -0.56 |

CPU deltas had 15.625 ms resolution. Of 153,600 timed passes, 136,408 had a zero CPU delta.
All launches registered CPU time. The mixed 100-row CPU result was +11.81% with the reference
first and 0% in the reverse order. At 500 fallback rows the two series gave +7.11% and
+6.00% P99. At 1,000 unavailable rows, paired P95 changes had an interquartile range of
−9.53% to +11.58%. Retain the individual series even when the combined median is close to zero.

Repeat mixed, fallback and unavailable with 24 warmups and 400 passes each on the
same binaries. Across the extra 288 launches (115,200 timed passes) the two threshold
crossings did not repeat. Both runs used verified binaries and matched the ordered
transcripts. Retain the 5% investigation threshold and the outstanding interactive profile.

| Second run | Reference | Candidate | Median paired change [IQR] | Pairs above +5% |
| --- | ---: | ---: | --- | ---: |
| Mixed 100 CPU per pass | 625 µs | 625 µs | 0.00% [0.00, +1.47] | 4/16 |
| Fallback 500 P99 | 3,538 µs | 3,551 µs | −0.42% [−2.83, +2.78] | 2/16 |
| Unavailable 1,000 P95 | 2,887 µs | 2,893 µs | +0.32% [−1.84, +1.62] | 0/16 |
| Unavailable 1,000 P99 | 3,052 µs | 3,103 µs | −0.02% [−4.61, +4.64] | 4/16 |

The reference and candidate columns are separate medians of the launches. Subtracting
those columns can give a different sign from the median of the paired changes.


## What still blocks certification

- Confirm elevated cancellation during a real session end and fault handling for failed
  stop, failed lease clear, mismatch, restart and competing capture. Keep unconfirmed
  cleanup explicit. Verify durable warning delivery under file contention in
  an isolated Windows test session.
- Repeat [foreground and accessibility checks](https://github.com/TatshSiow/Winderust/issues/76)
  with narrow and wide layouts, Search open and closed, keyboard navigation and overflowing
  tabs. Keep the localized workaround under review during CPUI upgrades.
- Run six counterbalanced blocks on each power source. The launch plan passed
  eight offline checks for the three pinned images. The planned 36 launches per
  power source still require a supervised desktop. Capture cold and warm
  startup, first usable data, input latency, owned restoration and clean exit. Match
  foreground time and process populations. Keep untraced controls alongside traces.
- Follow one process through 30 minutes, one, four and eight hours. Cover Dashboard,
  both Search states and widths, tray with automation off and on, repeated transitions,
  minimal and full Process List columns, 1,000 rows, editor changes, policy activation
  and withdrawal, transient and sustained storage failures. Compare the same state
  after each transition. Track private bytes, working set, allocations, handles,
  threads, GDI and USER objects, CPU, cycles, context switches, wakes, native queries
  and measured energy. Repeat on representative additional hardware.
- Investigate tuning, registry and cycle tails with per-stage timing and scheduling evidence.
  Keep the sorted-vector experiment outside production. Record changes independently of the
  architecture count. Require a separate acceptance review before any release promotion.
