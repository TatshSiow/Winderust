"""Build trusted local Git revisions in disposable exports. No native claim is submitted."""
import argparse
from collections import defaultdict
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import statistics
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
TARGET = ROOT / "target"
TEST = "runtime::automation::tests::catalog::catalog_cost"
CHECK = "runtime::automation::tests::catalog::catalog_requests"
ORIGINAL = "070f534031b329ceec1c1e00f72d4f590b7866c3"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def checked(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def replace(path, pattern, subst):
    text = path.read_text(encoding="utf-8")
    result, n = re.subn(pattern, subst, text, flags=re.M | re.S)
    if n != 1:
        raise ValueError(f"Expected exactly one entry in {path}, found {n}")
    path.write_text(result, encoding="utf-8")


def original_bindings(dest):
    # Only the original release export predates both the workspace and the read seams.
    with (dest / "Cargo.toml").open("a", encoding="utf-8") as f:
        f.write("\n[workspace]\n")
    with (dest / "src/main.rs").open("a", encoding="utf-8") as f:
        f.write("\nmod process_values { pub(crate) use crate::foreground::ProcessInfo; }\n")
    replace(dest / "src/foreground/process_list.rs", r"^    fn from_entry\(",
            "    pub(crate) fn from_entry(")
    path = dest / "src/runtime/observations.rs"

    def expose(match):
        fields = re.sub(r"^    (\w+: fn\()", r"    pub(crate) \1", match.group(1), flags=re.M)
        return "pub(crate) struct ObservationSources {" + fields + "}"

    replace(path, r"^struct ObservationSources \{(.*?)^\}", expose)
    replace(path, r"^    fn with_sources\(", "    pub(crate) fn with_sources(")


def launch_order(pairs, i):
    # Six successive three-build rounds cover each permutation once.
    if len(pairs) == 3:
        offset = i // 2 % 3
        pairs = pairs[offset:] + pairs[:offset]
    return pairs[::-1] if i % 2 else pairs


def limiter_bindings(path, check):
    """Keep synchronous reconciliation. Never start a duty worker or touch a target."""
    replace(path, r"^    struct CoveragePlatform;$", "    pub(super) struct CoveragePlatform;")
    replace(path, r"^(pub\(crate\) struct CpuLimiterController \{\n    suspension: Arc<Mutex<SuspensionController)>>,",
            r"\1<tests::CoveragePlatform>>>,")
    replace(path, r"^    pub\(crate\) fn new\(suspension: Arc<Mutex<SuspensionController>>\).*?^    \}",
            """    pub(crate) fn new(_: Arc<Mutex<SuspensionController>>) -> Result<Self, String> {
        Ok(Self {
            suspension: Arc::new(Mutex::new(SuspensionController::new(tests::CoveragePlatform))),
            state: Arc::new(Mutex::new(WorkerState::default())),
            command_event: CommandEvent::new()?,
            worker: None,
        })
    }""")
    # Keep the existing controller test literal type-correct in the disposable test binary.
    replace(path, r"^            suspension: Arc::new\(Mutex::new\(SuspensionController::default\(\)\)\),$",
            "            suspension: Arc::new(Mutex::new(SuspensionController::new(CoveragePlatform))),")
    replace(path, r"^                Err\(error\) if should_use_thread_fallback\(&error\) => \{.*?^                \}",
            '                Err(error) if should_use_thread_fallback(&error) => panic!("unexpected thread fallback"),')
    replace(path, r"^(    pub\(crate\) fn replace_targets_with_inventory\([^{]+?-> Result<Vec<ProcessTargetKey>, String> \{)",
            r"""\1
        use crate::runtime::automation::tests::catalog;
        std::hint::black_box(&targets);
        if !catalog::RECONCILE.get() {
            if targets.is_empty() { return Ok(Vec::new()); }
            assert!(targets.iter().all(|t| t.allowed_cpu_time_percent == 50));
            return Err("benchmark stop".into());
        }""")
    if check:
        # The outer limiter maps a missing suspension claim to Ok(true). Inspect the
        # inner result and independently verify the shared owner's retained generations.
        with path.with_name("suspension.rs").open("a", encoding="utf-8") as file:
            file.write("""
#[cfg(test)]
impl<P: SuspensionPlatform> SuspensionController<P> {
    pub(super) fn assert_catalog_jobs(&self, requested: &std::collections::BTreeSet<ProcessTargetKey>) {
        assert!(self.managed.keys().eq(requested.iter()));
        for (key, job) in &self.managed {
            assert!(job.identity.matches_target_key(key));
            assert_eq!(job.cpu_limiter_phase, Some(false));
            assert_eq!(job.app_suspension_phase, None);
            assert!(matches!(job.state, SuspensionState::Thawed));
            assert!(!job.recovery_armed && job.retry.is_none());
        }
    }
}
""")
        replace(path, r"^(            \.release_cpu_limiter_target\(&target.target.suspension_target, force\)\n)"
                      r"            \.map\(\|_\| true\)$",
                r'\1            .map(|released| { assert!(released, "missing simulated job"); released })')
        replace(path, r"^(        if let Err\(error\) = self.command_event.signal\(\) \{)$",
                r"""        if !std::thread::panicking() {
            self.suspension.lock().unwrap().assert_catalog_jobs(&BTreeSet::new());
        }
\1""")
        replace(path, r"^        std::hint::black_box\(&targets\);$",
                "        catalog::record_limiter(&targets);")
        replace(path, r"^(                let result = release_worker_target\(target, &mut suspension, true\);)$",
                r'\1\n                if result == Ok(true) { catalog::transition(&target.target, "ReleaseJob"); }')
        replace(path, r"^(                if can_retain_target\(current, &target\) \{)$",
                r'\1\n                    catalog::transition(&target, "RetainJob");')
        replace(path, r"^                Ok\(\(\)\) => CpuLimiterBackend::Job,$",
                '                Ok(()) => { catalog::transition(&target, "AssignJob"); CpuLimiterBackend::Job },')
        replace(path, r"^        drop\(suspension\);$",
                """        assert!(state.targets.keys().eq(requested_keys.iter()));
        assert!(state.targets.values().all(|t| t.backend.is_job() && !t.retiring && !t.applied_frozen));
        suspension.assert_catalog_jobs(&requested_keys);
        drop(suspension);""")


def build(parent, rev, instrument, debug, profile, check):
    sha = checked("git", "rev-parse", "--verify", "--end-of-options", rev + "^{commit}")
    dest = parent / sha[:12]
    dest.mkdir()
    archive = dest / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, sha], cwd=ROOT, check=True)
    subprocess.run(["tar", "-xf", archive, "-C", dest], check=True)
    if sha == ORIGINAL:
        original_bindings(dest)
    runtime = dest / "src/runtime/automation"
    replace(runtime.with_suffix(".rs"), r"^mod tests;$", "pub(crate) mod tests;")
    with (runtime / "tests.rs").open("a", encoding="utf-8") as f:
        f.write("\npub(crate) mod catalog;\n")
    source = (HERE / "catalog.rs").read_text(encoding="utf-8")
    source += "\n" + ((HERE / "catalog_heap.rs").read_text(encoding="utf-8") if instrument else
                       'fn before() {}\nfn after() -> (&\'static str, &\'static str, &\'static str) { ("","","") }\n')
    # Only this export enables dispatch counters. Production bindings stay unchanged.
    replace(dest / "Cargo.toml", r'^    "Win32_System_Performance",$',
            '    "Win32_System_Performance",\n    "Win32_System_Performance_HardwareCounterProfiling",')
    source += "\n" + (HERE / "catalog_telemetry.rs").read_text(encoding="utf-8")
    if profile:
        from catalog_profile import instrument as attribute
        source = attribute(dest, source) + "\nconst PROFILE_SELECTION: bool = true;\n"
    else:
        source += """
const PROFILE_SELECTION: bool = false;
fn profile_reset() {}
fn profile_write(_: &mut impl std::io::Write, _: &str, _: usize, _: usize, _: usize) {}
"""
    if check:
        source += "\n" + (HERE / "catalog_check.rs").read_text(encoding="utf-8")
    # Keep the common workload hash. The old provider has no session or path callbacks.
    bound = source
    if sha == ORIGINAL:
        for field in ("process_session_id", "priority_path_match"):
            bound, count = re.subn(rf"^        {field}: .*\n", "", bound, flags=re.M)
            if count != 1:
                raise ValueError(f"Unexpected original provider field: {field}")
    (runtime / "tests/catalog.rs").write_text(bound, encoding="utf-8")
    # Both entry points must match before compiling or running anything.
    control = dest / "src/control"
    replace(control / "thread_priority.rs",
            r"^(    pub\(crate\) fn apply_policy_claim\([^{]+?-> Result<ThreadPriorityApplyOutcome, ProcessControlError> \{).*?^    \}",
            r"""\1
        // Retain every field and temporary path even when the optimizer sees the test controller.
        std::hint::black_box(&claim);
        crate::runtime::automation::tests::catalog::CALLS.with(|n| n.set(n.get()+1));
        Ok(ThreadPriorityApplyOutcome { unchanged_threads: 1, ..Default::default() })
    }""")
    limiter_bindings(control / "cpu_limiter.rs", check)
    if check:
        # Keep recording and its allocation costs entirely out of measured exports.
        replace(control / "thread_priority.rs", r"^        std::hint::black_box\(&claim\);$",
                "        crate::runtime::automation::tests::catalog::record_thread(&claim, allow_cross_session_process_control);")
    # Distinct binary names avoid accidental reuse across identical Cargo package metadata.
    name = f"catalog_{sha[:12]}_{parent.name}"
    with (dest / "Cargo.toml").open("a", encoding="utf-8") as f:
        f.write(f'\n[[bin]]\nname="{name}"\npath="src/main.rs"\n')
    out = TARGET if debug else TARGET / "catalog-build"
    cmd = ["cargo", "test", "--locked", "--offline", "--bin", name,
           "--target-dir", out / sha[:12],
           "--no-run", "--message-format=json"]
    if not debug:
        cmd.append("--release")
    artifacts = []
    with subprocess.Popen(cmd, cwd=dest, stdout=subprocess.PIPE, encoding="utf-8") as proc:
        for line in proc.stdout:
            msg = json.loads(line)
            if msg["reason"] == "compiler-message" and msg["message"]["level"] == "error":
                print(msg["message"]["rendered"])
            if msg["reason"] == "compiler-artifact" and msg.get("executable") and msg["target"]["name"] == name:
                artifacts.append(Path(msg["executable"]))
        if proc.wait() or len(artifacts) != 1:
            raise RuntimeError(f"Build failed for {sha}")
    exe = artifacts[0]
    metadata = {
        "sha": sha,
        "modes": MODES,
        "check": check,
        "heap": instrument,
        "selection": profile,
        "attribution": digest(HERE / "catalog_profile.py") if profile else None,
        "debug": debug,
        "fixture": hashlib.sha256(source.encode("utf-8")).hexdigest(),
        "bound_fixture": hashlib.sha256(bound.encode("utf-8")).hexdigest(),
        "runner": digest(Path(__file__)),
        "binary": str(exe),
        "sha256": digest(exe),
        "profile": {k: v for k, v in os.environ.items()
                    if k.startswith(("CARGO_PROFILE_", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"))},
        "compiler": checked("rustc", "-vV"),
        "os": platform.platform(),
        "cpu": platform.processor(),
        "logical": os.cpu_count(),
        "plan": checked("powercfg", "/getactivescheme"),
    }
    (dest / "build.json").write_text(json.dumps(metadata, indent=2))
    print(dest, flush=True)
    return dest


DEFAULT_MODES = ("thread", "focus", "limiter")
MODES = (*DEFAULT_MODES, "limiter-success")
CASES = [(mode, n, k) for n in (100, 500, 1000) for mode in MODES
         for k in ((1, 16) if mode.startswith("limiter") else (0, 16))]


def ordered_cases(args, index):
    cases = [(m, n, k) for m, n, k in CASES
             if m in (args.mode or DEFAULT_MODES) and (not args.size or n in args.size)
             and (args.rules is None or k == args.rules)]
    if not cases:
        raise ValueError("No cases match the selected mode, size and rule count")
    if args.order == "descending":
        cases.sort(key=lambda c: -c[1])
    elif args.order == "shuffle":
        random.Random(args.seed + index).shuffle(cases)
    elif args.order == "reverse" or (args.order == "alternate" and index % 2):
        cases.reverse()
    return [f"{m},{n},{k}" for m, n, k in cases]


def key(row):
    return f"{row['mode']},{row['processes']},{row['rules']}", int(row["pass"])


def expected_requests(mode, count, step):
    # The controllers receive ascending PIDs, the reverse of input order.
    if step == "shutdown":
        if mode == "limiter-success":
            for i in reversed(range(count)):
                yield i, 1000 + i + (i == count - 1), "ReleaseJob", "50"
        return
    replacement = count - 1 if mode == "limiter-success" and step == 2 else None
    for i in reversed(range(2 if mode == "focus" and step else count)):
        if mode.startswith("limiter"):
            yield i, 1000 + i + (i == replacement), "CpuLimiter", "50"
        else:
            yield i, 1000 + i, "ThreadPriority", "Normal" if i == step % 2 else "Lowest"
    if mode == "limiter-success":
        if replacement is not None:
            yield replacement, 1000 + replacement, "ReleaseJob", "50"
        for i in reversed(range(count)):
            operation = "AssignJob" if step == 0 or i == replacement else "RetainJob"
            yield i, 1000 + i + (i == replacement), operation, "50"


def verify_requests(folder, cases):
    """Derive exact requests from the fixture inputs, independently of runtime selection."""
    with (folder / "requests.csv").open(encoding="utf-8", newline="") as stream:
        rows = csv.reader(stream)
        if next(rows, None) != ["mode", "processes", "rules", "pass", "pid", "creation_time",
                                "operation", "value", "name", "path", "service_account",
                                "guard_disabled", "allow_cross_session"]:
            raise ValueError("Invalid request header")
        for case in cases:
            mode, size, rules = case.split(",")
            for step in (0, 1, 2, "shutdown"):
                for i, creation, operation, value in expected_requests(mode, int(size), step):
                    name = f"probe{i:04}.exe"
                    service = "Some(false)" if mode.startswith("limiter") else ""
                    expected = [mode, size, rules, str(step), str(0xFFFFFFFF - 4 * i),
                                str(creation), operation, value, name,
                                rf"C:\Catalog\Applications\組件\{name}", service, "false", "true"]
                    actual = next(rows, None)
                    if actual != expected:
                        raise ValueError(f"Expected request {expected}, got {actual}")
        if next(rows, None) is not None:
            raise ValueError("Unexpected extra request")


def verify_round(folder, cases, args, selection):
    with (folder / "passes.csv").open() as f:
        rows = list(csv.DictReader(f))
    expected = [(case, i) for case in cases for i in range(args.passes)]
    if [key(row) for row in rows] != expected:
        raise ValueError("Incomplete, unordered or repeated catalog replay")
    if args.telemetry:
        boundaries = [*range(0, args.passes, args.window), args.passes]
        with (folder / "boundaries.csv").open() as f:
            actual = [key(dict(row, **{"pass": row["completed"]})) for row in csv.DictReader(f)]
        if actual != [(case, i) for case in cases for i in boundaries]:
            raise ValueError("Incomplete telemetry")
    if selection:
        totals = defaultdict(lambda: [0, 0])
        seen = set()
        with (folder / "stages.csv").open() as f:
            for row in csv.DictReader(f):
                stage = (key(row), row["stage"])
                if stage in seen:
                    raise ValueError("Repeated stage")
                seen.add(stage)
                counts = totals[key(row)]
                counts[0] += int(row["allocations"])
                counts[1] += int(row["requested_bytes"])
        if set(totals) != set(expected) or any(
                totals[key(r)] != [int(r["allocations"]), int(r["requested_bytes"])] for r in rows):
            raise ValueError("Unbalanced allocation attribution")


def run(dirs, args):
    metadata = [json.loads((d / "build.json").read_text()) for d in dirs]
    if any(b.get("check", False) != args.check for b in metadata):
        raise ValueError("Untimed check builds cannot produce measurements")
    if any(set(args.mode or DEFAULT_MODES) - set(b.get("modes", DEFAULT_MODES)) for b in metadata):
        raise ValueError("Rebuild with support for the requested modes")
    for field in ["profile", "runner", "debug", "heap", "selection", "attribution",
                  "compiler", "os", "cpu", "logical", "plan", "fixture"]:
        if any(b[field] != metadata[0][field] for b in metadata):
            raise ValueError(f"Incompatible {field}")
    if args.heap and not metadata[0]["heap"] or args.profile_selection and not metadata[0]["selection"]:
        raise ValueError("Requested instrumentation is missing from the supplied build")
    orders = [ordered_cases(args, i) for i in range(1 if args.check else args.rounds)]
    batch = TARGET / "catalog-results" / str(time.time_ns())
    pairs = []
    for d, b in zip(dirs, metadata):
        if d.parent.parent != TARGET / "catalog" or d.name != b["sha"][:12]:
            raise ValueError("Use original build directories")
        exe = Path(b["binary"])
        expected = TARGET if b["debug"] else TARGET / "catalog-build"
        if not exe.resolve().is_relative_to(expected) or not exe.name.startswith(f"catalog_{d.name}_{d.parent.name}-"):
            raise ValueError("Unexpected executable")
        dest = batch / d.name
        dest.mkdir(parents=True)
        (dest / "build.json").write_text(json.dumps(b, indent=2))
        pairs.append((exe, b, dest))

    for i, cases in enumerate(orders):
        for exe, b, dest in launch_order(pairs, i):
            if checked("powercfg", "/getactivescheme") != b["plan"] or digest(exe) != b["sha256"]:
                raise RuntimeError("Power plan or binary changed")
            if args.check:
                subprocess.run([exe, "--exact", CHECK, "--test-threads=1"], cwd=dest, check=True,
                               env=dict(os.environ, CATALOG_CASES=";".join(cases)), timeout=300)
                verify_requests(dest, cases)
                continue
            folder = dest / f"round-{i:03}"
            folder.mkdir()
            params = {"passes": args.passes, "warmups": args.warmups, "window": args.window,
                      "pause_ms": args.pause_ms, "telemetry": int(args.telemetry),
                      "cases": ";".join(cases)}
            env = {f"CATALOG_{k.upper()}": str(v) for k, v in params.items()}
            subprocess.run([exe, "--exact", TEST, "--test-threads=1"], cwd=folder, check=True,
                           env=dict(os.environ, **env), timeout=300 + len(cases) * (
                               args.passes // args.window * args.pause_ms / 1000 + args.passes / 50))
            if checked("powercfg", "/getactivescheme") != b["plan"]:
                raise RuntimeError("Power plan changed")
            verify_round(folder, cases, args, b["selection"])
    for _, _, dest in pairs:
        if args.check:
            (dest / "check.json").write_text(json.dumps(dict(cases=orders[0], passes=3,
                                                             requests=digest(dest / "requests.csv")), indent=2))
        else:
            builds = [b["sha"] for b in metadata]
            (dest / "run.json").write_text(json.dumps(dict(vars(args), orders=orders,
                                                           launches=[launch_order(builds, i) for i in range(len(orders))],
                                                           invoked_runner=digest(Path(__file__))), indent=2))
        print(dest, flush=True)


def summarize(dirs, width):
    """Report verified runs by round with optional non-overlapping pass windows."""
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["commit", "mode", "processes", "rules", "round", "field", "n",
                     "median", "p95", "p99", "min", "max", "mean", "first_pass", "sum"])
    for d in dirs:
        b = json.loads((d / "build.json").read_text())
        manifest = json.loads((d / "run.json").read_text())
        fields = (("allocations", "requested_bytes", "peak_live_bytes")
                  if b["heap"] else ("cycles", "ns", "cpu_100ns"))
        for index, cases in enumerate(manifest["orders"]):
            folder = d / f"round-{index:03}"
            group = defaultdict(list)
            with (folder / "passes.csv").open() as stream:
                rows = list(csv.DictReader(stream))
            if [key(r) for r in rows] != [(c, p) for c in cases for p in range(manifest["passes"])]:
                raise ValueError(f"Incomplete matrix in {folder}")
            for row in rows:
                i = int(row["pass"])
                start = i - i % width if width else 0
                for field in fields:
                    group[row["mode"], row["processes"], row["rules"], start, field].append(int(row[field]))
            for (mode, n, k, first, field), values in group.items():
                values.sort()
                size = len(values)
                tails = [values[math.ceil(q * size / 100) - 1] if size >= 100 else ""
                         for q in (95, 99)]
                writer.writerow([b["sha"], mode, n, k, folder.name, field, size,
                                 statistics.median(values), *tails, values[0], values[-1],
                                 statistics.mean(values), first, sum(values)])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("revisions", nargs="+")
    action = p.add_mutually_exclusive_group()
    action.add_argument("--summary", action="store_true", help="Summarize completed result directories")
    action.add_argument("--build-only", action="store_true")
    action.add_argument("--built", action="store_true", help="Use original build directories")
    action.add_argument("--check", action="store_true", help="Verify exact controller requests without timing")
    p.add_argument("--heap", action="store_true")
    p.add_argument("--profile-selection", action="store_true", help="Attribute Thread Priority heap requests")
    p.add_argument("--debug", action="store_true")
    p.add_argument("--passes", type=int, default=100)
    p.add_argument("--rounds", type=int, default=4)
    p.add_argument("--warmups", type=int, default=10)
    p.add_argument("--mode", choices=MODES, action="append",
                   help="limiter stops at dispatch with a controlled error. Opt in to limiter-success "
                        "for synchronous reconciliation with simulated jobs and no duty worker.")
    p.add_argument("--size", type=int, choices=[100, 500, 1000], action="append")
    p.add_argument("--rules", type=int, choices=[0, 1, 16])
    p.add_argument("--order", choices=["original", "descending", "reverse", "alternate", "shuffle"],
                   default="original")
    p.add_argument("--seed", type=int, default=0)
    p.add_argument("--telemetry", action="store_true")
    p.add_argument("--window", type=int, help="Boundary or summary interval in passes")
    p.add_argument("--pause-ms", type=int, default=0, help="Idle gap between windows")
    a = p.parse_args()
    if a.window is not None and a.window < 1:
        p.error("Use a positive window")
    if a.summary:
        summarize([Path(r) for r in a.revisions], a.window)
        return
    if not 1 <= a.passes <= 10000 or not 1 <= a.rounds <= 100:
        p.error("Use 1..10000 passes and 1..100 rounds")
    if not 0 <= a.warmups <= 1000 or not 0 <= a.pause_ms <= 10000:
        p.error("Use 0..1000 warmups and 0..10000 ms gaps")
    if a.profile_selection and not a.heap:
        p.error("--profile-selection requires --heap")
    if a.check and (a.heap or a.telemetry or a.pause_ms or a.window is not None):
        p.error("--check is separate from heap instrumentation, telemetry and timing windows")
    a.window = a.window or 100
    ordered_cases(a, 0)
    if a.built:
        dirs = [Path(r).resolve() for r in a.revisions]
    else:
        parent = TARGET / "catalog" / str(time.time_ns())
        parent.mkdir(parents=True)
        dirs = [build(parent, r, a.heap, a.debug, a.profile_selection, a.check) for r in a.revisions]
    if not a.build_only:
        run(dirs, a)


if __name__ == "__main__":
    main()
