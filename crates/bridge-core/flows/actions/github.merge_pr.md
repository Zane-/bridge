---
schema: bridge-flow-action/v1
id: github.merge_pr
version: "1.0.0"
kind: action
name: Gated PR Merge
description: Merges a GitHub PR hub-side pinned to an exact 40-char head SHA under either an approved Bridge approval card or the hub auto-merge gate.
category: github
icon: git-merge
color: "#a78bfa"
runtime: deterministic
handler: "mcp://bridge/bridge_pr_merge"
side_effects: external_write
sealed: true
tags:
  - github
  - merge
  - autopilot
dry_run:
  mode: plan_only
  summary_template: "Would execute SHA-pinned {{inputs.merge_method}} merge of PR #{{inputs.pr_number}} @ {{inputs.head_sha}}"
  mock_output:
    merged: false
    merge_commit_sha: null
    gate_mode: auto_merge
    blocked_reason: "[dry-run] Irreversible merge intercepted in plan_only mode"
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Owning Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Advanced
  pr_number:
    type: integer
    required: true
    description: GitHub pull request number to merge.
    validation:
      min: 1
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr_number}}"
      supports_magic_vars: true
      group: Primary
  head_sha:
    type: sha
    required: true
    description: Exact 40-character head commit SHA; merge aborts if GitHub head moved.
    ui:
      widget: magic_var
      placeholder: "{{trigger.head_sha}}"
      supports_magic_vars: true
      group: Primary
  approval_id:
    type: "string?"
    required: false
    default: null
    description: Approved merge card ID (apr-...) from logic.approval_gate. Omit ONLY for hub-gated auto-merge projects.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Gate
  merge_method:
    type: "enum<merge|squash|rebase>"
    required: false
    default: squash
    description: Git merge strategy passed to GitHub.
    ui:
      widget: select
      group: Delivery
outputs:
  merged:
    type: boolean
    description: True iff GitHub completed the SHA-pinned merge.
  merge_commit_sha:
    type: "sha?"
    description: Resulting merge commit SHA on the base branch.
  gate_mode:
    type: "enum<approval_card|auto_merge>"
    description: Which Bridge authorization gate permitted the merge.
  blocked_reason:
    type: "string?"
    description: Explicit policy reason if the hub merge gate declined to merge.
---

## Purpose
Wraps `bridge_pr_merge` (`crates/bridge-mcp/src/tools/merge.rs`) so Flows can never bypass Bridge's strict cross-model review, verification suite, live green CI, goal, delegation, or global pause gates.

## Deterministic Binding
- Calls `mcp://bridge/bridge_pr_merge`. When `approval_id` is provided, atomically verifies and consumes the single-use `apr-...` card. When omitted, enforces project `auto_merge == true` plus every hub auto-merge invariant (failing closed if any gate is unmet).

## Dry-Run Behavior
Under Dry Run (`mode: plan_only`), NEVER merges on GitHub and NEVER consumes an approval card; records an irreversible `external_write` entry in the Mutation Plan.

## Error Handling
- `merge_gate_blocked`: One or more cross-model, verification, CI, conflict, goal, or delegation gates were not satisfied.
- `stale_head`: PR head SHA changed on GitHub.

## Examples
```yaml
- id: gated_merge
  use: github.merge_pr
  with:
    project_slug: "{{flow.project_slug}}"
    pr_number: "{{trigger.pr_number}}"
    head_sha: "{{trigger.head_sha}}"
    merge_method: squash
```
