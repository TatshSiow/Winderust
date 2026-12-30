"""Sample a trusted Windows release test executable at the idle fixture's markers."""
import argparse
from contextlib import ExitStack
import ctypes as c
from ctypes import wintypes as w
import json
from pathlib import Path
import platform
import subprocess
import time

from suspension import digest, power_source


PREFIX = "runtime::automation::tests::idle_profile::native_idle_automation_"
CASES = ("default", "instance_limits")
KERNEL = c.WinDLL("kernel32", use_last_error=True)
WCT = c.WinDLL("advapi32", use_last_error=True)
for fn in (KERNEL.CreateToolhelp32Snapshot, KERNEL.OpenThread, KERNEL.OpenProcess,
           WCT.OpenThreadWaitChainSession):
    fn.restype = w.HANDLE


# Windows SDK wct.h, WAITCHAIN_NODE_INFO (including the larger lock union arm).
# https://learn.microsoft.com/windows/win32/api/wct/ns-wct-waitchain_node_info
class LockObject(c.Structure):
    _fields_ = [("name", w.WCHAR * 128), ("timeout", c.c_int64), ("alertable", w.BOOL)]


class ThreadObject(c.Structure):
    _fields_ = [(field, w.DWORD) for field in ("pid", "tid", "wait_ms", "switches")]


class NodeObject(c.Union):
    _fields_ = [("lock", LockObject), ("thread", ThreadObject)]


class WaitNode(c.Structure):
    _fields_ = [("kind", c.c_int), ("status", c.c_int), ("object", NodeObject)]


def require(condition, problem):
    if not condition:
        raise ValueError(problem)


def checked(value):
    if not value:
        raise c.WinError(c.get_last_error())
    return value


def counters(handle, times, cycles, exit_code):
    created, exited, kernel, user, count = (c.c_ulonglong() for _ in range(5))
    checked(times(handle, c.byref(created), c.byref(exited), c.byref(kernel), c.byref(user)))
    checked(cycles(handle, c.byref(count)))
    status = w.DWORD()
    checked(exit_code(handle, c.byref(status)))
    require(status.value == 259, "sampled after exit")  # STILL_ACTIVE
    return dict(created=created.value, cpu_100ns=kernel.value + user.value, cycles=count.value)


