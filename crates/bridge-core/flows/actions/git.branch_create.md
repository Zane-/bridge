---
schema: bridge-flow-action/v1
id: git.branch_create
version: "1.0.0"
kind: action
name: Create Git Branch
description: Creates a fresh local git branch under bridge/<agent_id>/<name> off a base branch hub-side without overwriting existing refs.
category: github
icon: git-branch-plus
color: "#a78bfa"
runtime: deterministic
handler: "mcp://bridge/bridge_git_branch"
side_effects: workspace_write
sealed: true
tags:
  - github
  - git
  - branch
dry_run:
  mode: plan_only
  summary_template: "Would create branch '{{inputs.branch}}' off '{{inputs.base}}'"
  mock_output:
    branch: "bridge/claude-dev/ci-fix-pr-412"
    base: "main"
    base_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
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
  branch:
    type: string
    required: true
    description: New branch name under bridge/<agent_id>/<name> (validated by validate_safe_branch_name).
    ui:
      widget: text
      placeholder: "bridge/claude-dev/ci-fix-pr-{{trigger.pr_number}}"
      supports_magic_vars: true
      group: Primary
  base:
    type: "string?"
    required: false
    default: null
    description: Base branch (defaults to project.default_branch, usually main).
    ui:
      widget: text
      placeholder: "main"
      supports_magic_vars: true
      group: Primary
outputs:
  branch:
    type: string
    description: Created local branch name.
  base:
    type: string
    description: Resolved base branch name.
  base_sha:
    type: sha
    description: Exact 40-char base commit SHA the branch was cut from.
---

## Purpose
Safely cuts an isolated branch hub-side for automated fixes or generated PRs via `bridge_git_branch`, enforcing Bridge's `bridge/<agent_id>/` namespace and safe ref validation.

## Deterministic Binding
- Invokes `mcp://bridge/bridge_git_branch` (never overwrites an existing branch, never force-pushes, validates ref with `validate_safe_branch_name`).

## Dry-Run Behavior
Under Dry Run (`mode: plan_only`), creates no git ref; records a `workspace_write` entry in the Mutation Plan and emits `dry_run.mock_output`.

## Error Handling
- `invalid_input`: Invalid or unsafe branch name (e.g. `..`, leading `-`, `.lock`).
- `conflict`: Branch already exists.

## Examples
```yaml
- id: create_branch
  use: git.branch_create
  with:
    branch: "bridge/claude-dev/ci-fix-pr-{{trigger.pr_number}}"
    base: "{{trigger.branch}}"
```
