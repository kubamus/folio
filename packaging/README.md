# Folio release packaging

Scripts and instructions to build, sign, install, update and cleanly remove Folio on Windows and macOS. Nothing here contains a certificate, password or signing key: credentials come from the machine or CI secret store that runs a release. Nothing here runs during `cargo build` or `cargo test`.

## What is here and what is verified

| Area | Files | Tested here | Not yet verified on real systems |
|---|---|---|---|
| Windows shell registration (reversible) | [FolioRegistration.ps1](windows/FolioRegistration.ps1), [register-folio.ps1](windows/register-folio.ps1) | Full register/unregister logic against an in-memory registry, in PowerShell 7 and 5.1 | Writes to the real registry; behaviour of the shell verbs on Windows 10 and 11 |
| Windows build, signing, installer | [build-windows.ps1](windows/build-windows.ps1), [sign-windows.ps1](windows/sign-windows.ps1), [folio.iss](windows/folio.iss) | Command order, arguments and secret handling with fake `signtool`/`iscc`; static checks on `folio.iss` | A real signature; compiling `folio.iss` with Inno Setup; installing and uninstalling |
| macOS bundle, signing, notarization | [package-macos.sh](macos/package-macos.sh), [Info.plist.template](macos/Info.plist.template), [entitlements.plist](macos/entitlements.plist) | Command order, arguments and failure handling with stub tools; plist parses; a real `--unsigned` universal build and disk image on macOS 27.3 | Everything that needs a Developer ID: `codesign`, `notarytool`, `stapler`, `spctl` |
| macOS registration (reversible) | [register-folio.sh](macos/register-folio.sh) | Logic and rollback against stub `defaults`, `duti`, `lsregister` | The real `lsregister`, `defaults` and `duti` output formats |
| Authenticated updates | [updates/](updates/README.md) | Signing and verification with real Ed25519 keys; tamper, expiry, rollback and mismatch cases; a published conformance vector | Live update delivery, OS signature checks and installer handoff |

Run all tests with `pwsh packaging/tests/run-tests.ps1` (details at the end).

## Before the first public release

1. **Decide the macOS bundle identifier** (`FOLIO_BUNDLE_ID`, default `dev.folio.Folio` is a placeholder). It cannot change later without losing user preferences and update continuity. The Windows installer `AppId` in `folio.iss` is fixed for the same reason.
2. **Obtain signing identities.** Windows: an Authenticode certificate (an EV or hardware-token certificate, or Azure Artifact Signing, avoids SmartScreen warm-up). macOS: a "Developer ID Application" certificate in the build keychain and a notarization profile (below).
3. **Generate the update signing key** and embed its public half in Folio ([updates/README.md](updates/README.md)).
4. **Add an application icon.** The binary currently has none (`crates/folio/windows/folio.rc` only embeds the manifest), so context-menu entries, the installer and the `.app` have no icon.
5. **Confirm the minimum macOS version** (`FOLIO_MIN_MACOS`, default 13.0) against what the GPUI build really supports.

## Folder-open contract

Registration and the update flow rely on the command-line contract shared with the platform work:

```
folio --open PATH      open PATH (a folder, or a file's containing folder)
folio --reveal PATH    open the containing folder and select PATH
```

Windows passes folders to `--open` and files to `--reveal`. Drive and background verbs append `\.` so the final backslash of a root path cannot escape the closing quote. On macOS, Launch Services delivers folder requests through the app bundle. Test both launch paths from the real shell before release.

## Windows

### Build and sign

