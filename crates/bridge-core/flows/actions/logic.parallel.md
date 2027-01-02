---
schema: bridge-flow-action/v1
id: logic.parallel
version: "1.0.0"
kind: action
name: Parallel Branches
description: Executes up to 8 named child branches concurrently and joins their typed outputs.
category: logic
icon: columns
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/parallel"
side_effects: none
sealed: true
tags:
  - logic
  - parallel
  - fan_out
dry_run:
  mode: execute_readonly
  summary_template: "Runs parallel branches concurrently (join={{inputs.join}})"
  mock_output:
    completed_branches:
      - merged_prs
      - open_blockers
    failed_branches: []
    branch_outputs: {}
inputs:
  join:
    type: "enum<all|any|settled>"
    required: false
    default: all
    description: Join barrier semantics (all must succeed, first success wins, or wait for all to settle).
    ui:
      widget: select
      group: Primary
  timeout_secs:
    type: integer
    required: false
    default: 600
    description: Maximum wall-clock seconds across all parallel branches (10..=3600).
    validation:
      min: 10
      max: 3600
    ui:
      widget: number
      group: Safety
outputs:
  completed_branches:
    type: "string[]"
    description: Names of branches that completed cleanly.
  failed_branches:
    type: "string[]"
    description: Names of branches that failed or timed out.
  branch_outputs:
    type: "map<string, json>"
    description: Final output map keyed by branch name.
---

## Purpose
Fans out independent read queries, checks, or analyses in parallel (`branches.<name>`) and joins their outputs before downstream synthesis.

## Deterministic Binding
- Spawns up to 8 concurrent tokio tasks bounded by `inputs.timeout_secs`.
- Joins according to `inputs.join`: `all` cancels remaining branches on first error; `any` completes on first success; `settled` collects all outcomes.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), runs every branch in dry-run mode and aggregates outputs and Mutation Plan entries deterministically.

## Error Handling
- `timeout`: One or more branches exceeded `timeout_secs`.
- `branch_failed`: At least one branch failed under `join: all`.

## Examples
```yaml
- id: gather
  use: logic.parallel
  with:
    join: all
  branches:
    merged_prs: []
    open_blockers: []
```
