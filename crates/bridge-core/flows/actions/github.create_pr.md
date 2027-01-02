---
schema: bridge-flow-action/v1
id: github.create_pr
version: "1.0.0"
kind: action
name: Create Pull Request
description: Creates a GitHub pull request hub-side from a pushed bridge/<agent_id>/<name> branch (idempotent) and links optional Bridge items.
category: github
icon: git-pull-request-create
color: "#a78bfa"
runtime: deterministic
handler: "mcp://bridge/bridge_pr_create"
side_effects: external_write
sealed: true
tags:
  - github
  - pr
  - write
dry_run:
  mode: simulate
  summary_template: "Would create PR '{{inputs.title}}' from '{{inputs.head}}' -> '{{inputs.base}}' (draft={{inputs.draft}})"
  mock_output:
    pr_number: 413
    url: "https://github.com/acme/bridge/pull/413"
    head_sha: "f0e1d2c3b4a5968778695a4b3c2d1e0f12345678"
    is_draft: true
    created: true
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
  head:
    type: string
    required: true
    description: Pushed head branch under bridge/<agent_id>/<name>.
    ui:
      widget: magic_var
      placeholder: "{{steps.fix_agent.output.branch}}"
      supports_magic_vars: true
      group: Primary
  title:
    type: string
    required: true
    description: Single-line PR title (max 256 chars).
    validation:
      max_length: 256
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  body:
    type: markdown
    required: false
    default: ""
    description: Markdown pull request description.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  base:
    type: "string?"
    required: false
    default: null
    description: Target base branch (defaults to project.default_branch).
    ui:
      widget: text
      placeholder: "main"
      supports_magic_vars: true
      group: Primary
  draft:
    type: boolean
    required: false
    default: true
    description: Create as draft PR (recommended for automated fixes).
    ui:
      widget: toggle
      group: Delivery
  item_id:
    type: "string?"
    required: false
    default: null
    description: Optional Bridge WorkItem ID to attach pr_number/pr_url/head_sha onto.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Linking
  parent_id:
    type: "string?"
    required: false
    default: null
    description: Optional top-level parent Bridge task/PR ID to link the created PR under.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Linking
outputs:
  pr_number:
    type: integer
    description: Created or existing open GitHub PR number.
  url:
    type: url
    description: GitHub HTML URL for the pull request.
  head_sha:
    type: sha
    description: Current 40-char head commit SHA on GitHub.
  is_draft:
    type: boolean
    description: True if the PR is currently a draft.
  created:
    type: boolean
    description: True when newly created; false when an open PR for head already existed.
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on:
    - rate_limit
    - transient_io
---

## Purpose
Opens draft or ready pull requests hub-side via `bridge_pr_create`, working even when agent shells block outbound network access.

## Deterministic Binding
- Invokes `mcp://bridge/bridge_pr_create` with secret-redacted title/body, returning the existing open PR idempotently if one already exists for `head`.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), logs the exact planned PR title, head/base branches, and draft flag into the Mutation Plan and emits `dry_run.mock_output`.

## Error Handling
- `forbidden`: Branch outside caller's `bridge/<agent_id>/` namespace.
- `not_found`: Head branch was not pushed to origin yet.

## Examples
```yaml
- id: open_draft_pr
  use: github.create_pr
  with:
    head: "{{steps.fix_agent.output.branch}}"
    base: "{{trigger.branch}}"
    title: "fix(ci): {{steps.fix_agent.output.commit_message}}"
    draft: true
```
