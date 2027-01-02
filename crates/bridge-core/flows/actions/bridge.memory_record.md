---
schema: bridge-flow-action/v1
id: bridge.memory_record
version: "1.0.0"
kind: action
name: Record Project Memory
description: Stores or smart-merges a durable project memory, living checkpoint, or debugging playbook in Bridge SQLite.
category: bridge
icon: brain
color: "#2dd4bf"
runtime: deterministic
handler: "mcp://bridge/bridge_memory_remember"
side_effects: bridge_write
sealed: true
tags:
  - bridge
  - memory
  - checkpoint
dry_run:
  mode: simulate
  summary_template: "Would record {{inputs.kind}} memory '{{inputs.title}}' (recall_mode={{inputs.recall_mode}})"
  mock_output:
    memory_id: mem-dryrun-0001
    slug: release-digest-bridge
    action_taken: merged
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
  title:
    type: string
    required: true
    description: Concise single-line memory or checkpoint title.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  body:
    type: markdown
    required: true
    description: Markdown content scrubbed automatically by redact_secrets.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  kind:
    type: "enum<preference|decision|architecture|workflow|gotcha|glossary|person|checkpoint|playbook>"
    required: false
    default: checkpoint
    description: Built-in Bridge memory kind.
    ui:
      widget: select
      group: Primary
  workstream:
    type: "string?"
    required: false
    default: null
    description: Deterministic workstream key; when set with checkpoint/playbook routes to bridge_memory_checkpoint.
    ui:
      widget: text
      placeholder: "release-digest-{{flow.project_slug}}"
      supports_magic_vars: true
      group: Primary
  recall_mode:
    type: "enum<ambient|indexed>"
    required: false
    default: ambient
    description: Recall tier (direct 'pinned' requires human admin promotion per Bridge memory guardrails).
    ui:
      widget: select
      group: Recall
  concepts:
    type: "string[]"
    required: false
    default: []
    description: Lowercase concept tags for indexing and recall.
    ui:
      widget: multiselect
      group: Recall
  triggers:
    type: "string[]"
    required: false
    default: []
    description: Optional file globs or exact keywords boosting ambient recall.
    ui:
      widget: multiselect
      group: Recall
  item_id:
    type: "string?"
    required: false
    default: null
    description: Optional linked WorkItem ID for provenance.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Provenance
  thread_id:
    type: "string?"
    required: false
    default: null
    description: Optional linked ForumThread ID for provenance.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Provenance
  merge:
    type: boolean
    required: false
    default: true
    description: Smart-merge into matching existing memory or compact living checkpoint in place.
    ui:
      widget: toggle
      group: Advanced
outputs:
  memory_id:
    type: string
    description: Persisted ProjectMemory ID.
  slug:
    type: string
    description: Normalized project-unique memory slug.
  action_taken:
    type: "enum<created|merged|superseded>"
    description: Whether the memory was newly created, merged/compacted, or superseded.
---

## Purpose
Captures release digests, flaky test gotchas, and incident playbooks into Bridge's Open-Knowledge Project Memory (`crates/bridge-core/src/memory.rs`) so future agent sessions automatically recall them.

## Deterministic Binding
- Calls `mcp://bridge/bridge_memory_checkpoint` when `workstream` is set and `kind` is `checkpoint` or `playbook`; otherwise calls `mcp://bridge/bridge_memory_remember`.
- Secrets are scrubbed automatically via `redact_secrets`.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), logs the planned memory kind, slug, and recall tier in the Mutation Plan without writing to SQLite.

## Error Handling
- `invalid_input`: Title or body exceeded Bridge memory length limits.

## Examples
```yaml
- id: save_checkpoint
  use: bridge.memory_record
  with:
    workstream: "release-digest-{{flow.project_slug}}"
    title: "Release Snapshot ({{trigger.date}})"
    body: "{{steps.digest.output.markdown_body}}"
    kind: checkpoint
    concepts: [release, digest]
```
