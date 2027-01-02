---
schema: bridge-flow-action/v1
id: bridge.cleanup_worktrees
version: "1.0.0"
kind: action
name: Clean Stale Worktrees
description: Deterministically removes clean, idle merged/closed ephemeral worktrees and detached review checkouts, then prunes git metadata.
category: bridge
icon: folder-minus
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/bridge/cleanup_worktrees"
side_effects: workspace_write
sealed: true
tags:
  - bridge
  - maintenance
  - worktrees
  - autopilot
dry_run:
  mode: plan_only
  summary_template: "Would prune clean idle worktrees older than {{inputs.min_idle_mins}}m for {{inputs.project_slug}}"
  mock_output:
    removed_paths: []
    skipped_dirty_count: 0
    reclaimed_bytes: 0
inputs:
  project_slug:
    type: string
    required: false
    default: "{{flow.project_slug}}"
    description: Target Bridge project slug.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  min_idle_mins:
    type: integer
    required: false
    default: 60
    description: Minimum idle minutes before an eligible clean worktree may be pruned.
    validation:
      min: 10
      max: 10080
    ui:
      widget: number
      group: Safety
outputs:
  removed_paths:
    type: "filepath[]"
    description: Worktree paths pruned cleanly.
  skipped_dirty_count:
    type: integer
    description: Count of worktrees preserved because uncommitted/untracked changes or active runs were present.
  reclaimed_bytes:
    type: integer
    description: Total disk space reclaimed in bytes.
---

## Purpose
Direct built-in Flow action backing legacy `AutopilotAction::CleanupWorktrees` and the `cleanup-worktrees` built-in maintenance workflow.

## Deterministic Binding
- Skips active `DispatchRun`s (`claimed | running | queued`), acquires OS worktree locks, enforces `min_idle_mins`, never deletes dirty files, and runs `git worktree prune` inside `spawn_blocking`.

## Dry-Run Behavior
Under Dry Run (`mode: plan_only`), inspects eligible worktrees read-only and reports candidate paths in the Mutation Plan without deleting anything on disk.

## Error Handling
- `locked`: Worktree currently locked by an active agent turn is safely skipped (never treated as fatal).

## Examples
```yaml
- id: prune_worktrees
  use: bridge.cleanup_worktrees
  with:
    project_slug: "{{flow.project_slug}}"
    min_idle_mins: 60
```
