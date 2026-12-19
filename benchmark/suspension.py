"""Replay App Suspension, Sleep Prevention, Resource Thresholds, Instance Limits or Timer Resolution. Only trusted local Git revisions."""
import argparse
import ctypes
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
import time


HERE = Path(__file__).resolve().parent
ROOT = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
WORK = ROOT / "target/m6d/suspension-study"
CASES = [100, 500, 1000]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def checked(*cmd, cwd=ROOT):
    return subprocess.check_output(cmd, cwd=cwd, text=True).strip()


def power_source():
    # SYSTEM_POWER_STATUS starts with ACLineStatus. Only inspect a successful result.
    status = (ctypes.c_ubyte * 12)()
    if ctypes.windll.kernel32.GetSystemPowerStatus(ctypes.byref(status)):
        return {0: "battery", 1: "AC"}.get(status[0], "unknown")
    return "unknown"


def fixture(heap, study):
    source = (HERE / f"{study}.rs").read_text(encoding="utf-8")
    catalog = (ROOT / "benchmark/catalog.rs").read_text(encoding="utf-8")
    # Reuse the catalog's CPU/cycle counters and separate allocation instrumentation.
    for fn in ["cycles", "process_cpu_100ns"]:
        code, = re.findall(rf"^fn {fn}\(\) -> u64 \{{.*?^\}}", catalog, re.M | re.S)
        source += "\n" + code + "\n"
    if heap:
        source += (ROOT / "benchmark/catalog_heap.rs").read_text(encoding="utf-8")
    else:
        source += "fn before() {}\nfn after()->(&'static str,&'static str,&'static str){(\"\",\"\",\"\")}\n"
    return source


def inject_suspension(dest, source):
    # Locate the one manager even after its move from Policy into Runtime.
    module, = [p for p in (dest / "src").rglob("app_suspension.rs")
               if "struct AppSuspensionManager" in p.read_text(encoding="utf-8")]
    with module.open("a", encoding="utf-8") as f:
        f.write("\n#[cfg(test)]\nmod suspension_study;\n")
    (module.with_suffix("") / "suspension_study.rs").write_text(source, encoding="utf-8")
    # No job assignment, even if qualification regresses in a candidate.
    control = dest / "src/control/suspension.rs"
    blocked, count = re.subn(
        r"^(impl SuspensionPlatform for WindowsSuspensionPlatform \{.*?^    fn assign\([^{]+?\{).*?^    \}",
        r'\1 panic!("unexpected native job assignment") }',
        control.read_text(encoding="utf-8"), flags=re.M | re.S)
    if count != 1:
        raise ValueError("Could not block native assignment")
    control.write_text(blocked, encoding="utf-8")


def inject_timer_resolution(dest, source):
    src = dest / "src"
    with (src / "runtime/automation.rs").open("a", encoding="utf-8") as f:
        f.write("\n#[cfg(test)]\nmod timer_resolution_study;\n")
    (src / "runtime/automation/timer_resolution_study.rs").write_text(source, encoding="utf-8")
    # Fail closed even if a future controller bypasses its simulated bounds.
    adapter = src / "platform/windows/timer_resolution.rs"
    code, n = re.subn(r'^#\[link\(name = "winmm"\)\]\nunsafe extern "system" \{.*?^\}', """
unsafe fn time_get_dev_caps(_: *mut TimeCaps, _: u32) -> u32 { panic!("native query") }
unsafe fn time_begin_period(_: u32) -> u32 { panic!("native request") }
unsafe fn time_end_period(_: u32) -> u32 { panic!("native release") }""",
                      adapter.read_text(encoding="utf-8"), flags=re.M | re.S)
    if n != 1:
        raise ValueError("Cannot isolate WinMM timer operations")
    adapter.write_text(code, encoding="utf-8")


