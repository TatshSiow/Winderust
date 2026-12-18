"""Summarize Resource Thresholds call counts and separately instrumented phases."""
import argparse
from collections import defaultdict
from statistics import median

from resource_attribution import cases, label, load_run, read_csv, require, WORK

CALLS = ["monitored", "skipped", "sample", "verification", "fallback", "equal",
         "different", "uncertain", "resolve", "forced_failure", "delta"]
STAGES = ["catalog", "selection", "sampling", "evaluation", "grouping", "aggregation"]


def summarize(name, out):
    run = load_run(name)
    args = run["args"]
    versions = run["versions"]
    require(all(v["attribution"] for v in versions), "Need attribution builds")
    require(args["passes"] > 0, "A census without phase timings has no timing report")
    controls = defaultdict(list)
    durations = defaultdict(list)
    calls = {}
    keys = set()
    for pair in range(args["pairs"]):
        for size in cases:
            for v in range(len(versions)):
                folder = WORK / name / f"{pair:03}-{size}-{v}"
                for row in read_csv(folder / "controls.csv"):
                    controls[row["operation"], v].append(float(row["ns_per_call"]))
                for row in read_csv(folder / "phases.csv"):
                    key = size, row["case"], v
                    keys.add(key)
                    if row["mode"] == "calls":
                        require(calls.setdefault(key, row) == row, "Inconsistent call counts")
                        require(row["catalog"] == row["sampling"] == "1", "Unexpected scan count")
                    elif row["mode"] == "ns":
                        durations[key].append(row)
                    else:
                        raise ValueError(f"Unknown phase mode {row['mode']}")
    n = args["pairs"] * args["passes"]
    require(keys == set(calls) == set(durations), "Unpaired calls and timings")
    require(all(len(group) == n for group in durations.values()), "Wrong sample count")
    require(all(len(group) == n * len(cases) for group in controls.values()), "Missing control")
    require(len(keys) == len(cases) * len(versions) * 9, "Incomplete case matrix")

    def say(text=""):
        print(text, file=out)

    def cell(render):
        return " / ".join(render(i) for i in range(len(versions)))

    def phase(size, case, v, field):
        key = size, case, v
        if field == "grouping" and calls[key]["grouping"] == "0":
            return "fused"
        values = [int(row["selection"]) + int(row["grouping"]) if field == "combined"
                  else int(row[field]) for row in durations[key]]
        return f"{median(values) / 1000:,.2f}"

    say("### Resource Thresholds attribution")
    say()
    say("Revision order " + cell(lambda v: versions[v]["sha"]) + ". "
        f"{args['pairs']} rounds with {args['passes']} measured passes each. One process per "
        "catalog, revision and round. Revision order reverses every round. Case and catalog "
        "order reverse every two rounds. The manager receives synthetic process metadata, CPU "
        "times, working sets, capacity and time. No actions are dispatched.")
    say()
    say("Two warmups precede a call census with phase clocks disabled. Counts below show "
        "900 selector candidates among 1,000 rows. Image helper counts calls to the shared "
        "verification helper. A captured path can be reused directly. Resolve attempts "
        "include injected denials. Alias uses a local file with a different spelling. "
        "OneSided forces a denial on one spelling. The other spelling resolves normally. "
        "An independent name rule can still match a captured path.")
    say()
    say("| Case | Monitored | Skipped | Sample attempts | Image helper | Fallback | "
        "Same | Different | Unknown | Resolve attempts | Injected failures | CPU deltas |")
    say("| --- |" + " ---: |" * len(CALLS))
    for case in sorted({key[1] for key in keys}):
        cells = [cell(lambda v: calls[1000, case, v][field]) for field in CALLS]
        say(f"| {case} | " + " | ".join(cells) + " |")
    say()
    say("Median microseconds per update in separately instrumented passes. The original "
        "manager groups inside evaluation. The revised policy groups during selection. "
        "Combined uses the sum of selection and grouping for the original manager and the "
        "selection time for the revised policy. Aggregation is inside evaluation. Sampling "
        "includes synthetic map construction. Overlapping phases cannot be summed to "
        "estimate end-to-end latency.")
    say()
    say("| Rows | Case | Catalog | Selection | Sample batch | Evaluation | Grouping | "
        "Aggregation | Combined |")
    say("| ---: | --- |" + " ---: |" * (len(STAGES) + 1))
    for size, case, v in sorted(keys):
        if v == 0 and (size == 1000 or case == "Cached"):
            cells = [cell(lambda j: phase(size, case, j, field)) for field in STAGES + ["combined"]]
            say(f"| {size} | {case} | " + " | ".join(cells) + " |")
    say()
    say("Median nanoseconds per call in separate batched controls. Counters and phase "
        "timers are disabled. Instrumentation branches remain. Synthetic fallback excludes "
        "opening a Windows process. CPU delta uses the production batch calculation with "
        "an injected processor count. Alias controls use a warm local file.")
    say()
    say("| Operation | ns per call |")
    say("| --- | ---: |")
    for operation in sorted({key[0] for key in controls}):
        values = cell(lambda v: f"{median(controls[operation, v]):,.2f}")
        say(f"| {operation} | {values} |")
    say()
    say("Use independently compiled timing binaries for the 5% CPU and P95 comparison. "
        "This replay excludes live verification, action dispatch and recovery.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=label)
    name = parser.parse_args().run
    with (WORK / f"{name}-summary.md").open("w", encoding="utf8") as stream:
        summarize(name, stream)
