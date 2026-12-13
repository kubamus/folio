# Folio

Folio is a native file browser for Windows and macOS built with Rust and GPUI Kit. [Phase 1](ROADMAP.md#phase-1--core-file-manager-mvp) is in progress.

The first build browses local folders, filters filenames, and opens files with their system associations. Folio itself does not create, rename, copy, move, or delete user files yet. Opening a file can launch another application.

## Run

Install Rust through rustup. The [toolchain file](rust-toolchain.toml) selects the compiler and checks for this workspace. On Windows use the MSVC host with Visual Studio C++ Build Tools and a Windows SDK. On macOS install Xcode and its command line tools.

```sh
cargo run --locked --release -p folio -- .
```

Replace `.` with a folder path, or omit `-- .` to open your home folder. For development, omit `--release`. The app uses the system appearance. Double-click a folder or select it with the arrow keys and press Enter. Files and links open through the OS on explicit activation.

| Command | Windows | macOS |
| --- | --- | --- |
| Back / forward | Alt+Left / Right | Cmd+[ / ] |
| Parent folder | Alt+Up | Cmd+Up |
| Home folder | Alt+Home | Cmd+Shift+H |
| Edit location | Ctrl+L | Cmd+Shift+G |
| Filter current folder | Ctrl+F | Cmd+F |
| Toggle hidden files | Ctrl+H | Cmd+Shift+. |
| Refresh | F5 | Cmd+R |
| New / close window | Ctrl+N / W | Cmd+N / W |

Enter in the filter returns focus to the list. Escape clears the filter and restores the current address. Home and End select the first and last visible results. Refresh to see external changes. Hidden files use the hidden attribute on Windows and leading dots on macOS. The current view uses generic icons, single selection and folders-first, case-sensitive filename ordering.

## Contributing

Read [AGENTS.md](AGENTS.md) and check the [roadmap](ROADMAP.md) before starting a change. Keep contributions focused so others can review and test them independently.

- [folio-core](crates/folio-core/src) owns directory reading, ordering, filtering, and navigation history. It has no runtime dependencies. Run `cargo test -p folio-core` for a quick check without building the GUI.
- [folio](crates/folio/src) owns native windows, background task lifetimes, and input. Each window has its own history. The list renders only the visible rows. Run `cargo test -p folio` for GPUI interaction tests.
- [folio-perf](crates/folio-perf/src) exercises the same filesystem code as the app. It owns its fixtures and never scans your home directory.

Run the shared checks before submitting a change.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The [CI workflow](.github/workflows/checks.yml) also builds the app and runs a benchmark smoke test on Windows and macOS. Headless GPUI tests cover behavior. Inspect a native release window on each affected platform for rendering and performance.

On a Windows desktop, run the optional [UI Automation smoke test](crates/folio-perf/windows-ui.ps1) from PowerShell 7. It opens the local release build in the core crate, invokes Parent folder, verifies a row in the parent directory, and closes its window. Leave that window idle during the check.

```powershell
cargo build --locked --release -p folio
./crates/folio-perf/windows-ui.ps1
```

The probe reports one sample of time to an accessible row, including automation overhead. This is separate from frame presentation time. It also reports private memory and working set in bytes, plus process CPU time as a percentage of all logical processors after a five-second settling period.

## Measure the core

```sh
cargo perf run --suite smoke --output target/perf/before.json
# Make one focused change and rerun correctness tests.
cargo perf run --suite smoke --output target/perf/after.json
cargo perf compare --baseline target/perf/before.json --candidate target/perf/after.json
cargo perf run --suite full --output target/perf/full.json
```

Use new output filenames for each run. Smoke creates 10,000 filesystem entries and full creates 100,000. For a different workload, use `cargo perf run --scenario navigation.large --entries 1000`. The maximum is 1,000,000 real entries. Check free space and allow time for fixture creation and cleanup at that size.

The runner creates isolated directories under `target/perf` with mixed filenames, extensions, empty files, and folders. It excludes compilation, fixture setup, validation, and cleanup from timings. Each run warms the filesystem with three scans, then records 31 samples. Every listing and set of filter matches is checked against the expected order.

- **First batch** measures opening the folder through preparing the first 256 rows, or fewer in a small directory.
- **Full listing** measures the same start through preparing all batches and the final sorted rows.
- **Filter** measures a case-insensitive substring query on the completed snapshot in memory.

These measurements exclude app launch, scheduling, and rendered frames. The JSON files store raw nanoseconds, workload identity and Git state. Keep the hardware, storage, power mode and background load comparable. The comparison rejects incompatible workloads and flags median increases larger than 5%, three times the larger median absolute deviation, and one microsecond. Repeat noisy results before drawing conclusions. CI checks the workload without enforcing timing thresholds on shared machines.
