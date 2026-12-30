"""Check worker attribution and partial observations without starting a fixture."""
import unittest

import worker_overhead as worker


class WorkerOverheadTests(unittest.TestCase):
    def test_marker_delay_consumes_the_cleanup_grace(self):
        sample = dict(sample_ms=60, worker=dict(switch_sample_ms=70, switches=9))
        worker.check_window(sample, 79)
        self.assertEqual(sample["worker"]["switches"], 9)
        worker.check_window(sample, 80)
        self.assertIsNone(sample["worker"]["switches"])
        with self.assertRaisesRegex(ValueError, "cleanup grace"):
            worker.check_window(sample, 90)
        with self.assertRaisesRegex(ValueError, "marker delay"):
            worker.check_window(sample, -100)

    def test_identification_requires_one_new_thread_after_the_named_fixture(self):
        previous = {(1, 100), (2, 110)}
        current = {
            1: dict(created=100, name=""),
            3: dict(created=200, name=worker.PREFIX + "instance_limits"),
            2: dict(created=210, name=""),  # reused ID, distinct generation
        }
        self.assertEqual(worker.identify_worker(current, previous)["tid"], 2)
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            worker.identify_worker({**current, 4: dict(created=205, name="")}, previous)
        for candidate in (dict(created=199, name=""), dict(created=210, name="other")):
            with self.assertRaisesRegex(ValueError, "unverified"):
                worker.identify_worker({**current, 2: candidate}, previous)

    def test_missing_switches_preserve_cpu_measurements_but_reuse_invalidates_them(self):
        before = dict(tid=1, created=100, cycles=10, cpu_100ns=0, switches=20)
        after = dict(before, cycles=110, switches=25)
        self.assertEqual(worker.delta(before, after), dict(cpu_100ns=0, cycles=100, switches=5))
        for switches in (None, 19):
            result = worker.delta(before, dict(after, switches=switches))
            self.assertIsNone(result["switches"])
            self.assertEqual(result["cycles"], 100)
        with self.assertRaisesRegex(ValueError, "generation changed"):
            worker.delta(before, dict(after, created=101))


if __name__ == "__main__":
    unittest.main()
