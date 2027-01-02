---
schema: bridge-flow-trigger/v1
id: bridge.item_event
version: "1.0.0"
kind: trigger
name: Work Item Event
description: Fires when a Bridge WorkItem (task, PR, bug, design, discussion) is created, changes status, or is claimed/blocked.
category: bridge
icon: layers
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/trigger/bridge_item"
side_effects: read_only
sealed: true
tags:
  - bridge
  - items
dry_run:
  mode: mock_output
  summary_template: "Simulated item {{outputs.event}} on {{outputs.item.id}} ({{outputs.item.status}})"
  mock_output:
    event: status_changed
    project_slug: bridge
    item:
      id: item-398
      project_slug: bridge
      external_id: null
      title: "Support HMAC verification on Flows webhooks"
      kind: task
      status: blocked
      priority: P1
      description: "Needs secret vault policy decision before landing."
      author_id: zane
      assignee_id: claude-dev
      pr_number: null
      head_sha: null
      parent_id: null
      blocked_by:
        - item-390
      milestone_id: ms-flows-v1
      updated_at: "2027-01-01T19:00:00Z"
    previous_status: in_progress
    actor_id: claude-dev
    occurred_at: "2027-01-01T19:00:00Z"
inputs:
  events:
    type: "enum<created|status_changed|assigned|claimed|released|blocked|priority_changed>[]"
    required: true
    default:
      - created
      - status_changed
    description: Work item transitions that fire this trigger.
    ui:
      widget: multiselect
      group: Primary
  item_kinds:
    type: "enum<task|pr|bug|design|discussion>[]"
    required: false
    default: []
    description: Optional item kind filter (empty matches all kinds).
    ui:
      widget: multiselect
      group: Filters
  to_statuses:
    type: "enum<backlog|ready|in_progress|in_review|changes_requested|approved|merged|blocked|closed>[]"
    required: false
    default: []
    description: Only match status_changed transitions entering one of these states.
    ui:
      widget: multiselect
      group: Filters
      depends_on: "events contains 'status_changed'"
  priorities:
    type: "enum<P0|P1|P2|P3>[]"
    required: false
    default: []
    description: Optional scheduling priority filter.
    ui:
      widget: multiselect
      group: Filters
  milestone_id:
    type: "string?"
    required: false
    default: null
    description: Optional roadmap milestone scope filter.
    ui:
      widget: text
      group: Filters
outputs:
  event:
    type: string
    description: Matched lifecycle transition name.
  project_slug:
    type: string
    description: Owning Bridge project slug.
  item:
    type: WorkItem
    description: Full typed Bridge WorkItem snapshot.
  previous_status:
    type: "string?"
    description: Prior ItemStatus before the transition, when applicable.
  actor_id:
    type: string
    description: Agent or human handle who modified the item.
  occurred_at:
    type: datetime
    description: RFC 3339 UTC timestamp of the update.
---

## Purpose
Automates triage, escalation, milestone tracking, and handoffs directly on Bridge's native SQLite `WorkItem` lifecycle (`HubEvent::ItemUpdated`).

## Deterministic Binding
- Subscribes to `HubEvent::ItemUpdated(WorkItem)` filtered by `project_slug`, `events`, `item_kinds`, `to_statuses`, `priorities`, and `milestone_id`.
- Diffs against the prior item state cached in `flow_trigger_state` to classify transitions accurately.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), emits `dry_run.mock_output` (or selects an existing project item read-only) without changing database state.

## Error Handling
- `invalid_input`: Invalid enum token rejected during Flow validation.

## Examples
```yaml
trigger:
  use: bridge.item_event
  with:
    events: [status_changed]
    item_kinds: [bug, task]
    to_statuses: [blocked]
    priorities: [P0, P1]
```
