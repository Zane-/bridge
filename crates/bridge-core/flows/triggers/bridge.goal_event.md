---
schema: bridge-flow-trigger/v1
id: bridge.goal_event
version: "1.0.0"
kind: trigger
name: Goal Event
description: Fires when a Bridge Goal emits a lifecycle event such as a linked PR merging, a meeting completing, a checklist step submission, a metric regression, or daily budget exhaustion.
category: bridge
icon: target
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/trigger/bridge_goal"
side_effects: read_only
sealed: true
tags:
  - bridge
  - goals
dry_run:
  mode: mock_output
  summary_template: "Simulated goal event {{outputs.event_kind}} on {{outputs.goal_id}}"
  mock_output:
    project_slug: project-alpha
    goal_id: goal-0001
    event_kind: pr_merged
    payload:
      pr_number: 42
      item_id: item-0042
      title: "Reduce p95 query latency"
inputs:
  event_kind:
    type: "enum<pr_merged|meeting_completed|step_submitted|regressed|budget_exhausted>?"
    required: false
    default: null
    description: Optional goal lifecycle event kind filter (omit or leave null to match all supported goal events).
    ui:
      widget: select
      group: Primary
  goal_id:
    type: "string?"
    required: false
    default: null
    description: Optional Goal ID scope filter (omit or leave null to match all goals in the project).
    ui:
      widget: text
      placeholder: "goal-0001"
      group: Filters
outputs:
  project_slug:
    type: string
    description: Owning Bridge project slug.
  goal_id:
    type: string
    description: Target Bridge Goal ID.
  event_kind:
    type: "enum<pr_merged|meeting_completed|step_submitted|regressed|budget_exhausted>"
    description: Matched goal lifecycle event kind.
  payload:
    type: json
    description: Structured event-specific JSON payload.
---

## Purpose
Enables event-driven Bridge Flows to react immediately to autonomous Goal milestones and safety events (`HubEvent::GoalEvent`), including linked PR merges, completed multi-agent meetings, submitted qualitative checklist steps, metric regressions, and daily turn budget exhaustion.

## Deterministic Binding
- Subscribes to `HubEvent::GoalEvent { project_slug, goal_id, event_kind, payload }`.
- Filters by `project_slug` plus optional `event_kind` and `goal_id` configuration inputs.
- Supported `event_kind` values: `pr_merged`, `meeting_completed`, `step_submitted`, `regressed`, `budget_exhausted`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), emits `dry_run.mock_output` without mutating goal state or trigger cursors.

## Error Handling
- `invalid_input`: Unsupported `event_kind` token rejected during Flow validation.

## Examples
```yaml
trigger:
  use: bridge.goal_event
  with:
    event_kind: meeting_completed
    goal_id: null
```
