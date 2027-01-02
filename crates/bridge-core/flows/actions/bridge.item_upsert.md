---
schema: bridge-flow-action/v1
id: bridge.item_upsert
version: "1.0.0"
kind: action
name: Create or Update Work Item
description: Creates a new Bridge WorkItem (task, bug, design, discussion) or updates an existing native SQLite item.
category: bridge
icon: clipboard-plus
color: "#2dd4bf"
runtime: deterministic
handler: "mcp://bridge/bridge_item_create"
side_effects: bridge_write
sealed: true
tags:
  - bridge
  - items
  - write
dry_run:
  mode: simulate
  summary_template: "Would upsert {{inputs.kind}} item '{{inputs.title}}' (priority={{inputs.priority}}, status={{inputs.status}})"
  mock_output:
    item:
      id: item-dryrun-0001
      project_slug: bridge
      title: "Release & Triage Digest"
      kind: task
      status: ready
      priority: P2
      author_id: bridge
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
  item_id:
    type: "string?"
    required: false
    default: null
    description: Existing work item ID to update; omit to create a new item.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Primary
  title:
    type: "string?"
    required: false
    default: null
    description: Concise item title (required when creating).
    ui:
      widget: text
      placeholder: "Release & Triage Digest — {{trigger.date}}"
      supports_magic_vars: true
      group: Primary
  kind:
    type: "enum<task|pr|bug|design|discussion>"
    required: false
    default: task
    description: Work item classification.
    ui:
      widget: select
      group: Primary
  status:
    type: "enum<backlog|ready|in_progress|in_review|changes_requested|approved|blocked|closed>?"
    required: false
    default: ready
    description: Item lifecycle status (manually setting merged is rejected by Bridge).
    ui:
      widget: select
      group: Primary
  priority:
    type: "enum<P0|P1|P2|P3>"
    required: false
    default: P2
    description: Scheduling priority.
    ui:
      widget: select
      group: Primary
  description:
    type: "markdown?"
    required: false
    default: null
    description: Detailed Markdown item body.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  parent_id:
    type: "string?"
    required: false
    default: null
    description: Optional top-level parent work item ID (1-level max).
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Relations
  blocked_by:
    type: "string[]?"
    required: false
    default: null
    description: Optional blocking work item IDs in the same project.
    ui:
      widget: multiselect
      supports_magic_vars: true
      group: Relations
  milestone_id:
    type: "string?"
    required: false
    default: null
    description: Optional roadmap milestone ID.
    ui:
      widget: text
      supports_magic_vars: true
      group: Relations
  acceptance_criteria:
    type: "object[]?"
    required: false
    default: null
    description: Optional proof-linked acceptance criteria checklist.
    ui:
      widget: json_schema
      group: Advanced
outputs:
  item:
    type: WorkItem
    description: Created or updated Bridge WorkItem record.
  created:
    type: boolean
    description: True if a new item was created; false if an existing item was updated.
---

## Purpose
Files bugs, release tracking tasks, or status transitions directly in Bridge's native SQLite Work board.

## Deterministic Binding
- Routes to `mcp://bridge/bridge_item_create` when `item_id` is null, or `mcp://bridge/bridge_item_update` when `item_id` is set.
- Rejects edits on `external_readonly` mirrored tasks and forbids manually setting `status: merged`.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), logs the exact item fields into the Mutation Plan and emits a synthetic `WorkItem` without writing to SQLite.

## Error Handling
- `invalid_input`: Missing title on create or disallowed `merged` status.
- `forbidden`: Target item is `external_readonly` or caller lacks write access.

## Examples
```yaml
- id: release_item
  use: bridge.item_upsert
  with:
    kind: task
    title: "Release & Triage Digest — {{trigger.date}}"
    status: ready
    priority: P2
    description: "{{steps.digest.output.markdown_body}}"
```
