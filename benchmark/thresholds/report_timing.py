"""Compare two opposite-order timing series with a separate heap series."""
import argparse
from collections import defaultdict
from hashlib import sha256
import math
from statistics import median, quantiles

from resource_attribution import cases, label, load_run, read_csv, require, WORK


METRICS = [
    ("cpu_us", "Process CPU us", 1),
    ("thread_cycles", "Thread kcycles", 1000),
    ("p50_us", "P50 us", 1),
    ("p95_us", "P95 us", 1),
    ("p99_us", "P99 us", 1),
]


def spread(values, scale=1, fmt=",.1f"):
    scaled = [v / scale for v in values]
    if len(scaled) < 2:
        return "n/a" if not scaled else format(scaled[0], fmt)
    lower, middle, upper = quantiles(scaled, method="inclusive")
    return f"{middle:{fmt}} [{lower:{fmt}} to {upper:{fmt}}]"


def comparison(series):
    reference, candidate = [], []
    changes = defaultdict(list)
    for i, pairs in enumerate(series):
        for n, (before, after) in enumerate(pairs):
            reference.append(before)
            candidate.append(after)
            if before > 0:
                delta = 100 * (after / before - 1)
                # Series B starts with the candidate. Both alternate within series.
                for group in ("all", i, 2 + ((i + n) % 2)):
                    changes[group].append(delta)
    return reference, candidate, changes


def validate(runs):
    a, b, heap = runs
    revisions = [v["sha"] for v in a["versions"]]
    require(revisions == [v["sha"] for v in reversed(b["versions"])],
            "Reverse the starting revision in the second timing series")
    require(len(set(revisions)) == 2, "Select two distinct revisions")
    for i, run in enumerate(runs):
        require(run["args"].get("workload", "cached") == a["args"].get("workload", "cached"),
                "Mismatched workload")
        require(all(v.get("workloads", False) == a["versions"][0].get("workloads", False)
                    for v in run["versions"]), "Mismatched workload fixture")
        require(run["power"] == a["power"] and run["plan"] == a["plan"], "Power mismatch")
        require({v["sha"] for v in run["versions"]} == set(revisions), "Revision mismatch")
        require({v["heap"] for v in run["versions"]} == {i == 2}, "Wrong heap series")
        require(not any(v["attribution"] for v in run["versions"]), "Attribution build")
        for key in ["profile", "compiler", "os", "processor", "logical", "script"]:
            require(run["versions"][0][key] == a["versions"][0][key], f"Mismatched {key}")
    require({v["sha256"] for v in b["versions"]} == {v["sha256"] for v in a["versions"]},
            "Timing binaries differ across series")
    for key in ("warm", "pairs", "passes"):
        require(a["args"][key] == b["args"][key], f"Mismatched {key}")
    return revisions