def inject_limits(dest, source):
    src = dest / "src"
    control = src / "control/instance_limits.rs"
    runtime = src / "runtime/automation/instance_limits.rs"
    policy = src / "features/watchdog/instance_limits.rs"
    # Replace the single catalog owner, including the admission checks. Any placement read fails.
    text, n = re.subn(r"^fn collect\([^{]+\{.*?^\}", r"""fn collect(
    _: &[&ExecutableSelector], _: &ProcessGuardSettings, catalog: native::Catalog,
) -> Vec<MembershipObservation> {
    assert!(matches!(catalog, native::Catalog::Counts));
    crate::runtime::automation::instance_limits_study::take_batch()
}""", control.read_text(encoding="utf-8"), flags=re.S | re.M)
    if n != 1:
        raise ValueError("Cannot isolate count acquisition")
    control.write_text(text, encoding="utf-8")
    migrated = "struct InstanceLimitsPolicy" in policy.read_text(encoding="utf-8")
    policy_type = "InstanceLimitsPolicy" if migrated else "InstanceLimitsManager"
    extra = ", &crate::runtime::observations::ExecutableObservations" if migrated else ""
    if migrated and "instance_limits_paths()" in runtime.read_text(encoding="utf-8"):
        extra = ", &super::instance_limits_paths()"
    owner = "super" if migrated else "crate::control::instance_limits"
    values = "crate::process_values" if migrated else "crate::control"
    source += f"""
use {owner}::collect_selectors;
use crate::features::watchdog::instance_limits::{policy_type} as StudyPolicy;
fn observe(policy: &mut StudyPolicy, counts: &[{values}::instance_limits::PathCounts], now: Instant)
 -> Vec<crate::features::watchdog::instance_limits::PathEvent> {{
    policy.observe_groups(counts, now, true{extra})
}}
"""
    with runtime.open("a", encoding="utf-8") as f:
        f.write("\n#[cfg(test)]\npub(crate) mod instance_limits_study;\n")
    runtime.with_suffix("").mkdir(exist_ok=True)
    (runtime.with_suffix("") / "instance_limits_study.rs").write_text(source, encoding="utf-8")
    with runtime.parent.with_suffix(".rs").open("a", encoding="utf-8") as f:
        f.write("\n#[cfg(test)]\npub(crate) use instance_limits::instance_limits_study;\n")


def inject_watchdog(dest, source, study):
    src = dest / "src"
    manager = "".join(part.title() for part in study.split("_")) + "Manager"
    module, = [p for p in src.rglob(f"{study}.rs")
               if f"struct {manager}" in p.read_text(encoding="utf-8")]
    with module.open("a", encoding="utf-8") as f:
        f.write(f"\n#[cfg(test)]\npub(crate) mod {study}_study;\n")
    module.with_suffix("").mkdir(exist_ok=True)
    (module.with_suffix("") / f"{study}_study.rs").write_text(source, encoding="utf-8")
    # The manager can stay private. Only re-export the injected test module.
    with module.parent.with_suffix(".rs").open("a", encoding="utf-8") as f:
        f.write(f"\n#[cfg(test)]\npub(crate) use self::{study}::{study}_study;\n")
    path = "::".join(module.parent.relative_to(src).parts)
    hook = f"crate::{path}::{study}_study"

    def replace(file, pattern, replacement, expected):
        text, count = re.subn(pattern, replacement, file.read_text(encoding="utf-8"), flags=re.M | re.S)
        if count != expected:
            raise ValueError(f"Could not isolate {file.name}: {count} matches for {pattern!r}")
        file.write_text(text, encoding="utf-8")

    catalog = src / "foreground/process_list.rs"
    # Fail closed if the synthetic catalog is bypassed.
    for file, n in [(catalog, 4), (src / "platform/windows/process.rs", 1)]:
        replace(file, r"unsafe \{ (?:OpenProcess|CreateToolhelp32Snapshot)\([^;\n]+\) \}",
                f"{hook}::unexpected_handle()", n)
    if study == "resource_thresholds":
        replace(catalog, r"^(pub fn sample_process_resources[^{]+\{).*?^\}",
                rf"\1 {hook}::samples(processes, sampling) }}", 1)
        replace(src / "backend/dashboard_metrics.rs", r"^(pub fn sample_memory_usage\([^{]+\{).*?^\}",
                rf"\1 {hook}::memory() }}", 1)
        replace(src / "cpu.rs", r"^(pub\(crate\) fn logical_processor_count\([^{]+\{).*?^\}",
                rf"\1 {hook}::processors() }}", 1)
        replace(module, r"^(    pub\(crate\) fn update\(.*?)(Instant::now\(\))",
                rf"\1{hook}::now()", 1)
    else:
        # Both the old direct session lookup and cycle provider use the same injected evidence.
        replace(catalog, r"^(pub fn process_session_id\([^{]+\{).*?^\}", rf"\1 {hook}::session() }}", 1)
        replace(src / "platform/windows/sleep_prevention.rs",
                r"^(    fn (?:create|set|clear)\([^;{]+\{).*?^    \}",
                r'\1 panic!("unexpected native power request") }', 3)


