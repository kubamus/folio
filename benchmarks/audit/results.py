"""Pack raw evidence and compute the report statistics from the same samples."""
import argparse
import hashlib
import json
import math
from pathlib import Path
from statistics import median

SIZES = (1000, 10000, 100000)
MIB = 1024**2
WARMUPS = 5
MEASURED = 31


def identity(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return {"size_bytes": path.stat().st_size, "sha256": digest.hexdigest()}


def load(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def read_rows(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines()]


def collect(base, app):
    payload = {
        "warmups": WARMUPS,
        "measured": MEASURED,
        "percentile": "nearest rank, one based ceil(p * n)",
        "files": {"app": identity(app), "probe": identity(base / "build/release/folio.exe"),
                  "application_lock": identity(Path("Cargo.lock"))},
        "manifest": load(base / "data/manifest.json"),
        "inventory": load(base / "inventory.json"),
        "confirmation": load(base / "confirmation.json"),
        "runs": {},
    }
    for n in SIZES:
        payload["runs"][str(n)] = {
            "core": read_rows(base / f"core-{n}.jsonl"),
            "probe": read_rows(base / f"probe-{n}/samples.jsonl"),
            "uia": read_rows(base / f"uia/{n}.jsonl"),
        }
    return payload


def validate(payload):
    if (payload["warmups"], payload["measured"]) != (WARMUPS, MEASURED):
        raise ValueError("Incompatible repetition counts")
    for n in SIZES:
        runs = payload["runs"][str(n)]
        for source in ("core", "probe", "uia"):
            rows = runs[source]
            if len(rows) != WARMUPS + MEASURED:
                raise ValueError(f"{n}: {source} has {len(rows)} trials")
            for trial, row in enumerate(rows):
                if (row["entries"], row["trial"], row["warmup"]) != (n, trial, trial < WARMUPS):
                    raise ValueError(f"{n}: unexpected {source} trial {trial}")
                if source == "probe":
                    for key, times in row["desktop"].items():
                        expected = 32 if key in ("input.selection_ns", "view.scroll_ns") else 1
                        if len(times) != expected or min(times) <= 0:
                            raise ValueError(f"{n}: invalid {key} at {trial}")
                    if row["idle_private_bytes"] <= 0 or row["idle_elapsed_ns"] < 3_500_000_000:
                        raise ValueError("Incomplete idle measurement")
                else:
                    if any(value <= 0 for key, value in row.items() if key.endswith("_ns")):
                        raise ValueError(f"Invalid {source} timing")
                    if source == "core" and row["first_ns"] > row["complete_ns"]:
                        raise ValueError("Invalid directory timing order")
                    if source == "uia" and row["file_row_ns"] > row["complete_ui_ns"]:
                        raise ValueError("First row observed after complete listing")


def values(payload, n):
    runs = payload["runs"][str(n)]
    core = runs["core"][WARMUPS:]
    uia = runs["uia"][WARMUPS:]
    probe = runs["probe"][WARMUPS:]
    result = {}
    for rows in (core, uia):
        for key in rows[0]:
            if key.endswith("_ns"):
                result[key[:-3] + "_ms"] = [row[key] / 1e6 for row in rows]
    for key in probe[0]["desktop"]:
        result[key[:-3] + "_ms"] = [median(row["desktop"][key]) / 1e6 for row in probe]
    result["launch_to_full_list_ms"] = [row["launch_to_full_list_ns"] / 1e6 for row in probe]
    result["idle_mib"] = [row["idle_private_bytes"] / MIB for row in probe]
    result["loaded_mib"] = [row["private_loaded_bytes"] / MIB for row in uia]
    result["peak_mib"] = [row["peak_commit_bytes"] / MIB for row in uia]
    result["cpu_pct"] = [row["idle_machine_percent"] for row in probe]
    result["jump_rate"] = [32e9 / sum(row["desktop"]["view.scroll_ns"]) for row in probe]
    return result


def summarize(payload):
    validate(payload)
    summary = {}
    for n in SIZES:
        for name, unsorted in values(payload, n).items():
            data = sorted(unsorted)
            if len(data) != MEASURED or not all(math.isfinite(x) and x >= 0 for x in data):
                raise ValueError(f"{name} has invalid samples")
            summary.setdefault(name, {})[n] = [median(data), data[math.ceil(0.95 * len(data)) - 1]]
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("path", type=Path, help="Run directory or existing results JSON")
    parser.add_argument("--save", type=Path, help="New archive file. Existing results are never overwritten.")
    parser.add_argument("--binary", type=Path, default=Path("target/release/folio.exe"))
    args = parser.parse_args()
    payload = collect(args.path, args.binary) if args.path.is_dir() else load(args.path)
    summary = summarize(payload)
    if args.save:
        with args.save.open("x", encoding="utf-8") as output:
            json.dump(payload, output, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
            output.write("\n")
    print("Median / P95 for 1,000, 10,000 and 100,000 entries")
    for name, sizes in summary.items():
        print(f"{name:30}", "   ".join(f"{p50:.4f} / {p95:.4f}" for p50, p95 in sizes.values()))
