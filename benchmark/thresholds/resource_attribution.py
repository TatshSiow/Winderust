"""Profile Resource Thresholds separately from the uninstrumented paired timing builds."""
import argparse
import csv
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import suspension as replay

WORK = replay.ROOT / "target/m6d/resource-attribution"
cases = replay.CASES
label = replay.label
HOOK = "crate::runtime::automation::resource_thresholds_study"
STUDY = "resource_thresholds"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def load_run(name):
    return json.loads((WORK / name / "run.json").read_text(encoding="utf-8"))


def read_csv(path):
    with path.open(encoding="utf-8", newline="") as file:
        return list(csv.DictReader(file))


def replace(file, pattern, replacement):
    text, count = re.subn(pattern, replacement, file.read_text(encoding="utf-8"), flags=re.M | re.S)
    if count != 1:
        raise ValueError(f"Expected one {pattern} in {file}, found {count}")
    file.write_text(text, encoding="utf-8")


def probe(file, fn, statement):
    replace(file, rf"^([^\n]*\bfn {fn}\b[^{{;]*\{{)", rf"\1\n    {statement}")


def instrument(dest, source):
    """Modify the disposable Git export before the normal guard rails are installed."""
    src = dest / "src"
    policy = src / "features/watchdog/resource_thresholds.rs"
    # Timers around bulk phases only. The call census runs in separate passes.
    for file, fn, stage in [
        (src / "runtime/observations.rs", "processes_for_path_matching", "Catalog"),
        (policy, "select", "Selection"),
        (policy, "evaluate_catalog", "Evaluation"),
        (policy, "combined_metric_value", "Aggregation"),
    ]:
        probe(file, fn, f"let _span = {HOOK}::phase({HOOK}::{stage});")
    # #102 groups after selection. A fused selection records the combined
    # duration without inserting a per-row clock in the new hot loop.
    code = policy.read_text(encoding="utf-8")
    if "fn group_matches" in code:
        probe(policy, "group_matches", f"let _span = {HOOK}::phase({HOOK}::Grouping);")
    elif "verified_path:" not in code:
        raise ValueError("Check how the new candidate groups observations")
    for file, fn, kind in [
        (src / "foreground/process_list.rs", "verified_process_executable_path", "Verification"),
        (src / "runtime/observations/cpu_history.rs", "process_cpu_time_percent", "Delta"),
    ]:
        probe(file, fn, f"{HOOK}::count({HOOK}::{kind});")
    identity = src / "platform/windows/executable_identity.rs"
    replace(identity, r"^    compare_paths\(left, right, try_unicode_case_match, \|path\| \{.*?^    \}\)",
            f"    {HOOK}::comparison(compare_paths(left, right, try_unicode_case_match, {HOOK}::resolve))")
    probe(identity, "try_unicode_case_match", f"{HOOK}::count({HOOK}::Ordinal);")
    rust = (HERE / "resource_attribution.rs").read_text(encoding="utf-8")
    before = source[:source.index("#[test]")]
    before = before.replace('verified_path: |_| panic!("unexpected path query"),',
                            'verified_path: verified_process_executable_path,')
    if "verified_path: verified_process_executable_path" not in before:
        raise ValueError("Expected a verified path provider in the timing fixture")
    before = before.replace("let (sampled_at, tick, load)",
                            "let _span = phase(Sampling);\n    let (sampled_at, tick, load)")
    before = before.replace("let creation_time = row.creation_time?",
                            "count(Sample);\n            let creation_time = row.creation_time?")
    if before.count("count(Sample)") != 1 or before.count("phase(Sampling)") != 1:
        raise ValueError("Expected a single synthetic sample batch")
    return before + rust


def workloads(_dest, source):
    # Keep the original #103 timing fixture reproducible. Only the opt-in
    # fixture gets alternate inputs and preflight checks before the same loop.
    start = "    let epoch = Instant::now();"
    end = "    out.flush().unwrap();"
    reader = 'verified_path: |_| panic!("unexpected path query"),'
    for marker in (start, end, reader):
        require(source.count(marker) == 1, f"Expected one fixture marker {marker}")
    prepare = """    use crate::foreground::process_list::VERIFIED_PROCESS_PATH_LOOKUP;
    let saved = VERIFIED_PROCESS_PATH_LOOKUP.get();
    let workload = std::env::var("STUDY_WORKLOAD").unwrap();
    let mut rows = rows;
    let expected = if workload == "cached" {
        expected
    } else {
        prepare_workload(&workload, &mut rows, &mut settings, &mut manager, &guard, &mut checks)
    };
    checks.flush().unwrap();
"""
    source = source.replace(reader, "verified_path: crate::foreground::process_list::verified_process_executable_path,")
    source = source.replace(start, prepare + start).replace(end, "    VERIFIED_PROCESS_PATH_LOOKUP.set(saved);\n" + end)
    return source + "\n" + (HERE / "workloads.rs").read_text(encoding="utf-8")


