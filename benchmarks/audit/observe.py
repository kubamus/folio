"""Observe the uninstrumented release build via UI Automation on its own desktop."""
import argparse
import json
from pathlib import Path
import time
from desktop import Desktop
from fixtures import SIZES
from probe import MEASURED, WARM


def wait_for_file(path, worker, seconds):
    deadline = time.monotonic() + seconds
    while not path.exists():
        if not worker.running(5) or time.monotonic() > deadline:
            raise RuntimeError(f"No {path.name}. See {path.parent / 'worker.log'}")


def measure(base, sizes, app, pilot):
    channel = base / ("uia-pilot" if pilot else "uia")
    channel.mkdir(exist_ok=False)
    with Desktop() as desktop:
        worker = desktop.launch([base / "build/release/folio-observer.exe", channel],
                                channel / "worker.log")
        try:
            wait_for_file(channel / "ready", worker, 20)
            for count in sizes:
                listing = (base / "data" / str(count) / "listing").resolve(strict=True)
                with (channel / f"{count}.jsonl").open("x", encoding="utf-8") as file:
                    for index in range(1 if pilot else WARM + MEASURED):
                        child = desktop.launch([app, listing], channel / f"{count}-{index}.log")
                        try:
                            trial = {"process": child.pid, "launch": child.launched,
                                     "binary": str(app), "entries": count}
                            temp = channel / "request.tmp"
                            temp.write_text(json.dumps(trial), encoding="utf-8")
                            temp.rename(channel / "request.json")
                            result = channel / "result.json"
                            wait_for_file(result, worker, 60)
                            record = json.loads(result.read_text(encoding="utf-8-sig"))
                            result.unlink()
                            child.finish(5)
                        finally:
                            child.stop()
                        if not record or min(record.values()) <= 0:
                            raise ValueError(f"Bad process metrics: {record}")
                        file.write(json.dumps({"entries": count, "trial": index,
                                               "warmup": index < WARM, **record}) + "\n")
                        file.flush()
                        print(f"{count} entries, process {index+1} completed", flush=True)
            (channel / "stop").touch()
            worker.finish(10)
        finally:
            worker.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/folio.exe"))
    parser.add_argument("--pilot", action="store_true")
    parser.add_argument("--sizes", type=int, nargs="+", choices=SIZES, default=SIZES)
    args = parser.parse_args()
    measure(args.root.resolve(), args.sizes, args.binary.resolve(strict=True), args.pilot)
