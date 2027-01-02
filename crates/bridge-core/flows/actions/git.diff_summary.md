---
schema: bridge-flow-action/v1
id: git.diff_summary
version: "1.0.0"
kind: action
name: Structured Diff Summary
description: Computes a bounded, secret-redacted file/hunk diff summary matching Bridge's ItemDiffResponse.
category: github
icon: file-diff
color: "#a78bfa"
runtime: deterministic
handler: "builtin://flows/git/diff_summary"
side_effects: read_only
sealed: true
tags:
  - github
  - git
  - diff
dry_run:
  mode: execute_readonly
  summary_template: "Computes bounded secret-redacted diff for item {{inputs.item_id}} @ {{inputs.head_sha}}"
  mock_output:
    diff:
      item_id: item-pr-412
      base_ref: main
      base_sha: "99887766554433221100ffeeddccbbaa99887766"
      head_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
      source: local_git
      truncated: false
      total_files: 3
      total_additions: 84
      total_deletions: 12
      files: []
      unified_patch: "diff --git a/crates/bridge-server/src/flows/webhook.rs b/crates/bridge-server/src/flows/webhook.rs"
    changed_paths:
      - crates/bridge-server/src/flows/webhook.rs
      - crates/bridge-server/tests/flows_e2e_tests.rs
    is_large_diff: false
inputs:
  item_id:
    type: "string?"
    required: false
    default: null
    description: Bridge PR WorkItem ID to compute diff for.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.item_id}}"
      supports_magic_vars: true
      group: Primary
  base_ref:
    type: "string?"
    required: false
    default: null
    description: Optional base ref override (defaults to project default_branch).
    ui:
      widget: text
      supports_magic_vars: true
      group: Advanced
  head_sha:
    type: "sha?"
    required: false
    default: null
    description: Exact 40-char commit SHA to diff.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.head_sha}}"
      supports_magic_vars: true
      group: Primary
  max_files:
    type: integer
    required: false
    default: 50
    description: Maximum changed files included with hunks (default DIFF_MAX_FILES = 50).
    validation:
      min: 1
      max: 200
    ui:
      widget: number
      group: Limits
  max_total_bytes:
    type: integer
    required: false
    default: 262144
    description: Maximum total diff bytes returned (default DIFF_MAX_TOTAL_BYTES = 256 KiB).
    validation:
      min: 4096
      max: 1048576
    ui:
      widget: number
      group: Limits
outputs:
  diff:
    type: DiffSummary
    description: Structured, bounded, secret-redacted diff mirroring ItemDiffResponse.
  changed_paths:
    type: "filepath[]"
    description: List of changed repo-relative file paths.
  is_large_diff:
    type: boolean
    description: True when diff was truncated or exceeds 30 files / 1500 changed lines.
---

## Purpose
Produces a bounded, numbered-line, secret-redacted diff (`crates/bridge-core/src/diff.rs`) suitable for deterministic path guards and `agent.review_diff`.

## Deterministic Binding
- Invokes Bridge's diff parser (`parse_unified_diff`) over local git checkout or `GitHubBridge::pr_diff`, running every line through `redact_secrets`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), computes the live read-only diff (or uses `dry_run.mock_output` when no real PR exists in a synthetic test).

## Error Handling
- `not_found`: Unknown `item_id` or commit `head_sha`.

## Examples
```yaml
- id: diff
  use: git.diff_summary
  with:
    item_id: "{{trigger.pr.item_id}}"
    head_sha: "{{steps.fetch_pr.output.pr.head_sha}}"
    max_files: 50
```