def build(dest, args):
    hook = None if args.timing or args.heap else instrument
    if args.workloads:
        require(hook is None, "Select --timing or --heap for identity workloads")
        hook = workloads
    replay.build(dest, args.revision, args.heap, STUDY, instrument=hook)
    record = dest / "build.json"
    meta = json.loads(record.read_text())
    meta["attribution"] = hook is instrument
    meta["workloads"] = args.workloads
    meta["instrumentation"] = replay.digest(Path(__file__))
    meta["tree"] = replay.checked("git", "rev-parse", f"{meta['sha']}^{{tree}}")
    record.write_text(json.dumps(meta, indent=2))


def profile(dest, args):
    if args.pairs < 1 or args.passes < 0:
        raise ValueError("Use positive pairs and non-negative passes")
    control = dest / "probe.exe"
    control.touch(exist_ok=False)
    builds = [json.loads((WORK / label / "build.json").read_text()) for label in args.builds]
    for b in builds:
        if not b["attribution"] or replay.digest(Path(b["binary"])) != b["sha256"]:
            raise ValueError("Need an unchanged attribution executable")
    for key in ["fixture", "profile", "script", "compiler", "os", "processor", "logical", "instrumentation"]:
        if any(b[key] != builds[0][key] for b in builds):
            raise ValueError(f"Mismatched {key}")
    plan, power = replay.checked("powercfg", "/getactivescheme"), replay.power_source()
    (dest / "run.json").write_text(json.dumps(dict(versions=builds, args=vars(args),
        plan=plan, power=power), indent=2))
    for pair in range(args.pairs):
        for n in (replay.CASES if pair % 4 < 2 else reversed(replay.CASES)):
            for i in (range(len(builds)) if pair % 2 == 0 else reversed(range(len(builds)))):
                b = builds[i]
                run = dest / f"{pair:03}-{n}-{i}"
                run.mkdir()
                env = dict(os.environ, STUDY_COUNT=str(n), STUDY_FILE=str(control),
                           STUDY_PASSES=str(args.passes), STUDY_REVERSE=str(int(pair % 4 >= 2)))
                with (run / "output.log").open("wb") as output:
                    subprocess.run([b["binary"], "--exact", b["test"], "--test-threads=1"],
                                   cwd=run, env=env, stdout=output, stderr=subprocess.STDOUT, check=True)
                if b"1 passed; 0 failed" not in (run / "output.log").read_bytes():
                    raise ValueError(f"No result for {run}")
        if replay.power_source() != power or replay.checked("powercfg", "/getactivescheme") != plan:
            raise ValueError("Power source or plan changed")
        print("Completed attribution round", pair + 1, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    b = commands.add_parser("build")
    b.add_argument("label", type=replay.label)
    b.add_argument("revision")
    modes = b.add_mutually_exclusive_group()
    modes.add_argument("--timing", action="store_true")
    modes.add_argument("--heap", action="store_true")
    b.add_argument("--workloads", action="store_true")
    t = commands.add_parser("run")
    t.add_argument("label", type=replay.label)
    t.add_argument("builds", type=replay.label, nargs=2)
    t.add_argument("--workload", choices=["cached", "fallback", "mixed", "unavailable"], default="cached")
    t.add_argument("--pairs", type=int, default=24)
    t.add_argument("--warm", type=int, default=40)
    t.add_argument("--passes", type=int, default=1200)
    r = commands.add_parser("profile")
    r.add_argument("label", type=replay.label)
    r.add_argument("builds", nargs="+", type=replay.label)
    r.add_argument("--pairs", type=int, default=4)
    r.add_argument("--passes", type=int, default=4)
    args = parser.parse_args()
    dest = WORK / args.label
    dest.mkdir(parents=True)
    if args.command == "build":
        build(dest, args)
    elif args.command == "run":
        builds = [json.loads((WORK / v / "build.json").read_text()) for v in args.builds]
        require(not any(b["attribution"] for b in builds), "Use timing or allocation builds for paired comparisons")
        os.environ["STUDY_WORKLOAD"] = args.workload
        if args.workload == "cached":
            replay.run(dest, args)
        else:
            require(all(b.get("workloads") for b in builds), "Rebuild both with --workloads")
            with tempfile.TemporaryDirectory(dir=WORK) as root:
                control = Path(root) / "probe.exe"
                control.touch(exist_ok=False)
                os.environ["STUDY_FILE"] = str(control)
                replay.run(dest, args)
    else:
        profile(dest, args)
