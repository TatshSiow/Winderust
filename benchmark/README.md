# Benchmarks

Keep machine-specific reports, raw results, and captures local under ignored
`benchmark/results/`, `benchmark-results/`, or `target/`. Markdown reports under
`benchmark/` are also ignored except for this README. Commit reusable runners and
methodology; retain hardware, build, settings, test conditions, and limitations
alongside each local run.

See the [performance contract](../docs/performance.md) for workloads and review thresholds.

## Tray window placement

[tray_window.rs](tray_window.rs) compares keeping a hidden CPUI window with closing
and recreating it in the same process. On AC, run this from the repository root
in PowerShell. The disposable build uses the locked dependencies and release
profile. It has no Winderust startup, settings, tray registration or elevation.

```powershell
$probe = "target/tray-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $probe -ErrorAction Stop | Out-Null
Copy-Item Cargo.toml,Cargo.lock,benchmark/tray_window.rs -Destination $probe
Add-Content "$probe/Cargo.toml" -Encoding ascii -Value @('','[[bin]]','name = "tray_window"','path = "tray_window.rs"')
cargo build --locked --release --manifest-path "$probe/Cargo.toml" --target-dir "$probe/build"
if ($LASTEXITCODE) { throw 'Probe build failed' }
$i = 0
foreach ($mode in (@('hide','recreate','recreate','hide') * 2)) {
    & "$probe/build/release/tray_window.exe" $mode 24 | Set-Content "$probe/$i-$mode.csv" -Encoding ascii
    if ($LASTEXITCODE) { throw "Invalid trial $i" }
    $i++
}
```

Each launch creates a private Win32 desktop without switching the input desktop.
A driver wakes CPUI every 150 ms to simulate tray requests. The probe alternates
windowed and maximized views, moves and resizes the normal bounds, and checks
the old HWND while parked. It saves [window placement](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowplacement)
and [reapplies the normal rectangle](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowplacement)
before CPUI shows the replacement. It checks the restored layout, maximize state
and Restore Down rectangle. Reject incomplete runs, including a transition
still pending at the next driver tick.

Expect four rows per cycle. Discard the first four cycles of each launch for
steady-state comparisons. Group by mode and maximized state. Compare private
bytes, working set and handle counts from `before` to `parked` and back to
`restored`. The `frame` row measures microseconds from the restore request
to the first CPUI update after a matching-size UI pass. This synthetic text
layout cannot measure display presentation, real tray input, draft preservation
or full-application memory savings.

To time shortcut handling, repeat the same balanced launch order with
`$mode 24 input`. Keep the ordinary runs as controls. In input mode only,
after verifying the first matching view is visible, the driver
[posts](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postmessagew)
[F1 down](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keydown)
and up to its own HWND on the private desktop. No system input is sent.
The extra `input` row ends at CPUI's F1 handler, measured from the same
restore request as `frame`. The difference includes placement verification,
message dispatch and scheduling. To keep file output and memory queries off
that path, the probe leaves the five resource fields on `frame` blank in
input mode. An absent or duplicate activation invalidates the trial.
This measures one synthetic key after layout. Physical input, notification
area activation, accessibility and the first usable process data still need
separate foreground tests.

## Sustained Windows residency

Use an isolated executable directory with reviewed portable settings. Open the intended
workload, verify the process ID, binary hash, helper and UI state, then sample from a
second PowerShell window at the same privilege level. For example, set `$appId` and
`$revision` to the running application's PID and full build commit. Use a new output
file for each run.

```powershell
.\benchmark\residency.ps1 -ProcessId $appId -Revision $revision -Workload dashboard-wide -OutputFile "$PWD\target\wide.jsonl"
```

The observer runs for eight hours by default. It never starts or stops either process.
Full application runs require a recovery watchdog. The sampler waits up to five
seconds for initial absence before starting the clock. Set `-WatchdogWaitSeconds`
from 0 to 30 to adjust this grace period. A slow CIM query can extend the wait.
Use `-Preview` only with `--cpui-preview`. It requires the helper to be absent.
Exercise these paths with `.\benchmark\test_residency.ps1`.

Check the initial state, wait, helper PID, creation time and epoch. Each sample
queries the child list. Unavailable evidence, a wrong identity or command, an
unexpected exit or a replacement ends the run as incomplete. Keep the partial
records for diagnosis. Never combine helper deltas across epochs. A helper that
appears and exits entirely between checks requires a separate event trace.
Use the recorded helper elapsed time for its rates. Check `app.workspace_found`
before interpreting visibility. The sampler matches the application PID and
workspace or preview title. Windows can select an auxiliary window as the main
window even when the workspace is hidden.
Capture each 30-minute, one-hour, four-hour and eight-hour point in the same process.
Keep the early samples and compare successive steady periods. Record page, logical width,
Search, column selection, automation, foreground and supply changes separately. For
transitions, mark each change in UTC and compare the same state before and after.
Use a separate run for `-ThreadSwitches`. Windows can take seconds to supply the
per-thread counters. A context switch does not identify a wake cause.

