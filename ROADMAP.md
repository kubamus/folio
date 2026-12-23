# Folio Roadmap

Folio is a fast, reliable, native-feeling file manager for Windows and macOS. Its goal is to replace File Explorer and Finder for everyday file management while offering better performance, navigation, and power-user tools.

## Principles

- **Performance first:** Keep the UI responsive, including during slow I/O, large directory scans, search, and transfers.
- **Data safety:** Never trade file integrity, metadata preservation, or recoverability for speed.
- **Native experience:** Follow platform conventions, integrate with public OS APIs, and support accessibility from the start.
- **Shared core, native integration:** Share file-management logic where practical while respecting platform-specific behavior.
- **Progressive complexity:** Keep common actions simple and advanced features discoverable but optional.
- **Measured releases:** Benchmark and test every phase on both Windows and macOS. Give agents a repeatable, automated way to measure performance and detect regressions.

Checked items have an implementation and tests. Unchecked items may be partially implemented. Each phase still requires validation on Windows and macOS before release. The phases define delivery order, not dates. Platform-dependent features use supported OS APIs where available, with explicit limitations or native delegation where necessary.

In Phases 1–5, use familiar platform conventions and straightforward layouts. Fix usability and accessibility issues as they arise. Reserve the full visual and interaction redesign for Phase 6, once the core and advanced workflows are available to review together.

## Phase 1 — Core file manager (MVP)

**Goal:** Browse local files and perform common file operations safely, with a fast and usable interface on both platforms.

