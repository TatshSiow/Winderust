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
import re
import statistics
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
TARGET = ROOT / "target"
TEST = "runtime::automation::tests::catalog::catalog_cost"


def checked(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def replace(path, pattern, subst):
    text = path.read_text(encoding="utf-8")
    result, n = re.subn(pattern, subst, text, flags=re.M | re.S)
    if n != 1:
        raise ValueError(f"Expected exactly one entry in {path}, found {n}")
    path.write_text(result, encoding="utf-8")


def build(parent, rev, instrument, debug):
    sha = checked("git", "rev-parse", "--verify", "--end-of-options", rev + "^{commit}")
    dest = parent / sha[:12]
    dest.mkdir()
    archive = dest / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, sha], cwd=ROOT, check=True)
    subprocess.run(["tar", "-xf", archive, "-C", dest], check=True)
    runtime = dest / "src/runtime/automation"
    replace(runtime.with_suffix(".rs"), r"^mod tests;$", "pub(crate) mod tests;")
    with (runtime / "tests.rs").open("a", encoding="utf-8") as f:
        f.write("\npub(crate) mod catalog;\n")
    source = (HERE / "catalog.rs").read_text(encoding="utf-8")
    source += "\n" + ((HERE / "catalog_heap.rs").read_text(encoding="utf-8") if instrument else
                       'fn before() {}\nfn after() -> (&\'static str, &\'static str, &\'static str) { ("","","") }\n')
    (runtime / "tests/catalog.rs").write_text(source, encoding="utf-8")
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
    replace(control / "cpu_limiter.rs",
            r"^(    pub\(crate\) fn replace_targets_with_inventory\([^{]+?-> Result<Vec<ProcessTargetKey>, String> \{).*?^    \}",
            r"""\1
        std::hint::black_box(&targets);
        if targets.is_empty() { return Ok(Vec::new()); }
        assert!(targets.iter().all(|t| t.allowed_cpu_time_percent == 50));
        Err("benchmark stop".into())
    }""")
    # Distinct binary names avoid accidental reuse across identical Cargo package metadata.
    name = f"catalog_{sha[:12]}_{parent.name}"
    with (dest / "Cargo.toml").open("a", encoding="utf-8") as f:
        f.write(f'\n[[bin]]\nname="{name}"\npath="src/main.rs"\n')
    cmd = ["cargo", "test", "--locked", "--offline", "--bin", name,
           "--target-dir", TARGET if debug else TARGET / "catalog-build",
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
        "heap": instrument,
        "debug": debug,
        "fixture": hashlib.sha256(source.encode("utf-8")).hexdigest(),
        "runner": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "binary": str(exe),
        "sha256": hashlib.sha256(exe.read_bytes()).hexdigest(),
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


def run(dirs, passes, rounds):
    metadata = [json.loads((d / "build.json").read_text()) for d in dirs]
    for key in ["profile", "runner", "debug", "heap", "compiler", "os", "cpu", "logical", "plan"]:
        if any(b[key] != metadata[0][key] for b in metadata[1:]):
            raise ValueError(f"Incompatible {key}")
    if len({b["fixture"] for b in metadata}) != 1:
        raise ValueError("Different catalog fixtures")
    pairs = list(zip(dirs, metadata))
    if any(d.parent.parent != TARGET / "catalog" or d.name != b["sha"][:12] for d, b in pairs):
        raise ValueError("Use the original build directories printed by this runner")
    for i in range(rounds):
        for d, b in (reversed(pairs) if i % 2 else pairs):
            exe = Path(b["binary"])
            expected = TARGET if b["debug"] else TARGET / "catalog-build"
            if not exe.resolve().is_relative_to(expected) or not exe.name.startswith(f"catalog_{d.name}_{d.parent.name}-"):
                raise ValueError("Unexpected executable")
            result = d / f"round-{i}.csv"
            if result.exists() or checked("powercfg", "/getactivescheme") != b["plan"]:
                raise RuntimeError("Output exists or power plan changed")
            if hashlib.sha256(exe.read_bytes()).hexdigest() != b["sha256"]:
                raise RuntimeError("Binary changed")
            data = d / "passes.csv"
            if data.exists():
                raise RuntimeError(f"Unverified data in {d}")
            subprocess.run([exe, "--exact", TEST, "--test-threads=1"], cwd=d, check=True,
                           env=dict(os.environ, CATALOG_PASSES=str(passes)), timeout=300)
            if checked("powercfg", "/getactivescheme") != b["plan"]:
                raise RuntimeError("Power plan changed")
            with data.open() as f:
                rows = list(csv.DictReader(f))
            expected_cases = {(mode, n, k, i) for mode in ("thread", "focus", "limiter")
                              for n in (100, 500, 1000)
                              for k in ((1, 16) if mode == "limiter" else (0, 16))
                              for i in range(passes)}
            actual = {(r["mode"], int(r["processes"]), int(r["rules"]), int(r["pass"])) for r in rows}
            if actual != expected_cases or len(actual) != len(rows):
                raise RuntimeError("Incomplete or repeated catalog replay")
            data.rename(result)
            print(result, flush=True)


def summarize(dirs):
    """Report within-round distributions and preserve the individual rounds for pairing."""
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["commit", "mode", "processes", "rules", "round", "field", "n",
                     "median", "p95", "p99", "min", "max", "mean"])
    for d in dirs:
        b = json.loads((d / "build.json").read_text())
        rounds = sorted(d.glob("round-*.csv"))
        if not rounds:
            raise ValueError(f"No runs at {d}")
        fields = (("allocations", "requested_bytes", "peak_live_bytes")
                  if b["heap"] else ("cycles", "ns", "cpu_100ns"))
        for path in rounds:
            group = defaultdict(list)
            with path.open() as stream:
                for row in csv.DictReader(stream):
                    for key in fields:
                        group[row["mode"], row["processes"], row["rules"], key].append(int(row[key]))
            if len(group) != 18 * len(fields):
                raise ValueError(f"Incomplete matrix in {path}")
            for (mode, n, k, key), values in group.items():
                values.sort()
                size = len(values)
                tails = [values[math.ceil(q * size / 100) - 1] if size >= 100 else ""
                         for q in (95, 99)]
                writer.writerow([b["sha"], mode, n, k, path.stem, key, size, statistics.median(values),
                                 *tails, values[0], values[-1], statistics.mean(values)])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("revisions", nargs="+")
    p.add_argument("--summary", action="store_true", help="Output CSV by round for completed directories")
    p.add_argument("--heap", action="store_true")
    p.add_argument("--debug", action="store_true")
    p.add_argument("--build-only", action="store_true")
    p.add_argument("--built", action="store_true", help="Use paths of completed build directories")
    p.add_argument("--passes", type=int, default=100)
    p.add_argument("--rounds", type=int, default=4)
    a = p.parse_args()
    if not 1 <= a.passes <= 1000 or not 1 <= a.rounds <= 100:
        p.error("Use 1..1000 passes and 1..100 rounds")
    if a.summary:
        summarize([Path(r) for r in a.revisions])
        return
    if a.built:
        dirs = [Path(r).resolve() for r in a.revisions]
    else:
        parent = TARGET / "catalog" / str(time.time_ns())
        parent.mkdir(parents=True)
        dirs = [build(parent, r, a.heap, a.debug) for r in a.revisions]
    if not a.build_only:
        run(dirs, a.passes, a.rounds)


if __name__ == "__main__":
    main()
