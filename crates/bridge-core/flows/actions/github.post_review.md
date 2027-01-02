---
schema: bridge-flow-action/v1
id: github.post_review
version: "1.0.0"
kind: action
name: Post PR Review
description: Records a SHA-pinned peer/cross-model review in Bridge and optionally mirrors formatted findings to GitHub.
category: github
icon: message-square-code
color: "#a78bfa"
runtime: deterministic
handler: "mcp://bridge/bridge_review_submit"
side_effects: external_write
sealed: true
tags:
  - github
  - review
  - pr
dry_run:
  mode: simulate
  summary_template: "Would submit '{{inputs.verdict}}' review on {{inputs.item_id}} @ {{inputs.head_sha}} (post_to_github={{inputs.post_to_github}})"
  mock_output:
    review_id: rev-dryrun-0001
    github_comment_url: "https://github.com/acme/bridge/pull/412#pullrequestreview-dryrun"
    open_findings: 2
inputs:
  item_id:
    type: string
    required: true
    description: Bridge PR work item ID being reviewed.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.item_id}}"
      supports_magic_vars: true
      group: Primary
  head_sha:
    type: sha
    required: true
    description: Exact 40-char commit SHA reviewed.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.head_sha}}"
      supports_magic_vars: true
      group: Primary
  verdict:
    type: "enum<approved|changes_requested|commented>"
    required: true
    description: Review verdict recorded in Bridge and mirrored to GitHub (accepts approve/request_changes/comment aliases).
    ui:
      widget: select
      supports_magic_vars: true
      group: Primary
  summary:
    type: markdown
    required: true
    description: Concise review summary posted above structured findings.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  findings:
    type: "ReviewFinding[]"
    required: false
    default: []
    description: Structured findings anchored to file_line with severity, trace, and fix suggestion.
    ui:
      widget: magic_var
      placeholder: "{{steps.review.output.findings}}"
      supports_magic_vars: true
      group: Findings
  post_to_github:
    type: boolean
    required: false
    default: true
    description: Mirror formatted review + findings comment to GitHub via GitHubBridge hooks.
    ui:
      widget: toggle
      group: Delivery
  reviewer_id:
    type: "string?"
    required: false
    default: null
    description: Optional reviewer handle override (admin-only).
    ui:
      widget: agent_picker
      group: Advanced
outputs:
  review_id:
    type: string
    description: Persisted Bridge ReviewRecord ID.
  github_comment_url:
    type: "url?"
    description: Mirrored GitHub review/comment URL when post_to_github is true.
  open_findings:
    type: integer
    description: Count of findings created in open state.
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on:
    - rate_limit
    - transient_io
---

## Purpose
Submits a strongly-typed `ReviewRecord` bound to an exact commit SHA via `bridge_review_submit`, keeping Bridge's cross-model merge gate and GitHub PR conversation synchronized.

## Deterministic Binding
- Invokes `mcp://bridge/bridge_review_submit` enforcing `resolve_self_actor` anti-forgery and `redact_secrets` over all prose and findings.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), validates every `ReviewFinding`, renders the exact preview comment into the Mutation Plan, and returns synthetic `review_id` without writing to SQLite or GitHub.

## Error Handling
- `stale_head`: PR head SHA advanced since diff was computed.
- `forbidden`: Caller lacks write permission or tried to spoof `reviewer_id`.

## Examples
```yaml
- id: post_changes
  use: github.post_review
  with:
    item_id: "{{trigger.pr.item_id}}"
    head_sha: "{{trigger.pr.head_sha}}"
    verdict: changes_requested
    summary: "{{steps.review.output.summary}}"
    findings: "{{steps.review.output.findings}}"
    post_to_github: true
```
