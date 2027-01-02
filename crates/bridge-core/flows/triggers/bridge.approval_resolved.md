---
schema: bridge-flow-trigger/v1
id: bridge.approval_resolved
version: "1.0.0"
kind: trigger
name: Approval Resolved
description: Fires when a signed-in human approves, rejects, decides, cancels, or expires a Bridge Approval or Decision card.
category: bridge
icon: shield-check
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/trigger/bridge_approval"
side_effects: read_only
sealed: true
tags:
  - bridge
  - approvals
  - human_gate
dry_run:
  mode: mock_output
  summary_template: "Simulated approval {{outputs.approval.state}} for {{outputs.action_kind}} on {{outputs.target}}"
  mock_output:
    project_slug: bridge
    channel: merges
    action_kind: merge_pr
    target: "acme/bridge PR #412 @ a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
    approval:
      approval_id: apr-dryrun-0001
      kind: approval
      state: approved
      approved: true
      decision: Approve
      selected_options:
        - Approve
      decision_text: null
      decision_note: "Looks good to land"
      decided_by: owner
      decided_at: "2027-01-01T19:00:00Z"
inputs:
  action_kinds:
    type: "string[]"
    required: false
    default: []
    description: Optional filter on ApprovalRequest.action_kind (e.g. merge_pr, deploy_prod, accept_rfc).
    ui:
      widget: multiselect
      placeholder: "merge_pr, deploy_prod"
      group: Primary
  states:
    type: "enum<approved|rejected|decided|expired|cancelled>[]"
    required: false
    default:
      - approved
      - decided
    description: Terminal ApprovalState values that activate this flow.
    ui:
      widget: multiselect
      group: Primary
  channels:
    type: "string[]"
    required: false
    default: []
    description: Optional channel filter where the approval card was raised.
    ui:
      widget: channel_picker
      group: Filters
outputs:
  project_slug:
    type: string
    description: Owning Bridge project slug.
  channel:
    type: string
    description: Channel or thread where the approval card lives.
  action_kind:
    type: string
    description: Machine-readable action identifier from ApprovalRequest.action_kind.
  target:
    type: string
    description: Exact target string verified by the human operator.
  approval:
    type: ApprovalResult
    description: Server-verified ApprovalResult snapshot.
---

## Purpose
Enables decoupled post-approval workflows whenever a human resolves a Bridge `ApprovalRequest` card (distinct from inline `logic.approval_gate`, which suspends an in-flight run).

## Deterministic Binding
- Subscribes to `HubEvent::ApprovalUpdated(ApprovalRequest)`.
- Verifies terminal state transition (`pending -> approved|rejected|decided|expired|cancelled`) and deduplicates by `approval.id`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), supplies a synthetic approved `ApprovalResult` fixture without touching SQLite approval rows.

## Error Handling
- `invalid_input`: Invalid state name rejected statically during validation.

## Examples
```yaml
trigger:
  use: bridge.approval_resolved
  with:
    action_kinds: [deploy_prod, accept_rfc]
    states: [approved, decided]
```
