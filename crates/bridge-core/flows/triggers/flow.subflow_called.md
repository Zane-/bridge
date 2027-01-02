---
schema: bridge-flow-trigger/v1
id: flow.subflow_called
version: "1.0.0"
kind: trigger
name: Subflow Called
description: Entry point for a reusable, strongly-typed subflow invoked by another flow via logic.call_flow.
category: core
icon: corner-down-right
color: "#38bdf8"
runtime: deterministic
handler: "builtin://flows/trigger/subflow"
side_effects: none
sealed: true
tags:
  - core
  - subflow
  - modular
dry_run:
  mode: execute_readonly
  summary_template: "Subflow invoked at depth {{outputs.call_depth}} from {{outputs.parent_flow_id}}"
  mock_output:
    parent_run_id: "frun-dryrun-parent"
    parent_flow_id: "pr-guardian"
    call_depth: 1
    args: {}
inputs:
  input_schema:
    type: json
    required: true
    default: {}
    description: JSON Schema validated against caller arguments from logic.call_flow.
    ui:
      widget: json_schema
      supports_magic_vars: false
      group: Contract
  output_schema:
    type: json
    required: true
    default: {}
    description: JSON Schema enforced on the subflow return value.
    ui:
      widget: json_schema
      supports_magic_vars: false
      group: Contract
outputs:
  parent_run_id:
    type: string
    description: Calling FlowRun ID.
  parent_flow_id:
    type: string
    description: Calling Flow ID.
  call_depth:
    type: integer
    description: Current nesting depth (1..=3, bounded by limits.max_subflow_depth).
  args:
    type: object
    description: Validated typed arguments passed by logic.call_flow.
---

## Purpose
Turns any Flow into a composable, strongly-typed subroutine callable from `logic.call_flow`, enforcing static recursion checks and a hard call-depth cap (`max_subflow_depth = 3`).

## Deterministic Binding
- Invoked directly by `StateMachineEngine` when a parent run executes `logic.call_flow`.
- Validates caller `args` against `inputs.input_schema` before starting the child `FlowRun` and propagates `is_dry_run` automatically.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), executes with caller arguments (or `dry_run.mock_output` when tested standalone) while keeping dry-run interception active across all child steps.

## Error Handling
- `max_depth_exceeded`: Call depth exceeded `limits.max_subflow_depth` (3).
- `invalid_input`: Caller arguments failed `input_schema`.

## Examples
```yaml
trigger:
  use: flow.subflow_called
  with:
    input_schema:
      type: object
      required: [item_id]
      properties:
        item_id:
          type: string
    output_schema:
      type: object
      properties:
        notified:
          type: boolean
```
