---
schema: bridge-flow-trigger/v1
id: github.pr_event
version: "1.0.0"
kind: trigger
name: Pull Request Event
description: Fires when a GitHub pull request is opened, updated with a new head SHA, reviewed, or merged via Bridge GitHub sync.
category: github
icon: git-pull-request
color: "#a78bfa"
runtime: deterministic
handler: "builtin://flows/trigger/github_pr"
side_effects: read_only
sealed: true
tags:
  - github
  - pr
  - autopilot
dry_run:
  mode: mock_output
  summary_template: "Simulated PR {{outputs.event}} on #{{outputs.pr.number}} ({{outputs.pr.head_sha}})"
  mock_output:
    event: synchronize
    project_slug: bridge
    repo: acme/bridge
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
    previous_head_sha: "99887766554433221100ffeeddccbbaa99887766"
    actor_id: claude-dev
    dedup_key: "pr:item-pr-412:synchronize:a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
inputs:
  events:
    type: "enum<opened|synchronize|review_requested|changes_requested|approved|merged|closed>[]"
    required: true
    default:
      - opened
      - synchronize
    description: Pull request lifecycle transitions that trigger this flow.
    ui:
      widget: multiselect
      group: Primary
  ignore_drafts:
    type: boolean
    required: false
    default: true
    description: Skip draft pull requests until marked ready for review.
    ui:
      widget: toggle
      group: Filters
  ignore_forks:
    type: boolean
    required: false
    default: true
    description: Ignore cross-repository fork PRs when downstream steps execute code or agents.
    ui:
      widget: toggle
      group: Filters
  base_branches:
    type: "string[]"
    required: false
    default:
      - main
    description: Only match PRs targeting one of these base branches (empty matches all).
    ui:
      widget: multiselect
      placeholder: "main"
      group: Filters
  path_globs:
    type: "string[]"
    required: false
    default: []
    description: Optional repo-relative file globs; fires only if at least one changed file matches.
    ui:
      widget: multiselect
      placeholder: "crates/**, app/src/**"
      group: Filters
  cooldown_secs:
    type: integer
    required: false
    default: 60
    description: Minimum seconds between automatic fires per PR number.
    validation:
      min: 30
      max: 86400
    ui:
      widget: number
      group: Advanced
outputs:
  event:
    type: "enum<opened|synchronize|review_requested|changes_requested|approved|merged|closed>"
    description: Matched lifecycle transition.
  project_slug:
    type: string
    description: Bridge project slug owning the tracked PR work item.
  repo:
    type: string
    description: GitHub owner/repo slug.
  pr:
    type: PullRequest
    description: Canonical typed PullRequest snapshot at the triggering head_sha.
  previous_head_sha:
    type: "sha?"
    description: Prior 40-char commit SHA when event is synchronize.
  actor_id:
    type: string
    description: Author or reviewer handle that initiated the event.
  dedup_key:
    type: string
    description: Stable idempotency key preventing duplicate runs on repeated sync polls.
---

## Purpose
Subscribes to Bridge's canonical pull request lifecycle stream produced by `GitHubBridge::sync_open_prs` and authenticated GitHub webhooks. Elevates legacy `AutopilotTrigger::PrHeadUpdated` and `AutopilotTrigger::ChangesRequested`.

## Deterministic Binding
- Subscribes to `HubEvent::ItemUpdated` (`ItemKind::Pr`) and `HubEvent::ReviewSubmitted`.
- Tracks `(item_id, last_head_sha, last_status)` in `flow_trigger_state` to detect exact transitions (`opened`, `synchronize`, `changes_requested`, `approved`, `merged`, `closed`).
- Applies `ignore_drafts`, `ignore_forks`, `base_branches`, `path_globs`, and per-PR `cooldown_secs` while respecting `DispatchControl.paused`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), hydrates `{{trigger.pr}}` from a selected live project PR read-only or uses `dry_run.mock_output` without advancing `flow_trigger_state`.

## Error Handling
- `project_unlinked`: Warns in Flow Health if the project has no configured GitHub `repo`.
- `connector_unavailable`: Defers cursor advancement on transient `gh` rate limits so events are never dropped.

## Examples
```yaml
trigger:
  use: github.pr_event
  with:
    events: [opened, synchronize]
    ignore_drafts: true
    ignore_forks: true
    base_branches: [main]
    cooldown_secs: 60
```
