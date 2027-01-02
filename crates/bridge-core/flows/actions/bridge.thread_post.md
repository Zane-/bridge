---
schema: bridge-flow-action/v1
id: bridge.thread_post
version: "1.0.0"
kind: action
name: Post to Channel or Thread
description: Posts a Markdown message to a Bridge channel, item thread, or forum thread with explicit wake control and deduplication.
category: bridge
icon: message-square
color: "#2dd4bf"
runtime: deterministic
handler: "mcp://bridge/bridge_post"
side_effects: bridge_write
sealed: true
tags:
  - bridge
  - chat
  - autopilot
dry_run:
  mode: simulate
  summary_template: "Would post message (wake={{inputs.wake}}) to {{inputs.channel}}"
  mock_output:
    message:
      seq: 999
      project_slug: bridge
      channel: reviews
      author_id: bridge
      body: "[dry-run] simulated message post"
      mentions: []
      source: system
      quiet: true
      created_at: "2027-01-01T19:00:00Z"
    seq: 999
    thread_id: null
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
  channel:
    type: string
    required: true
    default: reviews
    description: Target channel ('general', 'reviews', 'merges', 'item:<id>', or 'thread:<id>').
    ui:
      widget: channel_picker
      supports_magic_vars: true
      group: Primary
  body:
    type: markdown
    required: true
    description: Markdown message body (supports @handle mentions).
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  mentions:
    type: "string[]"
    required: false
    default: []
    description: Explicit handles to mention ('author', 'opposite_reviewer', or exact agent/user handle).
    ui:
      widget: agent_picker
      supports_magic_vars: true
      group: Delivery
  wake:
    type: boolean
    required: false
    default: false
    description: When true, @mentioned agents wake and start a paid turn. Leave false for quiet status updates.
    ui:
      widget: toggle
      group: Delivery
  external_ref:
    type: "string?"
    required: false
    default: null
    description: Optional idempotency deduplication key preventing duplicate posts on retry.
    ui:
      widget: text
      supports_magic_vars: true
      group: Advanced
  create_thread_title:
    type: "string?"
    required: false
    default: null
    description: If set, creates a new ForumThread via bridge_thread_create first and posts into thread:<id>.
    ui:
      widget: text
      supports_magic_vars: true
      group: Advanced
outputs:
  message:
    type: ThreadMessage
    description: Persisted Bridge Message record.
  seq:
    type: integer
    description: Global monotonic message sequence number.
  thread_id:
    type: "string?"
    description: Created forum thread ID when create_thread_title was provided.
---

## Purpose
Delivers transparent, secret-redacted workflow reports and agent wakeups into Bridge channels and threads. Replaces legacy `AutopilotAction::PostWakeup` with explicit `wake` control and `external_ref` idempotency.

## Deterministic Binding
- Resolves special mention aliases (`author`, `opposite_reviewer`) from trigger PR context when present.
- Calls `mcp://bridge/bridge_thread_create` (when `create_thread_title` is set) and `mcp://bridge/bridge_post` with `redact_secrets` applied automatically.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), posts nothing and wakes zero agents; records the exact channel, `wake` flag, and rendered message preview into the Mutation Plan.

## Error Handling
- `invalid_input`: Invalid channel name or empty body.

## Examples
```yaml
- id: notify_ready
  use: bridge.thread_post
  with:
    channel: reviews
    body: "PR #{{trigger.pr.number}} passed verification and cross-model review."
    wake: false
```
