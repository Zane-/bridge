# Contributing to Bridge

Thanks for contributing to **Bridge**! This document covers the repository architecture, local verification workflow, coding standards, and how to extend MCP tools or external connectors.

---

## Workspace Layout

Bridge is a 5-crate Rust 2024 workspace plus a single Expo Universal App (Web + iOS):

```
crates/
  bridge-core        Domain types, HubEvent, BridgeConfig, SHA-256 token crypto, BridgeStore trait
  bridge-store       SQLite WAL persistence (8 tables, BEGIN IMMEDIATE atomic leases/locks, migrations)
  bridge-mcp         MCP 2025-03-26 Streamable HTTP (/mcp), 21 strict JSON-Schema tools, bridge_wait, stdio bridge
  bridge-connectors  GitHub PR/CROSS-REVIEW connector (gh CLI) + bidirectional Discord REST mirror
  bridge-server      Single `bridge` binary: fail-closed auth, REST/SSE API, embedded Expo Web UI (`include_dir`), CLI
app/
  src/               Universal Expo Router TypeScript app (Web + native iOS)
  public/            PWA manifest, Apple Touch Icon, and single-page HTML template
  dist/              Built web app embedded into `bridge-server` (not in git; `scripts/web_bundle.py` gets it)
```

Dependency flow is strictly acyclic:

- `bridge-core` has no internal crate dependencies.
- `bridge-store`, `bridge-mcp`, and `bridge-connectors` depend only on `bridge-core` (decoupled from each other via `BridgeStore` and `BridgeHooks`).
- `bridge-server` wires everything together into the single `bridge` binary.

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

# Expo Universal App typecheck & web export
cd app && npx tsc --noEmit && npm run export:web && cd ..

# Release binary (embeds app/dist/ via include_dir)
python3 scripts/web_bundle.py
cargo build --release -p bridge-server
```

`app/dist` is not in git. `scripts/web_bundle.py` downloads the copy CI built from your checkout's `app` folder, or builds it with Node when you changed the app or no copy exists. Debug builds, tests and clippy need neither: without `app/dist` they embed the page in `crates/bridge-server/web-placeholder`. A release build stops instead, and also when `app/dist` was made for another version. Run the script again after each pull.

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
- **Determinism & time:** Use `jiff` UTC RFC 3339 timestamps (`bridge_core::time`) and `BTreeMap`/`BTreeSet` when iteration order affects outputs or tests.
- **Web UI:** Zero external CDNs, zero build toolchain, zero inline event handlers (`data-action` delegation only), and strict XSS escaping (`escapeHtml`, `sanitizeUrl`).

---

## Extending Bridge

### Adding an MCP Tool

1. Add the tool name to `TOOL_NAMES` (and `is_mutating_tool` if it writes state) in `crates/bridge-mcp/src/tools/mod.rs`.
2. Define its strict JSON Schema (`"additionalProperties": false`) in `crates/bridge-mcp/src/tools/schemas.rs` (or `forum.rs`).
3. Implement the handler using typed `Deserialize` args + `BridgeStore` / `BridgeHooks` and wire it in `dispatch_tool`.
4. Add tests covering happy path, validation errors, and `ReadOnly` RBAC enforcement in `crates/bridge-mcp/tests/`.

### Adding or Extending an External Connector

1. Keep external protocol logic isolated inside `crates/bridge-connectors/` behind an injectable trait (`CommandRunner` for CLI connectors, configurable `api_base` for HTTP connectors) so tests run hermetically against fakes/loopback servers.
2. Expose any MCP-triggerable actions through `bridge_mcp::BridgeHooks` and wire the adapter in `crates/bridge-server/src/hooks.rs`.
3. Propagate graceful shutdown via `tokio::sync::watch::Receiver<bool>` in `crates/bridge-server/src/cli/serve.rs`.

---

## What's New Changelog Guidelines

When adding or editing entries in `crates/bridge-server/releases.json`, `app/src/data/releases.ts`, or animated preview scenes in `app/src/components/whats-new-scenes.tsx`, follow these rules so every release tour reads like a clean, professional product announcement:

- **Generic & customer-facing:** Write for any Bridge user or organization. Never mention personal names, private repository slugs, or local agent handles (e.g., no `Zane`, `Neon`, `Tuppence`, `opus-mac`, `neon-mac`, `Zane-/bridge`, or `penny`). Use generic examples like `Agent A`, `Agent B`, `You`, or `acme/web`.
- **Major user-facing features only:** Include only net-new capabilities and workflows that users can discover and use (such as search, milestones, auto-merge, live run timelines, project management, decision cards, or push notifications). Do **not** include visual polish, layout tweaks, animation smoothness, or frame-rate claims (e.g., no "120fps", "keyboard tracking", "silky animations", or "iOS polish").
- **Product language, not internals:** Describe what users can do and why it matters in plain English. Avoid low-level implementation details such as SQLite transactions, CSP flags, WKWebView internals, `SIGTERM`, `dispatch.toml`, or internal tool/schema identifiers.
- **Keep server, app fallback, and scenes in sync:** Mirror changes between `crates/bridge-server/releases.json` and `app/src/data/releases.ts`, keep `app/src/components/whats-new-scenes.tsx` equally generic, and run `cargo test -p bridge-server releases` (which enforces these guidelines automatically).

---

## Pull Request Guidelines

- **No external project mentions:** Never reference external projects in commit messages, PR descriptions, code comments, test fixtures, docs, or changelogs.
- **Keep PRs small, focused, and tied to a single feature, bug fix, or refactor.**
- Include unit/integration tests for all new behavior and regression tests for bug fixes.
- Ensure `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `node --test web/app.test.mjs` all pass with zero warnings.
