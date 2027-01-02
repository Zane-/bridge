---
schema: bridge-flow-action/v1
id: shell.run_command
version: "1.0.0"
kind: action
name: Run Sandboxed Command
description: Executes an allowlisted argv command (no shell interpolation) inside an isolated worktree under a Bridge BuildLease.
category: dev
icon: terminal
color: "#38bdf8"
runtime: deterministic
handler: "shell://sandbox/allowlisted_argv"
side_effects: workspace_write
sealed: true
tags:
  - dev
  - shell
  - sandbox
dry_run:
  mode: plan_only
  summary_template: "Would execute allowlisted command {{inputs.argv}} in '{{inputs.cwd_rel}}' (timeout={{inputs.timeout_secs}}s)"
  mock_output:
    exit_code: 0
    passed: true
    duration_ms: 850
    stdout_tail: "[dry-run] command execution planned only"
    stderr_tail: ""
    artifact: null
inputs:
  argv:
    type: "string[]"
    required: true
    description: Exact program and argument vector (max 32 entries, NO shell interpolation; program must match project allowed_commands or detected toolchains).
    ui:
      widget: multiselect
      placeholder: "cargo, clippy, --workspace"
      supports_magic_vars: true
      group: Primary
  cwd_rel:
    type: filepath
    required: false
    default: "."
    description: Safe relative directory inside the isolated worktree (no '..' traversal).
    ui:
      widget: text
      placeholder: "."
      group: Primary
  ref_sha:
    type: "sha?"
    required: false
    default: null
    description: Optional exact 40-char commit SHA to check out in a throwaway detached worktree.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Workspace
  env:
    type: "map<string, string>"
    required: false
    default: {}
    description: Explicit environment overrides (cleared base env; max 16 UPPER_SNAKE_CASE keys).
    ui:
      widget: json_schema
      group: Advanced
  timeout_secs:
    type: integer
    required: false
    default: 300
    description: Hard wall-clock timeout in seconds (10..=1800).
    validation:
      min: 10
      max: 1800
    ui:
      widget: number
      group: Safety
  read_only_fs:
    type: boolean
    required: false
    default: false
    description: Hint that the command performs no workspace writes.
    ui:
      widget: toggle
      group: Safety
outputs:
  exit_code:
    type: integer
    description: Process exit status code (0 indicates success).
  passed:
    type: boolean
    description: True iff exit_code == 0.
  duration_ms:
    type: integer
    description: Wall-clock execution duration in milliseconds.
  stdout_tail:
    type: string
    description: Bounded, secret-redacted stdout tail (up to 16 KiB).
  stderr_tail:
    type: string
    description: Bounded, secret-redacted stderr tail (up to 16 KiB).
  artifact:
    type: "ArtifactRef?"
    description: Optional full archived log reference if output exceeded inline tail budget.
---

## Purpose
Runs deterministic project linters, code generators, or custom verification scripts safely inside an isolated worktree without ever exposing raw shell interpolation or host secrets.

## Deterministic Binding
- Validates `argv[0]` against the project's `allowed_commands` / `ToolchainPreset` allowlist (blocking `gh pr merge`, destructive git push, and shell metacharacters).
- Acquires a Bridge `BuildLease` (`crates/bridge-core/src/build_lease.rs`), runs with cleared env + hard timeout, and passes stdout/stderr through `redact_secrets`.

## Dry-Run Behavior
Under Dry Run (`mode: plan_only`), never spawns the subprocess; logs the exact resolved `argv`, `cwd_rel`, and `timeout_secs` in the Mutation Plan.

## Error Handling
- `forbidden`: Command program is not on the project's allowlist.
- `timeout`: Process exceeded `timeout_secs` and was terminated cleanly.

## Examples
```yaml
- id: lint_ui
  use: shell.run_command
  with:
    argv: ["python3", "scripts/ui_review_check.py"]
    cwd_rel: "."
    timeout_secs: 120
```
