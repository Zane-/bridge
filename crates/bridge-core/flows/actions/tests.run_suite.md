---
schema: bridge-flow-action/v1
id: tests.run_suite
version: "1.0.0"
kind: action
name: Run Verification Suite
description: Executes admin-configured Bridge hub verification suites in an isolated throwaway worktree at an exact 40-char commit SHA.
category: dev
icon: flask-conical
color: "#38bdf8"
runtime: deterministic
handler: "mcp://bridge/bridge_verify"
side_effects: read_only
sealed: true
tags:
  - dev
  - verify
  - tests
  - autopilot
dry_run:
  mode: execute_readonly
  summary_template: "Runs read-only hub verification suites [{{inputs.suites}}] in throwaway worktree at {{inputs.sha}} (force={{inputs.force}})"
  mock_output:
    all_passed: true
    runs:
      - id: ver-dryrun-1
        project_slug: bridge
        sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
        suite: rust
        command:
          - cargo
          - test
          - --workspace
        required: true
        state: passed
        exit_code: 0
        duration_ms: 14200
        log_tail: "[dry-run] simulated verification pass"
    failed_suites: []
    combined_log_tail: "[dry-run] all configured suites green"
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Owning Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Advanced
  sha:
    type: sha
    required: true
    description: Exact 40-character hexadecimal commit SHA to check out and verify.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr.head_sha}}"
      supports_magic_vars: true
      group: Primary
  suites:
    type: "string[]"
    required: false
    default: []
    description: Optional subset of admin-configured VerifySuite names (empty runs all project suites).
    ui:
      widget: multiselect
      placeholder: "rust, clippy, app"
      supports_magic_vars: true
      group: Primary
  force:
    type: boolean
    required: false
    default: false
    description: Re-run even if a queued, running, passed, or skipped run already exists at this SHA.
    ui:
      widget: toggle
      group: Safety
  wait_for_completion:
    type: boolean
    required: false
    default: true
    description: Wait until every queued suite reaches a terminal VerificationState before continuing.
    ui:
      widget: toggle
      group: Safety
  timeout_secs:
    type: integer
    required: false
    default: 900
    description: Maximum seconds to wait for all suites to finish (clamped to MAX_VERIFY_TIMEOUT_SECS = 3600).
    validation:
      min: 30
      max: 3600
    ui:
      widget: number
      group: Advanced
outputs:
  all_passed:
    type: boolean
    description: True when every requested suite reached passed or path-filter skipped.
  runs:
    type: "VerificationRun[]"
    description: Full terminal VerificationRun records including exit_code, duration_ms, and redacted log_tail.
  failed_suites:
    type: "string[]"
    description: Names of suites that finished in failed, timed_out, or error state.
  combined_log_tail:
    type: string
    description: Redacted, bounded failure log summary across failing suites.
retry_policy:
  max_attempts: 1
  backoff_secs: 0
  retry_on: []
---

## Purpose
Runs trusted, admin-configured `VerifySuite` commands (`crates/bridge-core/src/verify.rs`) against an exact commit SHA in a throwaway detached worktree—never trusting check commands from an unmerged PR branch.

## Deterministic Binding
1. Calls `mcp://bridge/bridge_verify` (`start_verifications`), reusing matching cached `passed`/`skipped` runs unless `force == true`.
2. When `wait_for_completion == true`, waits for `HubEvent::VerificationUpdated` terminal states and computes `all_passed` via `all_required_suites_passed_for_sha`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), never mutates any project branch or working tree: reuses existing passing `VerificationRun` rows at `inputs.sha` or runs the throwaway suite (and supports `dry_run_override: mock_output` for instant zero-build previews).

## Error Handling
- `invalid_input`: Invalid 40-char SHA or unknown suite name.
- `timeout`: One or more suites exceeded `timeout_secs`.

## Examples
```yaml
- id: verify
  use: tests.run_suite
  with:
    sha: "{{trigger.pr.head_sha}}"
    suites: [lint, unit]
    force: false
```