Requirements: the toolchain from the main README, the Windows SDK (`signtool.exe`), and [Inno Setup 6](https://jrsoftware.org/isinfo.php) for the installer (`iscc.exe`; set `FOLIO_ISCC` if it is not in a standard place).

Choose one signing method with environment variables (see `Get-Help .\packaging\windows\sign-windows.ps1`):

| Method | Variables |
|---|---|
| Certificate in the Windows store, smart card or HSM (preferred) | `FOLIO_SIGN_CERT_THUMBPRINT` |
| Cloud signing through a signtool dlib (such as Azure Artifact Signing) | `FOLIO_SIGN_DLIB_PATH`, `FOLIO_SIGN_DLIB_METADATA` |
| PFX file | `FOLIO_SIGN_PFX_PATH`, `FOLIO_SIGN_PFX_PASSWORD` |

`FOLIO_SIGN_TIMESTAMP_URL` overrides the default RFC 3161 timestamp server. A PFX password has to appear on signtool's command line while it runs, so prefer the first two methods on shared machines.

```powershell
# Release: refuses to run unless signing is configured, and refuses to ship without an installer.
.\packaging\windows\build-windows.ps1

# Local test package: files are named ...-UNSIGNED and must not be published.
.\packaging\windows\build-windows.ps1 -Unsigned
```

Output is written to `target\packaging\windows`: a portable zip, `Folio-<version>-windows-x86_64-setup.exe`, and `SHA256SUMS.txt`. The executable and the registration scripts are signed before they are packaged, and every signature is verified (`signtool verify /pa`) afterwards.

### Install, uninstall and system integration

The installer is per-user: no administrator rights, installs under `%LOCALAPPDATA%\Programs\Folio`, and registers nothing outside the user profile. Shell integration is optional and **off by default**; the installer offers it as unchecked tasks:

- **Add "Open in Folio" to the folder context menu**: folders, drives and the empty area of a folder window.
  - *Default folder action* (sub-option): makes `open` on a folder launch Folio for programs that ask the system to open a folder.
  - *"Show in Folio" on files* (sub-option): `--reveal`.

You can also manage it yourself, at any time, from the installed `integration` folder or from the source tree:

```powershell
.\register-folio.ps1 -Action Register -ExecutablePath 'C:\path\to\folio.exe' [-MakeDefaultFolderHandler] [-IncludeFileReveal]
.\register-folio.ps1 -Action Register -ExecutablePath ... -DryRun   # list what would be written
.\register-folio.ps1 -Action Status
.\register-folio.ps1 -Action Unregister
```

How reversibility works: only `HKEY_CURRENT_USER\Software\Classes` is written. Before the first write, the script saves a journal (`%LOCALAPPDATA%\Folio\registration-state.json`) listing every key it will create and the previous value of everything it will change. `Unregister` (also run by the uninstaller) restores those values, deletes the keys it created, and leaves anything that someone else changed in the meantime, with a warning. A failed registration rolls itself back. If the journal is lost, delete `HKCU\Software\Classes\Directory\shell\Folio`, `Directory\Background\shell\Folio`, `Drive\shell\Folio` and `*\shell\FolioReveal`, and clear the default value of `Directory\shell` and `Drive\shell` if it says `Folio`.

Uninstalling leaves your settings and session in `%APPDATA%\Folio`.

### Windows limits

- The verbs are classic context-menu entries. On Windows 11 they appear under **Show more options**; a modern-menu command needs a packaged `IExplorerCommand` handler, which is not part of this work.
- Windows offers no supported way to replace Explorer for **Win+E**, the taskbar, Explorer's own windows, or `explorer /select` calls from other programs; those keep launching Explorer. The *default folder action* only affects programs that ask the shell to *open* a folder.
- Windows can ignore or reset a default-handler choice after an update. Check **Status** if Folio stops being offered.

## macOS

### Build, sign, notarize

Requirements: Xcode command line tools, both Rust targets (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`), a Developer ID Application certificate in the keychain, and notarization credentials stored once with `xcrun notarytool store-credentials folio-notary` (follow its prompts; the secret stays in the Keychain). Then:

```sh
export FOLIO_CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)"
export FOLIO_NOTARY_PROFILE=folio-notary
bash packaging/macos/package-macos.sh            # release
bash packaging/macos/package-macos.sh --unsigned # local test build, files marked -UNSIGNED
```

The script builds a universal binary, assembles `Folio.app`, signs it with the hardened runtime, notarizes and staples it, builds the `.dmg`, signs, notarizes and staples that too, and ends with `spctl` assessments. It stops at the first rejected step. Output is in `target/packaging/macos`: `Folio-<version>-macos-universal.dmg` and `SHA256SUMS.txt`. Run it with `bash`; the repository does not rely on file mode bits.

### Install and system integration

Install by dragging Folio to **Applications**. The bundle declares a *Folder* document type with Alternate rank, so Folio appears in **Open With** for folders and accepts `open -a Folio <folder>`, and installing never takes over from Finder. Optional, reversible integration:

```sh
bash /Applications/Folio.app/Contents/Resources/register-folio.sh register [--default-folder-handler] [--dry-run]
bash /Applications/Folio.app/Contents/Resources/register-folio.sh status
bash /Applications/Folio.app/Contents/Resources/register-folio.sh unregister
```

`register` refreshes the Launch Services registration. `--default-folder-handler` also sets the `NSFileViewer` preference (honoured by some apps for "show in file viewer") and, when [`duti`](https://github.com/moretension/duti) is installed, the `public.folder` handler. Previous values are recorded in `~/Library/Application Support/Folio/registration-state` and restored by `unregister`. **Run `unregister` before deleting Folio.app.** To remove Folio completely, also delete `~/Library/Application Support/Folio` if you want to discard its settings.

### macOS limits

- Finder is still launched by `open -R`, the Dock's "Show in Finder", Spotlight and most apps' "Reveal in Finder"; `NSFileViewer` is honoured only by apps that read it. There is no supported way to replace Finder.
- A new macOS release can reset the default handler. Use `status`, or `unregister` and `register` again.
- Reading Documents, Desktop, Downloads, removable and network volumes triggers the system's privacy prompts the first time; the usage descriptions are in `Info.plist`.

## Updates

See [updates/README.md](updates/README.md) for the signed-manifest format, key management, and the exact checks the in-app updater must perform. Short version: a release is published as signed artifacts plus a manifest signed with an offline Ed25519 key; a client trusts only a manifest that verifies against the public key built into Folio, and then checks expiry, channel, a strictly newer version, and the artifact's size and SHA-256, before the operating system's own signature check on the installer.

Configured releases check for updates in the background. In Settings, choose **Open installer** to verify and launch a staged update. The OS handles installation. Automatic rollback and end-to-end testing with signed builds remain outstanding.

## Tests

```powershell
pwsh packaging/tests/run-tests.ps1      # every suite, each in its own process with a time limit
```

| Suite | Needs |
|---|---|
| `registration.tests.ps1`, `windows-packaging.tests.ps1` | Windows; run under PowerShell 7 and Windows PowerShell 5.1 |
| `macos.tests.sh` | bash (Git for Windows' bash works; no macOS tools needed, they are stubbed) |
| `test_folio_update.py` | Python 3 and OpenSSL 3 (with a newer default, set `FOLIO_OPENSSL`, for example to `/opt/homebrew/opt/openssl@3/bin/openssl`) |

The runner kills a test's whole process tree after `-TimeoutSeconds` (default 300) and exits non-zero for failures (1) or skipped suites (2, unless `-AllowSkips`). The registration tests never write the registry; the only real-registry calls are read-only probes and a test that checks writes outside `HKCU\Software\Classes` are refused.

Still to do on real machines before a release: install and uninstall on clean Windows 10 and 11 profiles (including Win 11 "Show more options"), a signed build verified by SmartScreen, a notarized `.dmg` opened on a clean Mac with Gatekeeper on, and the real `register-folio.sh` against `defaults`/`duti`/`lsregister`.
