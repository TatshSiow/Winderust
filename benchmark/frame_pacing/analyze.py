"""Inspect one explicit stream from a PresentMon 2.6.1 console CSV offline."""
from __future__ import annotations

import argparse
from array import array
import csv
from dataclasses import dataclass, field
import math
from pathlib import Path


MAX_BYTES = 128 * 1024 * 1024
MAX_LINE = 64 * 1024
MAX_INTERVALS = 250_000
MAX_SPANS = 256
INTERVAL = {"present": "MsBetweenPresents", "display": "MsBetweenDisplayChange"}


@dataclass
class Report:
    spans: list[dict] = field(default_factory=list)
    invalid: int = 0
    generated: int = 0
    unknown: int = 0
    resets: int = 0
    undisplayed: int | None = None
    labeled: bool = False


def summarize(intervals, budget):
    ordered = sorted(intervals)
    n = len(ordered)
    ms = math.fsum(ordered)

    def low(divisor):
        if n >= divisor:
            count = (n + divisor - 1) // divisor
            return 1000 * count / math.fsum(ordered[-count:])

    if not math.isfinite(1000 / ordered[0]):
        raise ValueError("interval outside the supported range")
    return dict(count=n, ms=ms, fps=1000 * n / ms,
                **{f"p{p}": ordered[(p * n - 1) // 100] for p in (50, 95, 99)},
                low1=low(100), low01=low(1000), long=sum(x > budget for x in ordered))


def rows(source):
    # The console writes one physical line per frame. Bound it before decoding.
    size = 0
    while line := source.readline(MAX_LINE + 1):
        size += len(line)
        if len(line) > MAX_LINE or size > MAX_BYTES:
            raise ValueError("CSV exceeds 64 KiB per record or 128 MiB in total")
        encoding = "utf-8-sig" if size == len(line) else "utf-8"
        yield next(csv.reader([line.decode(encoding)], strict=True))


def analyze(source, *, app, pid, chain, stream, budget, start_ms=0, end_ms=None):
    if not app or not 0 < pid < 2**32 or not 0 < chain < 2**64:
        raise ValueError("specify an application, positive PID and nonzero swap-chain address")
    if not math.isfinite(budget) or budget <= 0:
        raise ValueError("frame budget must be a positive number of milliseconds")
    if not math.isfinite(start_ms) or start_ms < 0 or (
        end_ms is not None and (not math.isfinite(end_ms) or end_ms <= start_ms)
    ):
        raise ValueError("expected a nonnegative start and a later end time")
    records = rows(source)
    header = next(records, [])
    metric = INTERVAL[stream]
    fields = {name: index for index, name in enumerate(header)}
    # v2.6.1 can emit a seconds header for a QPC-millisecond recording.
    clocks = {"TimeInSeconds", "TimeInMs", "TimeInQPC", "TimeInDateTime"}.intersection(fields)
    required = {"Application", "ProcessID", "SwapChainAddress", metric}
    if len(fields) != len(header) or not required <= fields.keys() or clocks != {"TimeInMs"}:
        raise ValueError("expected unique PresentMon 2.6.1 columns with default TimeInMs")
    if "MsBetweenPresents" not in fields:
        raise ValueError("display continuity requires MsBetweenPresents")
    clock = fields["TimeInMs"]
    result = Report(labeled="FrameType" in fields)
    if "MsBetweenDisplayChange" in fields:
        result.undisplayed = 0
    intervals = array("d")
    retained = 0
    previous = None
    runtime = None

    def finish():
        if intervals:
            if len(result.spans) == MAX_SPANS:
                raise ValueError("more than 256 separate spans, select a shorter capture")
            result.spans.append(summarize(intervals, budget))
            del intervals[:]

    for line, row in enumerate(records, 2):
        if len(row) != len(header):
            raise ValueError(f"wrong column count at line {line}")
        if row[fields["Application"]] != app or row[fields["ProcessID"]] != str(pid):
            continue
        address = row[fields["SwapChainAddress"]]
        if len(address) > 18:
            raise ValueError(f"invalid swap chain at line {line}")
        if int(address, 0) != chain:
            continue
        stamp = float(row[clock]) if row[clock] not in ("NA", "") else math.nan
        if not math.isfinite(stamp) or stamp < 0:
            finish()
            result.invalid += 1
            previous = None
            continue
        if stamp < start_ms or (end_ms is not None and stamp > end_ms):
            finish()
            previous = None
            continue
        if "PresentRuntime" in fields:
            current = row[fields["PresentRuntime"]]
            if runtime is not None and current != runtime:
                raise ValueError("multiple presentation runtimes in selected stream")
            runtime = current
        kind = row[fields["FrameType"]] if result.labeled else None
        if kind != "Application":
            if kind in ("Intel XeSS-FG", "AMD AFMF"):
                result.generated += 1
            else:
                result.unknown += 1
            # An unlabeled file is reported as mixed. Explicit foreign frames break a span.
            if kind is not None:
                finish()
                previous = None
                continue
        value = row[fields[metric]]
        if result.undisplayed is not None and row[fields["MsBetweenDisplayChange"]] == "NA":
            result.undisplayed += 1
        interval = float(value) if value not in ("", "NA") else 0
        valid = math.isfinite(interval) and interval > 0
        # A present can anchor the next present even if it never reached the screen.
        last = previous
        previous = stamp if stream == "present" or valid else None
        if last is None or stamp <= last:
            if last is not None:
                finish()
                result.resets += 1
            continue
        # TimeInMs follows presents even when measuring the separate display cadence.
        present = interval
        if stream == "display":
            value = row[fields["MsBetweenPresents"]]
            present = float(value) if value not in ("", "NA") else math.nan
        gap = present <= 0 or not math.isclose(present, stamp - last, abs_tol=0.00011)
        if not valid or gap:
            finish()
            result.invalid += 1
            continue
        retained += 1
        if retained > MAX_INTERVALS:
            raise ValueError("more than 250,000 selected intervals")
        intervals.append(interval)
    finish()
    if not result.spans:
        raise ValueError("no contiguous intervals for the selected stream")
    return result


def render(report, stream, budget):
    print(f"{INTERVAL[stream]} / budget {budget:g} ms / separate contiguous spans")
    print("Process generation and lost events unavailable. No automatic comparison.")
    print(f"Invalid intervals {report.invalid}, clock breaks {report.resets}")
    if report.undisplayed is not None:
        print(f"Display interval unavailable on {report.undisplayed} rows")
    if report.labeled:
        print(f"Provider labels excluded {report.generated} generated and {report.unknown} unknown rows.")
        print("Application labels can include repeated or unattributed frames.")
    else:
        print(f"Mixed stream. Frame type unavailable on all {report.unknown} selected rows.")
    print("Span  Count   Total ms    FPS   p50 ms   p95 ms   p99 ms   1% FPS  0.1% FPS  Long")
    for index, row in enumerate(report.spans, 1):
        def rate(key):
            return "-" if row[key] is None else f"{row[key]:.2f}"

        share = 100 * row["long"] / row["count"]
        print(f"{index:4} {row['count']:6} {row['ms']:10.2f} {row['fps']:6.2f} "
              f"{row['p50']:8.3f} {row['p95']:8.3f} {row['p99']:8.3f} "
              f"{rate('low1'):>8} {rate('low01'):>9}  {row['long']} ({share:.2f}%)"
              + (" short" if row["count"] < 100 else ""))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    parser.add_argument("--app", required=True)
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("--chain", required=True, type=lambda value: int(value, 0))
    parser.add_argument("--stream", required=True, choices=INTERVAL)
    parser.add_argument("--budget-ms", required=True, type=float)
    parser.add_argument("--start-ms", default=0, type=float)
    parser.add_argument("--end-ms", type=float)
    args = parser.parse_args()
    try:
        with args.file.open("rb") as source:
            report = analyze(source, app=args.app, pid=args.pid, chain=args.chain,
                             stream=args.stream, budget=args.budget_ms,
                             start_ms=args.start_ms, end_ms=args.end_ms)
    except (OSError, ValueError, OverflowError, csv.Error) as error:
        parser.error(str(error))
    render(report, args.stream, args.budget_ms)
