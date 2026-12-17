# Folio

Folio is a native Rust file manager for Windows and macOS. [Phase 1](ROADMAP.md#phase-1--core-file-manager-mvp) is complete; use disposable files when trying destructive commands in a development build.

## Run

Install Rust through rustup. The [toolchain file](rust-toolchain.toml) selects the compiler and checks for this workspace. On Windows use the MSVC host with Visual Studio C++ Build Tools and a Windows SDK. On macOS install Xcode and its command line tools.

```sh
cargo run --locked --release -p folio -- .
```

Omit `-- .` to open your home folder. Supply one or more folder paths to open separate windows. A file argument opens its containing folder and selects the file. Double-click or press Enter to open an item. Opening a file or link can launch another application. Use **More file actions → Open with system** to open a folder in the OS file browser.

## Navigation and selection

Each tab keeps its own location, history, and view. Click a breadcrumb to navigate or the pencil beside the path to enter a folder. Tab accepts the suggested folder. Pin frequently used locations in the sidebar. Drives show available space. Eject is available when the OS identifies a supported removable drive. Wait for the operating system to confirm ejection before unplugging a device.

| Command | Windows | macOS |
|---|---|---|
| Back / forward | Alt+Left / Right | Cmd+[ / ] |
| Parent folder | Alt+Up | Cmd+Up |
| Home folder | Alt+Home | Cmd+Shift+H |
| Edit location | Ctrl+L | Cmd+Shift+G |
| Filter current folder | Ctrl+F | Cmd+F |
| Include or stop searching subfolders | Ctrl+Shift+F | Cmd+Shift+F |
| Toggle hidden files | Ctrl+H | Cmd+Shift+. |
| Refresh | F5 | Cmd+R |
| New window | Ctrl+N | Cmd+N |
| New / close tab | Ctrl+T / W | Cmd+T / W |
| Next / previous tab | Ctrl+Tab / Ctrl+Shift+Tab | Ctrl+Tab / Ctrl+Shift+Tab |
| List / details / grid | Ctrl+1 / 2 / 3 | Cmd+1 / 2 / 3 |
| Preview | Alt+P | Cmd+Option+P |
| Properties | Alt+Enter | Cmd+I |
| New folder | Ctrl+Shift+N | Cmd+Shift+N |
| New file | Ctrl+Alt+N | Cmd+Option+N |
| Rename | F2 | F2 |
| Select all / copy / cut / paste | Ctrl+A / C / X / V | Cmd+A / C / X / V |
| Duplicate | Ctrl+D | Cmd+D |
| Move to system trash | Delete | Cmd+Backspace |
| Delete permanently | Shift+Delete | Cmd+Option+Backspace |
| Undo / redo | Ctrl+Z / Y | Cmd+Z / Cmd+Shift+Z |

Use the arrows, Home, End, or type the beginning of a name in the list. Shift extends a range. Ctrl-click on Windows or Cmd-click on macOS toggles individual items. File shortcuts apply to the file list. Enter in the filter returns focus to the list. Escape dismisses a command, cancels a transfer, or resets the search.

## Views, search and previews

**View** controls name, type, size and date ordering, grouping by type, extensions, size and date columns, icon size, and system/light/dark theme selection. Dates are UTC. Folder sizes are not recursively calculated. Hidden items use the hidden attribute on Windows and leading dots on macOS. Native type icons fall back to bundled icons. Grid thumbnails load on demand for supported images up to 8 MiB.

Type a case-insensitive substring in the filter. Select **Subfolders** for a cancellable recursive search. Combine words with any of these filters.

| Example | Meaning |
|---|---|
| `report ext:pdf` | PDF filenames containing “report” |
| `type:folder` | Folders only. Other values include `file`, `link` and extension names. |
| `min:1024 max:1048576` | Inclusive byte limits |
| `after:2026-01-01 before:2027-01-01` | Modified on or after the first UTC date and before the second |

Preview supports text up to 64 KiB, PNG, JPEG, BMP, GIF and WebP images, and the first page of a PDF through Windows.Data.Pdf or macOS Quick Look. Image and PDF input is limited to 64 MiB with additional decode limits for images. Links and detected online-only items are excluded from previews. Properties show the full path, timestamps, size where available and platform attributes.

## File safety

- Copies are built in a private temporary directory beside the destination. Folio checks the source and length, then publishes the completed item with an exclusive rename. New files are created exclusively.
- Same-volume moves use an exclusive rename. When crossing volumes, Folio publishes the copy first, rechecks source metadata and moves the original to system trash. If that fails, check both locations. The source may still exist. The progress bar reports completed items and bytes. Cancellation stops between items and during file copying. A system operation already in progress may finish.
- Dragging into a folder copies by default. Hold Shift during a Folio drag to move. Incoming external drops copy. Windows offers files to other applications with copy-only semantics. End-to-end delivery to other applications still needs verification. The system clipboard carries file references. Windows also carries the preferred drop effect. On macOS cut is remembered inside Folio while the pasteboard generation stays unchanged.
- Choose **Skip**, **Keep both** or **Replace** on a collision. Replacement of regular files first recycles the old file. Recover it from the OS trash if needed. Replacement has no automatic undo. Folder merging and replacing links are refused.
- Moving items to the system trash asks first by default; Settings can turn that prompt off. **Permanent deletion cannot be undone** and always asks for confirmation. A permanent-delete opt-out in an older settings file is ignored. Undo and redo retain up to 32 batches per tab for supported operations. Undo of a recycle operation restores the recorded item only if the destination is free. Older or ambiguous items must be restored through the OS.
- Tree copies reject links, Windows reparse points, detected cloud placeholders and special files. Renaming or deleting a link acts on the link. Copying is limited to 256 levels. Windows uses native file copying for streams and attributes. Directory ACLs can be inherited at the destination. macOS uses the native metadata copy API. Metadata support varies by filesystem. A cross-volume move can require free space on both volumes.
- The active directory is watched for changes. Refresh manually to retry unavailable locations or repeat a recursive search. Pins are stored in `pins.json` in the Folio settings folder described below.

## Saved state

Folio keeps its settings, per-folder view preferences, recent items, the previous session and the operation journal in JSON files in the `Folio` folder of the user configuration directory (`%APPDATA%\Folio` on Windows, `~/Library/Application Support/Folio` on macOS). Set `FOLIO_CONFIG_DIR` to use another folder, for example for tests or measurements; tests and the benchmark tools never touch your real settings.

- Files are written atomically by one background task, so a crash or a quit never leaves a half-written file and an older save never replaces a newer one. Folio writes everything that is still pending before it quits. Frequent changes such as navigation are saved about half a second to a second after the first change.
- Every file carries a `version`. A file that cannot be read is never silently replaced. A damaged file is moved aside as `<name>.corrupt-<time>` and Folio starts with defaults. A file written by a newer Folio, or one that cannot be read right now, is left untouched and not saved over for that run. Folio shows a notice in each case. Temporary files left by a crash are removed at the next start.
- The session holds every open window with its tabs, split panes and navigation history, so reopening restores all windows, not only the last one used. Limits keep it small: 20 windows, 50 tabs per window, 50 history entries per pane, 1,000 remembered folders and 50 recent items. A vanished folder falls back to its nearest existing parent, with a notice, when its tab is first shown. Tabs that are not shown yet are not scanned or watched until you open them.
- Two Folio processes do not coordinate: whichever writes last wins for each whole file.

## Contributing

Read [AGENTS.md](AGENTS.md) and check the [roadmap](ROADMAP.md) before starting a change. Keep contributions focused so others can review and test them independently.

- [folio-core](crates/folio-core/src) owns incremental reading, ordering, filtering, history and filesystem transactions. Run `cargo test -p folio-core` without building the GUI.
- [folio-platform](crates/folio-platform/src) isolates native copying, trash, clipboard, icons, ejection and PDF rendering.
- [folio](crates/folio/src) owns the GPUI Fast windows, tabs, view state, background task lifetimes and keyboard commands.
- [folio-perf](crates/folio-perf/src) manages isolated fixtures and comparable release measurements.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --locked -p folio
cargo build --locked --release -p folio
```

The [CI workflow](.github/workflows/checks.yml) runs on Windows and macOS. Headless GPUI tests exercise keyboard, pointer, selection, editing and confirmation behavior. Run `cargo test -- --include-ignored --test-threads=1` in a desktop session with the system trash and PDF renderer available. The additional tests create their own temporary items and exercise real OS services.

On Windows, run [windows-ui.ps1](crates/folio-perf/windows-ui.ps1) from PowerShell 7 after building the release app. It opens the core crate, invokes Parent folder through UI Automation, verifies the destination, measures idle resource usage and closes its window. Leave that window idle. Times to accessible rows include automation overhead.

## Benchmarks

```sh
cargo perf run --suite smoke --output target/perf/before.json
# Make a focused change and rerun correctness tests.
cargo perf run --suite smoke --output target/perf/after.json
cargo perf compare --baseline target/perf/before.json --candidate target/perf/after.json
cargo perf run --suite full --output target/perf/full.json
cargo perf run --suite operations --output target/perf/transfers.json
cargo perf run --suite desktop --output target/perf/desktop.json
cargo perf run --scenario concurrent.io --output target/perf/concurrent.json
```

Use a new filename for each output. Smoke and full retain the original core workloads of 10,000 and 100,000 real entries. Use `--scenario navigation.large --entries N` for 100 to 1,000,000 entries. The largest fixture can take many minutes and substantial disk space. The default core and transfer runs record 31 samples after three warmups. Override with `--warmups` and `--repetitions`.

- The core reports time to the first batch of up to 256 entries, the full sorted listing, and a case-insensitive filter on that snapshot. Timings exclude compilation, setup, correctness checks and cleanup.
- Operations measures the production copy path on 64 files of 4 KiB and one 16 MiB file, then verifies contents. Run either workload separately with `--scenario transfer.small_files` or `--scenario transfer.large_files`.
- Desktop builds with the opt-in `native-benchmark` feature, opens a real 1,000-entry folder and drives navigation, filtering, sorting, scrolling, keyboard selection, thumbnails and previews. Concurrent I/O repeats it while a second process copies and verifies files. These require a working graphical session. Rebuild normally for distribution.
- Desktop defaults to one launch with 32 scroll and keyboard samples. Timings end at the next GPUI frame callback after matching visible rows. Launch timing includes process creation and notification overhead. The second startup metric starts at Rust main. Neither metric measures physical display presentation. The OS cache state is unknown.
- The runner samples process resident memory and CPU, normalizing CPU over available logical processors. It measures a four-second idle interval after five seconds of settling. Sampled peaks can miss brief allocations.

The JSON files contain raw measurements, workload identity, host information and Git state. Keep hardware, storage, power mode and background load comparable. The comparison rejects incompatible workloads and flags median increases larger than 5%, three times the larger median absolute deviation, and one microsecond for latency. Runs with fewer than 20 samples are descriptive. Repeat noisy results before drawing conclusions. Shared CI checks correctness without enforcing timing thresholds.
