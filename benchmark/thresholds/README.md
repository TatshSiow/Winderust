# Resource Thresholds attribution and timing

Run from the repository root on Windows. Use a checkout containing the
study and two trusted local revisions to compare.
The script reads the two named revisions from the local Git object store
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

## Interpretation

The paired report summarizes median changes, launch-order sensitivity
and interquartile ranges. Investigate repeatable increases above 5% in
per-pass process CPU or P95 latency on equivalent builds. Report P99
variability separately. Synthetic timing cannot establish live process,
application, recovery or energy performance. The call census and bulk
phase controls are diagnostic and never feed the acceptance ratios.
