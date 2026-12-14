# Adaptive Engine benchmark guide

Use release-binary A/B runs to evaluate Adaptive Engine. Use the synthetic runner to isolate individual mechanisms.

## What this measures

Benchmark workers use a temporary hidden `cscript.exe` workload distinct from the visible benchmark shell. They are
created through the local WMI process provider so they are not descendants of that foreground shell; otherwise
Winderust's foreground process-group protection would correctly protect the generated load. The runner also clears
inherited Power Throttling before each measurement. The runtime benchmark checks for a native worker change that
matches the enabled process policy. CPU Set coverage is required when placement is enabled.

| Scenario | Measures under CPU contention | Limit |
| --- | --- | --- |
| `CpuLoop` | CPU work completion time | Latency proxy |
| `IoLoop` | Temp-file read/write time and IOPS | Cannot rate storage hardware |
| `MessageLoop` | Hidden WinForms timer delay | Measures message-pump delay |

The runtime runner executes all three in the excluded PowerShell host. They cannot verify foreground detection or
tuning of a real application.

`WinderustLaunch` measures normal startup under contention. It refuses an existing instance and closes only its
own.

Compare completed work per joule when throughput changes. The power runner prefers the RAPL package counter.

```text
\Energy Meter(RAPL_Package0_PKG)\Power
```

