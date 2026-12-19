# Authenticated updates

An update is trusted only if a **manifest signed with Folio's offline update key** says so, and the downloaded file matches that manifest. Transport security (HTTPS) is required but is not what makes an update trustworthy: a compromised download server or CDN can serve any file, but cannot produce a valid signature.

Layers, outermost first:

1. **Manifest signature** (Ed25519, this document): proves the release team approved this exact list of files and versions.
2. **Artifact SHA-256 and size** from the signed manifest: proves the download is the approved file.
3. **Operating-system signature** (Authenticode / Developer ID plus notarization): proves the installer comes from Folio's publisher and satisfies the OS. It is checked by the OS and, for the staged file, by the updater before launching it.

## Status

| Part | State |
|---|---|
| Format, signing tool, reference verifier (`folio_update.py`) | Done, tested with real keys |
| Conformance vector for client implementers ([test-vectors/](test-vectors)) | Done |
| Updater inside Folio ([`crates/folio/src/updates.rs`](../../crates/folio/src/updates.rs)) | Implemented and tested offline against the vector; **not yet run against a real server, a real signed installer, or on macOS**. Rollback is not implemented. See [Client implementation](#client-implementation). |

## Client implementation

`updates::start()` runs only in a release build configured with all of these environment variables at compile time; without any one of them it does nothing (fail closed). A placeholder endpoint (`*.invalid`, `*.example`, `example.com`, `localhost`, an IP address) counts as not configured.

| Variable | Meaning |
|---|---|
| `FOLIO_UPDATE_ENDPOINT` | `https://` base URL, no credentials or query |
| `FOLIO_UPDATE_PUBLIC_KEY` | the base64 public key printed by `keygen` |
| `FOLIO_UPDATE_PUBLISHER` | Windows: common name of the Authenticode signing certificate. macOS: the Apple Team ID |
| `FOLIO_UPDATE_CHANNEL` | optional, default `stable` |

The server layout is fixed by the client. For channel `stable`, platform `windows-x86_64` and running version `1.0.0` it fetches

```
<endpoint>/stable/windows-x86_64/1.0.0/manifest.json
<endpoint>/stable/windows-x86_64/1.0.0/manifest.json.sig
```

The request path contains the channel, platform and running version. Publish the same pair under every path that should see the update (or serve them from one file with a rewrite rule). The artifact URL in the manifest may be anywhere on HTTPS.

What differs from, or goes beyond, the checklist below:

- **The artifact must be launchable.** The manifest entry for Windows must be the signed per-user `*-setup.exe`, and for macOS the notarized `.dmg`; a zip cannot be handed to the system installer and is not what the updater stages. Windows runs the setup program; macOS opens the disk image so the user can replace the app.
- **Step 5 uses "not older than" for the persisted version**, not "strictly greater". The persisted version is the newest *staged* one, written only after a download verified; allowing equality lets a failed or lost staging be retried and cannot downgrade anything. Strictly newer than the *running* version is still required.
- **Step 7, Windows:** `Get-AuthenticodeSignature` must report `Valid`, the signer common name must equal `FOLIO_UPDATE_PUBLISHER`, and the file version must be the manifest version (`1.2.0` or `1.2.0.0`). The installer embeds the release version through `VersionInfoVersion`.
- **Step 7, macOS:** `codesign --verify --strict`, `spctl --assess --type open --context context:primary-signature`, and the `TeamIdentifier` must equal `FOLIO_UPDATE_PUBLISHER`. The version inside the disk image is not read; the version is bound only by the signed manifest and hash.
- **Step 8 is only partly done.** Installing happens only after the user agrees, and the staged file is re-hashed and re-verified immediately before it is started. Keeping the previous version and restoring it if the new one does not start is left to the installer; Folio does not do it.
- **Rotation:** the client trusts exactly one compiled-in key. A key set (as suggested under *Key management*) is not implemented.
- The staged installer lives in `<local app data>\Folio\updates` (`~/Library/Application Support/Folio/updates` on macOS). On macOS the client refuses a group- or world-writable folder; on Windows it relies on the per-user profile's permissions.

## Files published per release

- `manifest.json`: the manifest, exactly the bytes that were signed.
- `manifest.json.sig`: base64 of the 64-byte signature, one line, LF ending.
- The artifacts the manifest lists, on HTTPS URLs.

Publish artifacts first and the manifest and signature **last**, so a client never sees a manifest that points at a missing file.

## Manifest format (schema 1)

```json
{
  "schema": 1,
  "channel": "stable",
  "version": "1.1.0",
  "published": "2027-01-01T00:00:00Z",
  "expires": "2027-01-31T00:00:00Z",
  "artifacts": [
    { "platform": "windows-x86_64", "url": "https://…/Folio-1.1.0-windows-x86_64-setup.exe", "sha256": "<64 lowercase hex>", "size": 12345678 },
    { "platform": "macos-universal", "url": "https://…/Folio-1.1.0-macos-universal.dmg", "sha256": "…", "size": 23456789 }
  ]
}
```

- `version` is `MAJOR.MINOR.PATCH` with no leading zeros and no suffix; compare numerically.
- Timestamps are UTC `YYYY-MM-DDTHH:MM:SSZ`. `expires` is a **freshness limit**: a client refuses an expired manifest so an attacker cannot keep serving an old one that hides a newer release. Publish a fresh manifest (even with the same version) before the old one expires; the tool defaults to 30 days.
- `platform` is `windows-x86_64` or `macos-universal`; each appears at most once.
- URLs must be `https://`. `sha256` is lowercase hex. `size` is a positive integer number of bytes.
- Unknown keys are ignored by the verifier today; duplicate keys are an error.

## Signature construction

```
signature = Ed25519-sign( privateKey, "folio-update-manifest-v1\n" || manifest.json bytes )
```

The signature covers the raw file bytes (no JSON canonicalisation, so there is nothing to disagree about), prefixed with a fixed context string so that a signature produced for anything else can never be accepted as a manifest. Ed25519 is the pure variant (RFC 8032), deterministic, 64 bytes. The public key is the raw 32 bytes, stored as base64 (44 characters).

## What a client must do

In this order. Stop at the first failure and keep the installed version running.

1. Fetch `manifest.json` and `manifest.json.sig` over HTTPS (certificate errors are fatal; no fallback to HTTP, no redirects to HTTP).
2. Verify the signature over the exact fetched bytes with the **public key compiled into Folio**. Do not parse, log or act on any manifest field before this succeeds. Use a maintained Ed25519 implementation (for Rust, `ed25519-dalek` or `ring`), not a hand-written one.
3. Parse and validate strictly: `schema == 1`, channel equals the user's channel, platform entry exists, HTTPS URL, well-formed hash and size. Reject duplicate JSON keys.
4. Reject if now ≥ `expires`, or `published` is more than 5 minutes in the future.
5. Require `version` strictly greater than the running version **and** than the highest version this machine has ever accepted (persist it), so a replayed older manifest cannot downgrade Folio.
6. Download to a private temporary file in the update directory, not to a shared location. Enforce the manifest `size` while streaming; stop if it is exceeded. Compare the SHA-256 to the manifest before the file is opened by anything else.
7. Verify the operating-system signature of the staged artifact (Authenticode with a trusted chain and the expected publisher; `codesign --verify --strict` and `spctl --assess` on macOS) and that its version matches the manifest.
8. Install only after the user agrees (or per their setting), keep the previous version until the new one starts successfully, and restore it if it does not. Never run an installer from a world-writable directory.
9. Do not send identifying data in update requests: the version, platform and channel in the URL path are enough.

Not covered by the manifest signature and therefore not trusted: the file name, anything served alongside the manifest (release notes), HTTP headers.

## Release workflow

Requires Python 3.9+ and **OpenSSL 3** on the release machine (`FOLIO_OPENSSL` selects the binary; the system LibreSSL on macOS is not enough, install OpenSSL with Homebrew).

```sh
# Once, on a trusted machine. The private key file is created with mode 0600 and never overwritten.
python -I packaging/updates/folio_update.py keygen --private-key /secure/location/folio-update.pem
#   prints the public key: compile it into Folio

# Per release, after the signed artifacts exist and are uploaded:
python -I packaging/updates/folio_update.py manifest --version 1.1.0 --valid-days 30 \
    --artifact windows-x86_64=https://downloads.example/Folio-1.1.0-windows-x86_64-setup.exe=target/packaging/windows/Folio-1.1.0-windows-x86_64-setup.exe \
    --artifact macos-universal=https://downloads.example/Folio-1.1.0-macos-universal.dmg=target/packaging/macos/Folio-1.1.0-macos-universal.dmg \
    --output manifest.json
python -I packaging/updates/folio_update.py sign --private-key /secure/location/folio-update.pem \
    --manifest manifest.json --output manifest.json.sig
python -I packaging/updates/folio_update.py verify --public-key <public key or file> \
    --manifest manifest.json --signature manifest.json.sig --current-version 1.0.0 \
    --platform windows-x86_64 --artifact target/packaging/windows/Folio-1.1.0-windows-x86_64-setup.exe
```

`verify` is the reference behaviour for steps 2–6 and exits 0 (update available), 3 (genuine but not newer) or 1 (rejected). Always run it on the files you are about to upload.

### Key management

- The private key signs only manifests. Keep it offline or in an HSM/secret manager; never in the repository, CI logs or a build artifact. `FOLIO_UPDATE_SIGNING_KEY_FILE` names the key file; the tool never accepts key contents on a command line.
- **Rotation and compromise.** Clients trust only the key compiled into the app, so a leaked key cannot be revoked remotely. Plan for rotation by having the client accept a small set of public keys (the current one and a pre-generated next one); then you can rotate by releasing a version, signed with the old key, whose build trusts the new one. The reference `verify` command checks a single key; the set is a client decision. If the key is lost or leaked, users must install a new build manually. Decide the rotation policy before shipping the first updater.
- Short `expires` windows limit how long a stolen manifest stays useful; the cost is re-signing regularly.

## Conformance vector

`test-vectors/` holds a throwaway public key, a manifest, its signature, and an artifact. An independent client implementation should verify them exactly like `folio_update.py verify` does with `--now 2027-02-01T00:00:00Z --current-version 1.9.9` (accepted for both platforms), and must reject the vector after changing a single byte of any file. The private key that produced the vector was discarded; never use this key for anything real.
