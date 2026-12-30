"""Compare two completed, unversioned Winderust Interrupt Timing exports offline."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import math
from pathlib import Path


MAX_BYTES = 1024 * 1024
MAX_INTERVALS = 262_144
LOSS = ("events_lost", "buffers_lost", "invalid_intervals")
QUALITY = (*LOSS, "incomplete_intervals", "invalid_image_records", "unresolved_attribution")
TIMES = ("dpc_ms", "isr_ms", "threaded_dpc_ms")
LABELS = ("DPC", "ISR", "Threaded DPC")


@dataclass
class Report:
    quality: dict
    totals: tuple
    cpus: list | None


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def finite_number(token):
    value = float(token)
    if not math.isfinite(value):
        raise ValueError("non-finite number in report")
    return value


def times(row, fields):
    if not isinstance(row, dict):
        raise ValueError("expected a timing row")
    values = tuple(row.get(key) for key in fields)
    if any(type(v) not in (int, float) or not 0 <= v <= MAX_INTERVALS * 5000 for v in values):
        raise ValueError("invalid or missing inclusive milliseconds")
    return values


def minimum_intervals(milliseconds, span_ms):
    if not milliseconds:
        return 0
    # QPC tick conversion can round an exact boundary slightly upward.
    ratio = milliseconds / span_ms
    whole = round(ratio)
    return whole if math.isclose(ratio, whole, rel_tol=1e-14) else math.ceil(ratio)


def read_report(stream):
    raw = stream.read(MAX_BYTES + 1)
    if len(raw) > MAX_BYTES:
        raise ValueError("report exceeds 1 MiB")
    data = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_fields,
                      parse_float=finite_number, parse_constant=finite_number)
    if not isinstance(data, dict) or set(data) - {"capture_start"} != {
        *QUALITY, "modules", "timeline", "per_cpu"
    }:
        raise ValueError("expected the current unversioned Interrupt Timing export")
    if "capture_start" in data and not isinstance(data["capture_start"], dict):
        raise ValueError("expected a capture start object")
    modules = data["modules"]
    if not isinstance(modules, list) or len(modules) > 5 or not all(isinstance(m, dict) for m in modules):
        raise ValueError("expected up to five module rows")
    quality = {field: data[field] for field in QUALITY}
    if any(type(n) is not int or not 0 <= n < 2**64 for n in quality.values()):
        raise ValueError("expected nonnegative integer quality counters")
    if max(quality["events_lost"], quality["buffers_lost"]) >= 2**32:
        raise ValueError("loss counter exceeds Windows ULONG range")
    timeline = data["timeline"]
    if not isinstance(timeline, list) or len(timeline) != 5:
        raise ValueError("expected five one-second buckets")
    # Module rows only include the top five. The timeline includes all retained time.
    buckets = [times(row, TIMES) for row in timeline]
    totals = tuple(math.fsum(column) for column in zip(*buckets))
    # An interval can cross buckets but contributes at most one second to each.
    counts = [minimum_intervals(max(column), 1000) for column in zip(*buckets)]
    cpus = data["per_cpu"]
    if cpus is not None:
        if not isinstance(cpus, list) or not 1 <= len(cpus) <= 64:
            raise ValueError("expected one dense processor group or null")
        for index, row in enumerate(cpus):
            if not isinstance(row, dict) or type(row.get("cpu")) is not int or row["cpu"] != index:
                raise ValueError("expected consecutive logical CPU IDs starting at zero")
        # Threaded DPCs have no per-CPU attribution in this format.
        cpu_times = [times(row, TIMES[:2]) for row in cpus]
        for i, key in enumerate(("dpc_count", "isr_count")):
            count = 0
            for row, durations in zip(cpus, cpu_times):
                n, ms = row.get(key), durations[i]
                if (type(n) is not int or n < minimum_intervals(ms, 5000)
                        or (n == 0) != (ms == 0)):
                    raise ValueError("invalid or missing per-CPU interval count")
                count += n
            if count < counts[i]:
                raise ValueError("too few per-CPU intervals for a one-second bucket")
            counts[i] = count
            if not math.isclose(totals[i], math.fsum(row[i] for row in cpu_times), abs_tol=1e-9):
                raise ValueError("per-CPU times disagree with the timeline")
        cpus = cpu_times
    # Unresolved events can overlap timed intervals and include zero-duration events.
    retained = max(sum(counts), quality["unresolved_attribution"])
    if retained + quality["incomplete_intervals"] > MAX_INTERVALS:
        raise ValueError("intervals exceed capture capacity")
    return Report(quality, totals, cpus)


def compare(before, after, same_topology=False):
    warnings = {key for key in QUALITY if before.quality[key] or after.quality[key]}
    incomplete = not warnings.isdisjoint(LOSS)
    lines = [
        "Retained inclusive time (ms) across processors, 5 x 1 s per report",
        f"{'Metric':<26} {'Before':>15} {'After':>15} {'After - before':>15}",
    ]

    def timing(label, a, b):
        delta = "withheld" if incomplete else f"{b - a:+.6f}"
        lines.append(f"{label:<26} {a:>15.6f} {b:>15.6f} {delta:>15}")

    for label, a, b in zip(LABELS, before.totals, after.totals):
        timing(label, a, b)
    for key in QUALITY:
        lines.append(f"{key:<26} {before.quality[key]:>15} {after.quality[key]:>15}")
    if "incomplete_intervals" in warnings:
        lines.append("Intervals crossing the capture boundary were excluded.")
    if "invalid_image_records" in warnings or "unresolved_attribution" in warnings:
        lines.append("Module attribution is incomplete. Retained timings include unresolved routines.")
    if incomplete:
        lines.append("Loss or invalid timing prevents a reliable comparison.")
    elif before.cpus is None or after.cpus is None:
        lines.append("Per-CPU attribution unavailable.")
    elif len(before.cpus) != len(after.cpus):
        lines.append("Per-CPU comparison withheld because processor counts differ.")
    elif not same_topology:
        lines.append("Per-CPU comparison requires confirmation of the same machine and CPU mapping.")
    else:
        lines.append("Changed logical CPUs (ms, excludes Threaded DPC)")
        if before.cpus == after.cpus:
            lines.append("No changes.")
        for cpu, (left, right) in enumerate(zip(before.cpus, after.cpus)):
            for label, a, b in zip(LABELS, left, right):
                if a != b:
                    timing(f"CPU {cpu} {label}", a, b)
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--same-topology", action="store_true",
                        help="confirm both captures used the same machine and logical CPU mapping")
    args = parser.parse_args()
    reports = []
    for path in (args.before, args.after):
        try:
            with path.open("rb") as source:
                reports.append(read_report(source))
        except (OSError, ValueError, RecursionError) as error:
            parser.error(f"{path}: {error}")
    print(compare(*reports, same_topology=args.same_topology))
