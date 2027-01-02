---
schema: bridge-flow-action/v1
id: logic.switch
version: "1.0.0"
kind: action
name: Switch Cases
description: Routes execution to one named case lane matching an expression value, or falls back to default.
category: logic
icon: git-fork
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/switch"
side_effects: none
sealed: true
tags:
  - logic
  - switch
dry_run:
  mode: execute_readonly
  summary_template: "Switches on '{{inputs.expression}}' -> case '{{outputs.matched_case}}'"
  mock_output:
    matched_case: regression
    matched_value: regression
inputs:
  expression:
    type: string
    required: true
    description: Scalar Magic Variable expression matched against keys in cases.
    ui:
      widget: magic_var
      placeholder: "{{steps.triage.output.classification}}"
      supports_magic_vars: true
      group: Primary
outputs:
  matched_case:
    type: string
    description: Key of the matched case lane, or 'default'.
  matched_value:
    type: string
    description: Resolved string value of inputs.expression.
---

## Purpose
Clean multi-way routing across discrete enum outcomes (e.g. `flaky`, `regression`, `infra`, `env`) without deeply nested `logic.if_else` blocks.

## Deterministic Binding
- Resolves `inputs.expression` via `bridge_core::flow::expr`.
- Dispatches into `cases.<value>` if present, otherwise `default`, marking all other lanes `StepState::Skipped`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), resolves the expression live and executes only the matched case under dry-run rules.

## Error Handling
- `invalid_expression`: Caught statically at validation time.

## Examples
```yaml
- id: route_cause
  use: logic.switch
  with:
    expression: "{{steps.triage.output.classification}}"
  cases:
    flaky: []
    regression: []
  default: []
```