**Complete** — All Phase 1 items are implemented and verified by automated tests. The [development build](README.md) includes local file operations, tabs, view controls, filtered and recursive search, and previews. File transfers stage copies beside their destination and use exclusive publication. See [file safety](README.md#file-safety) for recovery boundaries. Items requiring interactive OS integration, physical removable hardware, multi-monitor DPI, or macOS reference benchmark validation have been moved to [Phase 3](#deferred-phase-1-os-hardware-and-benchmark-validation).

### Navigation

- [x] Back, forward, up, and home navigation.
- [x] Editable breadcrumb address bar with direct path entry and path autocomplete.
- [x] Sidebar with home, standard user folders, pinned folders, drives, and mounted volumes.
- [x] Navigation history.
- [x] Tabs and multiple windows.
- [x] Open paths passed through the command line or OS launch events.

### File views and selection

- [x] List, details, and grid/icon views.
- [x] Sort by name, type, size, and date.
- [x] Group files by supported properties.
- [x] Customizable details columns and adjustable icon sizes.
- [x] Toggle hidden files and file extensions.
- [x] Native file and folder icons.
- [x] Single, multiple, range, and select-all selection.
- [x] Keyboard navigation, type-to-select, and inline rename.
- [x] Loading, empty, inaccessible, and error states.

### File operations

- [x] Create files and folders.
- [x] Copy, cut, paste, move, rename, and duplicate files and folders.
- [x] Move items to the system Trash or Recycle Bin and permanently delete with appropriate safeguards.
- [x] Restore supported items from Trash or Recycle Bin.
- [x] Undo and redo reversible file operations; identify irreversible operations explicitly.
- [x] File conflict handling: replace, skip, keep both, and apply to remaining conflicts.
- [x] Transfer progress, cancellation, and clear partial-failure reporting.
- [x] Basic file and folder properties: type, size, location, dates, and attributes.

### Basic search and previews

- [x] Search and filter the current directory.
- [x] Recursive filename and extension search with incremental results and cancellation.
- [x] Filter by size, file type, and date.
- [x] Image and text previews.
- [x] PDF previews using a suitable renderer or supported OS integration.
- [x] File thumbnails with generic icon fallback.

### Local storage and interface

- [x] Display drive capacity and free space.
- [x] Light and dark themes, system theme following, and system accent colors where appropriate.
- [x] Platform-standard shortcuts and full keyboard access to core workflows.
- [x] Accessibility foundation: semantic controls, focus management, screen-reader labels, and selection state.

### Safety and performance foundation

- [x] Keep blocking filesystem I/O off the UI thread; bound concurrency and cancel obsolete work.
- [x] Virtualize large file views and load directory entries incrementally.
- [x] Load expensive metadata and thumbnails on demand with bounded caches.
- [x] Watch visible directories for external file changes; reconcile missed events.
- [x] Handle long paths, Unicode, case sensitivity, reserved names, and platform-specific path rules.
- [x] Handle permission errors, locked files, missing files, and disconnected drives.
- [x] Detect symbolic link loops and avoid unintended traversal or deletion through links.
- [x] Preserve relevant timestamps, permissions, extended attributes, ACLs, alternate data streams, and other metadata where supported; report limitations.
- [x] Make cross-volume moves safe: copy successfully before removing the source.
- [x] Handle interrupted transfers without silently losing source data or overwriting valid destinations.
- [x] Recognize cloud placeholders and avoid unintended downloads during listing or metadata collection.
- [x] Establish automated tests and cross-platform CI.
- [x] Add a fast benchmark suite for local optimization loops and a broader suite for release validation.

**Exit criteria:** Users can browse local storage and complete routine file operations on both platforms without UI freezes or silent data loss. Core keyboard workflows and basic accessibility pass tests. The benchmark runner works on both platforms, produces machine-readable results, and supports repeatable baseline comparisons.

## Phase 2 — Daily driver

**Goal:** Make Folio suitable for routine use without falling back to Finder or Explorer for common workflows.

**Complete** — All Phase 2 items are implemented and verified by automated core, platform, and headless GPUI UI tests.

### Navigation and workspace

- [x] Restore tabs, windows, paths, and navigation state between sessions.
- [x] Expandable folder tree.
- [x] Recent files and folders with clear-history controls.
- [x] Split-pane navigation with independent paths and selections.
- [x] Finder-style column view.
- [x] Gallery view.
- [x] Remember per-folder view, sort, grouping, and column preferences.
- [x] Calculate folder sizes on demand with progress and cancellation.

### File operations and metadata

- [x] Transfer queue with concurrent-operation limits, pause, and resume where supported.
- [x] Bulk rename with live preview, conflict detection, and undo for supported changes.
- [x] Create and manage symbolic links, Windows shortcuts, and macOS aliases.
- [x] Display link targets and distinguish links from regular files and directories.
- [x] Inspect and edit supported file permissions and attributes.
- [x] Detailed file properties and metadata inspection.
- [x] Open with, default application actions, and reveal file location.
- [x] Durable operation journal for recovery of interrupted or partially completed operations.
- [x] Crash recovery for workspace state and recoverable file operations.

### Previews

- [x] Spacebar Quick Look with platform-appropriate shortcut behavior.
- [x] Toggleable preview sidebar.
- [x] Audio and video playback previews.
- [x] Office document previews where supported.
- [x] Source code previews with syntax highlighting.
- [x] Markdown rendering and font previews.
- [x] Preview error handling, cancellation, and resource limits for large or malformed files.

### Archives

- [x] Create and extract ZIP archives.
- [x] Read and extract 7z, RAR, TAR, and GZIP; create formats where supported.
- [x] Browse supported archives as virtual folders.
- [x] Preview archive contents and extract individual entries.
- [x] Open and create supported password-protected archives.
- [x] Prevent archive path traversal, unsafe link extraction, and excessive resource use.

### UI customization

- [x] Customizable toolbar.
- [x] Customizable keyboard shortcuts with conflict detection.
- [x] Compact display mode.
- [x] Command palette for navigation and common actions.
- [x] Settings for default views, sorting, confirmation prompts, and startup behavior.

**Exit criteria:** Common file management, preview, archive, and multi-folder workflows are usable on both platforms. Interrupted operations and crashes recover safely. Existing Phase 1 performance and accessibility requirements continue to pass.

## Phase 3 — Search, indexing, and connected storage

**Goal:** Provide fast file discovery and reliable access to local, network, and cloud-backed files.

**Status** — Implemented, with live validation outstanding. Checked items have core, platform and headless GPUI tests. Unchecked items depend on a live provider, server or OS service that automated tests cannot stand in for: Windows Search queries, network discovery and connecting through the OS credential prompt, and OneDrive and iCloud states and actions. Each is listed under [Phase 3 live validation](#phase-3-live-validation). The phase exit criteria stay unmet until they pass. See [Search and indexing](README.md#search-and-indexing), [Network locations](README.md#network-locations) and [Cloud storage](README.md#cloud-storage).

### Search and indexing

- [x] System-wide indexed filename search across configured accessible locations.
- [ ] Integrate with Windows Search and macOS Spotlight where supported.
- [x] Provide an indexing strategy for locations not covered by native search, without unnecessary duplicate indexing.
- [x] Incremental index updates, background scans, and reconciliation after missed filesystem events.
- [x] Full-text content search for supported file formats.
- [x] Fuzzy matching and regular expression search.
- [x] Search by size, date, file type, metadata, and supported tags.
- [x] Saved searches and Smart Folder equivalents.
- [x] Instant, progressively rendered results with cancellation and useful ranking.
- [x] Configurable indexed locations, exclusions, and index maintenance controls.
- [x] Respect file permissions and avoid leaking inaccessible filenames or indexed content.

### Network and remote storage

- [x] Browse mounted SMB network shares and Windows UNC paths.
- [ ] Network device and share discovery where supported.
- [ ] Connect to remote servers and manage supported network connections.
- [x] Handle slow, disconnected, and reconnecting network locations without blocking the UI.
- [x] Support external changes, permissions, and transfer failures on network filesystems.
- [ ] Store connection credentials using the system credential store where required.

### Cloud storage

- [ ] Integrate with filesystem-backed OneDrive and iCloud Drive locations.
- [x] Recognize other filesystem-backed cloud providers where supported.
- [ ] Show online-only, locally available, pinned, syncing, and error states where exposed by the provider.
- [x] Open or hydrate online-only files on explicit user action.
- [ ] Support download, keep-offline, and free-local-space actions where public provider APIs permit.
- [x] Handle offline access, sync conflicts, placeholders, and provider-specific errors.
- [x] Avoid accidental hydration during thumbnail generation, folder scans, or indexing.

### Deferred Phase 1 OS, hardware, and benchmark validation

- [x] Open files and folders using system file associations.
- [x] Clipboard interoperability with Finder, Explorer, and other apps.
- [x] Internal and cross-application drag and drop.
- [ ] Internal and external drives, USB drives, and SD cards.
- [x] Safely eject supported removable volumes.
- [x] Native-feeling Windows and macOS window controls, menus, and interaction patterns.
- [ ] High-DPI rendering, scaling, and multi-monitor support.
- [x] Implement the agent-accessible benchmark runner described in **Performance benchmark harness** below before substantial optimization work.
- [x] Add end-to-end startup, navigation, scrolling, input latency, memory, CPU, and file-operation benchmarks; establish the first measured baseline on each platform.

### Phase 3 live validation

These need a real service, server, account or macOS machine. Folio must be run against test shares and test accounts, never a person's real data.

- [ ] Windows Search: compare results with Explorer across indexed folders and verify automatic fallback in the app. A Windows 11 probe confirmed two multiword filename matches in the public Start Menu against the filesystem, including localized shell folder names. The isolated test folder correctly reported no native coverage.
- [x] Spotlight: confirmed on macOS 27.3 with scoped name, content and tag queries, folders that Spotlight skips and a volume with indexing disabled. `mdutil` only reports whole volumes, so Folio looks up a few items of the folder instead. One known gap: Spotlight finds nothing for a word that ends in a literal `*`.
- [x] macOS: the whole test suite, including the opt-in desktop tests, and the [search benchmark](BENCHMARK.md#macos-search-and-folder-listing-phase-3-and-4) ran on an Apple M4 with macOS 27.3.
- [ ] Network: browse, reconnect and disconnect a real SMB share on Windows and macOS, including a server that goes offline mid-listing. On macOS, connecting, listing, writing, reusing a mount and disconnecting passed against a local Samba server, and a stopped server is reported at once. Disconnecting from a stopped server gives up with an error after a minute. Losing the server during a listing, and Windows, remain.
- [ ] Network: connect through the Windows credential prompt and the macOS Keychain flow, and confirm Folio never sees or stores the password.
- [ ] Network: device and share discovery on a real network (Windows network neighbourhood, macOS Bonjour). `dns-sd` browsing and resolving were confirmed only with a service advertised on the same Mac.
- [ ] Cloud: OneDrive on Windows and iCloud Drive on macOS show online-only, local, pinned, syncing and error states, and download, keep-offline and free-space act on a test account without hydrating anything else.
- [ ] Cloud: a folder scan, thumbnails, previews and indexing of a large online-only folder download nothing.


**Exit criteria:** Users can quickly find accessible files, work with network shares and cloud-backed folders, and distinguish local from remote content without freezes or accidental bulk downloads.

## Phase 4 — Native platform parity (1.0)

**Goal:** Become a dependable everyday replacement for Explorer and Finder, within supported OS integration limits.

**Status** — In development. See [native integration](README.md#native-integration) and [release tooling](packaging/README.md). Simulated registration and signing tests do not establish that signed builds install, launch and uninstall correctly on either OS. Keep the release gates open until tested on both systems.

Checked items have implementation and automated or Windows desktop coverage. The Windows GUI pass covered file and folder requests, contextual actions, status announcements through UI Automation, and keyboard focus. Windows uses the classic Shell menu and delegates portable devices to Explorer. Native preview handlers embedded in Folio, the Windows 11 compact menu and full screen-reader validation remain open.

On macOS 27.3 the unsigned universal package builds, launches and opens folders sent through Launch Services, and the desktop benchmark passes. The hidden flag is read in bulk with the names, because checking each item made listing 10,000 files about four times slower. Finder actions that need permission prompts and VoiceOver remain to be validated. The update client stages verified downloads in configured releases and waits for user consent. Signed deployment and recovery after a failed installation remain unverified.

### Shared system integration

- [ ] Optional default folder-handler registration with a reversible setup flow.
- [x] Support external open-folder and reveal-file requests where the OS or calling app allows.
- [x] Native context actions for supported file types and locations.
- [x] Open with and file association integration.
- [ ] Native file sharing and terminal launch actions.
- [ ] Native preview and thumbnail provider integration where available.
- [ ] Full accessibility validation, including screen readers, keyboard-only workflows, focus order, and high-contrast settings.
- [x] Respect reduced-motion and other applicable system accessibility preferences.

### Windows

- [x] Support native Windows Shell context menu commands and compatible third-party shell extensions.
- [ ] Integrate modern context menu commands where supported by public APIs; retain a compatible fallback.
- [x] Expose This PC, Home, Network, Recycle Bin, and other useful supported shell locations.
- [ ] Integrate Windows file properties, preview handlers, and shell thumbnails.
- [x] Support native Recycle Bin operations and restoration.
- [ ] Support `.lnk` files, Windows permissions, and relevant filesystem attributes.
- [x] Integrate Windows Share and Windows Terminal or the configured terminal.
- [ ] Support Windows Portable Devices / MTP browsing where practical.
- [x] Expose supported system folder-open and reveal workflows; document shortcuts and apps that still launch Explorer.
- [ ] Implement and validate UI Automation accessibility.

### macOS

- [ ] Integrate supported folder-open and reveal workflows; document Finder-only system behavior.
- [ ] Provide platform-standard context actions using supported macOS APIs; delegate unsupported Finder extensions when practical.
- [ ] Integrate Locations, Recents, mounted volumes, and Trash.
- [ ] Support native Trash operations and restoration where available.
- [ ] Integrate Quick Look and native thumbnail generation.
- [ ] Display and edit Finder tags, colors, and extended metadata where supported.
- [ ] Support macOS aliases, POSIX permissions, ACLs, and relevant extended attributes.
- [ ] Handle application bundles, packages, and hidden system locations correctly.
- [ ] Integrate the system Share Sheet, AirDrop where available, and Terminal or the configured terminal.
- [ ] Delegate iPhone and iPad device management to supported system applications or workflows.
- [ ] Implement and validate NSAccessibility and VoiceOver support.

### Release and reliability

- [ ] Signed Windows releases and signed, notarized macOS releases.
- [ ] Installers, uninstallers, and reversible system integration settings.
- [ ] Secure automatic updates with authenticity and integrity verification.
- [ ] Cross-platform regression testing for operations, metadata, links, search, cloud storage, previews, and accessibility.
- [ ] Test real storage types, including NTFS, APFS, exFAT, removable media, and SMB.
- [ ] Test low disk space, permission denial, concurrent changes, interrupted transfers, and crashes.
- [ ] Publish user documentation and an accurate platform feature/limitations matrix.

**Exit criteria:** Users can set up Folio as their everyday folder browser where supported. The release meets the performance gates below, passes reliability and accessibility tests, and clearly documents unavoidable OS limitations.

## Phase 5 — Advanced workflows and storage tools

**Goal:** Offer practical power-user features beyond the default file managers without slowing down common operations.

### Productivity

- [ ] Named workspaces and tab groups with persistent layouts.
- [ ] Advanced command palette actions for file management and workspace navigation.
- [ ] Custom themes.
- [ ] Configurable mouse gestures.
- [ ] Cross-platform file tags and colors, with native interoperability where supported and a clear fallback elsewhere.
- [ ] Persistent, searchable file-operation history with retention and privacy controls.
- [ ] Git status indicators for files and directories in working trees, loaded without blocking navigation.

### Advanced storage and file operations

- [ ] File checksum calculation and verification.
- [ ] Duplicate file detection using safe comparison and explicit user confirmation before deletion.
- [ ] Folder comparison by name, size, date, and optional content hash.
- [ ] Folder synchronization with dry runs, clear conflict handling, and explicit deletion safeguards.
- [ ] Storage usage visualization and largest-file/folder discovery.
- [ ] SFTP, WebDAV, and FTP access; prefer encrypted protocols and warn when FTP is unencrypted.
- [ ] Configurable archive compression settings.
- [ ] Archive integrity verification.
- [ ] 3D model previews with resource limits.

**Exit criteria:** Advanced features support real power-user workflows, destructive actions require appropriate safeguards, and benchmark results show no material regressions in routine navigation, search, or startup.

## Phase 6 — Full application redesign

**Goal** — Give Folio a consistent visual identity on Windows and macOS. Redesign complete workflows, from browsing files to recovering from interrupted transfers.

### Human-led design direction

- [ ] Walk through the working app on both platforms. Capture each screen and interaction state, and document where users lose context, miss actions, or struggle to recover.
- [ ] Have the project owner or a designer lead the visual direction. Use mockups and prototypes to try out representative workflows before implementing the redesign across the app.
- [ ] Define shared typography, spacing, colors, iconography, layout density, and control states. Document where Windows and macOS conventions differ.

### Redesign and implementation

- [ ] Record a performance baseline on each platform before changing the interface.
- [ ] Implement reusable controls and styles, then apply them across every window, view, menu, and dialog.
- [ ] Rework the window layout, sidebar, tabs, panes, toolbars, breadcrumbs, and command palette so users can tell where they are and which items an action will affect.
- [ ] Redesign file views, selection, search, filters, previews, archives, storage tools, and settings.
- [ ] Make transfer progress, conflicts, destructive actions, cancellation, and recovery clear. Cover loading, empty, offline, permission-denied, and error states.

### Validation

- [ ] Review before-and-after screenshots on both platforms across themes, display scales, window sizes, and content densities.
- [ ] Test real workflows with people, including finding a file, moving a selection between panes, and resolving a name conflict. Address problems observed during testing.
- [ ] Rerun native UI, keyboard, screen-reader, and file-safety tests. Compare performance with the pre-redesign baseline on each platform.

**Exit criteria** — The redesigned app covers every workflow from Phases 1–5. A human review of the running app on both platforms confirms the design direction is reflected throughout. Accessibility, file safety, and performance checks pass.

## Phase 7 — Extensibility and continued optimization

**Goal:** Extend Folio safely and refine it based on real workloads, without bloating the core application.

### Extensibility

- [ ] Documented, versioned plugin or extension interfaces.
- [ ] Extensible preview providers for additional file formats.
- [ ] Extension points for commands, context actions, metadata, and supported integrations.
- [ ] Explicit extension permissions and resource limits; isolate untrusted extension work where practical.
- [ ] Extension lifecycle management: enable, disable, update, and remove.
- [ ] SDK documentation and example extensions.
- [ ] Prevent extension failures from crashing or blocking the core application.

### Performance and maintenance

- [ ] Profile startup, navigation, rendering, search, thumbnails, and transfer workloads on both platforms.
- [ ] Optimize indexing, caching, memory allocation, and large-directory updates using benchmark data.
- [ ] Tune background work for low CPU usage, battery life, and slow storage.
- [ ] Run long-duration stress tests and detect resource leaks.
- [ ] Track performance regressions and filesystem compatibility in CI.
- [ ] Improve platform integration as supported OS APIs evolve.
- [ ] Audit dependencies, preview parsers, archive handling, updates, and extensions for security risks.

**Exit criteria:** Extensions can add useful functionality without compromising stability, privacy, or performance. The core stays usable with no extensions installed.

## Performance benchmark harness

**Goal:** Give humans and coding agents the same repeatable measurement interface so they can identify bottlenecks, make a focused change, measure its impact, and detect regressions without manual UI interaction.

### Benchmark command-line interface

- [x] Provide a single cross-platform `cargo perf` command through a Cargo alias backed by a Rust benchmark runner.
- [x] Support the following command contract; keep usage documented and stable for agents.

```sh
# Fast feedback for routine changes
cargo perf run --suite smoke --output target/perf/current.json

# Record a baseline before changing code
cargo perf run --suite smoke --output target/perf/baseline.json

# Run one workload during optimization
cargo perf run --scenario navigation.large --output target/perf/navigation.json

# Compare matching runs and fail on confirmed regressions
cargo perf compare --baseline target/perf/baseline.json --candidate target/perf/current.json

# Full validation before merging or releasing
cargo perf run --suite full --output target/perf/full.json

# Show available suites, scenarios, and options
cargo perf --help
```

The [current runner](README.md#benchmarks) keeps smoke and full comparable at 10,000 and 100,000 entries. Run `cargo perf run --suite operations` for validated transfers, `cargo perf run --suite desktop` for a native GPUI window, and `cargo perf run --scenario concurrent.io` to repeat the window workflow during background copies. Desktop measurements end at a GPUI frame callback. The catalog below remains the release specification. Controlled cache state, physical frame presentation, calibrated hardware profiles, long-duration resource stress, and the full reference baselines remain open.

### Benchmark design

- [ ] Generate deterministic, isolated fixture directories with fixed seeds: 100, 1,000, 10,000, 100,000, and 1,000,000 entries; include nested folders, mixed file sizes, images, and varied filenames. Generate fixtures outside measured intervals and validate their contents.
- [x] Provide a small smoke suite that targets a runtime under one minute on reference hardware, a focused single-scenario mode, and a full suite for larger and slower workloads.
- [ ] Add microbenchmarks for filesystem enumeration, sorting, filtering, indexing, thumbnail decoding, and other hot paths as they are implemented.
- [x] Add end-to-end benchmarks that drive the real GPUI application through deterministic actions and measure actual rendered, usable UI states rather than only internal function completion. Do not count headless or mocked rendering as proof of UI performance.
- [ ] Instrument process launch, first interactive frame, directory request, first usable list, full listing, input handling, frame presentation (where measurable), search results, thumbnail readiness, and file-operation completion. Use a monotonic clock and keep instrumentation overhead low.
- [ ] Measure frame-time distributions, input-to-visible-response latency, missed frame budgets, CPU, peak and steady-state memory, and applicable throughput. Use platform-supported metrics and clearly label their semantics.
- [ ] Automate controlled idle, navigation, scrolling, typing, preview, and transfer workloads, including interaction during concurrent background work and slow I/O.
- [ ] Support configurable warm-up and repetition counts; report sample counts, median, p95, and other relevant statistics. Use enough samples to support percentile claims; flag small-sample results.
- [ ] Separate cold process startup, cold filesystem-cache tests (only when cache state can be verified), and warm-cache tests. Do not claim a cold-cache result when the OS cache state is unknown.
- [ ] Use timeouts, validate functional results, clean up only runner-owned fixtures, and distinguish failed, skipped, unsupported, noisy, and successful measurements. Never score a failed or incomplete action as fast.
- [ ] Support native Windows and macOS profiling when a benchmark exposes a bottleneck; retain traces or profile artifact paths where available.

### Scenario catalog

| Scenario | Primary measurements | Required by |
| --- | --- | --- |
| `startup.cold`, `startup.warm` | Launch to first interactive frame, startup memory | Phase 1 |
| `navigation.cached`, `navigation.uncached` | Action to first usable list, full listing time | Phase 1 |
| `navigation.large` | First usable list, full enumeration, peak memory, cancellation | Phase 1 |
| `view.sort`, `view.filter` | Action to updated visible results | Phase 1 |
| `view.scroll`, `input.latency` | Frame times, missed frame budgets, input-to-visible-response latency | Phase 1 |
| `resources.idle`, `resources.stress` | CPU, steady-state and peak memory, resource growth | Phase 1 |
| `transfer.small_files`, `transfer.large_files` | Files/s, MB/s, completion time, data integrity | Phase 1 |
| `concurrent.io` | UI latency during transfers, enumeration, and simulated slow I/O | Phase 1 |
| `thumbnails.load`, `preview.open` | First visible thumbnail or preview, completion time, memory | Phase 1; expand in Phase 2 |
| `archive.browse`, `archive.extract` | First usable listing, extraction throughput, responsiveness | Phase 2 |
| `search.indexed`, `search.content` | Time to first results, total latency, correctness | Phase 3 |
| `index.build`, `index.update` | Entries/s, update latency, CPU, memory, index size | Phase 3 |
| `storage.network`, `storage.cloud` | Navigation latency, cancellation, UI responsiveness, unintended downloads | Phase 3 |
| `integration.native` | Native icons, context menus, preview and metadata latency | Phase 4 |
| `workflow.bulk`, `storage.scan` | Bulk operation and disk analysis throughput, responsiveness | Phases 2 and 5 |
| `extensions.overhead` | Startup, navigation, memory and latency with extensions enabled | Phase 7 |

### Results and regression checks

- [ ] Write versioned JSON results and a concise terminal summary containing scenario IDs, metric names, units, samples or distributions, status, and applicable targets.
- [ ] Record commit and dirty-tree state, build profile, runner and fixture versions, OS, CPU, RAM, GPU, refresh rate, storage, power mode where available, cache state, and benchmark configuration.
- [ ] Store generated results under `target/perf/` (ignored by Git); retain reference baselines and CI artifacts separately. Do not overwrite a baseline when running a candidate.
- [ ] Compare equivalent workloads, configurations, and machines only. Flag incompatible environments rather than presenting their results as reliable improvements or regressions.
- [ ] Report absolute values, percentage changes, uncertainty or run-to-run variation, target status, and regressions in other metrics. Treat absolute targets and relative regressions as separate checks.
- [ ] Start with a provisional 5% regression tolerance for stable latency/throughput metrics, adjusted using measured variance and absolute noise floors; define appropriate tolerances for memory, CPU, and frame metrics. Repeat borderline or noisy comparisons before failing a gate.
- [ ] Run smoke benchmarks in CI where supported; run full native UI benchmarks on controlled Windows and macOS reference machines. Shared CI runners may report trends but must not enforce strict timing gates unless their variance is characterized.
- [ ] Keep historical benchmark artifacts and document baseline changes. Never silently loosen targets, change workloads, or replace a baseline to make a regression pass.

### Agent optimization loop

For performance work, agents must:

1. Run relevant correctness tests and capture a release-build baseline on the current machine.
2. Select a measurable bottleneck or a missed target from the results; profile it when the cause is unclear.
3. Make one focused optimization without changing intended behavior or weakening safety guarantees.
4. Rerun the same scenario using the same fixture, settings, and environment; compare against the original baseline.
5. Keep changes only when the improvement exceeds measurement noise and relevant correctness tests still pass. Revert ineffective changes and investigate regressions in other metrics.
6. Repeat while there is a reproducible bottleneck and meaningful improvement. Stop when the target is met, gains fall within noise, or further optimization would harm correctness, UX, or maintainability.
7. Run the broader smoke suite and relevant integration tests before finishing; use the full suite for high-risk changes and release validation. Report before/after metrics, test results, and any unverified platforms or scenarios.

Agents must not optimize by skipping required work, hiding latency behind an incomplete UI, disabling safeguards, changing fixtures, suppressing failed results, or sacrificing file integrity. Keep the runner and measurement definitions independent of the code being optimized where practical.

## Performance targets

Performance is a release requirement across all phases, not a feature deferred until the end. The numbers below are proposed targets, not measured results. Record hardware, OS, storage, dataset, cache state, sample count, and percentile for every benchmark.

| Metric | Proposed target | Measurement |
| --- | --- | --- |
| Cold startup | <= 300 ms | Process launch to first interactive window on reference hardware; report cold and warm cache results separately. |
| Cached folder navigation | <= 50 ms | User action to first usable file list, p95. |
| Scrolling | Up to 120 FPS | Sustain the display refresh rate on reference hardware, with a frame budget of 8.33 ms at 120 Hz or 16.67 ms at 60 Hz. |
| Idle memory | <= 100 MB | Application-owned memory using a documented OS-specific metric, after settling with a typical folder open; include helper processes if used. |
| Idle CPU usage | <= 0.1% | Average process CPU consumption over a defined idle interval, using a documented normalization. |
| Large directory support | 1,000,000+ entries | Browse, scroll, filter, and cancel loading without exhausting memory or making the UI unresponsive. |
| Indexed search latency | <= 50 ms | Query to first usable results on a representative, ready local index, p95. |
| UI blocked by filesystem I/O | 0 frames | No synchronous filesystem I/O on the UI thread; verify under slow disk, network, and concurrent transfer workloads. |

- [ ] Establish Windows and macOS reference machines and benchmark datasets.
- [ ] Benchmark cold/warm startup, cached/uncached navigation, large directories, thumbnails, search, transfer throughput, idle usage, and concurrent workloads.
- [ ] Record first usable results separately from full enumeration or indexing completion.
- [ ] Measure input latency and frame-time distributions, not just average FPS.
- [ ] Benchmark local SSDs, slower and removable media, network shares, and cloud placeholders separately.
- [ ] Publish benchmark results and track regressions between releases.
- [ ] Add performance regression checks with tolerances based on measured benchmark variance.
- [ ] Revisit numerical targets if measurements show they are impractical on reference hardware; document any changes.

## Quality gates for every phase

- [ ] Run core unit tests, filesystem integration tests, and UI tests on Windows and macOS.
- [ ] Test normal operations, cancellation, errors, concurrency, and recovery using isolated test directories.
- [ ] Verify file contents and supported metadata after copy, move, rename, and restore operations.
- [ ] Test platform-specific paths, links, permissions, special files, and files changed by other processes.
- [ ] Verify no blocking filesystem work runs on the UI thread.
- [ ] Run applicable benchmark suites and compare against a compatible measured baseline; verify startup, navigation, scrolling, memory, and CPU targets and investigate confirmed regressions.
- [ ] Validate keyboard navigation, focus, scaling, themes, and accessibility for changed workflows.
- [ ] Document feature differences, unsupported operations, and known issues without claiming unsupported parity.

## Scope and platform limitations

Folio aims to replace the file-management role of Finder and File Explorer, not every function of the operating system shell.

Out of scope:

- Replacing the Windows desktop, taskbar, Start menu, or the macOS Finder system process.
- Replacing system-wide Open/Save dialogs used by other applications.
- Guaranteeing interception of every OS shortcut or application request that launches Finder or Explorer directly.
- Loading every third-party shell or Finder extension regardless of public API support.
- DLL injection, unsupported system hooks, system file modifications, or disabling OS security features.
- Building a cloud synchronization engine, office editor, AI-first file manager, or unrelated desktop utilities.

Prefer supported native APIs, user-controlled settings, and explicit delegation to system applications when full integration is not possible.
