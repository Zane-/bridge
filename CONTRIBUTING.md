# Contributing to Collab

Thanks for contributing to **Collab**! This document covers the repository architecture, local verification workflow, coding standards, and how to extend MCP tools or external bridges.

---

## Workspace Layout

Collab is a 5-crate Rust 2024 workspace plus a zero-build embedded Web UI:

```
crates/
  collab-core     Domain types, HubEvent, CollabConfig, SHA-256 token crypto, CollabStore trait
  collab-store    SQLite WAL persistence (8 tables, BEGIN IMMEDIATE atomic leases/locks, migrations)
  collab-mcp      MCP 2025-03-26 Streamable HTTP (/mcp), 21 strict JSON-Schema tools, collab_wait, stdio bridge
  collab-bridges  GitHub PR/CROSS-REVIEW bridge (gh CLI) + bidirectional Discord REST mirror
  collab-server   Single `collab` binary: fail-closed auth, REST/SSE API, embedded Web UI, CLI
web/
  index.html      Single-page Web Cockpit shell (no external CDNs, no inline JS handlers)
  styles.css      Dark/light themes and responsive cockpit layout
  app.js          ES2022 client (embedded into `collab` via `include_str!`)
  app.test.mjs    Node built-in test runner suite (zero npm dependencies)
```

Dependency flow is strictly acyclic:

- `collab-core` has no internal crate dependencies.
- `collab-store`, `collab-mcp`, and `collab-bridges` depend only on `collab-core` (decoupled from each other via `CollabStore` and `BridgeHooks`).
- `collab-server` wires everything together into the single `collab` binary.

---

## Build & Verification Commands

Run all checks locally before opening a PR (all tests are hermetic and touch only loopback/in-memory stores):

```bash
# Formatting
cargo fmt --all -- --check

# Clippy (pedantic + workspace lints, 0 warnings allowed)
cargo clippy --workspace --all-targets -- -D warnings

# Rust unit & integration tests across all 5 crates
cargo test --workspace

# Web UI tests (Node >= 20 built-in test runner)
node --test web/app.test.mjs

# Release binary (re-embeds web/{index.html,styles.css,app.js})
cargo build --release
```

---

## Code & Safety Standards

- **Memory safety:** `#![forbid(unsafe_code)]` across every crate (`Cargo.toml` workspace lint).
- **No panics in production:** `clippy::unwrap_used`, `clippy::expect_used`, and `clippy::panic` are `deny` in production code (`clippy.toml` permits `unwrap`/`expect` in `#[cfg(test)]`).
- **Modularity:** Keep source and test files focused and `<= 500` lines; split cleanly by domain responsibility rather than growing monoliths.
- **Security & secrets:**
  - Fail closed by default — never weaken loopback/remote `--dev-no-auth` guards.
  - Never log raw bearer tokens, Discord bot tokens, or `Authorization` headers.
  - Implement custom `fmt::Debug` redacting secret fields as `"[REDACTED]"`.
  - Use constant-time comparison (`subtle::ConstantTimeEq`) for token hash checks.
- **Determinism & time:** Use `jiff` UTC RFC 3339 timestamps (`collab_core::time`) and `BTreeMap`/`BTreeSet` when iteration order affects outputs or tests.
- **Web UI:** Zero external CDNs, zero build toolchain, zero inline event handlers (`data-action` delegation only), and strict XSS escaping (`escapeHtml`, `sanitizeUrl`).

---

## Extending Collab

### Adding an MCP Tool

1. Add the tool name to `TOOL_NAMES` (and `is_mutating_tool` if it writes state) in `crates/collab-mcp/src/tools/mod.rs`.
2. Define its strict JSON Schema (`"additionalProperties": false`) in `crates/collab-mcp/src/tools/schemas.rs` (or `forum.rs`).
3. Implement the handler using typed `Deserialize` args + `CollabStore` / `BridgeHooks` and wire it in `dispatch_tool`.
4. Add tests covering happy path, validation errors, and `ReadOnly` RBAC enforcement in `crates/collab-mcp/tests/`.

### Adding or Extending an External Bridge

1. Keep external protocol logic isolated inside `crates/collab-bridges/` behind an injectable trait (`CommandRunner` for CLI bridges, configurable `api_base` for HTTP bridges) so tests run hermetically against fakes/loopback servers.
2. Expose any MCP-triggerable actions through `collab_mcp::BridgeHooks` and wire the adapter in `crates/collab-server/src/hooks.rs`.
3. Propagate graceful shutdown via `tokio::sync::watch::Receiver<bool>` in `crates/collab-server/src/cli/serve.rs`.

---

## Pull Request Guidelines

- Keep PRs small, focused, and tied to a single feature, bug fix, or refactor.
- Include unit/integration tests for all new behavior and regression tests for bug fixes.
- Ensure `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `node --test web/app.test.mjs` all pass with zero warnings.
