---
schema: bridge-flow-action/v1
id: logic.wait_event
version: "1.0.0"
kind: action
name: Wait for Event or Timer
description: Suspends a flow run in waiting_event state until a matching HubEvent, webhook, or duration timer fires.
category: logic
icon: hourglass
color: "#64748b"
runtime: deterministic
handler: "builtin://flows/logic/wait_event"
side_effects: none
sealed: true
tags:
  - logic
  - wait
  - timer
dry_run:
  mode: simulate
  summary_template: "Would pause run in waiting_event (mode={{inputs.mode}}, timeout={{inputs.timeout}})"
  mock_output:
    resumed_by: event
    payload: {}
    waited_ms: 0
inputs:
  mode:
    type: "enum<duration|hub_event|webhook>"
    required: true
    default: duration
    description: What resumes the suspended run.
    ui:
      widget: select
      group: Primary
  duration:
    type: "duration?"
    required: false
    default: "15m"
    description: Wait interval when mode is duration (e.g. 30s, 15m, 2h).
    ui:
      widget: text
      placeholder: "15m"
      group: Primary
      depends_on: "mode == 'duration'"
  event_type:
    type: "string?"
    required: false
    default: null
    description: HubEvent event_name to match when mode is hub_event (e.g. verification_updated).
    ui:
      widget: text
      placeholder: "verification_updated"
      group: Primary
      depends_on: "mode == 'hub_event'"
  match_expr:
    type: "string?"
    required: false
    default: null
    description: Optional boolean predicate evaluated against inbound event payload.
    ui:
      widget: code
      group: Filters
      depends_on: "mode != 'duration'"
  timeout:
    type: duration
    required: false
    default: "24h"
    description: Maximum wait duration before timing out.
    ui:
      widget: text
      group: Safety
outputs:
  resumed_by:
    type: "enum<event|timer|timeout>"
    description: Reason the wait step completed.
  payload:
    type: "json?"
    description: Inbound event payload when resumed by hub_event or webhook.
  waited_ms:
    type: integer
    description: Total milliseconds spent suspended.
---

## Purpose
Allows durable, zero-compute waiting inside long-running workflows (e.g. waiting for external CI completion, a cooldown window, or a downstream webhook callback).

## Deterministic Binding
- Persists wait cursor and deadline in `flow_trigger_state`, transitions step and run to `waiting_event`, and releases worker capacity completely until woken.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), advances immediately with `resumed_by: event` and `waited_ms: 0` without sleeping.

## Error Handling
- `timeout`: Emits `resumed_by: timeout` if the deadline elapses before a matching event arrives.

## Examples
```yaml
- id: wait_verify
  use: logic.wait_event
  with:
    mode: hub_event
    event_type: verification_updated
    timeout: "30m"
```