Check the final `end` record, missed samples, actual timestamps, visibility, identity and
power source before comparing runs. Treat missing counters as unknown. CPU time uses
100 ns units and can round to zero while cycles advance. Compare thread deltas only for
continuous threads. A zero window handle alone cannot confirm tray parking. Capture
allocation, wake, draw, native-query and energy attribution separately. The supported
`--cpui-preview` is read-only and lacks the shell, automation and recovery helper.

## Offline frame pacing

The prototype reads an existing [PresentMon 2.6.1 console CSV](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/README-ConsoleApplication.md#csv-columns).
Use the default v3 metrics, UTF-8, one record per line and `TimeInMs`.
The [CSV writer](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/CsvOutput.cpp#L506-L553)
can give a QPC millisecond recording a seconds header. The reader rejects
alternate clocks. Keep dropped rows and enable `--track_frame_type` when
recording. No provider or elevated session is started by this tool.

```powershell
python -B benchmark/frame_pacing/analyze.py run.csv --app game.exe --pid 42 --chain 0x10 --stream present --budget-ms 16.67
python -B benchmark/frame_pacing/test_analyze.py
```

Select the exact application name, PID and swap chain. Use a file covering
one verified process lifetime. The file cannot prove generation, lost events
or equivalent workloads, so compare runs manually. Use `--start-ms` and
`--end-ms` to limit both interval endpoints by present timestamp.
`present` uses `MsBetweenPresents`. `display` uses `MsBetweenDisplayChange`.
Both check the difference between successive present timestamps against
`MsBetweenPresents`. Missing or inconsistent present intervals break a span
even when the corresponding display durations look valid.
Neither measures input latency. A span needs an initial timestamp before
counting intervals. Invalid values, repeated or reversed timestamps and
known generated or unknown labels break continuity. Unlabeled captures
remain mixed. [Application labels](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/CsvOutput.cpp#L44-L65)
can include repeated frames, so these figures cannot isolate rendered FPS.

Each span uses 1,000 times the interval count divided by total milliseconds.
Percentiles use nearest rank. The 1% and 0.1% low rates divide 1,000 by the
mean of the slowest fraction of intervals, rounded up in count. They require
100 and 1,000 intervals respectively. Long frames exceed the chosen budget.
The tool rejects files above 128 MiB, lines above 64 KiB, more than 250,000
selected intervals or more than 256 spans. Cancelling with Ctrl+C leaves
the source unchanged and writes no partial report.

For an offline cross-check, use the [PresentMon 2.6.1 gold pairs](https://github.com/GameTechDev/PresentMon/tree/v2.6.1/Tests/Gold).
Their CSV files use raw QPC timestamps. Verify the clock and frequency
against each matching [trace header](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/ns-evntrace-trace_logfile_header)
before converting a copy. For a QPC trace, replace `TimeInQPC` with
`TimeInMs` using `1000 × (ticks − minimum ticks) / PerfFreq`. Leave the
duration columns unchanged. Never guess a clock from the size of a value.

## Large process catalogs

Use 64-bit Python 3.10 or newer from the repository root on Windows. Choose **trusted**
local commit IDs. The runner builds and executes code from the supplied revisions.
Fetch locked dependencies first. In a clean PowerShell session, set `$base` and
`$candidate` to two distinct commits and run the following commands.

```powershell
py -3 benchmark/catalog.py $base $candidate --check
py -3 benchmark/catalog.py $base $candidate --rounds 4 --passes 100
py -3 benchmark/catalog.py $base $candidate --heap --rounds 2 --passes 10
```

For the [three certification revisions](../docs/performance.md#certification), use
the original, intermediate and integrated SHA in that order for both `--check` and
timing. Choose a multiple of six rounds to balance launch positions. The original
export exposes its catalog constructor and observation fields only inside the fixture.
It has no per-process session or priority-path callbacks. The tested cases supply
session IDs and use name rules with visibility detection off. Do not extend that
equivalence to path fallback. Inspect both the common workload hash and the bound
fixture hash. The build directories are separate per source revision.

```powershell
py -3 benchmark/catalog.py $original $intermediate $integrated --check
py -3 benchmark/catalog.py $original $intermediate $integrated --rounds 6 --passes 200 --warmups 20 --order alternate
```

Run `--check` before timing. A separate untimed build records the actual
controller requests in `requests.csv`. Each case always runs three passes,
regardless of the timing options. It checks a full selection and both focus
transitions against independently derived PIDs, creation times, operations,
values and dispatch order. The transcript also checks the executable name,
Unicode path, process guard, cross-session setting and applicable service
account evidence. CPU Limiter requests a 50% duty cycle. The default
`limiter` case measures **controlled dispatch failure**. It stops at the controller
entry point with a known error. Existing three-checkpoint timings and heap results
for CPU Limiter use that path. Use the same mode, size and rule filters
as the timed workload. Only a complete match writes `check.json` in the result
directory. Recording is absent from timing and heap builds.

### CPU Limiter reconciliation

Select `limiter-success` explicitly to measure successful target reconciliation.
The default 18 cases stay unchanged. Verify both modes on the same source exports.
Keep their timings separate.

```powershell
py -3 benchmark/catalog.py $original $intermediate $integrated --check --mode limiter --mode limiter-success
py -3 benchmark/catalog.py $original $intermediate $integrated --mode limiter-success --rounds 6 --warmups 0 --passes 300 --order alternate
```

The first pass admits all targets. The next pass retains them. The third
replaces the lowest PID with a new generation and retains its siblings.
The untimed transcript records the final generation of each released job on
separate `shutdown` rows. It checks that each release found its claim and
that both the worker targets and shared suspension owner retain the expected
generations. Shutdown stays outside the timed passes.
Warmups advance this sequence. Only pass zero admits the full catalog.
Subsequent passes retain every target except for the one replacement when
`(warmups + measured_pass) % 3 == 2` with zero-based measured passes.
The disposable export runs controller reconciliation against simulated job
operations without a duty worker. The controller still creates and signals a
local Windows event. The earlier failure fixture started a worker on first use.
Repeat failure controls with the same harness before comparing cold costs.
Neither mode measures real throttling, affinity enforcement, thread fallback,
recovery journal cost, live target authorization or native target API latency.

The default uses the release profile. For a shorter diagnostic build set
`CARGO_PROFILE_RELEASE_LTO=off` and `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`
identically for both revisions and record the overrides. Keep shipping-profile
controls separate. Use `--debug` for fixture checks only.

### Repeating a catalog workload

Run `py -3 benchmark/catalog.py $base $candidate --build-only` once. Set
`$a` and `$b` to the printed build directories under `target/catalog/`. The
runner verifies executable hashes, profile, fixture, instrumentation and power
plan before each comparison. Each invocation creates fresh revision directories
under `target/catalog-results/`. Only a complete replay writes `run.json`.
Keep it with `build.json` and the raw round directories. The former records
the selected order, warmup and window settings. The latter identifies the
binary, source, harness, compiler, machine and power plan.

```powershell
py -3 benchmark/catalog.py --built $a $b --order shuffle --seed 72 --passes 400
py -3 benchmark/catalog.py --built $a $b --order descending --mode limiter
py -3 benchmark/catalog.py --built $a --mode thread --size 1000 --rules 16 --warmups 0 --passes 2000 --window 50 --telemetry
```

Each round starts a new process per revision. Alternate revision order and
give each revision the same case order within that round. The default follows
100, 500 and 1,000 rows. `descending` reverses counts only, `reverse` reverses
the entire matrix, `alternate` reverses every other round and `shuffle` uses the
seed plus round index. Repeat `--mode` or `--size` to combine subsets. Isolate
a single case with mode, size and rule count. For a cold selection use zero
warmups in a fresh process. Focus-only still needs one full primer. This is
independent of application startup.

Compare the first and last windows on the same binary. Repeat with
`--pause-ms 250` between windows to separate passive elapsed time from active
work. Use `py -3 benchmark/catalog.py --summary $result --window 100` on a
**result** directory to get non-overlapping windows of passes. Omit the window
for whole rounds. Each row includes sums, median, range and nearest-rank
P95/P99 for at least 100 samples. Compare summed CPU ticks and thread cycles
with summed pass times and the elapsed clock in `passes.csv`. Sum only additive
fields. Peak live bytes are a high-water mark.

### Instrumentation limits

`--telemetry` records `boundaries.csv` outside each measured interval. Match
rows by case and completed pass count. Subtract cumulative dispatch switches
on the same thread and process page faults between boundaries. Check process
private bytes, working set, handle count and AC state. Missing counters stay
blank. Processor group and number are point samples, so transitions give partial
evidence of placement. [Windows clock estimates](https://learn.microsoft.com/en-us/windows/win32/power/processor-power-information-str)
reflect throttling information. Neither provides a continuous residency trace or
an energy measurement. [Thread profiling](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-enablethreadprofiling)
starts on the test thread only if available. Repeat without telemetry to check
observer effects.

For attribution on the post-#83 Thread Priority implementation, run
`py -3 benchmark/catalog.py $base --heap --profile-selection --mode thread --mode focus --passes 20`.
The profiler requires exact source markers and writes `stages.csv` with
exclusive counts per measured pass. Compare with an ordinary `--heap` build.
Sum the three `key_*` rows with `target_key` to include nested key construction.
Map construction excludes key work. Vector growth excludes name and path copies.
Compare the two cache insert stages and claim conversions across full and
focus-only passes. Unattributed work remains in `other`. Counts include concurrent
Rust allocator activity. Stage probes and heap builds are unsuitable for timing.

Each archive intercepts both controller entries before native acquisition. The
test supplies 100, 500 and 1,000 synthetic process generations with Unicode paths.
Thread Priority alternates full checks and focus changes in separate cases with
0 or 16 nonmatching exclusions. A full check must submit every instance. The
focus-only case must submit two claims. Timed passes check workload size.
Controller tests cover authorization and effect ownership. For the historical
path allocation comparison use the pre-migration commit `fa1c1272`. CPU Limiter
matches the last of 1 or 16 rules, checks 50% targets and returns a controlled
dispatch failure. The dispatched column reports selected targets from the failure
snapshot for CPU Limiter and intercepted calls for Thread Priority. Both interceptors
keep full targets observable to the optimizer. This includes failure reporting and
excludes duty cycling.
Run the [live comparison](../docs/development.md#cpu-limiter-mechanism-comparison)
for verified effects and release.

By default ten passes warm each case. The runner reverses revision order on alternate rounds.
The interval includes selection, coordination and status generation, excludes input
construction and uses a simulated clock for focus deadlines. Report elapsed ns,
test-thread cycles and summed process CPU ticks (100 ns units) separately. CPU
accounting can be much coarser than a pass. A zero delta does not establish zero cost.
Name matching may still use Windows comparisons. No live catalog, thread discovery
or production mutation cost can be inferred. The heap build counts process-wide Rust
allocation and resize requests, cumulative requested bytes and maximum live requested
bytes during each pass, including retained Rust state. It excludes allocator overhead
and native heaps. Compare only allocation fields from this build.

Run `py -3 -B benchmark/test_catalog.py` to check ordering, evidence validation
and rejection of a changed executable without starting a workload. Use the same
runner revision to build and replay a study. Retain the original runner with
earlier studies that wrote their results directly in the build directory.

## App Suspension replay

From the repository root, run these commands on Windows with the two scripts
in the same directory. Use trusted local revisions and the same compiler,
machine, power source, settings and available load. Change the labels for each
new build and result set. Replace BASE and HEAD with the full Git revisions.

```powershell
$env:CARGO_PROFILE_RELEASE_LTO = 'off'
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
$study = 'benchmark/suspension.py'
py -3 -B $study build before BASE
py -3 -B $study build after HEAD
py -3 -B $study run timing before after --pairs 12 --warm 20 --passes 600
py -3 -B $study build beforeHeap BASE --heap
py -3 -B $study build afterHeap HEAD --heap
py -3 -B $study run heap beforeHeap afterHeap --pairs 2 --warm 4 --passes 20
```

Each build injects the same test into the exported manager and makes Windows
Job assignment fail immediately. The script reuses the repository's catalog
CPU and cycle counters and optional heap instrumentation. It checks SHA-256
before running, alternates revision order and independently reverses the order
of 100, 500 and 1,000 process catalogs. Each case starts in a new process.
Build records and raw results stay under `target/m6d/suspension-study`.

Two processes share each synthetic path. One enabled basename rule matches
90% of rows. The focused and visible owners alternate between two sets of
groups on each update. A one-day grace interval keeps all eligible processes
in grace. The untimed preflight checks exact ordered snapshots and provider
calls across focus changes, unavailable visibility, recovery and disable.
Every measured update checks its snapshot after timing.

Only the actual `AppSuspensionManager::update` call and a compiler barrier are
inside the elapsed interval. Counter readings bracket the timer. Input copying,
output assertions, destruction of the returned snapshot, and logging stay outside.
The CPU column is the average per pass from Windows process times. Quantization
can dominate short runs. Cycle counts apply to the test thread. Read latency
percentiles as per-run estimates. The summary reports the median and range of
run metrics and the median paired relative change. The heap build reports the
number and total bytes of Rust allocation requests and the process-wide peak
live requested bytes during a pass. Avoid timing conclusions from that build.

This exercises selection and grace with injected evidence. It does not measure
live Windows probes, TCP or audio activity, actual freezes, journal writes,
timer wakes, desktop rendering, startup, application-wide CPU or energy.

## CPU, allocation and I/O comparisons

Use the same optimized profile and inputs for both revisions. Warm each
workload, alternate the order of repeated runs and report the median and
spread. [Google Benchmark's guide](https://google.github.io/benchmark/user_guide.html)
describes repetitions and warmup. Record elapsed time separately from
[thread cycles](https://learn.microsoft.com/en-us/windows/win32/api/realtimeapiset/nf-realtimeapiset-querythreadcycletime).
Measure heap allocations in a separate run so counting them does not affect
the timing. Distinguish cumulative requested bytes, peak live heap and the
process working set.

| Workload | What to compare | Correctness check |
| --- | --- | --- |
| Adaptive Processor Power | Prime the I/O sampler with 512 stable process IDs, then repeat with turnover, duplicate IDs and failed reads. Measure live Windows reads separately. | Compare all rates and tracked identities. Release handles and retry with the same PID and a new creation time. |
| Process List | Exercise a snapshot with many repeated account SIDs. Include unresolved names. | Compare account and service flags, count successful lookups per SID and retry failures. |
| Process List sorting | Sort two expanded members, then 256 groups of four. Use shuffled, sorted and tied measurements, and count temporary bytes per sort. | Compare row identities in both directions. Check missing readings, equal values, PID order and expanded GPU rows. |
| Exclusion picker | Run installed discovery with one name and with all built-in executable names. Count direct file probes and package listings separately. | Compare the complete candidate maps, including access flags and running instances. |
| Action Log | Measure empty, first entry, full history and Clear. | Check eviction order, retained export snapshots and recording modes. |
| Action Log search | Filter and group 512 entries with default and partial selections, ASCII and Unicode names, and numeric queries. Include batches with repeated or missing PIDs. | Compare every group and its entry order. A numeric query can match both an exact PID and text in a name. |
| Recovery | Insert batches of 1, 32 and 256 distinct process identities into an empty journal. Separately exercise repeated changes to one property. Count writes and flushes per watchdog frame. | Verify final baselines, pending intents and short writes. Run the [subprocess checks](../docs/development.md#recovery-subprocess-tests) for actual restoration. |

These workloads isolate individual costs. Report their scope alongside any
result. File probes and pipe writes alone cannot establish physical disk traffic.

For CPU Limiter duty cycling versus fixed half-pool Processor Affinity (Hard),
use the [disposable-worker comparison](../docs/development.md#cpu-limiter-mechanism-comparison).
It measures synthetic work, CPU time, and response latency inside the target,
with exact placement restoration after each case. It does not require a focused
window or change saved settings. Concurrency and CPU-time limits have different
semantics; these results cannot establish an automatic policy or performance in
an independent foreground application.

For isolated single-thread/multithread throughput comparisons, run in **64-bit
Windows PowerShell 5.1**:

```powershell
.\scripts\cpu_throughput_benchmark.ps1 -Label 'Default' -Rounds 5
.\scripts\cpu_throughput_benchmark.ps1 -Label 'Speed-thread-default-power-off' -Rounds 5
```

Apply and save each configuration manually before its run. The script does not
modify Winderust settings, power plans, affinity, or priorities. Its compiled
integer workload reports blocks/second, not CPU-Z scores; it does not reproduce
CPU-Z's instruction mix. A dedicated foreground window avoids classifying a
terminal-hosted benchmark as background work. Keep it focused; focus loss is
sampled during measurement and flagged in CSV, and flagged rows are excluded
from the printed average. Short focus changes between samples may be missed.

Each phase warms the same worker threads before a synchronized measurement.
MT uses the .NET-visible logical processor count by default (`-Threads` overrides
it); machines above 64 logical processors are unsupported. ST/MT order alternates.
CSV includes raw scores, elapsed time, CPU/runtime identity, script hash, and final
process priority. The label is your description, not verification of applied
settings. Save settings and Winderust build information alongside the results.

For comparisons, prefer alternating one-round invocations (`-Rounds 1`) in
A/B/B/A order. Keep AC power, cooling, Winderust visibility, other apps, and all
parameters constant. Fixed work and timing cannot fix thermal state or background
interference. Default measurements take roughly four minutes per configuration.
Use `-SelfTest -Label test` for a short kernel and ST/MT timing smoke test.

To automate configuration changes, build the opt-in runtime host, close Winderust,
and run the matrix from an elevated Windows PowerShell:

```powershell
cargo build --locked --release --features runtime-benchmark
.\scripts\adaptive_throughput_benchmark.ps1
```

This uses the production Speed process preset, fixed benchmark power settings, and
automation/recovery controllers without the UI. It never reads or writes your
saved settings. The default matrix
rotates Default, Speed, and SpeedPowerOff over three passes. Default leaves the
current Windows power plan in place with automation disabled. SpeedPowerOff uses
the Speed settings with Adaptive Processor Power disabled. Each case must restore
the original plan and complete runtime/watchdog shutdown before the next case.
The matrix stops on failure, leaving runtime and recovery helper cleanup intact.

Speed and SpeedPowerOff use temporary Below Normal priority and limit processors
only during verified restraint. The optional `SpeedRestraint` case runs Speed
with processor placement disabled. To compare the CPU presets with a fixed Windows
power plan, pass `-Cases Default,PowerSavePowerOff,BalancedPowerOff,PerformancePowerOff,SpeedPowerOff`.
Those cases apply the named Adaptive Engine preset with Adaptive Processor Power
off. The host waits for verified
ownership of the managed power plan when Adaptive Processor Power is enabled and
for unpaused process observations when any Adaptive Engine policy is enabled.
For a power-only run, set `adaptive_engine_enabled` to `false` in `request.json`.
For an isolated EcoQoS comparison, use `PowerSavePowerOff` with
`restraint_energy_efficient_scheduling` set to `false` and `true` in matched
runs. Check completed work and package energy per unit of work alongside watts.
The exported settings, sampled pressure state, final runtime status, binary hash, raw CSV and
transcript accompany every run under `target/throughput-*`. The host measures the
headless engine, has a ten-minute timeout, and retains the normal single-instance
and recovery barriers. The feature is excluded from normal builds.

For a diagnostic run, create `trace-engine-pressure` in a fresh runtime
benchmark directory before startup. At shutdown the host writes
`engine-pressure.json` with the CPU observations and pressure decisions.
While the workload is active, create `capture-interrupt-timing` in that same
directory to request one five-second Interrupt Timing capture. Leave the run
active until `interrupt-timing.json` is written. Setting the `stop` marker
before the capture completes cancels it and reports an unfinished capture
while still running the normal shutdown and recovery.

Use the capture's UTC start and timing uncertainty to line up its one-second
buckets with the engine decisions and Action Log. Check the event loss and
invalid interval counts before interpreting the result. Keep diagnostic runs
separate from performance measurements because capture adds work to the system.

Compare two completed Interrupt Timing JSON exports offline with Python 3.

```powershell
python -B benchmark/interrupt_timing/compare.py before.json after.json
python -B benchmark/interrupt_timing/test_compare.py
```

Use matched workloads. The tool reads the current five one-second buckets and
reports inclusive milliseconds for DPC, ISR and Threaded DPC separately. It
accepts at most 1 MiB per file. It rejects missing or inconsistent DPC and
ISR counts in CPU rows and times that exceed the capture's interval capacity.
A null CPU breakdown still permits comparison of totals.
Lost events, lost buffers or invalid intervals
withhold deltas. Review excluded boundary intervals and missing module names
separately. A change in inclusive time does not identify a device or a cause.

Add `--same-topology` only after verifying that both captures used the same
machine and logical processor mapping. The export has no topology identifier.
Per-CPU comparisons also require compatible, complete processor rows on both
sides. Threaded DPC has no per-CPU breakdown. The comparison starts no trace
and leaves both files unchanged.

For placement/power diagnostics, include `DefaultPCores` and use `-Telemetry`.
`DefaultPCores` uses the same disabled-engine settings as Default, but restricts
the benchmark process to the discovered performance-core mask during ST only.
The original process affinity is restored before MT and on failure. Missing
performance-core classification rejects the case rather than guessing indices.
Worker CPU masks are sampled, not complete migration traces. Each score also
records CPU milliseconds consumed by the runtime plus recovery helper during
measurement (the percentage column is relative to one logical CPU).

Telemetry samples Windows performance counters once per second into per-phase
TSV files: per-CPU and total Actual Frequency, total Processor Performance and
Performance Limit, package Power, and thermal-zone Temperature/Throttle Reasons.
Unavailable counters are recorded in `TelemetryNotes`; raw units are retained.
On the tested provider Power is milliwatts and Temperature is kelvin. ACPI thermal
zones are not necessarily CPU core temperatures, and frequency counters are not
a complete hardware throttling diagnosis. Use the same telemetry option in every
compared case; it adds measurement overhead. No sensor driver is installed.

- [Windows performance counters](https://learn.microsoft.com/en-us/windows/win32/perfctrs/about-performance-counters)
- [Process affinity](https://learn.microsoft.com/en-us/dotnet/api/system.diagnostics.process.processoraffinity)
- [Sampled processor number](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getcurrentprocessornumber)

Current custom-runner results use decimal byte units: 1 KB is 1,000 bytes and
1 MB is 1,000,000 bytes. Their score objects record `byte_unit_base = 1000` and
`byte_rate_unit = "MB/s"`. Before unit standardization, custom-runner byte rates
used 1,048,576 bytes per displayed unit, despite the `_mbps` field names and
MB/s table labels; size parameters used 1,024 bytes per KB. Preserve original
units in local raw JSON and reports. Multiply an older custom-runner byte-rate
value by 1.048576 to express it in decimal MB/s. Percentage ratios need no
conversion. This does not apply
to independently recorded third-party diagnostic results. Matching numeric
buffer-size parameters across the two conventions also changes the actual
workload, so cross-revision timing comparisons require matching byte sizes.

For a read-only observation-cost probe, run
`cargo test --locked profile_live_observation_costs -- --ignored --nocapture`
alone on an interactive Windows desktop. It checks that the visible-process
prefilter preserves membership and prints observation and path-grouping timings.
These component timings are not ST/MT throughput results.

To measure Process List refreshes with GPU Usage and GPU Memory enabled, run
`cargo test --locked --bin winderust profile_live_process_list_refresh -- --ignored --nocapture`.
Run alone with the same open applications for each build. The profiler runs with
all priorities hidden, each of the seven columns alone, then all seven together.
For each selection separate the first refresh, which primes the counters,
from the next 24. Compare timings alongside
the process, resource sample and distinct GPU PID counts. A missing GPU reading
can reduce work, so check coverage before interpreting differences.
The probe times enumeration and metadata together in `catalog_us`, then GPU
Usage, GPU Memory, resource sampling and CPU deltas separately. `priority_us`
times the priority stage and `readings` counts populated cells. `residual_us`
includes GPU identity filtering and work outside the timed stages. Check the
PID counts for each GPU column as well as their union.

For a live comparison, set `WINDERUST_GPU_TEST_PID` to a disposable process
with a hardware Direct3D context and stable, uniform thread priorities. Run
only the read-only comparison below. Other ignored GPU tests change the target.

```powershell
cargo test --locked --bin winderust application::process_list_values::priorities::live_priority_columns_match_immediate_action -- --exact --ignored --nocapture --test-threads=1
```

To time the Dashboard's first Process List rows, run
`cargo test --locked --bin winderust ui::profile_dashboard_start -- --ignored --exact --nocapture`
in fresh processes. Both Dashboard readers run. Compare `rows_us` for row
availability, `gpu_us` for the first GPU Memory response and `both_us` for
both readers to finish. These times exclude drawing. Keep GPU PID counts
and process sample counts alongside the timings.

To measure idle automation, run
`cargo test --locked --release --bin winderust native_idle_automation_ -- --ignored --test-threads=1 --nocapture`.
The default case checks that no worker starts. The second case counts one
absent executable with a read-only Instance Limits rule. The fixture supplies
stable power and watcher state and excludes the UI, tray and native event hooks.

After warmup, `idle_end` reports completed passes, returns from the worker wait
(including spurious wakes) and completed Instance Limits scans over 5.5 seconds.
Each completed pass contributes once to `idle_trigger`. The worker starts with
`start`. A changed intake generation (`changed`) takes precedence over an
expired deadline (`deadline`). A pass entered again without waiting counts as
`immediate`. The active fixture expects only deadline passes after warmup.
`max_queued_at_change` samples command depth when a generation change ends
the wait. Commands can arrive or be drained between those observations.
Wait returns and pass triggers are independent. A retry can wake the workspace
alone, and a deadline can already be due before the worker sleeps.

Each `idle_due` row counts passes in which that domain's deadline was checked
and found due at least once. Several domains can be due in one pass. A positive
check alone does not prove dispatch, a native read or the cause of a wake.
The default case requires zeros for all 27 domains. With the rule enabled,
only Instance Limits should be due and its count must match the scans.

`idle_native` counts calls on the same worker, published with each completed
pass. `basic_queries` includes every basic process query, including sizing and
retries. `toolhelp_snapshots`, `toolhelp_first` and `toolhelp_next` count
fallback calls, including the final attempt to advance past the last row.
`open_attempts` and `opens` distinguish calls to the shared process opener
from acquired handles. These are selected call sites. They exclude token,
identity and other Windows queries. A completed scan can require multiple calls.

Run `cargo test --locked --release --bin winderust native_idle_session_change -- --ignored --test-threads=1 --nocapture`
separately to inject one session change after warmup through Runtime's event
intake. It expects one generation change and subsequent deadline work.
Session invalidation also schedules one Instance Balancing check. With
balancing disabled, it returns before reading membership. All other domains
must stay quiet. This case does not change the Windows session or measure
OS event delivery.

The counters compile only into tests. Run
`cargo test --locked --bin winderust idle_profile`
to verify the accounting without a live catalog.

To exercise Thread Priority on focus changes, run
`cargo test --locked --bin winderust thread_priority_follows_focus_and_restores_on_exit -- --ignored --nocapture --test-threads=1`.
The test alternates simulated focus between the test process and one suspended
disposable child. It also compares repeated focus notifications with full checks
and with reuse enabled. The simulated clock crosses the verification deadline
after an independent controller changes the child's priority at 999 ms.
Include the final full check when comparing the two sequences.
It measures each automatic Thread Priority pass and separately
reads back the child's priority after every switch and after shutdown. The
timings exclude Windows event delivery, process catalog capture, the other
policies and verification reads. Run with no competing policy on the child.
Use `live_snapshot_matches_toolhelp_for_the_calling_thread` with the same test
flags to require that native thread discovery succeeds without fallback.

To compare full and incremental Dynamic Priority Boost checks, run
`cargo test --locked --bin winderust window_changes_preserve_background_ownership_and_match_full_checks -- --ignored --nocapture --test-threads=1`.
The fixture supplies focus and visibility for two suspended Windows child processes
and keeps eight more in the background. It reads all ten states after each pass
and verifies restoration on shutdown. A separate controller changes one background
process at 999 ms. The incremental path must correct it at 1100 ms, one second after
the first skip, without another focus event. Compare the five notifications after
initialization against the same five plus verification. The last two switches check
that a full pass can replace a pending wake. Elapsed time and [thread CPU cycles](https://learn.microsoft.com/en-us/windows/win32/api/realtimeapiset/nf-realtimeapiset-querythreadcycletime)
are measured separately around policy dispatch with a supplied catalog and
window observations. They exclude external readback, desktop event delivery
and other automations. Run with no competing policy on these processes.

For optimized timings, add `--release` before the test name. Run the command
in several fresh processes. Record the first `bottleneck` sample separately
from later samples. To investigate a slow first sample, time GPU Engine query
creation and counter registration separately from collection. Keep the first
unavailable value distinct from zero usage. [Windows performance counters](https://learn.microsoft.com/en-us/windows/win32/perfctrs/collecting-performance-data)
can require two readings to report a rate.

Run from the repository root:

```powershell
.\scripts\adaptive_engine_process_benchmark.ps1 -Passes 3 -Rounds 5 -Iterations 1000000
```

For a real Adaptive Engine comparison against stock Windows Balanced:

```powershell
.\scripts\adaptive_runtime_benchmark.ps1 -Passes 4 -Rounds 5 -Iterations 1000000 -WorkerSeconds 180
```

See [the benchmark guide](../docs/adaptive-engine-benchmark.md) for methodology,
metrics, and additional scenarios.

For a manual frame-time comparison, start a disposable game workload and pass
its PID and the PresentMon executable path to the placement probe.

```powershell
.\benchmark\adaptive_cpu_placement_probe.ps1 -ProcessId 1234 -PresentMonPath 'C:\Tools\PresentMon.exe'
```

It alternates shared and split processor affinity for the target and generated
background workers, restores the target's original affinity on exit, and saves
frame-time results under `benchmark/results/`. This isolates static affinity
placement and leaves Winderust settings alone.

## Idle worker overhead

On AC, build the release test harness from the revision under study. Use the
exact executable Cargo prints and record the revision and SHA-256. Run from
the repository root with 64-bit Windows Python. Only use trusted local builds.

```powershell
cargo test --locked --release --bin winderust --no-run
$binary = 'target/release/deps/winderust-<hash>.exe'
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $binary).Hash
python -B benchmark/worker_overhead.py $binary --sha256 $sha --runs 5 |
    Out-File -Encoding ascii target/worker-overhead.jsonl
python -B benchmark/test_worker_overhead.py
```

Each JSON line covers one fresh, idle-priority process running the two
`native_idle_automation_` fixtures in order. The sampler checks AC before and
after the run and at the four markers. It takes no periodic samples.
The first window establishes the thread inventory with automation disabled.
The second must add just one unnamed thread after the named Instance Limits
test starts. The sampler rejects ambiguous ownership or changed endpoint
identities using thread IDs and creation times. This inference depends on the
fixture's single-worker design.

Process counts include the test harness and marker output. Worker cycles per
pass divide the worker's entire window by completed passes. CPU time in
100 ns units can stay flat while [cycles](https://learn.microsoft.com/windows/win32/api/realtimeapiset/nf-realtimeapiset-querythreadcycletime)
advance. Keep the raw values separate. Compare handle and thread counts at
both ends. The sampler runs outside the measured process and can still
affect scheduling. Positive excess of the received marker interval over the
fixture duration consumes the 150 ms cleanup grace. Equal delivery delays
at both markers are invisible. Check sample duration and interval skew.

Only the worker's [wait-chain root](https://learn.microsoft.com/windows/win32/api/wct/ns-wct-waitchain_node_info)
provides context switches. Unavailable, unverified or late readings yield
`null`. Context switches, returns from wait and deadline passes are distinct.
None measures OS wakeups. These short windows exclude the production shell,
event watchers and recovery helper. They cannot establish tray or energy costs.

## Sleep Prevention replay

Use the App Suspension commands above with `--sleep-prevention` immediately
before each `build` or `run` subcommand. The runner uses the same release
profile, counter definitions, isolation, launch order and repeat counts.
Keep `sleep_prevention.rs` beside `suspension.py`. The runner saves raw
results under `target/m6d/sleep-study`.

The real manager and controller receive a synthetic catalog and a fake
request platform. Each disposable export blocks native power requests,
catalog snapshot handles and process opening on the tested paths. The
untimed checks compare ordered operations through final handle closure,
snapshots, catalog scans, session lookups and exact metadata and image
read sequences. They exercise failed scans, watcher loss, confirmed freezes,
stale generations, PID reuse, disable and reactivation.

Two same-path instances request the display. A basename rule requests only
the system for the other eligible processes. In total, 90% of rows match.
The timed update alternates which display instance is frozen, keeping both
requests active without additional setter calls. Each returned snapshot is
checked after timing. This measures steady manager work with fresh catalogs.
Live Windows acquisition, request latency, sleep behavior, worker scheduling
and energy use require separate validation.

## Resource Thresholds replay

Use the App Suspension commands above with `--resource-thresholds` before
each `build` or `run`. Keep `resource_thresholds.rs` beside `suspension.py`.
The runner saves raw results under `target/m6d/resource-study`.

The exported manager receives deterministic timestamps, processor count,
memory capacity and process samples. A name rule and a path rule cover the
same 90% of each fresh catalog. Untimed checks compare catalog, metadata,
image, batch and capacity requests, including CPU-only and disabled cases.
They check rejected stale samples, missing data, resumed qualification and
ordered Trim Memory intents for two siblings. No action is dispatched.

Steady updates stay below both thresholds. Validate the snapshot and empty
event list after timing. Each process starts with a fresh fixture. These
numbers include matching and grouping, with one shared sample batch. They
exclude input preparation, live process reads, action latency and recovery.

## Instance Limits replay

Use the App Suspension commands above with `--instance-limits` before
each `build` or `run`. Keep `instance_limits.rs` beside `suspension.py`.
The runner writes results under `target/m6d/limits-study`.

One injected count catalog supplies an exact path and four installations
of a named executable. The untimed check compares ordered counts, excess,
notification, error and recovery decisions across complete and partial
observations, conflict and unavailability. A read-only exclusive file must stay locked until projection
and reopen immediately afterward. `handles.csv` records process-wide totals
separately, including any unrelated startup changes. No live process is selected or notified.

Each pass measures count projection, closing duplicated read-only file
handles and evaluating incidents. It excludes fabrication of the batch,
selector setup, watcher and intake checks, native discovery, logging and
delivery. The outer elapsed time includes warmup and fixture preparation.
Use cycles and latency when process CPU time falls below timer resolution.
Compare allocations in separate heap builds.

## Timer Resolution replay

Run the existing release exporter with the revisions before and after the migration. The timer test uses
simulated bounds and traps raw WinMM operations. It checks name fallback, exact selection, uncertainty,
recovery, power pause, disable and ordered Action Log entries outside the timing loop. Each timed update
selects the final matching rule with an unchanged period. The catalog-size field counts configured rules
(100, 500 or 1,000). This replay excludes Windows observation, scheduling and native timer costs.

~~~powershell
$env:CARGO_PROFILE_RELEASE_LTO = 'off'
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
$study = 'benchmark/suspension.py'
py -3 -B $study --timer-resolution build timerBase '<base-sha>'
py -3 -B $study --timer-resolution build timerNext '<candidate-sha>'
py -3 -B $study --timer-resolution run timerPairs timerBase timerNext --pairs 12 --warm 40 --passes 4000
~~~

For allocation measurements use fresh build labels with the --heap flag and a separate run label.
Keep work per update, thread cycles and process CPU time separate. A short launch may fit within
one process CPU counter tick. Use fresh labels for retries and retain the original evidence.
