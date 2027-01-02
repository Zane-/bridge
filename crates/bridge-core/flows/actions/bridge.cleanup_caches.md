---
schema: bridge-flow-action/v1
id: bridge.cleanup_caches
version: "1.0.0"
kind: action
name: Clean Toolchain Build Caches
description: Deterministically sweeps idle language build, test, and bundler caches (Rust, Node, Python, Swift/iOS, Go) without touching active runs or source files.
category: bridge
icon: trash-2
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/bridge/cleanup_caches"
side_effects: workspace_write
sealed: true
tags:
  - bridge
  - maintenance
  - caches
  - autopilot
dry_run:
  mode: plan_only
  summary_template: "Would sweep idle {{inputs.toolchain}} build/test caches for {{inputs.project_slug}}"
  mock_output:
    cleaned_toolchains:
      - rust
    removed_dirs: []
    reclaimed_bytes: 0
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Target Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  toolchain:
    type: "enum<all|rust|node|python|swift_ios|go>"
    required: false
    default: all
    description: Language toolchain scope (mirrors parse_cache_cleanup_toolchain_filter; 'all' cleans every detected project toolchain).
    ui:
      widget: select
      group: Primary
outputs:
  cleaned_toolchains:
    type: "string[]"
    description: Language toolchains swept.
  removed_dirs:
    type: "filepath[]"
    description: Cache directories evicted.
  reclaimed_bytes:
    type: integer
    description: Total disk space reclaimed in bytes.
---

## Purpose
Direct built-in Flow action backing legacy `AutopilotAction::CleanupCaches` and all 5 language-tailored built-in cache cleanup Flows (`rust`, `node`, `python`, `swift_ios`, `go`).

## Deterministic Binding
- Invokes Bridge's safe toolchain cache sweeper while skipping active `DispatchRun`s and locked worktrees, preserving source files and dependencies (`node_modules` itself is never deleted).

## Dry-Run Behavior
Under Dry Run (`mode: plan_only`), enumerates eligible stale cache directories and estimated reclaimable bytes into the Mutation Plan without removing any files.

## Error Handling
- `locked`: Active worktrees holding OS locks are skipped safely.

## Examples
```yaml
- id: sweep_caches
  use: bridge.cleanup_caches
  with:
    project_slug: "{{flow.project_slug}}"
    toolchain: rust
```
