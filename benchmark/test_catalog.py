"""Local runner checks. No compilation or Windows measurements required."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import catalog


class CatalogTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.args = SimpleNamespace(mode=None, size=None, rules=None, order="original",
                                    seed=7, passes=3, window=2, telemetry=True)

    def test_filter_zero_rules_and_reject_empty_selection(self):
        self.args.mode, self.args.size, self.args.rules = ["focus"], [500], 0
        self.assertEqual(catalog.ordered_cases(self.args, 0), ["focus,500,0"])
        self.args.mode = ["limiter"]
        with self.assertRaisesRegex(ValueError, "No cases"):
            catalog.ordered_cases(self.args, 0)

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
