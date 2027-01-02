---
schema: bridge-flow-action/v1
id: logic.stop
version: "1.0.0"
kind: action
name: Early Stop
description: Terminates the flow run cleanly with a chosen FlowRunState outcome and structured reason.
category: logic
icon: octagon-x
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/stop"
side_effects: none
sealed: true
tags:
  - logic
  - stop
  - control
dry_run:
  mode: execute_readonly
  summary_template: "Stops flow early with outcome '{{inputs.outcome}}': {{inputs.reason}}"
  mock_output:
    stopped: true
    outcome: succeeded
    reason: "No work needed — staying quiet."
inputs:
  outcome:
    type: "enum<succeeded|cancelled|failed>"
    required: false
    default: succeeded
    description: Terminal FlowRunState for the run (remaining downstream steps are marked skipped).
    ui:
      widget: select
      group: Primary
  reason:
    type: string
    required: true
    description: Concise audit explanation surfaced in Execution History and Replay Stepper.
    ui:
      widget: text
      placeholder: "No merged PRs today — staying quiet."
      supports_magic_vars: true
      group: Primary
  output:
    type: "json?"
    required: false
    default: null
    description: Optional structured return payload (especially useful inside subflows).
    ui:
      widget: json_schema
      supports_magic_vars: true
      group: Advanced
outputs:
  stopped:
    type: boolean
    description: Always true when executed.
  outcome:
    type: "enum<succeeded|cancelled|failed>"
    description: Terminal FlowRunState requested.
  reason:
    type: string
    description: Resolved audit reason string.
---

## Purpose
Allows workflows (such as scheduled digests or preflight guards) to exit early and stay quiet without throwing spurious failure alerts.

## Deterministic Binding
- Marks all unexecuted downstream steps `StepState::Skipped` and transitions the `FlowRun` to `inputs.outcome` (`succeeded`, `cancelled`, or `failed`).

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), stops downstream simulation cleanly and records `reason` on the step trace.

## Error Handling
- `invalid_input`: Rejects any outcome outside `succeeded | cancelled | failed`.

## Examples
```yaml
- id: quiet_exit
  use: logic.stop
  with:
    outcome: succeeded
    reason: "No merged PRs and zero blocked items on {{trigger.date}} — staying quiet."
```
