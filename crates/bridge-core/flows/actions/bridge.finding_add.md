---
schema: bridge-flow-action/v1
id: bridge.finding_add
version: "1.0.0"
kind: action
name: Add or Update Review Finding
description: Records a structured file:line ReviewFinding on a PR work item or updates an existing finding's state (open/fixed/dismissed).
category: bridge
icon: alert-triangle
color: "#2dd4bf"
runtime: deterministic
handler: "mcp://bridge/bridge_finding_update"
side_effects: bridge_write
sealed: true
tags:
  - bridge
  - review
  - findings
dry_run:
  mode: simulate
  summary_template: "Would record {{inputs.severity}} finding at {{inputs.file_line}} on {{inputs.item_id}} (state={{inputs.state}})"
  mock_output:
    finding_index: 0
    state: open
    open_findings_total: 1
inputs:
  item_id:
    type: string
    required: true
    description: Reviewed Bridge WorkItem ID.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.item_id}}"
      supports_magic_vars: true
      group: Primary
  review_id:
    type: "string?"
    required: false
    default: null
    description: Parent ReviewRecord ID (from github.post_review).
    ui:
      widget: magic_var
      placeholder: "{{steps.post_changes.output.review_id}}"
      supports_magic_vars: true
      group: Primary
  severity:
    type: "enum<critical|high|medium|low>"
    required: true
    default: medium
    description: FindingSeverity classification.
    ui:
      widget: select
      supports_magic_vars: true
      group: Finding
  file_line:
    type: string
    required: true
    description: Repo-relative path and line range (e.g. crates/bridge-mcp/src/access.rs:84-96).
    ui:
      widget: magic_var
      placeholder: "{{item.file_line}}"
      supports_magic_vars: true
      group: Finding
  summary:
    type: string
    required: true
    description: Concise defect description.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Finding
  trace:
    type: "string?"
    required: false
    default: null
    description: Optional reproduction or execution trace.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Details
  fix:
    type: "string?"
    required: false
    default: null
    description: Optional minimal fix suggestion.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Details
  finding_index:
    type: "integer?"
    required: false
    default: null
    description: Zero-based index when updating an existing finding's state via bridge_finding_update.
    ui:
      widget: number
      group: Update
  state:
    type: "enum<open|fixed|dismissed>"
    required: false
    default: open
    description: FindingState lifecycle value.
    ui:
      widget: select
      group: Update
  note:
    type: "string?"
    required: false
    default: null
    description: Commit SHA or rationale (required when dismissing a finding).
    ui:
      widget: text
      supports_magic_vars: true
      group: Update
outputs:
  finding_index:
    type: integer
    description: Zero-based index of the recorded or updated finding.
  state:
    type: "enum<open|fixed|dismissed>"
    description: Resulting FindingState.
  open_findings_total:
    type: integer
    description: Total remaining open findings on the review.
---

## Purpose
Persists individual structured findings anchored to `file:line` locations or transitions existing findings to `fixed`/`dismissed` via `bridge_finding_update`.

## Deterministic Binding
- Attaches a new `ReviewFinding` or calls `mcp://bridge/bridge_finding_update` (never mutating a submitted review's verdict or bypassing merge gates).

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), validates finding fields and appends the planned finding entry to the Mutation Plan without writing to SQLite.

## Error Handling
- `invalid_input`: Missing `note` when setting `state: dismissed`.

## Examples
```yaml
- id: add_finding
  use: bridge.finding_add
  with:
    item_id: "{{trigger.pr.item_id}}"
    review_id: "{{steps.post_changes.output.review_id}}"
    severity: "{{item.severity}}"
    file_line: "{{item.file_line}}"
    summary: "{{item.summary}}"
    state: open
```