def thread_ids(pid):
    # TH32CS_SNAPTHREAD and the seven 32-bit fields of THREADENTRY32.
    snapshot = w.HANDLE(KERNEL.CreateToolhelp32Snapshot(4, 0))
    if snapshot.value == w.HANDLE(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        entry = (w.DWORD * 7)()
        entry[0] = c.sizeof(entry)
        checked(KERNEL.Thread32First(snapshot, entry))
        ids = []
        while True:
            if entry[3] == pid:
                ids.append(entry[2])
            entry[0] = c.sizeof(entry)
            if not KERNEL.Thread32Next(snapshot, entry):
                if c.get_last_error() != 18:  # ERROR_NO_MORE_FILES
                    raise c.WinError(c.get_last_error())
                return ids
    finally:
        KERNEL.CloseHandle(snapshot)


def threads(pid):
    result = {}
    for tid in thread_ids(pid):
        handle = w.HANDLE(checked(KERNEL.OpenThread(0x0800, False, tid)))  # query limited
        try:
            require(KERNEL.GetProcessIdOfThread(handle) == pid, "thread owner changed")
            info = counters(handle, KERNEL.GetThreadTimes, KERNEL.QueryThreadCycleTime,
                            KERNEL.GetExitCodeThread)
            name = w.LPWSTR()
            require(KERNEL.GetThreadDescription(handle, c.byref(name)) >= 0,
                    "thread description unavailable")
            try:
                info["name"] = name.value
            finally:
                KERNEL.LocalFree(name)
            result[tid] = info
        finally:
            KERNEL.CloseHandle(handle)
    return result


def worker_switches(session, pid, tid):
    if not session:
        return None, "wait-chain session unavailable"
    nodes = (WaitNode * 16)()  # WCT_MAX_NODE_COUNT
    count, cycle = w.DWORD(len(nodes)), w.BOOL()
    if not WCT.GetThreadWaitChain(session, None, 0, tid, c.byref(count), nodes, c.byref(cycle)):
        return None, f"wait-chain error {c.get_last_error()}"
    node = nodes[0]
    thread = node.object.thread
    if (not count.value or node.kind != 8 or node.status not in (2, 3)  # running/blocked thread
            or thread.pid != pid or thread.tid != tid):
        return None, "unverified wait-chain root"
    return thread.switches, "observed"


def identify_worker(inventory, previous):
    # Only one worker is spawned after the named test thread. Never select by load.
    harness, = [row for row in inventory.values() if row["name"] == PREFIX + "instance_limits"]
    candidates = [tid for tid, row in inventory.items()
                  if row is not harness and (tid, row["created"]) not in previous]
    require(len(candidates) == 1, "ambiguous automation worker")
    tid = candidates[0]
    row = inventory[tid]
    require(row["name"] == "" and row["created"] > harness["created"], "unverified worker")
    return dict(row, tid=tid)


def check_window(sample, skew_ms):
    require(abs(skew_ms) < 100, "marker delay")
    remaining = 150 - max(0, skew_ms)
    require(sample["sample_ms"] < remaining, "sample exceeded cleanup grace")
    worker = sample["worker"]
    if worker and worker["switch_sample_ms"] >= remaining:
        worker.update(switches=None, switch_status="outside sample window")


def snapshot(pid, case, previous, session):
    start = time.perf_counter()
    require(power_source() == "AC", "AC power required")
    process = w.HANDLE(checked(KERNEL.OpenProcess(0x1000, False, pid)))  # query limited
    try:
        require(KERNEL.GetPriorityClass(process) == subprocess.IDLE_PRIORITY_CLASS,
                "fixture did not retain idle priority")
        totals = counters(process, KERNEL.GetProcessTimes, KERNEL.QueryProcessCycleTime,
                          KERNEL.GetExitCodeProcess)
        handles = w.DWORD()
        checked(KERNEL.GetProcessHandleCount(process, c.byref(handles)))
        inventory = threads(pid)
        ids = {(tid, row["created"]) for tid, row in inventory.items()}
        worker = identify_worker(inventory, previous) if case == "instance_limits" else None
        cost_ms = round((time.perf_counter() - start) * 1000, 3)
        if worker:
            switches, status = worker_switches(session, pid, worker["tid"])
            elapsed = round((time.perf_counter() - start) * 1000, 3)
            worker.update(switches=switches, switch_status=status, switch_sample_ms=elapsed)
        return dict(process=totals, handles=handles.value, threads=len(ids),
                    worker=worker, sample_ms=cost_ms), ids
    finally:
        KERNEL.CloseHandle(process)


def delta(start, end):
    require(start["created"] == end["created"], "generation changed")
    values = {k: end[k] - start[k] for k in ("cpu_100ns", "cycles")}
    require(min(values.values()) >= 0, "regressing CPU counter")
    if "tid" in start:
        require(start["tid"] == end["tid"], "worker changed")
        a, b = start["switches"], end["switches"]
        values["switches"] = b - a if a is not None and b is not None and b >= a else None
        if values["switches"] is None:
            values["switch_status"] = "unavailable or regressing counter"
    return values


def measure(binary):
    require(c.sizeof(w.HANDLE) == 8 and c.sizeof(WaitNode) == 280, "requires 64-bit Windows Python")
    require(power_source() == "AC", "AC power required")
    command = [binary, *(PREFIX + case for case in CASES),
               "--exact", "--ignored", "--test-threads=1", "--nocapture"]
    states = {}
    previous = set()
    flags = subprocess.CREATE_NO_WINDOW | subprocess.IDLE_PRIORITY_CLASS
    with ExitStack() as stack:
        # Load wait-chain support before either measurement window.
        session = w.HANDLE(WCT.OpenThreadWaitChainSession(0, None))
        if session:
            stack.callback(WCT.CloseThreadWaitChainSession, session)
        child = stack.enter_context(subprocess.Popen(
            command, stdout=subprocess.PIPE, text=True, creationflags=flags))
        # Even a rejected sample must allow the fixture to finish its shutdown checks.
        stack.callback(child.stdout.read)
        for line in child.stdout:
            if not line.startswith("idle_"):
                continue
            kind, *fields = line.split()
            row = dict(field.split("=") for field in fields)
            case = row.pop("case")
            if kind == "idle_start":
                require(case == CASES[len(states)], "unexpected fixture order")
                started = time.perf_counter()
                before, initial = snapshot(child.pid, case, previous, session)
                check_window(before, 0)
                states[case] = dict(before=before, due={})
            elif kind == "idle_end":
                wall_ms = (time.perf_counter() - started) * 1000
                after, final = snapshot(child.pid, case, previous, session)
                check_window(after, wall_ms - int(row["elapsed_ms"]))
                require(initial == final, "thread inventory changed during the window")
                previous = final
                result = states[case]
                result.update(after=after, marker_ms=round(wall_ms, 3),
                              process=delta(before["process"], after["process"]),
                              wait_returns=int(row.pop("wakes")))
                result.update({k: int(v) for k, v in row.items()})
                if before["worker"]:
                    worker = delta(before["worker"], after["worker"])
                    worker["cycles_per_pass"] = worker["cycles"] / result["passes"]
                    result["worker"] = worker
            elif kind == "idle_trigger":
                states[case]["trigger"] = {k: int(v) for k, v in row.items()}
            elif kind == "idle_due":
                states[case]["due"][row["domain"]] = int(row["passes"])
        require(child.wait() == 0, "fixture failed")
    require(power_source() == "AC" and tuple(states) == CASES, "power or case mismatch")
    for result in states.values():
        require("trigger" in result and len(result["due"]) == 27, "incomplete fixture output")
    return states


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--runs", type=int, default=1)
    args = parser.parse_args()
    require(args.runs > 0, "expected a positive run count")
    binary = args.binary.resolve(strict=True)
    for run in range(args.runs):
        require(digest(binary) == args.sha256.lower(), "test binary hash mismatch")
        results = measure(binary)
        print(json.dumps(dict(run=run + 1, binary_sha256=args.sha256, os=platform.platform(),
                              power="AC at markers", cases=results)), flush=True)
