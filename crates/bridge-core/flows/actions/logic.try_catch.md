---
schema: bridge-flow-action/v1
id: logic.try_catch
version: "1.0.0"
kind: action
name: Try / Catch Recovery
description: Runs a try lane and recovers cleanly in a catch lane with {{error.code}}, {{error.message}}, and {{error.step_id}}.
category: logic
icon: shield-alert
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/try_catch"
side_effects: none
sealed: true
tags:
  - logic
  - error_handling
  - recovery
dry_run:
  mode: execute_readonly
  summary_template: "Executes protected try lane with catch recovery (recovered={{outputs.recovered}})"
  mock_output:
    recovered: false
    failed_step_id: null
    error_code: null
inputs:
  catch_errors:
    type: "string[]"
    required: false
    default:
      - "*"
    description: Error codes to catch (e.g. ['timeout', 'blast_radius_exceeded'] or ['*'] for all).
    ui:
      widget: multiselect
      group: Primary
outputs:
  recovered:
    type: boolean
    description: True when a step inside try failed and the catch lane ran cleanly.
  failed_step_id:
    type: "string?"
    description: Step ID inside try that raised the caught error.
  error_code:
    type: "string?"
    description: Lowercase snake_case error code caught from try.
---

## Purpose
Wraps risky or external steps (`try`) with deterministic fallback notifications or compensating actions (`catch`) and optional cleanup (`finally`).

## Deterministic Binding
- Executes `try` lane; if a step fails with a code matching `inputs.catch_errors`, binds `{{error.code}}`, `{{error.message}}`, and `{{error.step_id}}`, runs `catch`, and always runs `finally` when present.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), simulates `try` normally (and allows simulating injected errors via Replay/Fork to test `catch` paths).

## Error Handling
- Unmatched error codes propagate cleanly to the enclosing scope or fail the run.

## Examples
```yaml
- id: safe_autofix
  use: logic.try_catch
  with:
    catch_errors: ["*"]
  try: []
  catch: []
```
