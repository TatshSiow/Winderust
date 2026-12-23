"""Local runner checks. No compilation or Windows measurements required."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import catalog


HEADER = ("mode,processes,rules,pass,pid,creation_time,operation,value,name,path,"
          "service_account,guard_disabled,allow_cross_session\n")


def request(case, step, identity, operation, value):
    name = {"4294967295": "probe0000.exe", "4294967291": "probe0001.exe",
            "4294967287": "probe0002.exe"}[identity.split(",")[0]]
    service = "" if operation == "ThreadPriority" else "Some(false)"
    return (f"{case},{step},{identity},{operation},{value},{name},"
            rf"C:\Catalog\Applications\組件\{name},{service},false,true" + "\n")


class CatalogTests(unittest.TestCase):
    def test_three_revisions_rotate_and_reverse(self):
        builds = ["A", "B", "C"]
        orders = ["".join(catalog.launch_order(builds, i)) for i in range(6)]
        self.assertEqual(orders, ["ABC", "CBA", "BCA", "ACB", "CAB", "BAC"])
        self.assertEqual(catalog.launch_order(builds, 6), builds)
        self.assertEqual(catalog.launch_order(builds[:2], 3), ["B", "A"])

    def test_original_export_changes_visibility_only(self):
        with TemporaryDirectory() as root:
            dest = Path(root)
            (dest / "src/runtime").mkdir(parents=True)
            (dest / "src/foreground").mkdir()
            path = dest / "src/runtime/observations.rs"
            original = "struct ObservationSources {\n    foo: fn() -> u32,\n}\n    fn with_sources() {}"
            path.write_text(original)
            entry = dest / "src/foreground/process_list.rs"
            entry.write_text("    fn from_entry() {}")
            catalog.original_bindings(dest)
            self.assertEqual(path.read_text().replace("pub(crate) ", ""), original)
            self.assertIn("pub(crate) fn from_entry", entry.read_text())
            with self.assertRaises(ValueError):
                catalog.original_bindings(dest)

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.args = SimpleNamespace(mode=None, size=None, rules=None, order="original", check=False,
                                    seed=7, passes=3, window=2, telemetry=True)

    def test_filter_zero_rules_and_reject_empty_selection(self):
        self.args.mode, self.args.size, self.args.rules = ["focus"], [500], 0
        self.assertEqual(catalog.ordered_cases(self.args, 0), ["focus,500,0"])
        self.args.mode = ["limiter"]
        with self.assertRaisesRegex(ValueError, "No cases"):
            catalog.ordered_cases(self.args, 0)

    def test_successful_limiter_reconciliation_is_opt_in_and_requires_new_fixture(self):
        default = catalog.ordered_cases(self.args, 0)
        self.assertEqual(len(default), 18)
        self.assertFalse(any(c.startswith("limiter-success,") for c in default))
        self.args.mode, self.args.size = ["limiter-success"], [500]
        self.assertEqual(catalog.ordered_cases(self.args, 0),
                         ["limiter-success,500,1", "limiter-success,500,16"])
        (self.root / "build.json").write_text("{}")
        with self.assertRaisesRegex(ValueError, "Rebuild"):
            catalog.run([self.root], self.args)

    def test_counterbalance_and_seeded_replay(self):
        original = catalog.ordered_cases(self.args, 0)
        self.args.order = "alternate"
        self.assertEqual(catalog.ordered_cases(self.args, 1), original[::-1])
        self.assertEqual(catalog.ordered_cases(self.args, 2), original)
        self.args.order = "descending"
        sizes = [int(c.split(",")[1]) for c in catalog.ordered_cases(self.args, 0)]
        self.assertEqual(sizes, [1000] * 6 + [500] * 6 + [100] * 6)
        self.args.order = "shuffle"
        shuffled = catalog.ordered_cases(self.args, 0)
        self.assertCountEqual(shuffled, original)
        self.assertEqual(catalog.ordered_cases(self.args, 0), shuffled)
        self.assertNotEqual(catalog.ordered_cases(self.args, 1), shuffled)

    def test_evidence_requires_partial_window_and_exclusive_stage_totals(self):
        case = "thread,100,0"
        prefix = "mode,processes,rules,"
        passes = prefix + "pass,allocations,requested_bytes\n"
        stages = prefix + "pass,stage,allocations,requested_bytes\n"
        for i in range(3):
            passes += f"{case},{i},3,48\n"
            stages += f"{case},{i},candidate_path,2,40\n{case},{i},other,1,8\n"
        windows = prefix + "completed\n" + "".join(f"{case},{i}\n" for i in (0, 2, 3))
        evidence = {"passes.csv": passes, "boundaries.csv": windows, "stages.csv": stages}
        for file, body in evidence.items():
            (self.root / file).write_text(body)
        catalog.verify_round(self.root, [case], self.args, True)
        for file, broken in [
            ("boundaries.csv", windows.removesuffix(f"{case},3\n")),
            ("passes.csv", passes.replace(f"{case},1,", f"{case},0,")),
            ("stages.csv", stages.replace("candidate_path", "other")),
            ("stages.csv", stages.replace("2,40", "2,39")),
            ("stages.csv", stages.replace("2,40", "1,40")),
        ]:
            with self.subTest(file=file):
                (self.root / file).write_text(broken)
                with self.assertRaises(ValueError):
                    catalog.verify_round(self.root, [case], self.args, True)
                (self.root / file).write_text(evidence[file])

    def test_exact_requests_include_both_focus_transitions_and_full_passes(self):
        path = self.root / "requests.csv"
        cases = ["thread,3,0", "focus,3,16", "limiter,3,1"]
        rows = []
        for case in cases:
            for step in (0, 1, 2):
                a, b = ("Lowest", "Normal") if step == 1 else ("Normal", "Lowest")
                values = ["Lowest", b, a]
                operation = "ThreadPriority"
                if case == "limiter,3,1":
                    values = ["50"] * 3
                    operation = "CpuLimiter"
                identities = ["4294967287,1002", "4294967291,1001", "4294967295,1000"]
                for identity, value in zip(identities, values):
                    if case == "focus,3,16" and step and identity == identities[0]:
                        continue
                    rows.append(request(case, step, identity, operation, value))
        path.write_text(HEADER + "".join(rows), encoding="utf-8")
        catalog.verify_requests(self.root, cases)
        for old, new in [
            ("4294967287", "4294967291"),
            ("1002", "1003"),
            ("ThreadPriority", "AdaptiveEngine"),
            ("Normal", "Lowest"),
            ("CpuLimiter", "ThreadPriority"),
            ("50", "51"),
            ("probe0002.exe", "probe0001.exe"),
            ("組件", "other"),
            ("Some(false)", "None"),
            (",false,true", ",true,true"),
            (",false,true", ",false,false"),
        ]:
            with self.subTest(field=old):
                path.write_text(HEADER + "".join(rows).replace(old, new, 1), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "Expected request"):
                    catalog.verify_requests(self.root, cases)
        for malformed in (rows[:-1], rows + rows[-1:], [rows[0]] + rows[:-1],
                          [rows[1], rows[0]] + rows[2:]):
            path.write_text(HEADER + "".join(malformed), encoding="utf-8")
            with self.assertRaises(ValueError):
                catalog.verify_requests(self.root, cases)

    def test_check_binary_is_rejected_before_timing(self):
        (self.root / "build.json").write_text(json.dumps({"check": True}))
        with self.assertRaisesRegex(ValueError, "Untimed check"):
            catalog.run([self.root], self.args)

    def test_job_replay_requires_exact_generation_release_before_reassignment(self):
        case = "limiter-success,2,1"
        path = self.root / "requests.csv"
        records = []
        for step, transitions in enumerate([
            [(1001, "AssignJob"), (1000, "AssignJob")],
            [(1001, "RetainJob"), (1000, "RetainJob")],
            [(1001, "ReleaseJob"), (1002, "AssignJob"), (1000, "RetainJob")],
        ]):
            requests = [(1002 if step == 2 else 1001, "CpuLimiter"), (1000, "CpuLimiter")]
            for generation, operation in requests + transitions:
                pid = 4294967295 if generation == 1000 else 4294967291
                records.append(request(case, step, f"{pid},{generation}", operation, 50))
        records.append(request(case, "shutdown", "4294967291,1002", "ReleaseJob", 50))
        records.append(request(case, "shutdown", "4294967295,1000", "ReleaseJob", 50))
        path.write_text(HEADER + "".join(records), encoding="utf-8")
        catalog.verify_requests(self.root, [case])
        for broken in [
            records[:10] + records[11:],
            records[:10] + [records[11], records[10]] + records[12:],
            records[:-1],
            [row.replace("1002,ReleaseJob", "1001,ReleaseJob") for row in records],
            [row.replace("RetainJob", "AssignJob") for row in records],
            [row.replace("1001,ReleaseJob", "1002,ReleaseJob") for row in records],
            [row.replace("1002,AssignJob", "1001,AssignJob") for row in records],
            [row.replace("Some(false)", "Some(true)") for row in records],
            [row.replace(",false,true", ",true,false") for row in records],
            [row.replace("probe0001.exe", "probe0000.exe") for row in records],
        ]:
            path.write_text(HEADER + "".join(broken), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Expected request"):
                catalog.verify_requests(self.root, [case])

    def test_changed_binary_is_rejected_before_launch(self):
        self.args.rounds, self.args.heap, self.args.profile_selection = 1, False, False
        build = self.root / "catalog" / "1" / ("a" * 12)
        build.mkdir(parents=True)
        exe = self.root / f"catalog_{build.name}_1-sample.exe"
        exe.write_bytes(b"changed")
        meta = dict(sha="a" * 40, binary=str(exe), sha256="0" * 64, debug=True, plan="test",
                    profile={}, runner="runner", heap=False, selection=False, attribution=None,
                    compiler="rustc", os="Windows", cpu="test", logical=1, fixture="fixture")
        (build / "build.json").write_text(json.dumps(meta))
        with (
            patch.object(catalog, "TARGET", self.root),
            patch.object(catalog, "checked", return_value="test"),
            patch.object(catalog.subprocess, "run") as launch,
        ):
            with self.assertRaisesRegex(RuntimeError, "binary changed"):
                catalog.run([build], self.args)
            launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
