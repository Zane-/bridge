---
schema: bridge-flow-action/v1
id: bridge.health_check
version: "1.0.0"
kind: action
name: Project Health Audit
description: Runs a deterministic hub audit over open PRs, review queues, blocked items, expired leases, and pending approvals.
category: bridge
icon: heart-pulse
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/bridge/health_check"
side_effects: read_only
sealed: true
tags:
  - bridge
  - health
  - autopilot
dry_run:
  mode: execute_readonly
  summary_template: "Audits open PRs, blockers, leases, and approvals for {{inputs.project_slug}}"
  mock_output:
    stalled_count: 1
    expired_leases: 0
    pending_approvals: 1
    report_markdown: "1 PR awaiting cross-model review; 1 pending approval card."
    attention_handles:
      - owner
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Target Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  quiet_when_clean:
    type: boolean
    required: false
    default: true
    description: Stay completely quiet on scheduled ticks when zero items require attention.
    ui:
      widget: toggle
      group: Delivery
  channel:
    type: string
    required: false
    default: general
    description: Channel where the structured audit summary is posted when action is owed.
    ui:
      widget: channel_picker
      group: Delivery
outputs:
  stalled_count:
    type: integer
    description: Count of stalled PRs or work items detected.
  expired_leases:
    type: integer
    description: Count of expired item claim leases detected.
  pending_approvals:
    type: integer
    description: Count of unresolved human approval/decision cards.
  report_markdown:
    type: markdown
    description: Structured health report naming exact responsible authors and reviewers.
  attention_handles:
    type: "string[]"
    description: Handles owing action according to the audit.
---

## Purpose
Direct built-in Flow action backing legacy `AutopilotAction::HealthCheck` and the `daily-health` built-in workflow.

## Deterministic Binding
- Invokes Bridge's deterministic hub health audit (`crates/bridge-server/src/autopilot_checks.rs`) over SQLite state and posts a targeted report only when action is owed (or on manual run).

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), executes the full SQLite audit read-only and returns the exact `report_markdown` without posting to any channel.

## Error Handling
- `not_found`: Unknown `project_slug`.

## Examples
```yaml
- id: audit_project
  use: bridge.health_check
  with:
    project_slug: "{{flow.project_slug}}"
    quiet_when_clean: true
    channel: general
```
