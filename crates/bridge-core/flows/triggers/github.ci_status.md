---
schema: bridge-flow-trigger/v1
id: github.ci_status
version: "1.0.0"
kind: trigger
name: GitHub CI Status
description: Fires when a pull request or default branch CI checks_status transitions to failed, passed, or pending.
category: github
icon: activity
color: "#a78bfa"
runtime: deterministic
handler: "builtin://flows/trigger/github_ci"
side_effects: read_only
sealed: true
tags:
  - github
  - ci
  - autopilot
dry_run:
  mode: mock_output
  summary_template: "Simulated CI {{outputs.status}} on PR #{{outputs.pr_number}} @ {{outputs.head_sha}}"
  mock_output:
    project_slug: bridge
    repo: acme/bridge
    item_id: item-pr-412
    pr_number: 412
    branch: bridge/claude-dev/flow-webhook-auth
    head_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
    status: failed
    previous_status: pending
    failed_check_names:
      - cargo-test
      - clippy
    dedup_key: "ci:acme/bridge:a1b2c3d4e5f60718293a4b5c6d7e8f9012345678:failed"
inputs:
  status:
    type: "enum<failed|passed|pending>"
    required: true
    default: failed
    description: Canonical ChecksStatusClass transition that activates this flow.
    ui:
      widget: select
      group: Primary
  target_scope:
    type: "enum<pull_requests|default_branch|all>"
    required: false
    default: pull_requests
    description: Whether to watch pull requests, the project default branch, or both.
    ui:
      widget: select
      group: Filters
  check_name_globs:
    type: "string[]"
    required: false
    default: []
    description: Optional check run name filters (empty matches any check).
    ui:
      widget: multiselect
      placeholder: "cargo-test, e2e-*"
      group: Filters
  ignore_drafts:
    type: boolean
    required: false
    default: true
    description: Skip CI events on draft pull requests.
    ui:
      widget: toggle
      group: Filters
  cooldown_secs:
    type: integer
    required: false
    default: 120
    description: Minimum seconds between fires for the same PR or branch.
    validation:
      min: 30
      max: 86400
    ui:
      widget: number
      group: Advanced
outputs:
  project_slug:
    type: string
    description: Owning Bridge project slug.
  repo:
    type: string
    description: GitHub owner/repo slug.
  item_id:
    type: "string?"
    description: Bridge PR WorkItem ID (present for PR checks).
  pr_number:
    type: "integer?"
    description: GitHub PR number (present for PR checks).
  branch:
    type: string
    description: Head branch or default branch name.
  head_sha:
    type: sha
    description: Full 40-char commit SHA evaluated by CI.
  status:
    type: "enum<failed|passed|pending>"
    description: Canonical transitioned status.
  previous_status:
    type: "string?"
    description: Previous checks_status prior to transition.
  failed_check_names:
    type: "string[]"
    description: Deduplicated names of failing check runs.
  dedup_key:
    type: string
    description: Stable idempotency key for (repo, head_sha, status).
---

## Purpose
Subscribes to `HubEvent::PrChecksChanged` and normalizes raw GitHub check strings via `bridge_core::autopilot::classify_checks_status`. Elevates legacy `AutopilotTrigger::ChecksFailed` and `AutopilotTrigger::ChecksPassed`.

## Deterministic Binding
- Listens to `HubEvent::PrChecksChanged` and default-branch check updates from `GitHubBridge`.
- Maps `ChecksStatusClass::Green -> passed`, `Failed -> failed`, `Pending -> pending`.
- Fires strictly on state transition (never re-firing continuously on unchanged status) and enforces `cooldown_secs` and `dedup_key`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), emits a realistic failed/passed CI fixture (or hydrates from a real PR's latest checks read-only) without modifying trigger cursors.

## Error Handling
- `stale_head`: If the PR's head SHA already advanced before dispatch, marks the trigger delivery superseded cleanly.

## Examples
```yaml
trigger:
  use: github.ci_status
  with:
    status: failed
    target_scope: pull_requests
    ignore_drafts: true
    cooldown_secs: 120
```
