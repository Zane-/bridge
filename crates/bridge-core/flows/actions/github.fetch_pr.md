---
schema: bridge-flow-action/v1
id: github.fetch_pr
version: "1.0.0"
kind: action
name: Fetch Pull Request
description: Fetches live pull request metadata, mergeability, head SHA, check rollup, and open review findings.
category: github
icon: git-pull-request-arrow
color: "#a78bfa"
runtime: deterministic
handler: "builtin://flows/github/fetch_pr"
side_effects: read_only
sealed: true
tags:
  - github
  - pr
  - read
dry_run:
  mode: execute_readonly
  summary_template: "Fetches live PR #{{inputs.pr_number}} metadata in project {{inputs.project_slug}}"
  mock_output:
    pr:
      item_id: item-pr-412
      project_slug: bridge
      number: 412
      title: "feat(auth): enforce per-project token scoping on flow webhooks"
      url: "https://github.com/acme/bridge/pull/412"
      body: "Adds scoped HMAC webhook tokens for Flows."
      author_id: claude-dev
      author_model: claude-opus-4-6
      head_branch: bridge/claude-dev/flow-webhook-auth
      base_branch: main
      head_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
      is_draft: false
      is_fork: false
      has_conflicts: false
      checks_status: pending
      status: in_review
    mergeable: true
    checks_count: 4
    open_findings_count: 0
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
    description: GitHub pull request number to fetch.
    validation:
      min: 1
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.number}}"
      supports_magic_vars: true
      group: Primary
  sync_item:
    type: boolean
    required: false
    default: false
    description: When true, also syncs the Bridge WorkItem via bridge_github_sync (off by default to remain read-only).
    ui:
      widget: toggle
      group: Advanced
outputs:
  pr:
    type: PullRequest
    description: Canonical live PullRequest snapshot.
  mergeable:
    type: boolean
    description: True when GitHub reports no merge conflicts.
  checks_count:
    type: integer
    description: Total entries in GitHub statusCheckRollup.
  open_findings_count:
    type: integer
    description: Count of unresolved Bridge review findings on the tracked PR item.
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on:
    - rate_limit
    - transient_io
---

## Purpose
Hydrates fresh, authoritative GitHub + Bridge PR metadata at the start of any PR review, verification, or merge workflow.

## Deterministic Binding
- Queries `GitHubBridge` (`PrMergeState`) and the tracked SQLite `WorkItem` + `ReviewRecord` open findings count.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), reads live PR state with `sync_item` forced `false` (falling back to `dry_run.mock_output` when testing offline/synthetic PR numbers).

## Error Handling
- `not_found`: PR number does not exist in the project's linked repository.
- `rate_limit`: Retries with backoff per `retry_policy`.

## Examples
```yaml
- id: fetch_pr
  use: github.fetch_pr
  with:
    project_slug: "{{flow.project_slug}}"
    pr_number: "{{trigger.pr.number}}"
```
