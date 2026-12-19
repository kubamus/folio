#!/usr/bin/env python3
"""Release-side tooling for Folio's authenticated update manifests.

Subcommands
    keygen       create an Ed25519 signing key (private PEM file + public key text)
    public-key   print the public key of an existing signing key
    manifest     describe release artifacts (URL, SHA-256, size) in a manifest
    sign         sign a manifest with the private key
    verify       the reference verifier: signature, expiry, channel, version,
                 platform and (optionally) the downloaded artifact itself

The format and the rules a client must follow are in README.md next to this file.
The Ed25519 operations are delegated to the OpenSSL 3 command line, because the
Python standard library has no Ed25519. Set FOLIO_OPENSSL to choose a binary.

Exit status: 0 success, 1 rejected or failed, 2 usage error, 3 verified but no newer version.
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1

# Prepended to the manifest bytes before signing, so a signature made for some
# other purpose (or another file format) can never be replayed as a manifest.
SIGNATURE_CONTEXT = b"folio-update-manifest-v1\n"

# DER prefix of an Ed25519 SubjectPublicKeyInfo. Its length is a multiple of 3,
# so base64(prefix) + base64(raw 32-byte key) is base64(SubjectPublicKeyInfo).
ED25519_SPKI_BASE64_PREFIX = "MCowBQYDK2VwAyEA"

KNOWN_PLATFORMS = frozenset({"windows-x86_64", "macos-universal"})
CLOCK_SKEW = dt.timedelta(minutes=5)
EXIT_REJECTED = 1
EXIT_NOT_NEWER = 3


class UpdateError(Exception):
    """The manifest, signature or artifact must not be trusted."""


class NotNewerError(Exception):
    """The manifest is genuine but offers nothing newer than the installed version."""


@dataclass(frozen=True)
class Artifact:
    platform: str
    url: str
    sha256: str
    size: int


@dataclass(frozen=True)
class Manifest:
    channel: str
    version: tuple[int, int, int]
    published: dt.datetime
    expires: dt.datetime
    artifacts: dict[str, Artifact]


# ---------------------------------------------------------------- OpenSSL ----

def find_openssl() -> str:
    candidate = os.environ.get("FOLIO_OPENSSL") or shutil.which("openssl")
    if not candidate:
        raise UpdateError("OpenSSL 3 is required but 'openssl' was not found (set FOLIO_OPENSSL).")
    result = subprocess.run([candidate, "version"], capture_output=True, text=True, check=False)
    if not result.stdout.startswith("OpenSSL 3"):
        raise UpdateError(
            f"OpenSSL 3 is required for Ed25519 signing; found '{result.stdout.strip() or 'unknown'}'. "
            "Install it (for example from Homebrew) and set FOLIO_OPENSSL."
        )
    return candidate


def run_openssl(arguments: list[str], *, input_bytes: bytes | None = None) -> bytes:
    result = subprocess.run([find_openssl(), *arguments], input=input_bytes, capture_output=True, check=False)
    if result.returncode != 0:
        # OpenSSL never prints key material in its errors, but keep the output short.
        detail = result.stderr.decode(errors="replace").strip().splitlines()[:3]
        raise UpdateError("openssl " + arguments[0] + " failed: " + " | ".join(detail))
    return result.stdout


def raw_public_key(private_key_path: Path) -> str:
    spki = run_openssl(["pkey", "-in", str(private_key_path), "-pubout", "-outform", "DER"])
    if len(spki) != 44 or not spki.startswith(base64.b64decode(ED25519_SPKI_BASE64_PREFIX)):
        raise UpdateError(f"{private_key_path} is not an Ed25519 private key.")
    return base64.b64encode(spki[-32:]).decode("ascii")


def public_key_pem(raw_public_key_base64: str) -> bytes:
    try:
        raw = base64.b64decode(raw_public_key_base64.strip(), validate=True)
    except ValueError as error:
        raise UpdateError("The public key is not valid base64.") from error
    if len(raw) != 32:
        raise UpdateError("The public key must be a raw 32-byte Ed25519 key, base64 encoded.")
    body = ED25519_SPKI_BASE64_PREFIX + base64.b64encode(raw).decode("ascii")
    return f"-----BEGIN PUBLIC KEY-----\n{body}\n-----END PUBLIC KEY-----\n".encode("ascii")


# ------------------------------------------------------------- keys & sign ----

def generate_key(private_key_path: Path) -> str:
    """Writes a new private key (mode 0600, never overwriting) and returns the public key."""
    pem = run_openssl(["genpkey", "-algorithm", "ED25519"])
    # O_EXCL: refuse to replace an existing key; the mode is set at creation, so
    # the key is never readable by others, not even briefly.
    descriptor = os.open(private_key_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as key_file:
        key_file.write(pem)
    return raw_public_key(private_key_path)


def sign_bytes(private_key_path: Path, manifest_bytes: bytes) -> str:
    with tempfile.TemporaryDirectory() as scratch:
        message_path = Path(scratch) / "message"
        message_path.write_bytes(SIGNATURE_CONTEXT + manifest_bytes)
        signature = run_openssl(
            ["pkeyutl", "-sign", "-inkey", str(private_key_path), "-rawin", "-in", str(message_path)]
        )
    if len(signature) != 64:
        raise UpdateError("Unexpected signature length; is the key an Ed25519 key?")
    return base64.b64encode(signature).decode("ascii")


def verify_signature(public_key_base64: str, manifest_bytes: bytes, signature_text: str) -> None:
    try:
        signature = base64.b64decode(signature_text.strip(), validate=True)
    except ValueError as error:
        raise UpdateError("The signature is not valid base64.") from error
    if len(signature) != 64:
        raise UpdateError("The signature must be exactly 64 bytes.")
    with tempfile.TemporaryDirectory() as scratch:
        scratch_path = Path(scratch)
        (scratch_path / "public.pem").write_bytes(public_key_pem(public_key_base64))
        (scratch_path / "message").write_bytes(SIGNATURE_CONTEXT + manifest_bytes)
        (scratch_path / "signature").write_bytes(signature)
        try:
            run_openssl([
                "pkeyutl", "-verify", "-pubin", "-inkey", str(scratch_path / "public.pem"),
                "-rawin", "-in", str(scratch_path / "message"), "-sigfile", str(scratch_path / "signature"),
            ])
        except UpdateError as error:
            raise UpdateError("The manifest signature is not valid for this public key.") from error


# ---------------------------------------------------------------- manifest ----

def parse_timestamp(text: Any, field: str) -> dt.datetime:
    if not isinstance(text, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", text):
        raise UpdateError(f"'{field}' must be a UTC timestamp like 2027-01-31T12:00:00Z.")
    return dt.datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)


def parse_version(text: Any, field: str = "version") -> tuple[int, int, int]:
    if not isinstance(text, str) or not re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", text):
        raise UpdateError(f"'{field}' must look like 1.2.3.")
    major, minor, patch = (int(part) for part in text.split("."))
    return (major, minor, patch)


def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise UpdateError(f"The manifest repeats the key '{key}'.")
        result[key] = value
    return result


def parse_manifest(manifest_bytes: bytes) -> Manifest:
    """Parses and validates manifest bytes. Call only after the signature has been verified."""
    try:
        document = json.loads(manifest_bytes.decode("utf-8"), object_pairs_hook=reject_duplicate_keys)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise UpdateError(f"The manifest is not valid JSON: {error}") from error
    if not isinstance(document, dict):
        raise UpdateError("The manifest must be a JSON object.")
    if document.get("schema") != SCHEMA_VERSION:
        raise UpdateError(f"Unsupported manifest schema {document.get('schema')!r}; expected {SCHEMA_VERSION}.")

    channel = document.get("channel")
    if not isinstance(channel, str) or not re.fullmatch(r"[a-z][a-z0-9-]{0,31}", channel):
        raise UpdateError("'channel' must be a short lowercase name such as 'stable'.")

    raw_artifacts = document.get("artifacts")
    if not isinstance(raw_artifacts, list) or not raw_artifacts:
        raise UpdateError("'artifacts' must be a non-empty list.")
    artifacts: dict[str, Artifact] = {}
    for item in raw_artifacts:
        if not isinstance(item, dict):
            raise UpdateError("Every artifact must be an object.")
        platform, url, sha256, size = (item.get(name) for name in ("platform", "url", "sha256", "size"))
        if platform not in KNOWN_PLATFORMS:
            raise UpdateError(f"Unknown platform {platform!r}.")
        if platform in artifacts:
            raise UpdateError(f"Platform {platform!r} appears twice.")
        if not isinstance(url, str) or not re.fullmatch(r"https://[^\s/]+/\S*", url):
            raise UpdateError(f"The URL for {platform} must be an https:// URL.")
        if not isinstance(sha256, str) or not re.fullmatch(r"[0-9a-f]{64}", sha256):
            raise UpdateError(f"The sha256 for {platform} must be 64 lowercase hexadecimal characters.")
        if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
            raise UpdateError(f"The size for {platform} must be a positive integer.")
        artifacts[platform] = Artifact(platform, url, sha256, size)

    published = parse_timestamp(document.get("published"), "published")
    expires = parse_timestamp(document.get("expires"), "expires")
    if expires <= published:
        raise UpdateError("'expires' must be later than 'published'.")
    return Manifest(channel, parse_version(document.get("version")), published, expires, artifacts)


def sha256_of_file(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def build_manifest(
    *, version: str, channel: str, published: dt.datetime, valid_days: int, artifacts: list[tuple[str, str, Path]]
) -> bytes:
    parse_version(version)
    entries = []
    for platform, url, path in artifacts:
        digest, size = sha256_of_file(path)
        entries.append({"platform": platform, "url": url, "sha256": digest, "size": size})
    document = {
        "schema": SCHEMA_VERSION,
        "channel": channel,
        "version": version,
        "published": published.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "expires": (published + dt.timedelta(days=valid_days)).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "artifacts": entries,
    }
    text = json.dumps(document, indent=2) + "\n"
    manifest_bytes = text.encode("utf-8")
    parse_manifest(manifest_bytes)  # never write a manifest the verifier would reject
    return manifest_bytes


# ------------------------------------------------------------------ verify ----

def verify_update(
    *,
    public_key: str,
    manifest_bytes: bytes,
    signature_text: str,
    current_version: str,
    platform: str,
    channel: str,
    now: dt.datetime,
    artifact_path: Path | None = None,
) -> Artifact:
    """The order matters: nothing in the manifest is looked at before its signature is verified."""
    verify_signature(public_key, manifest_bytes, signature_text)
    manifest = parse_manifest(manifest_bytes)

    if manifest.channel != channel:
        raise UpdateError(f"The manifest is for channel '{manifest.channel}', not '{channel}'.")
    if now >= manifest.expires:
        raise UpdateError(f"The manifest expired at {manifest.expires:%Y-%m-%dT%H:%M:%SZ}; refusing a possibly stale update.")
    if manifest.published > now + CLOCK_SKEW:
        raise UpdateError("The manifest claims to be published in the future; check the system clock.")
    if platform not in manifest.artifacts:
        raise UpdateError(f"The manifest has no artifact for {platform}.")
    if manifest.version <= parse_version(current_version, "current version"):
        raise NotNewerError(
            f"Version {'.'.join(map(str, manifest.version))} is not newer than {current_version}."
        )

    artifact = manifest.artifacts[platform]
    if artifact_path is not None:
        digest, size = sha256_of_file(artifact_path)
        if size != artifact.size:
            raise UpdateError(f"The artifact is {size} bytes but the manifest says {artifact.size}.")
        if digest != artifact.sha256:
            raise UpdateError("The artifact's SHA-256 does not match the manifest.")
    return artifact


# --------------------------------------------------------------------- CLI ----

def read_public_key(value: str) -> str:
    candidate = Path(value)
    return candidate.read_text(encoding="utf-8").strip() if candidate.is_file() else value.strip()


def private_key_argument(arguments: argparse.Namespace) -> Path:
    # Only a path is accepted: key material must never travel on a command line.
    chosen = arguments.private_key or os.environ.get("FOLIO_UPDATE_SIGNING_KEY_FILE")
    if not chosen:
        raise UpdateError("Give --private-key PATH or set FOLIO_UPDATE_SIGNING_KEY_FILE.")
    return Path(chosen)


def parse_artifact_option(text: str) -> tuple[str, str, Path]:
    parts = text.split("=", 2)
    if len(parts) != 3:
        raise argparse.ArgumentTypeError("use PLATFORM=URL=FILE, for example windows-x86_64=https://example.org/a.zip=a.zip")
    return parts[0], parts[1], Path(parts[2])


def parse_arguments(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    keygen = commands.add_parser("keygen", help="create a signing key")
    keygen.add_argument("--private-key", type=Path, required=True, help="new file for the private key (must not exist)")

    public = commands.add_parser("public-key", help="print the public key")
    public.add_argument("--private-key", type=Path)

    manifest = commands.add_parser("manifest", help="create a manifest from release artifacts")
    manifest.add_argument("--version", required=True)
    manifest.add_argument("--channel", default="stable")
    manifest.add_argument("--published", help="UTC timestamp; default is now")
    manifest.add_argument("--valid-days", type=int, default=30, help="how long clients may trust the manifest (default 30)")
    manifest.add_argument("--artifact", type=parse_artifact_option, action="append", required=True, metavar="PLATFORM=URL=FILE")
    manifest.add_argument("--output", type=Path, required=True)

    sign = commands.add_parser("sign", help="sign a manifest")
    sign.add_argument("--private-key", type=Path)
    sign.add_argument("--manifest", type=Path, required=True)
    sign.add_argument("--output", type=Path, required=True, help="signature file, conventionally <manifest>.sig")

    verify = commands.add_parser("verify", help="verify a manifest (reference client behaviour)")
    verify.add_argument("--public-key", required=True, help="raw base64 key, or a file containing it")
    verify.add_argument("--manifest", type=Path, required=True)
    verify.add_argument("--signature", type=Path, required=True)
    verify.add_argument("--current-version", required=True)
    verify.add_argument("--platform", required=True, choices=sorted(KNOWN_PLATFORMS))
    verify.add_argument("--channel", default="stable")
    verify.add_argument("--artifact", type=Path, help="downloaded file to check against the manifest")
    verify.add_argument("--now", help="UTC timestamp to use instead of the clock (for tests)")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    arguments = parse_arguments(argv)
    try:
        if arguments.command == "keygen":
            print(generate_key(arguments.private_key))
            print(f"Private key written to {arguments.private_key}. Keep it offline or in a secret store; "
                  "the line above is the public key to embed in Folio.", file=sys.stderr)
        elif arguments.command == "public-key":
            print(raw_public_key(private_key_argument(arguments)))
        elif arguments.command == "manifest":
            published = parse_timestamp(arguments.published, "published") if arguments.published else \
                dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
            manifest_bytes = build_manifest(
                version=arguments.version, channel=arguments.channel, published=published,
                valid_days=arguments.valid_days, artifacts=arguments.artifact,
            )
            arguments.output.write_bytes(manifest_bytes)
            print(f"Wrote {arguments.output}")
        elif arguments.command == "sign":
            signature = sign_bytes(private_key_argument(arguments), arguments.manifest.read_bytes())
            arguments.output.write_bytes(signature.encode("ascii") + b"\n")  # LF on every OS
            print(f"Wrote {arguments.output}")
        elif arguments.command == "verify":
            now = parse_timestamp(arguments.now, "now") if arguments.now else dt.datetime.now(dt.timezone.utc)
            artifact = verify_update(
                public_key=read_public_key(arguments.public_key),
                manifest_bytes=arguments.manifest.read_bytes(),
                signature_text=arguments.signature.read_text(encoding="ascii"),
                current_version=arguments.current_version, platform=arguments.platform,
                channel=arguments.channel, now=now, artifact_path=arguments.artifact,
            )
            print(f"OK: update available for {arguments.platform}: {artifact.url}")
    except NotNewerError as error:
        print(f"No update: {error}", file=sys.stderr)
        return EXIT_NOT_NEWER
    except (UpdateError, OSError) as error:
        print(f"REJECTED: {error}", file=sys.stderr)
        return EXIT_REJECTED
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
