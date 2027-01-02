---
schema: bridge-flow-action/v1
id: logic.call_flow
version: "1.0.0"
kind: action
name: Call Subflow
description: Invokes another flow triggered by flow.subflow_called with typed arguments and returns its result.
category: logic
icon: workflow
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/call_flow"
side_effects: none
sealed: true
tags:
  - logic
  - subflow
dry_run:
  mode: execute_readonly
  summary_template: "Calls subflow '{{inputs.flow_id}}' (wait={{inputs.wait}})"
  mock_output:
    child_run_id: frun-dryrun-child
    status: simulated
    result: {}
inputs:
  flow_id:
    type: string
    required: true
    description: Target project flow ID declaring a flow.subflow_called trigger.
    ui:
      widget: select
      supports_magic_vars: false
      group: Primary
  args:
    type: object
    required: false
    default: {}
    description: Typed arguments validated against the target subflow input_schema.
    ui:
      widget: json_schema
      supports_magic_vars: true
      group: Primary
  wait:
    type: boolean
    required: false
    default: true
    description: Wait for the child subflow to reach a terminal state and return outputs.result.
    ui:
      widget: toggle
      group: Execution
outputs:
  child_run_id:
    type: string
    description: Created child FlowRun ID.
  status:
    type: string
    description: Terminal FlowRunState of the child run (or queued when wait is false).
  result:
    type: "json?"
    description: Validated return payload from the child subflow.
---

## Purpose
Composes modular workflows without duplicating step trees, while statically rejecting recursive cycles and enforcing `limits.max_subflow_depth` (default `3`).

## Deterministic Binding
- Resolves `inputs.flow_id`, checks call depth `<= limits.max_subflow_depth`, validates `inputs.args` against the child's `input_schema`, and launches a linked child `FlowRun`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), propagates `is_dry_run = true` into the child run and merges child Mutation Plan entries into the parent run.

## Error Handling
- `not_found`: Target `flow_id` does not exist or lacks `flow.subflow_called`.
- `max_depth_exceeded`: Nested subflow depth exceeded `limits.max_subflow_depth`.

## Examples
```yaml
- id: run_release_checks
  use: logic.call_flow
  with:
    flow_id: release-preflight
    args:
      sha: "{{trigger.pr.head_sha}}"
```
