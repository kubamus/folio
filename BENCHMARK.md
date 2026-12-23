### 1. Environment

| Item | Audit configuration |
|---|---|
| Date and revision | 13 December 2026 · [`b5bca81da90d808aedd8114f8dbeef7f2b3dd980`](https://github.com/kubamus/folio/commit/b5bca81da90d808aedd8114f8dbeef7f2b3dd980) · `phase1-ci/folio-20261213` |
| CPU | Intel Core i5-12400F · 6 cores, 12 logical processors · Balanced power plan |
| RAM | 16 GiB installed · 15.84 GiB visible to Windows |
| Storage | Lexar NM620 512 GB NVMe SSD · local NTFS volume C |
| Operating system | Windows 11 Pro x64 · 10.0.26300 |
| Graphics and display | AMD Radeon RX 7600 · 1920 × 1080 at 165 Hz · benchmark windows on an inactive desktop |
| Compiler | Rust 1.100.0 (`0ef1bc386`) · Cargo 1.100.0 · LLVM 23.1.5 · `x86_64-pc-windows-msvc` |
| Ordinary release executable | `target/release/folio.exe` · 33,231,360 bytes (31.692 MiB) |
| Instrumented release | Existing `native-benchmark` feature, separate target directory · 33,263,104 bytes (31.722 MiB) |

The checkout was clean at the start. Application code, build settings and the existing benchmark runner were unchanged. The ordinary executable had the same SHA-256 before and after the audit. [Raw samples, build hashes, fixture hashes and inventory](benchmarks/audit/windows-b5bca81.json) accompany this report.

### 2. Performance

All latencies are in **milliseconds**. Each size used the same deterministic directory across the core and both UI paths. Each series has **5 warm-ups and 31 measured trials**. No earlier runs or CI timings enter these tables. At 100,000 entries, the core delivered its first 256 entries in 7.206 ms median and completed the sorted listing in 54.943 ms. Returning to the full view in GPUI took 66.295 ms median. Switching to an existing tab exposed a file sooner because that timer stops at the first file.

**Ordinary release, end-to-end Windows UI Automation**

| Workload (ms) | 1,000 median | 1,000 P95 | 10,000 median | 10,000 P95 | 100,000 median | 100,000 P95 |
|---|---:|---:|---:|---:|---:|---:|
| Fresh launch → interactive control | 320.640 | 699.054 | 304.338 | 365.795 | 298.639 | 320.191 |
| Fresh launch → first visible file | 327.003 | 713.848 | 311.798 | 365.795 | 315.860 | 332.240 |
| Fresh launch → full item count | 327.003 | 713.848 | 311.798 | 365.795 | 351.522 | 370.963 |
| New tab → first visible file | 27.220 | 36.695 | 28.282 | 34.450 | 29.544 | 37.552 |
| Switch tab → first visible file | 18.715 | 27.309 | 24.193 | 26.253 | 23.123 | 29.899 |
| Navigate up → parent listed | 25.663 | 31.872 | 21.127 | 28.888 | 16.651 | 22.121 |

The clock starts immediately before process creation or command invocation. Interactive means the **New tab** button is visible, enabled and exposes its Invoke action. The first file must have nonempty visible bounds and a fixture filename. The observer polls at a requested 2 ms interval, using the Windows performance counter in the controller and observer. The count must match N. These timestamps measure accessibility observations. Physical display presentation is unobserved. A single snapshot can satisfy multiple endpoints. The interactive control and first file appeared in the same snapshot in 14, 16 and 5 of the 31 measured launches, respectively. Creating a tab requires an additional tab label and an accessible file. Switching returns from a separate tab showing the two-entry parent. The two slowest 1,000-entry readiness observations were 699.054 and 1,413.518 ms. Both were retained. No cause was isolated for those outliers. The smaller folder’s longer launch tail is not evidence that larger folders launch faster.

**Instrumented release, real GPUI window**

| Workload (ms) | 1,000 median | 1,000 P95 | 10,000 median | 10,000 P95 | 100,000 median | 100,000 P95 |
|---|---:|---:|---:|---:|---:|---:|
| Open 32-file child folder | 11.985 | 12.481 | 12.178 | 15.039 | 12.140 | 12.496 |
| Return → complete N-entry view | 12.076 | 12.590 | 20.317 | 32.788 | 66.295 | 90.768 |
| Filename filter → 20 matches | 12.143 | 12.826 | 12.060 | 13.876 | 12.118 | 12.474 |
| Clear filter → all entries | 12.090 | 12.605 | 12.044 | 13.682 | 12.121 | 12.466 |
| Descending name order | 12.130 | 12.544 | 12.214 | 12.822 | 12.209 | 12.608 |
| Grid thumbnail ready | 12.121 | 13.123 | 12.090 | 16.512 | 12.147 | 12.333 |
| PNG preview ready | 102.493 | 109.129 | 102.982 | 109.619 | 97.114 | 108.832 |
| Keyboard selection update | 6.063 | 6.109 | 6.063 | 6.163 | 6.059 | 6.090 |

The probe measures through the next GPUI callback after the requested view state is observed in layout. Revisit includes a fresh scan. Filter and sort start inside the application. The PNG preview includes the 80 ms selection delay. Text and PDF preview latencies are N/A. No physical input or display timestamps were recorded.

**Core only, release mode**

| Workload (ms) | 1,000 median | 1,000 P95 | 10,000 median | 10,000 P95 | 100,000 median | 100,000 P95 |
|---|---:|---:|---:|---:|---:|---:|
| Open → first 256 entries | 0.395 | 0.490 | 1.446 | 1.628 | 7.206 | 11.038 |
| Open → complete sorted listing | 0.919 | 1.132 | 8.075 | 8.554 | 54.943 | 75.627 |
| Filename filter in memory | 0.026 | 0.031 | 0.246 | 0.301 | 1.550 | 2.758 |
| Build name-sorted index | 0.018 | 0.030 | 0.180 | 0.201 | 1.255 | 1.656 |
| Copy one 1 MiB file | 2.888 | 3.458 | 3.169 | 3.527 | 2.452 | 3.436 |
| Move file to sibling folder | 1.107 | 1.307 | 1.122 | 1.289 | 0.746 | 1.165 |
| Rename within the folder | 0.888 | 1.133 | 1.033 | 1.143 | 0.631 | 1.023 |
| Permanent file deletion | 0.364 | 0.496 | 0.449 | 0.558 | 0.310 | 0.424 |

These are synchronous core calls, excluding UI scheduling, dialogs and redraws. Copy, move, rename and delete are single-file operations with no conflict. End-to-end transfer UI latency, cross-volume transfer latency and time to recycle are N/A. The move and rename use the same-volume rename path. The standalone name sort rebuilds the index, whereas the UI descending command reverses an existing order.

### 3. Resource consumption

| Metric | 1,000 median | 1,000 P95 | 10,000 median | 10,000 P95 | 100,000 median | 100,000 P95 |
|---|---:|---:|---:|---:|---:|---:|
| Private memory at full listing (MiB) | 54.65 | 54.96 | 55.54 | 55.98 | 63.49 | 64.12 |
| Peak process commit through load (MiB) | 54.65 | 54.96 | 55.54 | 55.99 | 63.49 | 64.12 |
| Idle private memory (MiB) | 66.51 | 66.69 | 67.29 | 67.47 | 73.85 | 74.02 |
| Idle CPU (% of machine) | 0.0000 | 0.0327 | 0.0000 | 0.0328 | 0.0000 | 0.0327 |
| Scroll jump → frame callback (ms) | 6.047 | 6.097 | 6.043 | 6.503 | 6.060 | 6.085 |
| Completed scroll jumps/s | 165.37 | 165.71 | 165.42 | 165.85 | 165.37 | 165.79 |
| Presented scrolling frame time (ms) | N/A | N/A | N/A | N/A | N/A | N/A |
| Presented scrolling FPS | N/A | N/A | N/A | N/A | N/A | N/A |

- The ordinary process was sampled at its first complete N-item accessibility snapshot. Peak is the Windows process commit high-water mark from creation to that observation. It includes startup and can equal the current private allocation at the reported precision. The isolated peak attributable to enumeration alone is N/A.
- The instrumented process retained the directory, grid and image preview. Idle private memory is the per-trial mean of Windows `PrivateUsage` samples during seconds 5–9 of the final 10-second pause. CPU is the change in kernel plus user CPU time divided by measured wall time and 12 logical processors. In 29 of 31 trials at each size, the counters showed no measurable increase. CPU activity below their resolution remains possible.
- Each instrumented process issued 32 alternating first/last viewport jumps and 32 keyboard selections. The latency tables use each process’s median interval as one sample, then summarize 31 such samples. Jump throughput is 32 divided by the sum of those intervals in seconds. Neither this rate nor the display refresh rate measures presented FPS. Actual frame times, dropped frames and sustained FPS are unavailable.

### 4. Implementation quality

The Phase 1 checklist in [ROADMAP.md](ROADMAP.md#phase-1--core-file-manager-mvp) has 39 checked items out of 55. Several unchecked items already have code and still need validation. The checklist is not a percentage of working features.

| Area | Implemented | Gaps and limits |
|---|---|---|
| Browsing | Independent tabs and windows, history, editable paths, breadcrumbs, completion, pins, volume capacity, list, details, grid, keyboard and range selection | Tab reactivation rescans. Only the four nearest path components are shown. External drive ejection, multi-monitor scaling and assistive technology coverage remain incomplete. |
| Files | Create, copy, move, duplicate, rename, recycle, supported restore, permanent delete, conflict choices, progress, cancellation, clipboard and drag adapters | Folder merging and link-tree copies are refused. The last 32 reversible batches live in each tab. A durable recovery journal is absent. An earlier cross-process drop failed before the latest Windows handoff change. The Shell-format test passes, but the revised delivery path was not exercised end to end. |
| Discovery | Filename and extension search, recursion, type, size and date filters, lazy icons, thumbnails, text, image and first-page PDF previews | No archive browser. Content search is on demand with no index. Grid thumbnails stop at 8 MiB inputs, text at 64 KiB, and image/PDF previews at 64 MiB inputs. |
| Integration | Windows and macOS platform adapters, associated applications, themes, file watching and OS trash | The project targets Windows and macOS. Full ACL, cloud placeholder, physical removable media and cross-volume behavior remain unverified. |

**Architecture and size**

The GPUI application owns views, commands and asynchronous task lifetimes. The core owns directory pages, history and filesystem transactions. The platform crate wraps OS services. The in-tree performance runner is a separate executable. The audit adapter has its own manifests and is excluded from all production counts.

| Production Rust | Files | Code lines | Physical lines after exclusions |
|---|---:|---:|---:|
| `folio` | 11 | 3,787 | 3,960 |
| `folio-core` | 5 | 820 | 921 |
| `folio-platform` | 4 | 623 | 696 |
| **Total** | **20** | **5,230** | **5,577** |

| Normal external dependency graph | Windows x64 | macOS ARM64 |
|---|---:|---:|
| Direct across the three production crates, deduplicated | 15 | 15 |
| Transitive only | 365 | 383 |
| Total distinct package and version pairs | 380 | 398 |
| Distinct package names | 363 | 381 |
| Total package and version pairs including build edges | 399 | 416 |

The application manifest directly names 10 external normal dependencies and two local crates. The workspace lockfile has 854 external package records across all targets, features and tooling. That number does not describe the shipped executable.

**Readability and maintenance**

The crate boundaries, typed operations and descriptive names make the main workflows traceable. The two largest production modules, [view.rs](crates/folio/src/browser/view.rs) and [commands.rs](crates/folio/src/browser/commands.rs), contain 729 and 668 code lines. They combine rendering and command routing, or progress, conflict decisions, undo bookkeeping and prompts. Following one operation across its UI and worker transitions requires more context than the small core modules.

| Finding | Evidence and consequence |
|---|---|
| Tab switches discard state | [Activation](crates/folio/src/browser.rs#L95) refreshes a deactivated tab. [Reload](crates/folio/src/browser.rs#L240) resets the scroll handle and selection and restores at most the cursor filename. A previous multi-selection can be lost. Switching incurs filesystem work. |
| One metadata error can clear the results | [Size and date projection](crates/folio/src/browser/projection.rs#L176) looks up every candidate with a fallible metadata call. [The error branch](crates/folio/src/browser.rs#L358) clears all rows. One file disappearing during a sort can hide otherwise accessible items. |
| Partial failure details are lost | [Batch reporting](crates/folio/src/browser/commands.rs#L172) presents the first failure and a count. Each later warning replaces the preceding warning. Users cannot reconstruct every affected path from the summary. |
| Large selections are not always cheap | [Selection remapping](crates/folio/src/browser/selection.rs#L74) materializes a hash set and a tree set after a projection change. [Batch preparation](crates/folio/src/browser/commands.rs#L116) collects jobs before execution. Memory can grow with the number selected even though rows are virtualized. |
| Preview work is serialized | [Media requests](crates/folio/src/browser/media.rs#L233) wait for the in-flight batch. Crossing the details cache limit clears it wholesale. [Preview selection](crates/folio/src/browser/media.rs#L325) waits 80 ms before loading, which is included in the observed latency. |
| Cancellation has boundaries | [Scanning](crates/folio-core/src/directory.rs#L266) checks cancellation between pages, but the final name sort runs to completion. The [watcher](crates/folio/src/browser/watch.rs#L48) is nonrecursive and refreshes are suppressed during recursive search. Those results may become stale. |

### 5. Correctness

| Check | Result |
|---|---|
| Windows `cargo fmt --all -- --check` | Passed |
| Windows `cargo clippy --locked --all-targets -- -D warnings` | Passed |
| Windows `cargo test --locked` | 33 passed, 0 failed, 2 ignored |
| Windows including opt-in desktop tests | 35 passed, 0 failed. The native PDF pixel check and exact Recycle Bin restoration both passed. |
| [CI for this commit](https://github.com/kubamus/folio/actions/runs/49149568299) | Windows and macOS jobs passed, including the isolated file clipboard round trip. Their benchmark configurations differ from this audit and are excluded from the tables. |
| Audit checks | All timed core iterations verified row order, exact matches, byte content, path changes and removal. Reset and result validation were outside each operation timer. |

**Reproduced data-loss risk**

The [independent confirmation check](benchmarks/audit/src/bin/guards.rs) prepared a permanent deletion of a new synthetic file, changed its contents, then submitted the existing confirmation. With a different length, Folio refused the request and retained the updated file. With different bytes of the same length and the original modification time restored, Folio reported success and deleted the changed file. This is a separate audit finding despite the green repository suite.

[The confirmation stamp](crates/folio-core/src/operations.rs#L159) compares type, length, creation time when available and modification time. It does not bind the operation to an open file handle, stable identity or version of the contents. [Confirmation and removal](crates/folio-core/src/operations.rs#L309) are separate path lookups. A directory stamp also does not verify each descendant. Undo uses the same stamp checks.

| Safety property | What the implementation establishes |
|---|---|
| Collision handling | [Creation and name checks](crates/folio-core/src/operations.rs#L190) reject traversal and Windows reserved names. Exclusive publication protects ordinary copies. The destination stamp for Replace is captured on the retry after the conflict prompt, leaving a gap while the user decides. |
| Interrupted copy or move | [Transfers](crates/folio-core/src/operations/transfer.rs#L19) stage beside the target, reject redirected and offline entries, check size and source metadata, and publish before attempting source retirement. A failed cross-volume retirement may leave two copies. Production checks do not compare every byte. |
| Replacement and recovery | The old target is recycled before publication. Failure triggers a restore attempt when a receipt exists. A crash between those steps can leave the destination absent. Permanent deletion and replacement have no automatic undo. |
| Tested edge cases | The suite covers missing and empty folders, duplicate names, locked files, long Unicode paths, junctions, cancellation, alternate streams, stale selections and restore collisions. There is no evidence here of crash or power-loss durability, real cross-device failure recovery, or complete cloud and permission handling. |

### 6. Reproducibility

Run the following from the repository root in PowerShell 7 on Windows. The [audit harness](benchmarks/audit) is separate from the application workspace. The test suite used the default test profile. The workloads and native probes used release builds. Choose an unused directory for every run. The path shown is the one used for this audit. The two audit workspaces have independent lockfiles. The run used Python 3.12.10, PowerShell 7.6.11, MSVC and the repository’s pinned Rust toolchain. The commands below assume the locked dependencies are cached. On a new machine, run `cargo fetch --locked` at the root and omit `--offline` on the two initial adapter builds. The output directory must be on the storage under test.

```powershell
$run = 'target/audit-b5bca81'
New-Item -ItemType Directory -Path $run
git rev-parse HEAD
rustc -Vv
cargo -V
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release -p folio
cargo build --release --locked -p folio --features native-benchmark --target-dir "$run/build" -j 7
python -B benchmarks/audit/fixtures.py $run
cargo build --offline --locked --release --manifest-path benchmarks/audit/Cargo.toml --target-dir "$run/build" -j 6
& "$run/build/release/folio-audit.exe" $run
python -B benchmarks/audit/probe.py $run
cargo build --offline --locked --release --manifest-path benchmarks/audit/windows/Cargo.toml --target-dir "$run/build" -j 4
python -B benchmarks/audit/observe.py $run
python -B benchmarks/audit/inventory.py "$run/inventory.json"
& "$run/build/release/guards.exe" $run
cargo test --locked -- --include-ignored --test-threads=1
python -B benchmarks/audit/results.py $run --save "$run/results.json"
```

The opt-in suite uses real system trash and PDF services with temporary items. Keep the fixture tree in place to evaluate the other implementation. Only use the audit's generated data for file operations.

**Input contract**

[The generator](benchmarks/audit/fixtures.py) creates `data/<N>/listing` and an empty sibling `work` for each N. Each listing contains exactly N immediate entries, including one `folder` with 32 children, 20 `match-00.txt` through `match-19.txt` files, N − 22 zero-padded `other-` files and `z-image.png`. The first `other-` file holds bytes 0–255 repeated 4,096 times. Its peers are empty. The PNG is a fixed 800 × 600 RGBA image. Manifest hashes cover relative filenames and contents in generation order. Timestamps, OS enumeration order and physical disk layout are uncontrolled. The ASCII names sort easily and the filter always selects 20 items. Mixed real-world folders may behave differently.

**Trial contract**

Each size and workload uses 5 warm-ups followed by 31 measured trials. Median is sorted value 16 and P95 is nearest-rank value 30, using one-based ranks. No outliers were trimmed. Process launches are fresh, with OS caches left intact. The pilot runs are excluded. Sizes ran in ascending order. The three timed series ran separately. There were 108 core iterations, 108 instrumented launches and 108 ordinary launches, including warm-ups. Some UIA pilot work and source inspection overlapped the native series, so task order and machine load may affect the tails. Results are specific to this shared machine, with no isolated CPU cores or verified cold storage cache.

- [Core adapter](benchmarks/audit/src/main.rs) uses a monotonic timer. The first-batch clock starts before `Scan::open` and stops after projecting 256 entries. Full listing uses the same start, includes incremental projections and ends at the sorted list. Filtering times `rows("MATCH-", false, …)` on the finished snapshot. Standalone sorting compiles the original private directory module directly in the audit crate, then times only rebuilding its name index in original enumeration order.
- The operation subject is `other-0000000`. Operations run in copy, move, rename, delete order. Copy and move target the empty sibling on the same volume. Rename stays within the listing. Permanent deletion uses the confirmed removal path. Setup, confirmation preparation, restoration, content checks, and compilation are untimed. The measurements include Folio’s own safety checks and undo bookkeeping.
- [The native driver](benchmarks/audit/probe.py) launches the unmodified, feature-enabled application with `FOLIO_DESKTOP_BENCH_ENTRIES=N`. Its [existing probe](crates/folio/src/browser/probe.rs) validates layout and advances at the next GPUI callback. Folder navigation enters the 32-child directory, then revisits the N-entry directory. Sorting requests descending name order, which reverses an existing index. Preview opens the selected PNG after its grid thumbnail has loaded. The embedded probe issues its own application-local actions.
- [The external observer](benchmarks/audit/observe.py) launches the ordinary release with no benchmark feature. It uses [cached Windows UI Automation snapshots](benchmarks/audit/windows/src/main.rs) on a separate inactive desktop. The initial readiness checks share snapshots and can have the same timestamp. UI Automation adds provider and polling overhead. The desktop is never switched into view, and no global keyboard or pointer input is sent. The initial PowerShell pilot spent about two seconds per Invoke call on the inactive desktop. The measured Rust observer disabled automatic focus. All measured invocation times are included, with no delay subtracted.
- [The inventory script](benchmarks/audit/inventory.py) counts tracked Rust in the three production `src` trees, including both platform implementations. It excludes inline and external test modules, examples, the performance runner, feature-only probe code and generated output. Code counts omit blank and comment-only lines. The separate build script adds 13 code lines. Dependency counts deduplicate name/version pairs in `cargo tree -p folio --edges normal` per target and exclude workspace crates. Direct counts union the three depth-one production graphs.

For another implementation, reuse the fixture directories, match the query and operation semantics, and replace only the subject-specific adapters. Keep the timing endpoints and validation rules identical. A core call, a UI Automation observation and a frame callback measure different events.

To recalculate the tables without launching the app, run `python -B benchmarks/audit/results.py benchmarks/audit/windows-b5bca81.json`. The shipped runner uses different default datasets for the core, desktop and transfer suites. Directly mixing those results would break the same-input comparison. This audit therefore uses a separate driver and the existing native probe.

---

### macOS Apple M4 Baseline (Phase 1 + Phase 2)

| Item | Configuration |
|---|---|
| Date | 13 December 2026 |
| CPU | Apple M4 · 10 logical processors |
| RAM | 24 GiB |
| Operating system | macOS 27.2.1 (26B131) · ARM64 |
| Display | Built-in Liquid Retina Display · 2560 × 1664 Retina |
| Compiler | Rust 1.100.0 (`0ef1bc386`) · `aarch64-apple-darwin` |

Raw JSON outputs: [macos-smoke.json](benchmarks/audit/macos-smoke.json), [macos-operations.json](benchmarks/audit/macos-operations.json), [macos-archive-browse.json](benchmarks/audit/macos-archive-browse.json), [macos-archive-extract.json](benchmarks/audit/macos-archive-extract.json), [macos-workflow-bulk.json](benchmarks/audit/macos-workflow-bulk.json), [macos-desktop.json](benchmarks/audit/macos-desktop.json), [macos-concurrent.json](benchmarks/audit/macos-concurrent.json).

**Core, transfers, archives, and bulk workflows (`cargo perf`, 3 warm-ups, n=31)**

| Scenario / Metric | Median (ms) | P95 (ms) |
|---|---:|---:|
| `smoke` (10,000 entries) · First batch (256) | 0.111 | 0.124 |
| `smoke` (10,000 entries) · Full sorted listing | 3.535 | 4.098 |
| `smoke` (10,000 entries) · Filter | 0.370 | 0.378 |
| `operations` · `transfer.large_files` (16 MiB) | 14.946 | 16.567 |
| `operations` · `transfer.small_files` (64 × 4 KiB) | 311.167 | 338.549 |
| `archive.browse` (64-entry ZIP) | 0.253 | 0.262 |
| `archive.extract` (64-entry ZIP) | 3.198 | 3.600 |
| `workflow.bulk` (64 bulk renames + folder size scan) | 2.945 | 3.738 |

**Native macOS GPUI window (`desktop` and `concurrent.io`, 1,000 entries)**

| Metric | `desktop` | `concurrent.io` | Samples |
|---|---:|---:|---:|
| `startup.main_to_list` | 233.150 ms | 218.707 ms | n=1 |
| `startup.launch_to_list` | 683.482 ms | 614.872 ms | n=1 |
| `navigation.first_visit` | 33.259 ms | 33.331 ms | n=1 |
| `navigation.revisit` | 33.367 ms | 33.330 ms | n=1 |
| `view.filter` | 33.297 ms | 33.394 ms | n=1 |
| `view.sort` | 33.340 ms | 33.342 ms | n=1 |
| `view.scroll` (median / p95) | 16.666 / 16.696 ms | 16.669 / 16.694 ms | n=32 |
| `input.selection` (median / p95) | 16.666 / 16.701 ms | 16.664 / 16.705 ms | n=32 |
| `thumbnails.load` | 33.337 ms | 33.309 ms | n=1 |
| `preview.open` (includes 80 ms delay) | 116.688 ms | 116.669 ms | n=1 |
| `resources.idle_cpu` | 0.009 % | 0.003 % | n=1 |
| `resources.idle_bytes` | 326.815 MB | 362.451 MB | n=1 |

---

### Windows search and indexing (Phase 3)

Measured on the development machine, not a clean reference host: the working tree was uncommitted (`dirty: true`), the OS cache state is unknown, and only 7 samples follow one warm-up, so the numbers are descriptive. Rerun on a macOS reference host before drawing conclusions about it.

| Item | Configuration |
|---|---|
| CPU | Intel Core i9-10900K · 20 logical processors |
| RAM | 32 GiB |
| Operating system | Windows 11 Pro · x86_64 |
| Dataset | 20,000 files in 200 folders, 5 extensions (`txt`, `md`, `pdf`, `png`, `rs`), tiny contents |
| Command | `cargo perf run --scenario search.index` and `--scenario search.content`, 1 warm-up, n=7 |

Raw JSON outputs: [windows-search-index.json](benchmarks/audit/windows-search-index.json), [windows-search-content.json](benchmarks/audit/windows-search-content.json).

| Metric | Median (ms) | Max (ms) |
|---|---:|---:|
| Build the index (`index_build`, scan of 20,000 entries) | 43.80 | 44.62 |
| Reconcile an unchanged index (`reconcile_unchanged`) | 10.70 | 11.11 |
| Name query for one file (`name`) | 1.07 | 1.93 |
| Name query matching every file (`name_common`, 500 verified hits) | 58.30 | 67.82 |
| Filter query `ext:pdf min:1b` (`filter`) | 36.74 | 42.94 |
| Fuzzy query (`fuzzy`) | 8.25 | 14.75 |
| Regular expression (`regex`) | 1.52 | 2.29 |
| Same name query, folder not indexed, read directly (`live_scan`) | 41.92 | 44.00 |
| Content search, first result (`search.content_first_ns`) | 269.66 | 277.31 |
| Content search, completion (`search.content_complete_ns`) | 516.83 | 530.75 |

The content workload scans the tree and reads supported files on demand. The first matching file appears before all files have been checked. The table uses a repeat run after the workspace builds finished. During concurrent builds, median completion took 964 ms for content search and 76 ms for indexing. These small samples describe this machine only.

### macOS search and folder listing (Phase 3 and 4)

Measured on 23 December 2026 on the Apple M4 from the baseline above, now with macOS 27.3 (26C62) and an uncommitted working tree. Other applications were running, so the numbers are descriptive. Same datasets and commands as the Windows run: 1 warm-up, n=7. Raw JSON outputs: [macos-search-index.json](benchmarks/audit/macos-search-index.json), [macos-search-content.json](benchmarks/audit/macos-search-content.json).

| Metric | Median (ms) | Max (ms) |
|---|---:|---:|
| Build the index (`index_build`, scan of 20,000 entries) | 34.12 | 36.76 |
| Reconcile an unchanged index (`reconcile_unchanged`) | 0.29 | 0.37 |
| Name query for one file (`name`) | 0.45 | 0.61 |
| Name query matching every file (`name_common`) | 8.52 | 10.21 |
| Filter query (`filter`) | 2.86 | 3.10 |
| Fuzzy query (`fuzzy`) | 4.06 | 4.99 |
| Regular expression (`regex`) | 0.54 | 0.80 |
| Folder not indexed, read directly (`live_scan`) | 35.68 | 39.43 |
| Content search, first result | 113.37 | 118.83 |
| Content search, completion | 113.38 | 118.84 |

Reading Finder's hidden flag one item at a time had slowed the listing down. Reading it in bulk recovers most of that (`cargo perf run --suite smoke`, 10,000 entries, n=31, same day):

| Metric | One lookup per item, median (ms) | Bulk read, median (ms) |
|---|---:|---:|
| First batch (256) | 0.431 | 0.219 |
| Full sorted listing | 15.804 | 7.645 |
| Filter | 0.415 | 0.403 |

Repeated bulk runs varied between 5 and 8 ms for the full listing. The December baseline of 3.5 ms did not read the flag and ran on an earlier macOS version.
