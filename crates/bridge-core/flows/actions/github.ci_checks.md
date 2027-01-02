---
schema: bridge-flow-action/v1
id: github.ci_checks
version: "1.0.0"
kind: action
name: Inspect Failed CI Checks
description: Fetches failed GitHub checks on a PR head along with bounded, ANSI-cleaned, secret-redacted job log tails.
category: github
icon: list-checks
color: "#a78bfa"
runtime: deterministic
handler: "mcp://bridge/bridge_pr_checks"
side_effects: read_only
sealed: true
tags:
  - github
  - ci
  - logs
dry_run:
  mode: execute_readonly
  summary_template: "Fetches failed GitHub check runs and redacted log tails for item {{inputs.item_id}}"
  mock_output:
    head_sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
    stale: false
    failed_count: 1
    failed_checks:
      - name: cargo-test
        conclusion: FAILURE
        url: "https://github.com/acme/bridge/actions/runs/1001"
        log_tail: "test flows::webhook::rejects_missing_sig ... FAILED"
        log_note: null
inputs:
  item_id:
    type: string
    required: true
    description: Bridge WorkItem ID tracking the pull request.
    ui:
      widget: magic_var
      placeholder: "{{trigger.item_id}}"
      supports_magic_vars: true
      group: Primary
outputs:
  head_sha:
    type: sha
    description: Exact 40-char commit SHA these checks ran on.
  stale:
    type: boolean
    description: True if GitHub has moved past the head_sha recorded on the Bridge item.
  failed_count:
    type: integer
    description: Total number of failing checks returned.
  failed_checks:
    type: "CheckRun[]"
    description: Failed check runs with redacted bounded log tails (up to MAX_CHECK_LOGS = 5 logs).
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on:
    - rate_limit
    - transient_io
---

## Purpose
Wraps `bridge_pr_checks` (`crates/bridge-core/src/checks.rs`) to supply clean, ANSI-stripped, secret-redacted CI failure logs to `agent.triage_failure` or notification steps.

## Deterministic Binding
- Invokes `mcp://bridge/bridge_pr_checks`, applying `failure_log_tail` (keeps output up to last `##[error]`, strips escape sequences, runs `redact_secrets`, bounds to 8 KiB per check).

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), reads live failed checks from GitHub (or falls back to `dry_run.mock_output` on synthetic fixtures) with zero mutations.

## Error Handling
- `not_found`: Work item has no linked PR number.

## Examples
```yaml
- id: checks
  use: github.ci_checks
  with:
    item_id: "{{trigger.item_id}}"
```
