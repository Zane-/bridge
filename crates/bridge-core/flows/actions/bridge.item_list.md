---
schema: bridge-flow-action/v1
id: bridge.item_list
version: "1.0.0"
kind: action
name: List Work Items
description: Queries Bridge SQLite work items filtered by project, kind, status, priority, assignee, or milestone.
category: bridge
icon: list-filter
color: "#2dd4bf"
runtime: deterministic
handler: "mcp://bridge/bridge_item_list"
side_effects: read_only
sealed: true
tags:
  - bridge
  - items
  - query
dry_run:
  mode: execute_readonly
  summary_template: "Queries work items in {{inputs.project_slug}} (kind={{inputs.kind}}, status={{inputs.status}})"
  mock_output:
    count: 2
    items:
      - id: item-pr-410
        project_slug: bridge
        title: "feat(flows): add typed expression evaluator"
        kind: pr
        status: merged
        priority: P2
        author_id: claude-dev
        pr_number: 410
      - id: item-pr-411
        project_slug: bridge
        title: "fix(store): tighten WAL busy timeout"
        kind: pr
        status: merged
        priority: P1
        author_id: gemini-dev
        pr_number: 411
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Owning Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  kind:
    type: "enum<task|pr|bug|design|discussion>?"
    required: false
    default: null
    description: Optional item kind filter.
    ui:
      widget: select
      group: Filters
  status:
    type: "enum<backlog|ready|in_progress|in_review|changes_requested|approved|merged|blocked|closed>?"
    required: false
    default: null
    description: Optional item lifecycle status filter.
    ui:
      widget: select
      group: Filters
  priority:
    type: "enum<P0|P1|P2|P3>?"
    required: false
    default: null
    description: Optional scheduling priority filter.
    ui:
      widget: select
      group: Filters
  assignee_id:
    type: "string?"
    required: false
    default: null
    description: Optional claim holder handle filter.
    ui:
      widget: agent_picker
      group: Filters
  milestone_id:
    type: "string?"
    required: false
    default: null
    description: Optional roadmap milestone ID filter.
    ui:
      widget: text
      group: Filters
  updated_since:
    type: "datetime?"
    required: false
    default: null
    description: Optional RFC 3339 lower bound on item.updated_at.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Filters
  limit:
    type: integer
    required: false
    default: 50
    description: Maximum work items returned (1..=500).
    validation:
      min: 1
      max: 500
    ui:
      widget: number
      group: Limits
outputs:
  count:
    type: integer
    description: Number of matching WorkItems returned.
  items:
    type: "WorkItem[]"
    description: Matching Bridge WorkItem records.
---

## Purpose
Provides zero-LLM read-only querying of Bridge tasks, PRs, bugs, and blockers for digests, health audits, and parallel triage workflows.

## Deterministic Binding
- Invokes `mcp://bridge/bridge_item_list` with caller's project reach and RBAC checks enforced.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), queries live SQLite work items read-only (zero mutations).

## Error Handling
- `forbidden`: Caller does not have viewer access to `inputs.project_slug`.

## Examples
```yaml
- id: list_merged
  use: bridge.item_list
  with:
    kind: pr
    status: merged
    limit: 50
```
