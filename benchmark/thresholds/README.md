# Resource Thresholds attribution and timing

Run from the repository root on Windows. Use a checkout containing the
study and trusted local revisions to compare in pairs.
The script reads each named revision from the local Git object store
and compiles only disposable exports. Use fresh labels for each run.
Exports and raw results stay under `target/m6d/resource-attribution/`.
The same existing study harness supplies all synthetic process inputs,
blocks native process handle opens and never dispatches an action.

~~~powershell
$env:CARGO_PROFILE_RELEASE_LTO = 'off'
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
$dir = 'benchmark/thresholds'
$script = "$dir/resource_attribution.py"
$baseline = '<reference SHA>'
$candidate = '<candidate SHA>'
py -3 -B $script build before $baseline --timing
py -3 -B $script build after $candidate --timing
py -3 -B $script build beforeHeap $baseline --heap
py -3 -B $script build afterHeap $candidate --heap
py -3 -B $script build beforePhases $baseline
py -3 -B $script build afterPhases $candidate
~~~

Leave the power source and plan unchanged. Wait for background compiles,
tests, tracing and other experiments to stop before starting the four
measurement series. The first two runs reverse the starting revision.
Each series alternates revisions and reverses the catalog order every
second pair. Each single-revision workload starts a fresh process.

~~~powershell
py -3 -B $script run timingA before after --pairs 24 --warm 40 --passes 1200
py -3 -B $script run timingB after before --pairs 24 --warm 40 --passes 1200
py -3 -B $script run heap beforeHeap afterHeap --pairs 12 --warm 4 --passes 20
py -3 -B $script profile phases beforePhases afterPhases --pairs 4 --passes 4
py -3 -B "$dir/report_timing.py" timingA timingB heap
py -3 -B "$dir/report_profile.py" phases
~~~

The ordinary timing build has no phase counters, allocator or path
injection. The separate allocation build adds only the catalog heap
instrumentation. Their 15-step untimed transcripts must agree on the
overlapping rules, stale generation, missing sample, disabled scans,
acquisition counts, qualification and ordered intents. Timing uses
captured absolute paths.

The attribution build separately records calls, then times bulk
phases with call counters disabled. Instrumentation branches remain.
The grouping timer applies only to the separate group construction
in #102. The candidate's grouping cost is included in selection.
The synthetic fallback returns a supplied success, missing response,
mismatch or success on only the first request for the same PID and
pass. The alias tests use an empty local file and its uppercase
spelling. The one-sided failure intercepts the uppercase spelling
with a permission error. The other spelling resolves normally.
Filesystem work uses read-only canonicalization in the result
directory. No executable is launched from the synthetic catalog.

The provider controls time repeated calls with the same evidence and
both instrumentation modes disabled. Native process opens, live CPU
sampling, scheduler wakeups, power, restoration, working set and crash
recovery are outside the scope of this workload.

## Identity workloads

Use the release settings, `$dir` and `$script` above. Pin all three commits and
use the same harness for every build. Each timing or allocation binary supports
all four workloads. The original cached-only export remains the default.

~~~powershell
$revisions = [ordered]@{
    ref102 = 'ea7db910b3ec7608980f4e8bf4670efddebc5c50'
    fix104 = 'bdcf33c10569b97179764d726b755c44c6ac6710'
      opt    = '6b544b4698bc7853ca56b24d54499355d31e4788'
}
foreach ($key in $revisions.Keys) {
    py -3 -B $script build $key $revisions[$key] --timing --workloads
    if ($LASTEXITCODE) { throw "Timing build failed for $key" }
    py -3 -B $script build "${key}Heap" $revisions[$key] --heap --workloads
    if ($LASTEXITCODE) { throw "Heap build failed for $key" }
}
~~~

| Workload | Inputs at 100, 500 and 1,000 rows |
| --- | --- |
| `cached` | Original overlapping exact-path and name rules with captured paths. |
| `fallback` | One row in 20 lacks a path. The lazy test reader returns a case alias of an empty local file. Windows canonicalizes both spellings. |
| `mixed` | As above, plus one row in 20 with missing creation time and one in 20 from another confirmed installation. |
| `unavailable` | One row in 20 has two Unicode case spellings of an absent path. Windows must return an uncertain comparison. The other installation stays observable. |

The extra cases verify identity evidence, sampled PIDs, initial CPU baselines,
steady counts and absence of actions before timing. The fallback check compares
the set of requested PIDs because #102 can read the same path twice. Use
attribution for call counts. No native process opens or actions are timed.
The local file exercises a warm filesystem. Heap figures cover requested Rust
allocations, including retained fixture state in the peak.

~~~powershell
foreach ($ref in 'ref102', 'fix104') {
    foreach ($case in 'cached', 'fallback', 'mixed', 'unavailable') {
        $name = "$ref$case"
        $warm, $passes = if ($case -eq 'cached') { 40, 1000 } else { 12, 200 }
        py -3 -B $script run "${name}A" $ref opt --workload $case --pairs 8 --warm $warm --passes $passes
        if ($LASTEXITCODE) { throw "First series failed for $name" }
        py -3 -B $script run "${name}B" opt $ref --workload $case --pairs 8 --warm $warm --passes $passes
        if ($LASTEXITCODE) { throw "Reverse series failed for $name" }
        py -3 -B $script run "${name}Heap" "${ref}Heap" optHeap --workload $case --pairs 6 --warm 4 --passes 20
        if ($LASTEXITCODE) { throw "Heap series failed for $name" }
        py -3 -B "$dir/report_timing.py" "${name}A" "${name}B" "${name}Heap"
        if ($LASTEXITCODE) { throw "Comparison failed for $name" }
    }
}
~~~

These are the counts used in [#106](https://github.com/TatshSiow/Winderust/pull/106).
Each size has 16 paired launches per reference across the two timing series.
Allocation measurements use six separate pairs with four warmups and 20 passes.

### Longer unavailable-identity comparison

Reuse the verified timing binaries for the 500-row follow-up. Keep 100 and
1,000 rows as controls. Each series alternates launch order and reverses the
size order every two pairs. Run the second series with the binaries swapped.

~~~powershell
foreach ($ref in 'ref102', 'fix104') {
    py -3 -B $script run "${ref}LongA" $ref opt --workload unavailable --pairs 12 --warm 40 --passes 1200
    if ($LASTEXITCODE) { throw "First series failed for $ref" }
}
foreach ($ref in 'fix104', 'ref102') {
    py -3 -B $script run "${ref}LongB" opt $ref --workload unavailable --pairs 12 --warm 40 --passes 1200
    if ($LASTEXITCODE) { throw "Reverse series failed for $ref" }
    py -3 -B "$dir/report_timing.py" "${ref}LongA" "${ref}LongB" "${ref}unavailableHeap"
    if ($LASTEXITCODE) { throw "Comparison failed for $ref" }
}
~~~

Keep each report within one workload. Check both launch orders for noisy tails
or coarse CPU increments. The 5% CPU and P95 investigation threshold still applies.

## Interpretation

The paired report summarizes median changes, launch-order sensitivity
and interquartile ranges. Investigate repeatable increases above 5% in
per-pass process CPU or P95 latency on equivalent builds. Report P99
variability separately. Synthetic timing cannot establish live process,
application, recovery or energy performance. The call census and bulk
phase controls are diagnostic and never feed the acceptance ratios.
