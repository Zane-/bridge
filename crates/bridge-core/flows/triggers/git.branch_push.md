---
schema: bridge-flow-trigger/v1
id: git.branch_push
version: "1.0.0"
kind: trigger
name: Git Branch Push
description: Fires when new commits land on a matching git branch via hub push or remote sync.
category: github
icon: git-commit-horizontal
color: "#a78bfa"
runtime: deterministic
handler: "builtin://flows/trigger/git_push"
side_effects: read_only
sealed: true
tags:
  - github
  - git
  - push
dry_run:
  mode: mock_output
  summary_template: "Simulated push of {{outputs.commit_count}} commit(s) to {{outputs.branch}} @ {{outputs.head_sha}}"
  mock_output:
    project_slug: bridge
    branch: main
    before_sha: "1111111111111111111111111111111111111111"
    head_sha: "2222222222222222222222222222222222222222"
    pusher_id: zane
    commit_count: 2
    commit_messages:
      - "feat(flows): wire embedded catalog loader"
      - "test(flows): add parser unit coverage"
    changed_files:
      - crates/bridge-core/src/flow/registry.rs
      - crates/bridge-core/tests/flow_core_tests.rs
inputs:
  branch_globs:
    type: "string[]"
    required: true
    default:
      - main
    description: Branch glob patterns to watch (e.g. main, release/*, bridge/*).
    ui:
      widget: multiselect
      placeholder: "main, release/*"
      group: Primary
  ignore_tags:
    type: boolean
    required: false
    default: true
    description: Ignore annotated/lightweight tag pushes.
    ui:
      widget: toggle
      group: Filters
  path_globs:
    type: "string[]"
    required: false
    default: []
    description: Optional repo-relative path filter over changed files between before_sha and head_sha.
    ui:
      widget: multiselect
      placeholder: "crates/**, docs/**"
      group: Filters
outputs:
  project_slug:
    type: string
    description: Owning Bridge project slug.
  branch:
    type: string
    description: Matched branch name without refs/heads/ prefix.
  before_sha:
    type: sha
    description: Previous 40-char tip commit SHA.
  head_sha:
    type: sha
    description: New 40-char tip commit SHA.
  pusher_id:
    type: string
    description: Verified Bridge handle or git author who pushed.
  commit_count:
    type: integer
    description: Number of commits between before_sha and head_sha.
  commit_messages:
    type: "string[]"
    description: Bounded list of commit subject lines.
  changed_files:
    type: "filepath[]"
    description: Repo-relative paths changed in this push.
---

## Purpose
Enables post-merge verification, release automation, documentation checks, and branch hygiene flows whenever commits land on watched branches.

## Deterministic Binding
- Subscribes to hub `bridge_git_push` completions and periodic remote ref checks on the project checkout.
- Persists last-seen `(branch, head_sha)` in `flow_trigger_state` so each pushed commit range fires at most once.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), supplies `dry_run.mock_output` (or diffs the latest commit on `project.default_branch` read-only) without mutating cursors.

## Error Handling
- `invalid_glob`: Rejected statically during Flow validation.

## Examples
```yaml
trigger:
  use: git.branch_push
  with:
    branch_globs: ["main", "release/*"]
    ignore_tags: true
```