Convert typical Energy Meter milliwatts to watts. The default foreground suite runs under load and measures managed
integer, double and unrolled float work, GZip/Deflate round trips, SHA-256, AES-CBC, a 256 KB L2 scan proxy and
larger memory copies. See [limitations](#known-limitations) before interpreting scores.

Match buffer sizes and units across runs. `-ScoreDataKb` uses decimal KB. Reports including runtime scores record
`byte_unit_base = 1000` and `byte_rate_unit = "MB/s"`. Preserve historical units.

The [synthetic runner](../scripts/adaptive_engine_process_benchmark.ps1) sets priorities, boost, QoS and placement
directly, bypassing automation even during launch. It approximates CPU Sets with stricter affinity on all-P
machines and omits this on likely hybrids where Windows can steer Idle workers to E-cores.

## Hardware scope

Record CPU model, logical processors, power mode and core layout. Check
[placement](adaptive-engine-implementation.md#demand-and-placement) for the configured pool, fixed core selections
and rebalance behavior. Distinguish aggregate pressure from per-app eligibility. Benchmark matrix for preset
changes:

| Hardware class | Required check |
| --- | --- |
| Intel hybrid P-core + E-core | Verify foreground median, p95, jitter, and that Foreground First does not steal P-core time from the focused app. |
| AMD or other all-P-core CPU | Verify foreground median and p95 improve without collapsing background retained capacity. |
| Low-core CPU, 4 to 8 logical processors | Verify Foreground First still leaves at least one background lane and does not produce unstable tails. |

With one hardware class, disclose the limitation. Require code evidence and topology tests for global preset
changes.

## Scheduling principles used for tuning

These Linux references motivate experiments on Windows.

- [EEVDF](https://docs.kernel.org/scheduler/sched-eevdf.html) supports weighting recent demand over lifetime history.
- [Utilization clamping](https://docs.kernel.org/scheduler/sched-util-clamp.html) illustrates why settings need calibration against observed pressure.
- [Energy Aware Scheduling](https://docs.kernel.org/scheduler/sched-energy.html) motivates releasing placement at foreground saturation while preserving eligible priority and EcoQoS hints.
- [cgroup v2 CPU control](https://docs.kernel.org/admin-guide/cgroup-v2.html) distinguishes soft weights from hard limits. Keep visible-window restraint soft. Restrict only selected hot background apps.

Measure total pressure against the machine and per-process heat against one logical processor so core count does not dilute single-thread demand. The Windows mapping follows Microsoft's own guidance: [Quality of Service](https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service) already distinguishes focused, visible, and background work; [CPU Sets](https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets) provide soft affinity; and Microsoft advises that [hard affinity should generally be avoided](https://learn.microsoft.com/en-us/windows/win32/procthread/multiple-processors) because it can interfere with scheduler placement.

## Validation hierarchy

| Stage | Purpose | Acceptance rule |
| --- | --- | --- |
| Policy unit tests | Prove pressure, saturation, restoration, bounded history, and topology decisions. | All deterministic state transitions pass. |
| Synthetic mechanism matrix | Isolate priority, QoS, CPU Sets, affinity, and processor-policy effects. | Both median and P95 improve by at least 3% in two of three paired passes. Rank cases by absolute times. |
| Release-runtime A/B | Exercise the real automation loop and current canonical preset. | Verify the enabled process policy with a native worker readback. Use CPU, I/O, and message-loop latency proxies to compare presets. |
| Hardware matrix | Check topology portability. | At least Intel hybrid plus AMD/all-P evidence before claiming a universal default. |

Do not rank presets as a linear slow-to-fast ladder. Compare foreground latency, background retained throughput,
package power, and action stability as a Pareto trade-off. A higher paired percentage does not mean one preset
beats another when each percentage has a different adjacent Stock denominator.

### Choose a sample size

A round measures the workload once. A pass compares cases in a particular order. Extra passes help expose order
effects. They cannot separate median and P95 when each case has only three rounds.

| Purpose | Passes | Rounds per case | What to check |
| --- | ---: | ---: | --- |
| Synthetic smoke test | 1 | 3 | Launch, worker survival, and report generation only |
| Synthetic comparison | 3 | 5 or more | Compare each case with its paired Off run |
| Release-runtime comparison | Even, at least 4 | 5 or more | Check readiness and the [runtime criteria](#windows-balanced-versus-winderust-balanced) |

These round counts are guidance for the examples. Five rounds separate the two
[sample ranks](#interpreting-results) but give little evidence about rare delays. For tail-latency claims, increase
rounds, inspect the raw timings and maximum, and repeat under comparable conditions.

## Before running

Run from the repository root:

```powershell
cargo check --locked
cargo test --locked adaptive_engine_process
```

For cleaner benchmark results:

- Plug in AC power.
- Close browsers, game launchers, update tools, and other background work.
- Avoid moving windows or using the machine during the run.
- Close Winderust before using `-ForegroundScenario WinderustLaunch`.
- Run the benchmark at least twice if results are surprising.

The agent must request escalation for the benchmark command because it spawns temporary CPU-load child processes,
changes process priority, applies affinity, and kills the workers during cleanup.

## Visibility and foreground thread policy

Keep window visibility fixed when comparing builds or presets. Hiding to tray requests execution-speed throttling
and reduces UI work. Winderust keeps its captured priority when automation is enabled and either power profile
enables an Adaptive Engine process policy. Otherwise, the tray requests Idle priority. Showing the window restores
both captured baselines. Record actual application outcomes, not only requested settings. Visible versus hidden is
a comparison of complete operating modes, not an isolated UI benchmark.

For a foreground Thread Priority experiment, compare Speed against the same configuration with only the foreground
override set to Default. Confirm the old override has been restored, retain background policy, and record actual
process and worker-thread priorities. Alternate runs with fixed visibility, power source, CPU-Z version and thread
count. Retain raw results and report both single-thread and multi-thread distributions before deciding whether to
change preset defaults.

## Benchmark command

The headless host lives in `src/runtime/benchmark.rs` and runs independently of the UI. Build it before running the
real-runtime matrix, including when using
`-SettingsOnly`.

```powershell
cargo build --locked --release --features runtime-benchmark
```

Use `-WinderustExePath` to select another build for the runtime or throughput runner.

### Windows Balanced versus Winderust Balanced

```powershell
.\scripts\adaptive_runtime_benchmark.ps1 -ForegroundScenario CpuLoop -Passes 4 -Rounds 5
.\scripts\adaptive_runtime_benchmark.ps1 -ForegroundScenario IoLoop -Passes 4 -Rounds 5
.\scripts\adaptive_runtime_benchmark.ps1 -ForegroundScenario MessageLoop -Passes 4 -Rounds 5
```

For foreground-only single-thread and multi-thread CPU throughput, start from Windows Balanced and keep the visible
benchmark window focused:

```powershell
.\scripts\adaptive_throughput_benchmark.ps1 -Cases Default,Balanced -Passes 4 -Seconds 20 -WarmupSeconds 10 -CooldownSeconds 10
```

The throughput runner checks foreground ownership and restoration. It balances case order, runs single-thread
before multi-thread and adds no competing load. It cannot verify internal foreground classification.

#### Controlled variants

The [runtime runner](../scripts/adaptive_runtime_benchmark.ps1) requests
`--runtime-benchmark-settings <directory> Balanced` then launches `--runtime-benchmark <directory> Balanced`
headlessly. Both start with fresh Balanced presets. Processor maximum is 100% on A/C and 95% on battery. Processor
power samples independently every 500 ms. Check generated TOML and structured JSON for the exact configuration.

- Both sources exclude the exact PowerShell host and share explicit process overrides. CPU Pressure Restraint
  defaults on. Toggle with `-EnableCpuPressureRestraint` or `-EnableCpuPressureRestraint:$false`.
- Control thresholds with `-ProcessRestraintThresholdPercent` and `-ForegroundOrSystemCpuThresholdPercent` (1 to
  100), and `-MaximumRestrainedApps` (1 to 32).
- Continuous limiting and zones default off. The stored 60% limit applies only when enabled. Isolate variants with
  `-DisableBackgroundProcessorLimit` or `-EnableDynamicResourceZones`.
- `-BackgroundPressureAcBoostPolicy` (0 to 100) and `-BackgroundPressureAcBoostMode` affect only A/C Background
  Pressure. Preserve Focus and Launch defaults.

#### Acceptance criteria

Balance Stock-first and Adaptive-first passes with identical 100-second background warmup and 30-second cooldown.
Shut down runtime and recovery normally and verify original plan restoration. Never force-kill or manually delete
plans.

- Require readiness every Adaptive pass. Reject a host outside Normal priority or any worker exiting during
  measurement.
- Verify a worker CPU Set, priority or EcoQoS change for restraint. Limiting and zoning require actual worker CPU
  Set allocation.
- Average paired percentages across passes. Require at least 3% improvement in both median and P95, at least 85%
  background throughput retained and at most 2% package power regression. Report individual wins separately.
- `-MinimumPowerSavingPercent` defaults to -2. Use 20 only for a 20% savings objective. `-SkipPower` bypasses this
  check. Inspect native `worker_efficiency_enabled_counts` and `worker_efficiency_coverage_percent` to distinguish
  missing EcoQoS from insufficient savings.

### Synthetic cases

The [script](../scripts/adaptive_engine_process_benchmark.ps1) defines these cases in `Run-NamedCase`. For shipping
defaults, see [Adaptive Engine presets](adaptive-engine-implementation.md#presets).

| Case | Processor policy | Scheduling | Maximum restrained workers |
| --- | --- | --- | ---: |
| `off` | Unchanged | Normal foreground and background | 0 |
| `powersave` | Saver, maximum 45%, boost disabled | Low Impact | 6 |
| `balanced` | Balanced, maximum 95% | Low Impact | 6 |
| `performance` | Performance, 25-100% | Foreground First | 8 |
| `speed` | Speed, 25-100%, parking minimum 100% | Maximum Foreground | 12 |

The default worker count is the logical processor count clamped to 4-12.
`-BackgroundWorkers` overrides it. Each cap also respects the available worker
count. Only `balanced` uses launch grace for `WinderustLaunch`. It sets
`AboveNormal` foreground priority and leaves background workers unrestrained.

Run the synthetic cases with the following command.

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -Passes 3 -Rounds 5 -Iterations 1000000
```

Use `-ProcessTier Focus`, `-ProcessTier VisibleWindow`, or
`-ProcessTier Background` to benchmark the corresponding current preset tier.
The default is `Focus`.

For pressure-transition validation, include moderate load, foreground saturation at 85% or more of whole-machine
CPU, and recovery below the restore band. At saturation, priority and EcoQoS must remain active while automatic CPU
Sets relax to 100%; recovery must not oscillate before the recovery period expires.

The score suite runs by default. Use `-ScoreIterations`, `-ScoreDataKb`, and
`-ScoreRounds` to scale it, or `-SkipScoreBenchmark` when validating only the
older foreground-latency path.

Foreground file-I/O scenario:

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -ForegroundScenario IoLoop -Passes 3 -Rounds 5 -IoOperations 2000
```

Foreground message-loop scenario:

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -ForegroundScenario MessageLoop -Passes 3 -Rounds 5 -MessageLoopTicks 200
```

For a launch smoke test, close Winderust first and run one short pass.

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -ForegroundScenario WinderustLaunch -Passes 1 -Rounds 3 -WorkerSeconds 20 -SkipScoreBenchmark
```

For a paired launch comparison, keep the workers alive through measurement. If a worker exits early, increase
`-WorkerSeconds` and repeat the comparison.

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -ForegroundScenario WinderustLaunch -Passes 3 -Rounds 5 -WorkerSeconds 45 -SkipScoreBenchmark
```

Compare each case with its adjacent Off run. The runner rotates cases and reverses pair order across passes to
reduce thermal and order bias. The summary Off row averages all Off runs. Use the
[validation criteria](#validation-hierarchy) and inspect `assist_controls`, `assist_status`, and `assist_coverage`
in JSON to see which controls took effect. Investigate worse jitter before accepting a latency improvement.

### Power drain

```powershell
.\scripts\power_drain_benchmark.ps1 -Phases Baseline,AdaptiveEngine -MinPasses 3 -MaxPasses 8 -SampleSeconds 30 -StableCvPercent 5
```

To check sensor availability first, run the shorter sample.

```powershell
.\scripts\power_drain_benchmark.ps1 -Phases Current -MinPasses 3 -MaxPasses 8 -SampleSeconds 10 -StableCvPercent 20 -NoPrompt
```

## Interpreting results

Lower foreground times are better. The synthetic runner reports the mean (`avg_ms`) and selects `median_ms` and `p95_ms` from sorted rounds at zero-based index `floor((n - 1) * p)` for `p = 0.50` and `0.95`. With three rounds both select the middle value. With five rounds P95 selects the fourth value. Check `max_ms` for the worst round. When comparing tools, check their [percentile definitions](https://www.itl.nist.gov/div898/software/dataplot/refman2/auxillar/percenti.htm).

### Paired comparisons

For `avg_vs_off`, `median_vs_off` and `p95_vs_off`, compare case and paired `Off` milliseconds. The
`avg_delta_vs_off`, `median_delta_vs_off` and `p95_delta_vs_off` fields omit absolute times. Faster results have
negative millisecond deltas and positive improvements. Repeat passes won counts pairs with both median and P95 at
least 3% faster. Treat differences below 3% as neutral unless consistent. Ignore isolated outliers.

### Timing and variation

Lower `foreground_stddev_ms`, `foreground_range_ms` (maximum minus minimum) and `p95_minus_median_ms` indicate
steadier timings. Higher iterations/sec indicates greater throughput.

### Workload scores

Read component values in `score_benchmark` and ratios in `score_benchmark_vs_off`. Prefer higher file IOPS and
lower average/P95 message delay. System average interactivity compares foreground latency against the same pass
without background load. Below 100% indicates slowdown, above 100% a faster sample.

### Background throughput and latency

Background throughput estimates workers' share of total logical CPU capacity. Divide by paired Off to get
retention. Suppression is `max(0, 100% - retention)`. Fixed-work time scales approximately inversely with retained
throughput (one-sixth retained implies six times as long). Keeping more work active can raise package watts.

### Package power

[`power_drain_benchmark.ps1`](../scripts/power_drain_benchmark.ps1) reports the following measures.

Use only `stable` runs. `median_w_avg` averages pass medians, `median_w_cv_percent` measures repeatability and
positive `saving_percent_vs_baseline` indicates lower watts than the first phase.

## Saved results

Follow the [benchmark storage conventions](../benchmark/README.md). Record build, hardware, settings, conditions
and limitations with local captures.

## Known limitations

- The foreground latency loop is CPU-bound. The score suite covers managed CPU, compression, crypto, and
  cache/memory probes, but it is not a native AVX/SSE/FMA feature benchmark and does not run BZIP2, 7z, or real ZIP
  archive workloads.
- Foreground/background I/O and GPU priority controls are coverage checks unless the optional I/O/message/launch
  scenarios or an external GPU benchmark are run.
- GPU priority is attempted against the benchmark process and generated workers; CPU-only work may not have a GPU
  context, so `gpu_priority_unavailable` is expected on many systems.
- It does not test real foreground-app detection, Winderust exclusions, restore, cooldown, the Focus and Launch
  profile, or failure handling.
- Hard affinity may make CPU-share behavior look harsher than Winderust CPU Sets (Soft).
- Thermal throttling and Windows background services can move results by several percent.
- The power-drain benchmark needs a Windows `Energy Meter` or `Power Meter` counter. CPU package watts are not
  whole-system battery drain, and idle results can stay unstable until background activity settles.

## After changes

Run:

```powershell
cargo check --locked
cargo test --locked adaptive_engine_process
cargo test --locked
git diff --check
```

After source changes, run:

```powershell
graphify update .
```