def summarize(labels, out):
    runs = [load_run(name) for name in labels]
    revisions = validate(runs)
    timings, checks = {}, {}
    heap = defaultdict(list)
    zero_samples = samples = zero_launches = launches = step = longest = 0
    for i, (name, run) in enumerate(zip(labels, runs)):
        folder = WORK / name
        count = run["args"]["pairs"]
        order = [revisions.index(v["sha"]) for v in run["versions"]]
        rows = read_csv(folder / "rounds.csv")
        require(len(rows) == count * len(cases) * 2, "Missing launches")
        seen = set()
        for row in rows:
            size, pair, v = (int(row[k]) for k in ("processes", "round", "version"))
            slot = (size, pair, v)
            require(size in cases and pair in range(count) and v in (0, 1) and slot not in seen,
                    "Missing or duplicated launch")
            seen.add(slot)
            path = folder / f"{pair:03}-{size}-{v}"
            check = sha256((path / "checks.txt").read_bytes()).hexdigest()
            require(checks.setdefault(size, check) == check, "Mismatched decisions")
            passes = read_csv(path / "passes.csv")
            require(len(passes) == run["args"]["passes"], f"Incomplete {path.name}")
            if i == 2:
                for key in ["allocations", "requested_bytes", "peak_live_bytes"]:
                    heap[size, order[v], key].extend(int(p[key]) for p in passes)
                continue
            launches += 1
            longest = max(longest, float(row["elapsed_ms"]))
            zero_launches += float(row["cpu_us"]) == 0
            for p in passes:
                tick = int(p["cpu_100ns"])
                samples += 1
                zero_samples += tick == 0
                step = math.gcd(step, tick)
            timings[size, i, pair, order[v]] = row

    def say(line=""):
        print(line, file=out)

    build = runs[0]["versions"][0]
    settings = runs[0]["args"]
    count = settings["pairs"]
    say(f"### Paired timing and allocations for {settings.get('workload', 'cached')} inputs")
    say()
    say(f"Compared {revisions[0]} with {revisions[1]}. Both used locked offline release "
        f"tests, {build['compiler'].splitlines()[0]}, {build['os']}, {build['processor']}, "
        f"{build['logical']} logical processors, {runs[0]['plan']} on {runs[0]['power']}. "
        "The attribution hooks were absent. The same verified timing binaries ran twice.")
    say()
    say(f"Each series used {count} pairs per size, {settings['warm']} warmups and "
        f"{settings['passes']:,} updates per launch. Series B reversed the starting revision. "
        "Revision order alternated and catalog order reversed independently. All transcript "
        f"hashes matched across timing and allocation runs. Longest loop {longest:,.1f} ms.")
    say()
    say(f"Observed process CPU increment {step / 10000:g} ms. Launch means include "
        f"{zero_samples:,} zero CPU increments among {samples:,} measurements. "
        f"{zero_launches} of {launches} launch means were zero. Paired ratios require a "
        "positive baseline. CPU and cycles use launch averages. Elapsed percentiles are "
        "per launch. Cells show medians [25th to 75th percentile].")
    say()
    say("| Rows | Metric | Reference | Candidate | Paired change | A | B | "
        "Reference first | Candidate first | Above 5% |")
    say("| ---: | --- |" + " ---: |" * 8)
    for size in cases:
        for metric, title, scale in METRICS:
            series = [[tuple(float(timings[size, i, p, v][metric]) for v in (0, 1))
                       for p in range(count)] for i in (0, 1)]
            baseline, candidate, changes = comparison(series)
            ratios = changes["all"]
            splits = " | ".join(f"{median(changes[g]):+.2f}%" if changes[g] else "n/a"
                                for g in range(4))
            say(f"| {size} | {title} | {spread(baseline, scale)} | {spread(candidate, scale)} | "
                f"{spread(ratios, fmt='+.2f')}% | {splits} | {sum(d > 5 for d in ratios)}/{len(ratios)} |")
    params = runs[2]["args"]
    say()
    say(f"The allocator builds used {params['pairs']} pairs, {params['warm']} warmups "
        f"and {params['passes']} updates per launch. Counts include Rust allocations and "
        "resize requests. Peak live requested bytes include retained fixture state. "
        "Private bytes, working set and native heaps are outside the measurement.")
    say()
    say("| Rows | Allocations | Requested bytes | Peak live bytes |")
    say("| ---: | ---: | ---: | ---: |")
    for size in cases:
        result = []
        for key in ("allocations", "requested_bytes", "peak_live_bytes"):
            cells = []
            for v in (0, 1):
                values = heap[size, v, key]
                cells.append(f"{values[0]:,}" if min(values) == max(values) else spread(values))
            result.append(" to ".join(cells) if cells[0] != cells[1] else cells[0])
        say(f"| {size} | " + " | ".join(result) + " |")
    say()
    say("Synthetic catalogs and resource samples exclude Windows process opens, "
        "native mutations, scheduler wakeups, sustained idle behavior and energy use.")
    say()
    for run in (runs[0], runs[2]):
        for v in run["versions"]:
            kind = "Allocation" if v["heap"] else "Timing"
            say(f"- {kind} {v['sha'][:12]} SHA-256 {v['sha256']}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs=3, type=label, metavar="LABEL",
                        help="First timing series, reversed timing series, heap series")
    names = parser.parse_args().runs
    with (WORK / f"{names[0]}-comparison.md").open("w", encoding="utf-8") as stream:
        summarize(names, stream)
