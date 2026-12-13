"""Collect real GPUI frame callbacks on an inactive desktop. Never inject system input."""
import argparse
import ctypes as c
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import time
from desktop import Desktop, api, kernel
from fixtures import SIZES

WARM = 5
MEASURED = 31


class Memory(c.Structure):
    _fields_ = [("size", w.DWORD), ("faults", w.DWORD)] + [
        (field, c.c_size_t) for field in (
            "peak_working", "working", "peak_paged", "paged", "peak_nonpaged",
            "nonpaged", "pagefile", "peak_pagefile", "private")]


get_memory = api(c.WinDLL("psapi", use_last_error=True), "GetProcessMemoryInfo",
                 w.BOOL, w.HANDLE, c.POINTER(Memory), w.DWORD)
get_times = api(kernel, "GetProcessTimes", w.BOOL, w.HANDLE, *([c.POINTER(c.c_ulonglong)] * 4))


def sample(child):
    counters = Memory()
    counters.size = c.sizeof(counters)
    fields = [c.c_ulonglong() for _ in range(4)]
    if not get_memory(child.handle, c.byref(counters), counters.size):
        raise c.WinError(c.get_last_error())
    if not get_times(child.handle, *(c.byref(f) for f in fields)):
        raise c.WinError(c.get_last_error())
    cpu_ns = (fields[2].value + fields[3].value) * 100
    return (time.perf_counter_ns() - child.launched, counters.private, cpu_ns, counters.peak_pagefile)


def measure(desktop, app, directory, count, log, timeout):
    child = desktop.launch([app, directory], log, {"FOLIO_DESKTOP_BENCH_ENTRIES": str(count)})
    ready = None
    samples = []
    try:
        while child.running(20 if ready else 2):
            elapsed = time.perf_counter_ns() - child.launched
            if elapsed > timeout * 1_000_000_000:
                raise TimeoutError(f"No complete GPUI workload for {count} in {timeout}s")
            if not ready and b"FOLIO_READY" in log.read_bytes():
                ready = time.perf_counter_ns() - child.launched
            samples.append(sample(child))
        end = time.perf_counter_ns() - child.launched
        child.finish(0)
    finally:
        child.stop()

    lines = log.read_text(encoding="utf-8").splitlines()
    reports = [json.loads(line.split(" ", 1)[1]) for line in lines if line.startswith("FOLIO_RESULTS ")]
    if not ready or len(reports) != 1:
        raise ValueError(f"No validated render markers in {log}")
    report = reports[0]
    for metric in ("startup.main_to_list_ns", "navigation.first_visit_ns", "navigation.revisit_ns",
                   "view.filter_ns", "view.clear_filter_ns", "view.sort_ns", "preview.open_ns",
                   "thumbnails.load_ns", "input.selection_ns", "view.scroll_ns"):
        expected = 32 if metric in ("input.selection_ns", "view.scroll_ns") else 1
        if len(report[metric]) != expected or min(report[metric]) <= 0:
            raise ValueError(f"Bad measurement of {metric}")
    idle = [point for point in samples if 1_000_000_000 <= end - point[0] <= 5_000_000_000]
    if len(idle) < 2 or idle[-1][0] - idle[0][0] < 3_500_000_000:
        raise ValueError("Incomplete idle window")
    cpu = idle[-1][2] - idle[0][2]
    duration = idle[-1][0] - idle[0][0]
    return {
        "desktop": report, "launch_to_full_list_ns": ready,
        "idle_private_bytes": sum(point[1] for point in idle) / len(idle),
        "idle_process_cpu_ns": cpu, "idle_elapsed_ns": duration,
        "idle_machine_percent": 100 * cpu / duration / os.cpu_count(),
        "logical_cpus": os.cpu_count(),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--pilot", action="store_true")
    parser.add_argument("--sizes", type=int, nargs="+", choices=SIZES, default=SIZES)
    args = parser.parse_args()
    base = args.root.resolve()
    app = (args.binary or base / "build/release/folio.exe").resolve(strict=True)
    with Desktop() as desktop:
        for count in args.sizes:
            directory = (base / "data" / str(count) / "listing").resolve(strict=True)
            out = base / (("pilot-" if args.pilot else "probe-") + str(count))
            out.mkdir(exist_ok=False)
            with (out / "samples.jsonl").open("x", encoding="utf-8") as file:
                for index in range(1 if args.pilot else WARM + MEASURED):
                    measurements = measure(desktop, app, directory, count, out / f"{index:02}.log", 45)
                    row = {"entries": count, "trial": index, "warmup": index < WARM, **measurements}
                    file.write(json.dumps(row) + "\n")
                    file.flush()
                    print(f"{count} entries, process {index+1} completed", flush=True)


if __name__ == "__main__":
    main()
