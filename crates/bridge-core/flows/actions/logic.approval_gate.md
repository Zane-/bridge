---
schema: bridge-flow-action/v1
id: logic.approval_gate
version: "1.0.0"
kind: action
name: Human Approval Gate
description: Suspends the flow with a signed Bridge Approval or Decision card and resumes deterministically when a human responds.
category: logic
icon: shield-check
color: "#64748b"
runtime: deterministic
handler: "mcp://bridge/bridge_approval_request"
side_effects: human_gate
sealed: true
tags:
  - logic
  - approval
  - human_gate
dry_run:
  mode: simulate
  summary_template: "Would raise {{inputs.kind}} card '{{inputs.title}}' in #{{inputs.channel}} targeting '{{inputs.target}}'"
  mock_output:
    approval:
      approval_id: apr-dryrun-0001
      kind: approval
      state: approved
      approved: true
      decision: Approve
      selected_options:
        - Approve
      decision_text: null
      decision_note: "Simulated approval in dry run"
      decided_by: owner
      decided_at: "2027-01-01T19:00:00Z"
    approved: true
    approval_id: apr-dryrun-0001
    decided_by: owner
inputs:
  kind:
    type: "enum<approval|decision>"
    required: true
    default: approval
    description: "'approval' gates an action (Approve/Reject, one-time consumable); 'decision' asks an open question."
    ui:
      widget: select
      group: Primary
  action_kind:
    type: string
    required: false
    default: flow_gate
    description: Short single-line machine identifier (e.g. merge_pr, override_pr_block, deploy_release).
    ui:
      widget: text
      placeholder: "merge_pr"
      supports_magic_vars: true
      group: Primary
      depends_on: "kind == 'approval'"
  title:
    type: string
    required: true
    description: Concise single-line title rendered on the Needs You approval card.
    validation:
      max_length: 140
    ui:
      widget: text
      placeholder: "Approve merge for PR #{{trigger.pr.number}}"
      supports_magic_vars: true
      group: Primary
  target:
    type: string
    required: true
    description: Exact single-line target entity (never vague).
    ui:
      widget: text
      placeholder: "{{trigger.repo}} PR #{{trigger.pr.number}} @ {{trigger.pr.head_sha}}"
      supports_magic_vars: true
      group: Primary
  details:
    type: markdown
    required: false
    default: ""
    description: Markdown summary of findings, risk, and exact downstream effect.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  channel:
    type: string
    required: false
    default: reviews
    description: Bridge channel or thread where the approval card is posted.
    ui:
      widget: channel_picker
      supports_magic_vars: true
      group: Delivery
  options:
    type: "json[]"
    required: false
    default:
      - Approve
      - Reject
    description: Choice labels or structured { label, approves, description, recommended } specs.
    ui:
      widget: json_schema
      group: Advanced
  ttl_secs:
    type: integer
    required: false
    default: 86400
    description: Expiry window in seconds (default 24h; range 60..=2592000).
    validation:
      min: 60
      max: 2592000
    ui:
      widget: number
      group: Advanced
  auto_consume:
    type: boolean
    required: false
    default: false
    description: If true, immediately calls bridge_approval_consume on approval. Keep false when passing approval_id to github.merge_pr.
    ui:
      widget: toggle
      group: Advanced
      depends_on: "kind == 'approval'"
  on_reject:
    type: "enum<fail|continue>"
    required: false
    default: continue
    description: Whether rejecting/expiring fails the step immediately or yields approved=false for downstream logic.if_else handling.
    ui:
      widget: select
      group: Advanced
outputs:
  approval:
    type: ApprovalResult
    description: Server-verified ApprovalRequest outcome read via bridge_approval_get.
  approved:
    type: boolean
    description: True iff state == 'approved' and decision_approved == true (or state == 'decided' for decision cards).
  approval_id:
    type: string
    description: Canonical apr-<uuid> ID passable directly into github.merge_pr.
  decided_by:
    type: "string?"
    description: Verified signed-in admin handle who resolved the card.
---

## Purpose
First-class human-in-the-loop state machine pause backed by Bridge's cryptographically verified `ApprovalRequest` ledger (`crates/bridge-mcp/src/tools/approvals.rs`). Suspends the run in `waiting_approval` and raises a `needsYou.flows` badge.

## Deterministic Binding
1. Calls `mcp://bridge/bridge_approval_request` and stores `approval_id` on the step checkpoint.
2. Transitions step and run to `waiting_approval` until `HubEvent::ApprovalUpdated` resolves the card.
3. Verifies outcome via `mcp://bridge/bridge_approval_get`, optionally consumes via `bridge_approval_consume`, and enforces `on_reject`.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), creates no real card or push notification; records a `human_gate` entry in the Mutation Plan and emits `dry_run.mock_output`.

## Error Handling
- `approval_denied`: Raised when rejected/expired/cancelled and `on_reject == 'fail'`.

## Examples
```yaml
- id: human_signoff
  use: logic.approval_gate
  with:
    kind: approval
    action_kind: override_pr_block
    title: "Override PR block on #{{trigger.pr.number}}"
    target: "{{trigger.repo}} PR #{{trigger.pr.number}} @ {{trigger.pr.head_sha}}"
    channel: reviews
```