def build(dest, rev, heap, study, *, instrument=None):
    sha = checked("git", "rev-parse", "--verify", "--end-of-options", rev + "^{commit}")
    archive = dest / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, sha], cwd=ROOT, check=True)
    subprocess.run(["tar", "-xf", archive, "-C", dest], check=True)
    source = fixture(heap, study)
    if instrument is not None:
        source = instrument(dest, source)
    if study in ("sleep_prevention", "resource_thresholds"):
        inject_watchdog(dest, source, study)
    elif study == "timer_resolution":
        inject_timer_resolution(dest, source)
    elif study == "instance_limits":
        inject_limits(dest, source)
    else:
        inject_suspension(dest, source)
    name = f"{study}_{sha[:12]}_{dest.name}"
    with (dest / "Cargo.toml").open("a", encoding="utf-8") as f:
        f.write(f'\n[[bin]]\nname="{name}"\npath="src/main.rs"\n')
    cmd = ["cargo", "test", "--locked", "--offline", "--release", "--bin", name,
           "--target-dir", ROOT / "target/catalog-build", "--no-run", "--message-format=json"]
    artifacts = []
    with subprocess.Popen(cmd, cwd=dest, stdout=subprocess.PIPE, encoding="utf-8") as proc:
        for line in proc.stdout:
            msg = json.loads(line)
            if msg["reason"] == "compiler-message" and msg["message"]["level"] == "error":
                print(msg["message"]["rendered"])
            if msg["reason"] == "compiler-artifact" and msg["target"]["name"] == name and msg.get("executable"):
                artifacts.append(Path(msg["executable"]))
        if proc.wait() or len(artifacts) != 1:
            raise RuntimeError("Compilation failed")
    exe, = artifacts
    test, = [s.removesuffix(": test") for s in checked(exe, "--list", cwd=dest).splitlines()
             if s.endswith(f"::{study}_study::{study}_update_cost: test")]
    meta = dict(
        sha=sha, heap=heap, fixture=hashlib.sha256(source.encode()).hexdigest(),
        script=digest(Path(__file__)), binary=str(exe), sha256=digest(exe), test=test,
        profile={k: v for k, v in os.environ.items()
                 if k.startswith(("CARGO_PROFILE_", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"))},
        compiler=checked("rustc", "-vV"), os=platform.platform(), processor=platform.processor(),
        logical=os.cpu_count(), plan=checked("powercfg", "/getactivescheme"))
    (dest / "build.json").write_text(json.dumps(meta, indent=2))
    print(dest, sha, meta["sha256"], flush=True)


def sample(parent, build, n, warm, passes):
    parent.mkdir()
    cmd = [build["binary"], "--exact", build["test"], "--test-threads=1"]
    result = subprocess.run(cmd, cwd=parent, capture_output=True,
                            env=dict(os.environ, STUDY_WARM=str(warm), STUDY_PASSES=str(passes),
                                     STUDY_COUNT=str(n)))
    (parent / "output.log").write_bytes(result.stdout + result.stderr)
    if result.returncode or b"1 passed; 0 failed" not in result.stdout:
        raise RuntimeError(f"Replay failed, see {parent / 'output.log'}")
    with (parent / "passes.csv").open() as f:
        rows = list(csv.DictReader(f))
    if [int(r["pass"]) for r in rows] != list(range(passes)):
        raise ValueError("Missing or reordered samples")
    ns = sorted(int(r["ns"]) for r in rows)
    def mean(key):
        return statistics.mean(int(r[key]) for r in rows)
    metrics = dict(elapsed_ms=int(rows[-1]["elapsed_ns"])/1e6)
    if build["heap"]:
        for key in ["allocations", "requested_bytes", "peak_live_bytes"]:
            metrics[key] = statistics.median(int(r[key]) for r in rows)
    else:
        metrics.update(cpu_us=mean("cpu_100ns")/10, thread_cycles=mean("cycles"),
                       p50_us=statistics.median(ns)/1000,
                       p95_us=ns[math.ceil(passes*.95)-1]/1000,
                       p99_us=ns[math.ceil(passes*.99)-1]/1000)
    return metrics


def run(dest, args):
    versions = [json.loads((dest.parent / v / "build.json").read_text()) for v in args.builds]
    for b in versions:
        if digest(Path(b["binary"])) != b["sha256"]:
            raise ValueError("Binary has changed")
    for key in ["fixture", "compiler", "profile", "heap", "script", "os", "processor", "logical"]:
        if len(set(json.dumps(b[key], sort_keys=True) for b in versions)) != 1:
            raise ValueError(f"Mismatched {key}")
    if args.warm < 1 or args.passes < 1 or args.pairs < 1:
        raise ValueError("Warmup, measured passes and repetitions must all be positive")
    plan = checked("powercfg", "/getactivescheme")
    power = power_source()
    (dest / "run.json").write_text(json.dumps(dict(versions=versions, args=vars(args),
                                                  started=time.time(), plan=plan, power=power), indent=2))
    rows, checks = [], {}
    for round_id in range(args.pairs):
        for n in (CASES if round_id % 4 < 2 else reversed(CASES)):
            for i in ([0, 1] if round_id % 2 == 0 else [1, 0]):
                folder = dest / f"{round_id:03}-{n}-{i}"
                stats = sample(folder, versions[i], n, args.warm, args.passes)
                fingerprint = digest(folder / "checks.txt")
                if checks.setdefault(n, fingerprint) != fingerprint:
                    raise ValueError(f"Ordered snapshots or acquisition counts differ at {folder}")
                rows.append(dict(round=round_id, processes=n, version=i, **stats))
        if power_source() != power:
            raise ValueError("Power source changed during replay")
        print(f"Completed pair {round_id+1}/{args.pairs}", flush=True)
    if checked("powercfg", "/getactivescheme") != plan:
        raise ValueError("Power plan changed during replay")
    with (dest / "rounds.csv").open("w", newline="") as f:
        out = csv.DictWriter(f, fieldnames=list(rows[0]))
        out.writeheader()
        out.writerows(rows)
    print("Ordered checks matched for", checks)
    for n in CASES:
        for key in list(rows[0])[3:]:
            a, b = [[s[key] for s in rows if s["processes"] == n and s["version"] == i] for i in [0, 1]]
            diffs = [100*(y/x-1) for x, y in zip(a, b) if x]
            pct = f"{statistics.median(diffs):+.2f}%" if diffs else "n/a"
            print(n, key, *(f"{statistics.median(v):.2f} [{min(v):.2f}, {max(v):.2f}]" for v in (a, b)), pct)


def label(value):
    if not re.fullmatch("[a-zA-Z][a-zA-Z0-9_]{0,25}", value):
        raise ValueError("Use a short unique alphanumeric label")
    return value


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    studies = parser.add_mutually_exclusive_group()
    studies.add_argument("--sleep-prevention", action="store_true")
    studies.add_argument("--resource-thresholds", action="store_true")
    studies.add_argument("--instance-limits", action="store_true")
    studies.add_argument("--timer-resolution", action="store_true")
    modes = parser.add_subparsers(dest="mode", required=True)
    b = modes.add_parser("build")
    b.add_argument("label", type=label)
    b.add_argument("revision")
    b.add_argument("--heap", action="store_true")
    r = modes.add_parser("run")
    r.add_argument("label", type=label)
    r.add_argument("builds", type=label, nargs=2)
    r.add_argument("--pairs", type=int, default=8)
    r.add_argument("--passes", type=int, default=180)
    r.add_argument("--warm", type=int, default=20)
    args = parser.parse_args()
    study = "sleep_prevention" if args.sleep_prevention else "suspension"
    if args.sleep_prevention:
        WORK = ROOT / "target/m6d/sleep-study"
    if args.resource_thresholds:
        study = "resource_thresholds"
        WORK = ROOT / "target/m6d/resource-study"
    if args.instance_limits:
        study = "instance_limits"
        WORK = ROOT / "target/m6d/limits-study"
    if args.timer_resolution:
        study = "timer_resolution"
        WORK = ROOT / "target/m6e/timer-study"
    target = WORK / args.label
    target.mkdir(parents=True)
    if args.mode == "build":
        build(target, args.revision, args.heap, study)
    else:
        run(target, args)
