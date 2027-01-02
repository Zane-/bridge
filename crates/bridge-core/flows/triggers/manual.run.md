---
schema: bridge-flow-trigger/v1
id: manual.run
version: "1.0.0"
kind: trigger
name: Manual Launch Form
description: Starts a flow on demand from the Flows tab or bridge_flow_run with optional typed launch form inputs.
category: core
icon: zap
color: "#38bdf8"
runtime: deterministic
handler: "builtin://flows/trigger/manual"
side_effects: none
sealed: true
tags:
  - core
  - manual
dry_run:
  mode: execute_readonly
  summary_template: "Manual launch triggered by {{outputs.triggered_by}} on {{outputs.project_slug}}"
  mock_output:
    triggered_by: owner
    caller_role: admin
    project_slug: bridge
    params:
      note: "Manual dry-run preview"
    triggered_at: "2027-01-01T19:00:00Z"
inputs:
  fields:
    type: json
    required: false
    default: {}
    description: Typed parameter schema rendered as a Shortcuts-style launch form before execution.
    ui:
      widget: json_schema
      supports_magic_vars: false
      group: Primary
  allowed_roles:
    type: "enum<admin|agent|contributor>[]"
    required: false
    default:
      - admin
      - agent
    description: Bridge roles permitted to trigger this flow manually.
    ui:
      widget: multiselect
      supports_magic_vars: false
      group: Safety
outputs:
  triggered_by:
    type: string
    description: Verified caller handle (signed-in operator or McpCaller.agent_id).
  caller_role:
    type: "enum<admin|agent|read_only>"
    description: Server-verified AgentRole of the caller.
  project_slug:
    type: string
    description: Target Bridge project slug.
  params:
    type: object
    description: Validated launch form parameters matching inputs.fields.
  triggered_at:
    type: datetime
    description: RFC 3339 UTC timestamp when the run was launched.
---

## Purpose
Allows humans in the Bridge Flows tab or connected agents via `bridge_flow_run` to launch a workflow on demand with a strongly typed parameter form. Supersedes `POST /api/autopilots/{id}/run`.

## Deterministic Binding
- Accepts launch parameters from `POST /api/flows/{id}/run` or `bridge_flow_run`.
- Validates `params` against `inputs.fields` before creating a `FlowRun`.
- Enforces `inputs.allowed_roles` against the authenticated caller identity and records a unique run UUID with zero cooldown suppression.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), binds the user's supplied launch form inputs (or `dry_run.mock_output` when omitted) directly into `{{trigger.*}}` with zero side effects.

## Error Handling
- `invalid_input`: Supplied launch `params` failed schema validation against `inputs.fields`.
- `forbidden`: Authenticated caller role is not listed in `allowed_roles`.

## Examples
```yaml
trigger:
  use: manual.run
  with:
    allowed_roles: [admin, agent]
```
