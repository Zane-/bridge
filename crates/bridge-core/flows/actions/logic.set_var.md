---
schema: bridge-flow-action/v1
id: logic.set_var
version: "1.0.0"
kind: action
name: Set Flow Variable
description: Assigns or updates a typed flow-scoped variable readable downstream via {{vars.<name>}}.
category: logic
icon: variable
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/set_var"
side_effects: none
sealed: true
tags:
  - logic
  - variable
dry_run:
  mode: execute_readonly
  summary_template: "Sets flow variable vars.{{inputs.name}}"
  mock_output:
    name: risk_level
    value: high
inputs:
  name:
    type: string
    required: true
    description: Lowercase snake_case variable identifier (^[a-z][a-z0-9_]*$).
    validation:
      pattern: "^[a-z][a-z0-9_]*$"
    ui:
      widget: text
      placeholder: "risk_level"
      supports_magic_vars: false
      group: Primary
  value:
    type: json
    required: true
    description: Typed literal or Magic Variable expression assigned to vars.<name>.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Primary
outputs:
  name:
    type: string
    description: Assigned variable name.
  value:
    type: json
    description: Resolved value written into vars.<name>.
---

## Purpose
Stores computed values or branch-merged state in `{{vars.<name>}}` so downstream steps after a branch join can read a single unified variable.

## Deterministic Binding
- Writes `(inputs.name, resolved_value)` into the run's immutable step event snapshot so Replay Stepper reconstructs `vars` cleanly at any sequence tick.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), evaluates and stores the variable in the dry-run scope normally.

## Error Handling
- `invalid_input`: Variable `name` failed identifier regex check.

## Examples
```yaml
- id: mark_severity
  use: logic.set_var
  with:
    name: risk_level
    value: "{{steps.review.output.max_severity}}"
```
