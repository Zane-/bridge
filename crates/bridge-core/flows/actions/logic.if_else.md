---
schema: bridge-flow-action/v1
id: logic.if_else
version: "1.0.0"
kind: action
name: If / Else Branch
description: Evaluates a typed boolean expression and routes execution to either the then or else child lane.
category: logic
icon: git-branch
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/if_else"
side_effects: none
sealed: true
tags:
  - logic
  - branch
dry_run:
  mode: execute_readonly
  summary_template: "Evaluates condition '{{inputs.condition}}' -> branch {{outputs.branch_taken}}"
  mock_output:
    branch_taken: then
    condition_result: true
inputs:
  condition:
    type: boolean
    required: true
    description: Typed boolean Magic Variable expression deciding which branch lane runs.
    ui:
      widget: magic_var
      placeholder: "{{steps.review.output.max_severity in ['critical', 'high']}}"
      supports_magic_vars: true
      group: Primary
outputs:
  branch_taken:
    type: "enum<then|else>"
    description: Name of the branch lane selected at runtime.
  condition_result:
    type: boolean
    description: Boolean result of evaluating inputs.condition.
---

## Purpose
Provides deterministic conditional branching with nested `branches.then` and `branches.else` lanes in both Cards and State Graph views.

## Deterministic Binding
- Evaluates `inputs.condition` via `bridge_core::flow::expr`.
- Executes steps in the matching lane (`branches.then` when true, `branches.else` when false) and records untaken lane steps as `StepState::Skipped`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), evaluates the live condition against upstream dry-run outputs so developers see the exact branch taken.

## Error Handling
- `invalid_expression`: Rejected statically at Flow compile/validate time.

## Examples
```yaml
- id: risk_gate
  use: logic.if_else
  with:
    condition: "{{!steps.verify.output.all_passed}}"
  branches:
    then: []
    else: []
```
