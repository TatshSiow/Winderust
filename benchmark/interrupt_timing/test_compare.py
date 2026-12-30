"""Synthetic export checks. No Windows capture or product build required."""
import io
import json
import unittest

if __package__:
    from . import compare
else:
    import compare


def fixture(**changes):
    return {
        "events_lost": 0, "buffers_lost": 0, "invalid_intervals": 0,
        "incomplete_intervals": 0, "invalid_image_records": 0, "unresolved_attribution": 0,
        "modules": [{"kind": "Threaded DPC", "module": "測試.sys", "count": 1,
                     "total_inclusive_ms": 2.5, "max_inclusive_ms": 2.5}],
        "timeline": [
            {"dpc_ms": 1.0, "isr_ms": 0, "threaded_dpc_ms": 0},
            {"dpc_ms": 0.5, "isr_ms": 0, "threaded_dpc_ms": 0},
            {"dpc_ms": 0, "isr_ms": 0, "threaded_dpc_ms": 1.25},
            {"dpc_ms": 0, "isr_ms": 0, "threaded_dpc_ms": 1.25},
            {"dpc_ms": 0, "isr_ms": 0.25, "threaded_dpc_ms": 0},
        ],
        "per_cpu": [
            {"cpu": 0, "dpc_count": 1, "isr_count": 0, "dpc_ms": 1.5, "isr_ms": 0},
            {"cpu": 1, "dpc_count": 0, "isr_count": 1, "dpc_ms": 0, "isr_ms": 0.25},
        ],
        **changes,
    }


def read(data):
    return compare.read_report(io.BytesIO(json.dumps(data).encode()))


class ComparisonTests(unittest.TestCase):
    def test_retained_times_use_all_buckets_and_keep_threaded_dpc_separate(self):
        before = read(fixture())
        self.assertEqual(before.totals, (1.5, 0.25, 2.5))
        data = fixture(per_cpu=None, incomplete_intervals=1, unresolved_attribution=2,
                       invalid_image_records=3,
                       capture_start={"utc_sample": "2026-11-24T04:15:30Z", "qpc_sample_span_ns": 700})
        data["timeline"][0]["dpc_ms"] += 0.25
        data["timeline"][4]["isr_ms"] = 0
        result = compare.compare(before, read(data), same_topology=True)
        self.assertRegex(result, r"DPC\s+1\.500000\s+1\.750000\s+\+0\.250000")
        self.assertIn("-0.250000", result)
        self.assertIn("boundary", result)
        self.assertIn("Module attribution is incomplete", result)
        self.assertIn("Per-CPU attribution unavailable", result)

    def test_loss_on_either_side_preserves_counts_but_withholds_changes(self):
        clean = read(fixture())
        for field in ("events_lost", "buffers_lost", "invalid_intervals"):
            lost = read(fixture(**{field: 7}))
            for pair in ((clean, lost), (lost, clean)):
                with self.subTest(field=field, before=pair[0] is lost):
                    text = compare.compare(*pair, same_topology=True)
                    self.assertRegex(text, rf"{field}\s+(0\s+7|7\s+0)")
                    self.assertRegex(text, r"DPC\s+1\.500000\s+1\.500000\s+withheld")
                    self.assertNotIn("Changed logical CPUs", text)

    def test_cpu_changes_require_confirmation_and_matching_cpu_ids(self):
        before = read(fixture())
        data = fixture()
        data["per_cpu"].reverse()
        for cpu, row in enumerate(data["per_cpu"]):
            row["cpu"] = cpu
        after = read(data)
        self.assertIn("requires confirmation", compare.compare(before, after))
        text = compare.compare(before, after, same_topology=True)
        self.assertRegex(text, r"CPU 0 DPC\s+1\.500000\s+0\.000000\s+-1\.500000")
        self.assertRegex(text, r"CPU 1 ISR\s+0\.250000\s+0\.000000\s+-0\.250000")
        self.assertNotIn("CPU 0 Threaded", text)
        data["per_cpu"].append({"cpu": 2, "dpc_count": 0, "isr_count": 0, "dpc_ms": 0, "isr_ms": 0})
        self.assertIn("counts differ", compare.compare(before, read(data), same_topology=True))

    def test_reject_malformed_or_unsupported_reports(self):
        for changes in ({"version": 2}, {"events_lost": True}, {"invalid_intervals": -1},
                        {"per_cpu": []}, {"timeline": fixture()["timeline"][:-1]}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                read(fixture(**changes))
        for field, key, value in (("per_cpu", "cpu", 1), ("per_cpu", "dpc_ms", 2),
                                  ("timeline", "dpc_ms", True), ("timeline", "isr_ms", -1),
                                  ("timeline", "threaded_dpc_ms", float("nan")),
                                  ("per_cpu", "isr_ms", float("inf"))):
            data = fixture()
            data[field][0][key] = value
            with self.subTest(field=field, key=key, value=value), self.assertRaises(ValueError):
                read(data)

    def test_duplicate_fields_and_oversized_input(self):
        raw = json.dumps(fixture()).encode()
        with self.assertRaisesRegex(ValueError, "non-finite"):
            compare.read_report(io.BytesIO(raw.replace(b'"max_inclusive_ms": 2.5',
                                                       b'"max_inclusive_ms": 1e999')))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            compare.read_report(io.BytesIO(b'{"events_lost": 2,' + raw[1:]))
        with self.assertRaisesRegex(ValueError, "1 MiB"):
            compare.read_report(io.BytesIO(raw + b" " * compare.MAX_BYTES))


if __name__ == "__main__":
    unittest.main()
