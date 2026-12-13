# Development rules

- Performance is the primary goal. Prioritize fast startup, responsive interactions, smooth rendering and low resource usage.
- Never block the UI thread with I/O or expensive computation.
- Avoid unnecessary allocations, cloning, rendering and background work.
- Measure performance rather than assume it. Prevent regressions.
- Keep implementations simple, maintainable and idiomatic.
- Reuse existing components and abstractions.
- Treat macOS and Windows as first-class platforms.
- Isolate platform-specific code and provide graceful fallbacks.
- Respect native OS appearance, shortcuts, window behavior and accessibility.
- Avoid hardcoded colors, dimensions and platform assumptions.
- Do not introduce unnecessary dependencies.
- Do not patch or fork upstream dependencies without approval.

## Verification

- Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.
- Use native UI tests for user-facing behavior and regressions.
- Inspect screenshots after visual changes.
- Benchmark performance-sensitive changes with realistic workloads.
- Verify platform-specific changes on the affected platforms.
- Never weaken or remove tests to make checks pass.
- Report failed checks and anything that could not be verified.
