# Development rules

These rules are mandatory for all agents, subagents, and human contributors. They apply to every current and future contribution across the repository.

## Human readability and maintainability

**Human readability comes first.** Keep the repository easy for developers to navigate, understand, debug, review, and extend by hand. Prioritize long-term human maintainability over convenience for AI tools.

- Make each section's purpose and behavior clear with minimal surrounding context. A developer should be able to understand it without AI assistance or extensive investigation of unrelated files.
- Give functions, variables, types, classes, and files descriptive names. Avoid cryptic abbreviations and unnecessary indirection.
- Use consistent formatting and meaningful whitespace to separate logical blocks.
- Prefer straightforward, explicit, idiomatic implementations over clever solutions. Introduce an abstraction only when you can explain the concrete problem it solves.
- Keep functions focused and organize files by responsibility. Avoid splitting a single operation across so many small functions or modules that its execution flow becomes hard to follow.
- Follow established language conventions and secure coding practices. Use strong types, handle errors explicitly, and test behavior in proportion to its complexity and risk.
- Use comments to explain the reasoning behind non-obvious decisions. Omit comments that merely restate the code.
- Avoid premature optimization, speculative architecture, and overengineering.
- Reuse existing components and abstractions. Do not introduce unnecessary dependencies.

## Performance and platform requirements

- Performance is a core product requirement. Prioritize fast startup, responsive interactions, smooth rendering, and low resource usage.
- Never block the UI thread with I/O or expensive computation.
- Avoid unnecessary allocations, cloning, rendering, and background work.
- Measure performance rather than assume it. Prevent regressions.
- Treat macOS and Windows as first-class platforms.
- Isolate platform-specific code and provide graceful fallbacks.
- Respect native OS appearance, shortcuts, window behavior, and accessibility.
- Avoid hardcoded colors, dimensions, and platform assumptions.
- Do not patch or fork upstream dependencies without approval.

## Verification

- Treat readability and maintainability as mandatory acceptance criteria. Revise any change that falls short before accepting it.
- Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.
- Use native UI tests for user-facing behavior and regressions.
- Inspect screenshots after visual changes.
- Benchmark performance-sensitive changes with realistic workloads.
- Verify platform-specific changes on the affected platforms.
- Never weaken or remove tests to make checks pass.
- Report failed checks and anything that could not be verified.
