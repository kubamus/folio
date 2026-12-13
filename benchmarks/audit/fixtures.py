"""Create a new, reusable dataset. No overwrites and no dependency on Folio."""
import hashlib
import json
from pathlib import Path
import struct
import sys
import zlib

SIZES = (1_000, 10_000, 100_000)
VERSION = "folio-audit-v1"


def preview_bytes():
    # A minimal, deterministic opaque 800 x 600 RGBA PNG. No external codecs.
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    header = struct.pack(">IIBBBBB", 800, 600, 8, 6, 0, 0, 0)
    pixels = (b"\0" + bytes((36, 90, 178, 255)) * 800) * 600
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(pixels, 6)) + chunk(b"IEND", b""))


def create(base):
    dataset = base / "data"
    dataset.mkdir(parents=True, exist_ok=False)
    payload = bytes(range(256)) * 4096
    image = preview_bytes()
    manifest = {
        "version": VERSION,
        "sizes": SIZES,
        "image_sha256": hashlib.sha256(image).hexdigest(),
        "payload_sha256": hashlib.sha256(payload).hexdigest(),
        "trees": {},
    }
    for count in SIZES:
        root = dataset / str(count)
        directory = root / "listing"
        nested = directory / "folder"
        nested.mkdir(parents=True)
        (root / "work").mkdir()
        digest = hashlib.sha256()

        def file(relative, data):
            with (directory / relative).open("xb") as stream:
                stream.write(data)
            digest.update(relative.encode("utf-8") + b"\0" + hashlib.sha256(data).digest())

        for number in range(32):
            file(f"folder/child-{number:02}", b"fixture")
        for number in range(20):
            file(f"match-{number:02}.txt", b"match")
        for number in range(count - 22):
            file(f"other-{number:07}", payload if number == 0 else b"")
        file("z-image.png", image)
        if sum(1 for _ in directory.iterdir()) != count:
            raise RuntimeError(f"Incorrect fixture size at {directory}")
        manifest["trees"][str(count)] = digest.hexdigest()
        print(f"Generated {count:,} items in {directory}", flush=True)

    (dataset / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    create(Path(sys.argv[1]).resolve())
