"""Synthetic PresentMon CSV checks. No live capture required."""
from io import BytesIO
import unittest

if __package__:
    from . import analyze
else:
    import analyze


HEADER = ("Application,ProcessID,SwapChainAddress,TimeInMs,"
          "MsBetweenPresents,MsBetweenDisplayChange,FrameType")


def row(ms, present=10, display=20, kind="Application", *, app="game.exe", pid=42, chain="0x10"):
    return f"{app},{pid},{chain},{ms},{present},{display},{kind}"


def report(rows, *, stream="present", header=HEADER):
    csv = BytesIO(("\n".join([header, *rows]) + "\n").encode())
    return analyze.analyze(csv, app="game.exe", pid=42, chain=16, stream=stream, budget=16.67)


class FramePacingTests(unittest.TestCase):
    def test_one_hitch_changes_elapsed_rate_and_low_but_not_p99(self):
        rows = [row(0, "NA")] + [row(i * 10) for i in range(1, 100)]
        for last, elapsed, low, long in [(10, 1000, 100, 0), (50, 1040, 20, 1)]:
            with self.subTest(last=last):
                result = report(rows + [row(elapsed, last)])
                self.assertEqual(result.invalid, 0)
                span, = result.spans
                self.assertEqual((span["count"], span["ms"], span["long"]), (100, elapsed, long))
                self.assertAlmostEqual(span["fps"], 100_000 / elapsed)
                self.assertEqual([span[k] for k in ("p50", "p95", "p99")], [10, 10, 10])
                self.assertEqual(span["low1"], low)
                self.assertIsNone(span["low01"])
        short, = report(rows).spans
        self.assertIsNone(short["low1"])

    def test_stream_and_target_selection_precede_gap_detection(self):
        rows = [row(0), row(1, app="other.exe"), row(2, pid=43),
                row(3, chain="0x11", kind="Intel XeSS-FG"), row(10), row(20)]
        for stream, ms in [("present", 20), ("display", 40)]:
            with self.subTest(stream=stream):
                result = report(rows, stream=stream)
                self.assertEqual((result.generated, result.unknown, result.invalid), (0, 0, 0))
                span, = result.spans
                self.assertEqual((span["count"], span["ms"]), (2, ms))

    def test_missing_present_breaks_display_continuity(self):
        # The display clock can differ from the present clock even without loss.
        for stamp, present in [(40, 10), (30, "NA")]:
            rows = [row(0), row(10), row(20), row(stamp, present), row(stamp + 10)]
            with self.subTest(stamp=stamp):
                result = report(rows, stream="display")
                self.assertEqual(result.invalid, 1)
                self.assertEqual([span["ms"] for span in result.spans], [40, 20])
        with self.assertRaisesRegex(ValueError, "MsBetweenPresents"):
            report([row(0), row(10)], stream="display",
                   header=HEADER.replace("MsBetweenPresents", "Other"))

    def test_unlabeled_millisecond_clock_and_alternating_intervals(self):
        header = HEADER.removesuffix(",FrameType")
        rows = ["game.exe,42,0x10,0,NA,NA"]
        for start in range(0, 15_000, 30):
            rows.extend([f"game.exe,42,0x10,{start + 10},10,NA",
                         f"game.exe,42,0x10,{start + 30},20,NA"])
        result = report(rows, header=header)
        self.assertEqual(result.unknown, 1001)
        span, = result.spans
        self.assertEqual((span["count"], span["ms"], span["p50"], span["low01"]),
                         (1000, 15_000, 10, 50))

    def test_invalid_interval_with_valid_time_anchors_next_delta(self):
        for bad in ("NA", 0, "NaN", "inf"):
            with self.subTest(interval=bad):
                result = report([row(0), row(10), row(20, bad), row(30)])
                self.assertEqual(result.invalid, 1)
                self.assertEqual([s["ms"] for s in result.spans], [10, 10])

    def test_bad_clock_rollback_and_non_application_frames_break_continuity(self):
        result = report([row(0), row(10), row("NA"), row(50, 40), row(60),
                         row(0), row(10), row(20, kind="Intel XeSS-FG"),
                         row(60, 40), row(70), row(80, kind="Unknown"),
                         row(120, 40), row(130)])
        self.assertEqual((result.generated, result.unknown), (1, 1))
        self.assertEqual((result.invalid, result.resets), (1, 1))
        self.assertEqual([s["ms"] for s in result.spans], [10] * 5)

    def test_missing_duplicate_headers_and_oversized_records_are_rejected(self):
        rows = [row(0), row(10)]
        for header, records in [
            (HEADER.replace("TimeInMs", "TimeInSeconds"), rows),
            (HEADER + ",PresentRuntime", [rows[0] + ",DXGI", rows[1] + ",D3D9"]),
            (HEADER.replace("ProcessID,", ""), [r.replace(",42,", ",") for r in rows]),
            (HEADER + ",ProcessID", [r + ",42" for r in rows]),
        ]:
            with self.subTest(header=header), self.assertRaises(ValueError):
                report(records, header=header)
        with self.assertRaises(ValueError):
            report([row(0), row(5, app="x" * 65_536), row(10)])

    def test_input_limits_reject_the_whole_capture(self):
        from unittest.mock import patch
        rows = [row(0), row(10), row(20), row(30, "NA"), row(40)]
        for limit in ("MAX_BYTES", "MAX_INTERVALS", "MAX_SPANS"):
            with self.subTest(limit=limit), patch.object(analyze, limit, 1):
                with self.assertRaises(ValueError):
                    report(rows)

    def test_time_window_anchors_and_gap_handling_are_stream_specific(self):
        rows = [row(0), row(10), row(20), row(70, display="NA"), row(80), row(90), row(100)]
        for stream, expected in [("present", [10, 20]), ("display", [20, 20])]:
            result = analyze.analyze(BytesIO(("\n".join([HEADER, *rows]) + "\n").encode()),
                                     app="game.exe", pid=42, chain=16, stream=stream,
                                     budget=16.67, start_ms=10, end_ms=90)
            self.assertEqual(result.invalid, 1)
            self.assertEqual([s["ms"] for s in result.spans], expected)

        # A dropped row cannot anchor a display interval inside the window.
        rows = [row(0), row(10, display="NA"), row(20, display=20), row(30, display=10),
                row(40, display="NA"), row(50, display="NA"), row(60, display=30),
                row(70, display=10)]
        result = analyze.analyze(BytesIO(("\n".join([HEADER, *rows]) + "\n").encode()),
                                 app="game.exe", pid=42, chain=16, stream="display",
                                 budget=16.67, start_ms=10)
        self.assertEqual([s["ms"] for s in result.spans], [10, 10])


if __name__ == "__main__":
    unittest.main()
