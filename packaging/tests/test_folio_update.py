"""Tests for packaging/updates/folio_update.py.

Run with: python -I packaging/tests/test_folio_update.py
Real Ed25519 keys are generated in temporary directories through OpenSSL 3, so
the signing and verification code is exercised end to end.
"""

from __future__ import annotations

import base64
import datetime as dt
import json
import os
import stat
import subprocess
import sys
sys.dont_write_bytecode = True  # keep the source tree clean
import tempfile
import unittest
from pathlib import Path

UPDATES_DIRECTORY = Path(__file__).resolve().parent.parent / "updates"
sys.path.insert(0, str(UPDATES_DIRECTORY))
import folio_update as fu  # noqa: E402

UTC = dt.timezone.utc
PUBLISHED = dt.datetime(2027, 1, 1, tzinfo=UTC)
NOW = dt.datetime(2027, 1, 10, tzinfo=UTC)
ARTIFACT_BYTES = b"pretend this is an installer\n"


def have_openssl3() -> bool:
    try:
        fu.find_openssl()
        return True
    except fu.UpdateError:
        return False


@unittest.skipUnless(have_openssl3(), "OpenSSL 3 is required")
class UpdateToolTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.scratch_object = tempfile.TemporaryDirectory()
        cls.scratch = Path(cls.scratch_object.name)
        cls.key = cls.scratch / "release.pem"
        cls.public_key = fu.generate_key(cls.key)
        cls.other_key = cls.scratch / "other.pem"
        cls.other_public_key = fu.generate_key(cls.other_key)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.scratch_object.cleanup()

    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(dir=self.scratch))
        self.artifact = self.work / "Folio-1.1.0-windows-x86_64.zip"
        self.artifact.write_bytes(ARTIFACT_BYTES)

    def make_manifest(self, version: str = "1.1.0", channel: str = "stable", valid_days: int = 30) -> bytes:
        return fu.build_manifest(
            version=version, channel=channel, published=PUBLISHED, valid_days=valid_days,
            artifacts=[("windows-x86_64", "https://updates.example.org/folio.zip", self.artifact)],
        )

    def signed(self, manifest: bytes | None = None, key: Path | None = None) -> tuple[bytes, str]:
        manifest = manifest if manifest is not None else self.make_manifest()
        return manifest, fu.sign_bytes(key or self.key, manifest)

    def verify(self, manifest: bytes, signature: str, **overrides):
        options = dict(
            public_key=self.public_key, manifest_bytes=manifest, signature_text=signature,
            current_version="1.0.0", platform="windows-x86_64", channel="stable", now=NOW,
            artifact_path=self.artifact,
        )
        options.update(overrides)
        return fu.verify_update(**options)

    # ------------------------------------------------------------- happy path
    def test_valid_update_is_accepted(self) -> None:
        manifest, signature = self.signed()
        artifact = self.verify(manifest, signature)
        self.assertEqual(artifact.url, "https://updates.example.org/folio.zip")

    def test_signature_matches_the_documented_construction(self) -> None:
        """An independent OpenSSL invocation must accept the signature, proving the spec in README.md."""
        manifest, signature = self.signed()
        message = self.work / "message"
        message.write_bytes(b"folio-update-manifest-v1\n" + manifest)
        raw_signature = self.work / "signature"
        raw_signature.write_bytes(base64.b64decode(signature))
        public_pem = self.work / "public.pem"
        subprocess.run([fu.find_openssl(), "pkey", "-in", str(self.key), "-pubout", "-out", str(public_pem)], check=True)
        subprocess.run(
            [fu.find_openssl(), "pkeyutl", "-verify", "-pubin", "-inkey", str(public_pem), "-rawin",
             "-in", str(message), "-sigfile", str(raw_signature)], check=True, capture_output=True)

    def test_signatures_are_deterministic_64_byte_ed25519(self) -> None:
        manifest = self.make_manifest()
        first, second = fu.sign_bytes(self.key, manifest), fu.sign_bytes(self.key, manifest)
        self.assertEqual(first, second)
        self.assertEqual(len(base64.b64decode(first)), 64)

    # ------------------------------------------------------- authenticity
    def test_tampered_manifest_is_rejected(self) -> None:
        manifest, signature = self.signed()
        tampered = manifest.replace(b"updates.example.org", b"evil.example.org")
        self.assertNotEqual(manifest, tampered)
        with self.assertRaisesRegex(fu.UpdateError, "signature is not valid"):
            self.verify(tampered, signature)

    def test_whitespace_change_is_rejected(self) -> None:
        """The signature covers the exact bytes, so there is no parsing ambiguity to exploit."""
        manifest, signature = self.signed()
        with self.assertRaises(fu.UpdateError):
            self.verify(manifest + b"\n", signature)

    def test_wrong_key_is_rejected(self) -> None:
        manifest, signature = self.signed(key=self.other_key)
        with self.assertRaisesRegex(fu.UpdateError, "signature is not valid"):
            self.verify(manifest, signature)

    def test_signature_without_the_context_prefix_is_rejected(self) -> None:
        manifest = self.make_manifest()
        message = self.work / "plain-message"
        message.write_bytes(manifest)
        raw = fu.run_openssl(["pkeyutl", "-sign", "-inkey", str(self.key), "-rawin", "-in", str(message)])
        with self.assertRaises(fu.UpdateError):
            self.verify(manifest, base64.b64encode(raw).decode())

    def test_malformed_signatures_and_keys_are_rejected(self) -> None:
        manifest, signature = self.signed()
        for bad_signature in ("", "not base64!!", base64.b64encode(b"short").decode()):
            with self.assertRaises(fu.UpdateError, msg=bad_signature):
                self.verify(manifest, bad_signature)
        for bad_key in ("", "AAAA", base64.b64encode(b"x" * 31).decode(), base64.b64encode(b"x" * 33).decode()):
            with self.assertRaises(fu.UpdateError, msg=bad_key):
                self.verify(manifest, signature, public_key=bad_key)

    def test_nothing_in_the_manifest_is_parsed_before_the_signature_is_checked(self) -> None:
        with self.assertRaisesRegex(fu.UpdateError, "signature is not valid"):
            self.verify(b"{ definitely not json", fu.sign_bytes(self.key, b"something else"))

    # ---------------------------------------------- freshness and rollback
    def test_older_and_equal_versions_are_not_offered(self) -> None:
        manifest, signature = self.signed(self.make_manifest(version="1.1.0"))
        for installed in ("1.1.0", "1.2.0", "2.0.0"):
            with self.assertRaises(fu.NotNewerError, msg=installed):
                self.verify(manifest, signature, current_version=installed)

    def test_version_comparison_is_numeric_not_textual(self) -> None:
        manifest, signature = self.signed(self.make_manifest(version="1.10.0"))
        self.verify(manifest, signature, current_version="1.9.0")
        manifest, signature = self.signed(self.make_manifest(version="1.9.0"))
        with self.assertRaises(fu.NotNewerError):
            self.verify(manifest, signature, current_version="1.10.0")

    def test_expired_manifest_is_rejected(self) -> None:
        manifest, signature = self.signed(self.make_manifest(valid_days=5))
        with self.assertRaisesRegex(fu.UpdateError, "expired"):
            self.verify(manifest, signature, now=PUBLISHED + dt.timedelta(days=5))
        self.verify(manifest, signature, now=PUBLISHED + dt.timedelta(days=5) - dt.timedelta(seconds=1))

    def test_manifest_from_the_future_is_rejected(self) -> None:
        manifest, signature = self.signed()
        with self.assertRaisesRegex(fu.UpdateError, "future"):
            self.verify(manifest, signature, now=PUBLISHED - dt.timedelta(hours=1))
        self.verify(manifest, signature, now=PUBLISHED - dt.timedelta(minutes=4))

    def test_other_channel_is_rejected(self) -> None:
        manifest, signature = self.signed(self.make_manifest(channel="beta"))
        with self.assertRaisesRegex(fu.UpdateError, "channel"):
            self.verify(manifest, signature)

    def test_missing_platform_is_rejected(self) -> None:
        manifest, signature = self.signed()
        with self.assertRaisesRegex(fu.UpdateError, "no artifact for macos-universal"):
            self.verify(manifest, signature, platform="macos-universal")

    # ------------------------------------------------------- the download
    def test_modified_artifact_is_rejected(self) -> None:
        manifest, signature = self.signed()
        self.artifact.write_bytes(ARTIFACT_BYTES.replace(b"pretend", b"PRETEND"))
        with self.assertRaisesRegex(fu.UpdateError, "SHA-256"):
            self.verify(manifest, signature)

    def test_truncated_or_extended_artifact_is_rejected(self) -> None:
        manifest, signature = self.signed()
        for content in (ARTIFACT_BYTES[:-1], ARTIFACT_BYTES + b"x"):
            self.artifact.write_bytes(content)
            with self.assertRaisesRegex(fu.UpdateError, "bytes"):
                self.verify(manifest, signature)

    # ---------------------------------------- validation of signed content
    def sign_document(self, mutate) -> tuple[bytes, str]:
        document = json.loads(self.make_manifest())
        mutate(document)
        return self.signed(json.dumps(document).encode())

    def assert_signed_document_rejected(self, mutate, pattern: str) -> None:
        manifest, signature = self.sign_document(mutate)
        with self.assertRaisesRegex(fu.UpdateError, pattern):
            self.verify(manifest, signature)

    def test_signed_but_invalid_content_is_still_rejected(self) -> None:
        artifact = lambda d: d["artifacts"][0]
        cases = {
            "schema": (lambda d: d.update(schema=2), "schema"),
            "plain http": (lambda d: artifact(d).update(url="http://updates.example.org/folio.zip"), "https"),
            "file url": (lambda d: artifact(d).update(url="file:///etc/passwd"), "https"),
            "javascript url": (lambda d: artifact(d).update(url="javascript:alert(1)"), "https"),
            "uppercase hash": (lambda d: artifact(d).update(sha256=artifact(d)["sha256"].upper()), "sha256"),
            "short hash": (lambda d: artifact(d).update(sha256="abc"), "sha256"),
            "zero size": (lambda d: artifact(d).update(size=0), "size"),
            "boolean size": (lambda d: artifact(d).update(size=True), "size"),
            "unknown platform": (lambda d: artifact(d).update(platform="plan9"), "platform"),
            "duplicate platform": (lambda d: d["artifacts"].append(dict(artifact(d))), "twice"),
            "no artifacts": (lambda d: d.update(artifacts=[]), "artifacts"),
            "bad version": (lambda d: d.update(version="1.2"), "version"),
            "leading zero version": (lambda d: d.update(version="01.2.3"), "version"),
            "prerelease version": (lambda d: d.update(version="1.2.3-beta"), "version"),
            "bad timestamp": (lambda d: d.update(published="yesterday"), "published"),
            "expires before published": (lambda d: d.update(expires=d["published"]), "later"),
            "bad channel": (lambda d: d.update(channel="Stable!"), "channel"),
        }
        for name, (mutate, pattern) in cases.items():
            with self.subTest(name):
                self.assert_signed_document_rejected(mutate, pattern)

    def test_duplicate_json_keys_are_rejected(self) -> None:
        text = self.make_manifest().decode().replace('"version": "1.1.0",', '"version": "1.1.0", "version": "9.9.9",')
        manifest, signature = self.signed(text.encode())
        with self.assertRaisesRegex(fu.UpdateError, "repeats"):
            self.verify(manifest, signature)

    def test_manifest_builder_refuses_to_write_an_invalid_manifest(self) -> None:
        with self.assertRaises(fu.UpdateError):
            fu.build_manifest(version="1.0.0", channel="stable", published=PUBLISHED, valid_days=1,
                              artifacts=[("windows-x86_64", "http://insecure.example.org/a.zip", self.artifact)])

    # ---------------------------------------------------------- key hygiene
    def test_keygen_never_overwrites_a_key(self) -> None:
        with self.assertRaises(FileExistsError):
            fu.generate_key(self.key)

    @unittest.skipIf(os.name == "nt", "POSIX permission bits")
    def test_private_key_is_owner_only(self) -> None:
        self.assertEqual(stat.S_IMODE(self.key.stat().st_mode), 0o600)

    def test_public_key_command_matches_keygen_and_leaks_nothing_private(self) -> None:
        self.assertEqual(fu.raw_public_key(self.key), self.public_key)
        self.assertEqual(len(base64.b64decode(self.public_key)), 32)
        self.assertNotIn("PRIVATE", self.public_key)

    def test_a_non_ed25519_key_is_rejected(self) -> None:
        rsa = self.work / "rsa.pem"
        subprocess.run([fu.find_openssl(), "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(rsa)],
                       check=True, capture_output=True)
        with self.assertRaisesRegex(fu.UpdateError, "Ed25519"):
            fu.raw_public_key(rsa)

    # ------------------------------------------------- command line + vector
    def run_cli(self, *arguments: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-I", str(UPDATES_DIRECTORY / "folio_update.py"), *arguments],
                              capture_output=True, text=True, check=False)

    def test_command_line_round_trip_and_exit_codes(self) -> None:
        manifest_path, signature_path = self.work / "manifest.json", self.work / "manifest.json.sig"
        result = self.run_cli("manifest", "--version", "1.1.0", "--published", "2027-01-01T00:00:00Z",
                              "--artifact", f"windows-x86_64=https://updates.example.org/f.zip={self.artifact}",
                              "--output", str(manifest_path))
        self.assertEqual(result.returncode, 0, result.stderr)
        result = self.run_cli("sign", "--private-key", str(self.key), "--manifest", str(manifest_path), "--output", str(signature_path))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(b"\r", signature_path.read_bytes(), "signature files must use LF on every OS")
        common = ["verify", "--public-key", self.public_key, "--manifest", str(manifest_path), "--signature", str(signature_path),
                  "--platform", "windows-x86_64", "--now", "2027-01-10T00:00:00Z"]
        self.assertEqual(self.run_cli(*common, "--current-version", "1.0.0", "--artifact", str(self.artifact)).returncode, 0)
        self.assertEqual(self.run_cli(*common, "--current-version", "1.1.0").returncode, fu.EXIT_NOT_NEWER)
        self.artifact.write_bytes(b"changed")
        rejected = self.run_cli(*common, "--current-version", "1.0.0", "--artifact", str(self.artifact))
        self.assertEqual(rejected.returncode, fu.EXIT_REJECTED)
        self.assertIn("REJECTED", rejected.stderr)

    def test_private_key_is_never_accepted_as_an_argument_value(self) -> None:
        result = self.run_cli("sign", "--manifest", str(self.work / "none"), "--output", str(self.work / "x"))
        self.assertEqual(result.returncode, fu.EXIT_REJECTED)
        self.assertIn("--private-key PATH", result.stderr)

    def test_published_conformance_vector_verifies(self) -> None:
        """The files in updates/test-vectors let an independent client prove it matches this tool."""
        vector = UPDATES_DIRECTORY / "test-vectors"
        manifest = (vector / "manifest.json").read_bytes()
        signature = (vector / "manifest.json.sig").read_text(encoding="ascii")
        public_key = (vector / "public-key.b64").read_text(encoding="ascii").strip()
        common = dict(public_key=public_key, signature_text=signature, current_version="1.9.9", channel="stable",
                      now=dt.datetime(2027, 2, 1, tzinfo=UTC), artifact_path=vector / "artifact.bin")
        for platform in ("windows-x86_64", "macos-universal"):
            self.assertTrue(fu.verify_update(manifest_bytes=manifest, platform=platform, **common).url.startswith("https://"))
        with self.assertRaises(fu.UpdateError):
            fu.verify_update(manifest_bytes=manifest.replace(b"2.0.0", b"9.0.0"), platform="windows-x86_64", **common)
        with self.assertRaises(fu.UpdateError):  # a different artifact
            fu.verify_update(manifest_bytes=manifest, platform="windows-x86_64", **{**common, "artifact_path": vector / "manifest.json"})


if __name__ == "__main__":
    unittest.main(verbosity=2)
