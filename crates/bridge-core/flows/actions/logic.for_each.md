---
schema: bridge-flow-action/v1
id: logic.for_each
version: "1.0.0"
kind: action
name: For Each Item
description: Iterates over a typed collection with bounded concurrency and loop-guard limits, injecting {{item}} and {{index}}.
category: logic
icon: repeat
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/for_each"
side_effects: none
sealed: true
tags:
  - logic
  - loop
  - fan_out
dry_run:
  mode: execute_readonly
  summary_template: "Iterates over {{len(inputs.items)}} item(s) (max_concurrency={{inputs.max_concurrency}})"
  mock_output:
    count: 2
    succeeded_count: 2
    failed_count: 0
    results: []
inputs:
  items:
    type: "json[]"
    required: true
    description: Array expression to iterate over.
    ui:
      widget: magic_var
      placeholder: "{{steps.review.output.findings}}"
      supports_magic_vars: true
      group: Primary
  max_concurrency:
    type: integer
    required: false
    default: 1
    description: Maximum parallel iterations (1..=6, aligned with Bridge subagent concurrency bounds).
    validation:
      min: 1
      max: 6
    ui:
      widget: number
      group: Execution
  max_iterations:
    type: integer
    required: false
    default: 50
    description: Loop-guard ceiling on items processed (1..=200).
    validation:
      min: 1
      max: 200
    ui:
      widget: number
      group: Safety
  on_item_error:
    type: "enum<fail_fast|continue>"
    required: false
    default: fail_fast
    description: Stop immediately on first item error or continue and collect failures.
    ui:
      widget: select
      group: Safety
outputs:
  count:
    type: integer
    description: Total number of iterations executed.
  succeeded_count:
    type: integer
    description: Count of iterations that succeeded.
  failed_count:
    type: integer
    description: Count of iterations that failed.
  results:
    type: "json[]"
    description: Per-iteration terminal output snapshots in input order.
---

## Purpose
Runs a child `body` lane across every element of an array while enforcing bounded concurrency (`1..=6`) and loop guards (`max_iterations <= 200`).

## Deterministic Binding
- Slices `inputs.items` to `max_iterations` (or fails with `loop_limit_exceeded` if strict).
- Binds scoped `{{item}}` and `{{index}}` variables for each iteration inside `body`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), simulates child steps across up to 5 preview items while reporting total collection size in the Mutation Plan.

## Error Handling
- `loop_limit_exceeded`: Input array exceeded `max_iterations`.
- `type_mismatch`: `inputs.items` resolved to a non-array value.

## Examples
```yaml
- id: record_findings
  use: logic.for_each
  with:
    items: "{{steps.review.output.findings}}"
    max_concurrency: 1
    max_iterations: 20
  body: []
```
