---
schema: bridge-flow-action/v1
id: logic.transform
version: "1.0.0"
kind: action
name: Pure Data Transform
description: Deterministically shapes, filters, counts, and projects JSON payloads with zero LLM tokens.
category: logic
icon: shuffle
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/transform"
side_effects: none
sealed: true
tags:
  - logic
  - transform
  - jq
dry_run:
  mode: execute_readonly
  summary_template: "Transforms structured input deterministically (0 LLM tokens)"
  mock_output:
    result: {}
inputs:
  input:
    type: json
    required: true
    description: Input JSON value or map of Magic Variables to transform.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Primary
  expression:
    type: string
    required: true
    description: Pure JQ-subset or projection expression evaluated against inputs.input.
    ui:
      widget: code
      language: jq
      placeholder: "{ count: (.items | length) }"
      supports_magic_vars: false
      group: Primary
  output_schema:
    type: "json?"
    required: false
    default: null
    description: Optional JSON Schema validated against outputs.result.
    ui:
      widget: json_schema
      group: Advanced
outputs:
  result:
    type: json
    description: Deterministically transformed JSON output.
---

## Purpose
Handles counting, filtering, sorting, and template projection deterministically so workflows never spend LLM tokens on mechanical JSON plumbing.

## Deterministic Binding
- Evaluates `inputs.expression` in-process with zero I/O and a 50ms CPU budget.
- Validates `outputs.result` against `inputs.output_schema` when supplied.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), executes live on upstream dry-run data with zero side effects.

## Error Handling
- `invalid_expression`: Syntax error in `expression`.
- `schema_violation`: Output failed optional `output_schema`.

## Examples
```yaml
- id: metrics
  use: logic.transform
  with:
    input:
      merged: "{{steps.list_merged.output.items}}"
    expression: "{ merged_count: (.merged | length) }"
```
