---
schema: bridge-flow-trigger/v1
id: bridge.run_finished
version: "1.0.0"
kind: trigger
name: Agent or Verification Run Finished
description: Fires when a dispatched agent turn, stall watchdog alert, or hub verification suite reaches a terminal outcome.
category: bridge
icon: check-circle
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/trigger/bridge_run"
side_effects: read_only
sealed: true
tags:
  - bridge
  - verification
  - runs
  - autopilot
dry_run:
  mode: mock_output
  summary_template: "Simulated {{outputs.run_kind}} run finished with outcome {{outputs.outcome}}"
  mock_output:
    run_kind: verification
    outcome: failed
    project_slug: bridge
    item_id: item-pr-412
    pr_number: 412
    pr_title: "feat(auth): enforce per-project token scoping on flow webhooks"
    head_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
    agent_run: null
    verification_run:
      id: ver-9012
      project_slug: bridge
      sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
      suite: rust
      command:
        - cargo
        - test
        - --workspace
      required: true
      state: failed
      exit_code: 101
      duration_ms: 18420
      log_tail: "test flows::webhook::rejects_bad_sig ... FAILED"
    stall_kind: null
inputs:
  run_kind:
    type: "enum<dispatch|verification|any>"
    required: true
    default: any
    description: Select dispatched agent runs (DispatchRun), hub verification suites (VerificationRun), or both.
    ui:
      widget: select
      group: Primary
  outcomes:
    type: "enum<succeeded|failed|timed_out|cancelled|stalled>[]"
    required: true
    default:
      - failed
      - timed_out
      - stalled
    description: Terminal outcomes that trigger this flow (VerificationState::Passed maps to succeeded; Error maps to failed).
    ui:
      widget: multiselect
      group: Primary
  agent_ids:
    type: "string[]"
    required: false
    default: []
    description: Optional agent handle filter for dispatched turns.
    ui:
      widget: agent_picker
      group: Filters
      depends_on: "run_kind != 'verification'"
  suite_names:
    type: "string[]"
    required: false
    default: []
    description: Optional VerifySuite name filter for verification runs.
    ui:
      widget: multiselect
      placeholder: "rust, clippy, app"
      group: Filters
      depends_on: "run_kind != 'dispatch'"
  require_all_suites_passed:
    type: boolean
    required: false
    default: false
    description: When true, fires only once every required hub VerifySuite passes at the exact head_sha (mirrors all_required_suites_passed_for_sha).
    ui:
      widget: toggle
      group: Verification
      depends_on: "run_kind == 'verification'"
  cooldown_secs:
    type: integer
    required: false
    default: 180
    description: Minimum seconds between automatic fires per scope/PR.
    validation:
      min: 30
      max: 86400
    ui:
      widget: number
      group: Advanced
outputs:
  run_kind:
    type: "enum<dispatch|verification>"
    description: Whether this trigger fired from a dispatched agent run or a hub verification suite.
  outcome:
    type: "enum<succeeded|failed|timed_out|cancelled|stalled>"
    description: Normalized terminal outcome.
  project_slug:
    type: string
    description: Owning Bridge project slug.
  item_id:
    type: "string?"
    description: Linked Bridge work item / PR item ID when applicable.
  pr_number:
    type: "integer?"
    description: Linked GitHub PR number when the run targets a PR head.
  pr_title:
    type: "string?"
    description: Linked PR title when available.
  head_sha:
    type: "sha?"
    description: Exact 40-char verified commit SHA (for verification runs).
  agent_run:
    type: "AgentRunResult?"
    description: Dispatched run telemetry when run_kind is dispatch.
  verification_run:
    type: "VerificationRun?"
    description: Hub verification run record when run_kind is verification.
  stall_kind:
    type: "string?"
    description: StallKind identifier when outcome is stalled.
---

## Purpose
Unified completion trigger for Bridge's dispatched agent turns (`HubEvent::RunUpdated`), stall watchdog (`StallKind`), and hub verification suites (`HubEvent::VerificationUpdated`). Setting `run_kind: verification` migrates legacy `AutopilotTrigger::VerificationFailed` and `AutopilotTrigger::VerificationPassed` 1:1.

## Deterministic Binding
- Subscribes to `HubEvent::RunUpdated` and `HubEvent::VerificationUpdated`.
- When `require_all_suites_passed == true`, calls `bridge_core::autopilot::all_required_suites_passed_for_sha` against the project's configured `VerifySuite`s so Flows and Bridge's auto-merge gate always agree.
- Deduplicates per `(flow_id, sha, outcome)` and respects `cooldown_secs`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), emits `dry_run.mock_output` (or selects a recent historical run read-only) without mutating trigger state.

## Error Handling
- `unconfigured`: Skips quietly if `run_kind == verification` and the project has no configured `verify_suites`.

## Examples
```yaml
trigger:
  use: bridge.run_finished
  with:
    run_kind: verification
    outcomes: [succeeded]
    require_all_suites_passed: true
    cooldown_secs: 180
```
