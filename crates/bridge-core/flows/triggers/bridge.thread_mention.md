---
schema: bridge-flow-trigger/v1
id: bridge.thread_mention
version: "1.0.0"
kind: trigger
name: Channel or Thread Mention
description: Fires when a non-quiet message in a Bridge channel or forum thread mentions @flow or matches keywords/regex.
category: bridge
icon: at-sign
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/trigger/bridge_mention"
side_effects: read_only
sealed: true
tags:
  - bridge
  - chat
  - mention
dry_run:
  mode: mock_output
  summary_template: "Simulated mention by {{outputs.message.author_id}} in {{outputs.message.channel}}"
  mock_output:
    project_slug: bridge
    message:
      seq: 512
      project_slug: bridge
      channel: general
      author_id: zane
      author_display: Zane
      body: "@flow triage-bugs please file a P1 bug for Safari WebSocket reconnect loop"
      mentions:
        - flow
      source: web
      quiet: false
      created_at: "2027-01-01T19:00:00Z"
    thread_id: null
    item_id: null
    command_args: "triage-bugs please file a P1 bug for Safari WebSocket reconnect loop"
inputs:
  mention_handle:
    type: string
    required: false
    default: flow
    description: Mention handle (without leading @) that activates this flow.
    ui:
      widget: text
      placeholder: "flow"
      group: Primary
  channels:
    type: "string[]"
    required: false
    default: []
    description: Optional channel filter (empty matches all non-subagent project channels).
    ui:
      widget: channel_picker
      group: Filters
  keywords:
    type: "string[]"
    required: false
    default: []
    description: Case-insensitive keyword triggers matched in addition to mention_handle.
    ui:
      widget: multiselect
      group: Filters
  regex_pattern:
    type: "string?"
    required: false
    default: null
    description: Optional regular expression matched against message body.
    ui:
      widget: code
      group: Advanced
  ignore_bots:
    type: boolean
    required: false
    default: true
    description: Ignore system and dispatched agent messages to prevent infinite feedback loops.
    ui:
      widget: toggle
      group: Safety
outputs:
  project_slug:
    type: string
    description: Owning Bridge project slug.
  message:
    type: ThreadMessage
    description: Full Bridge Message record that matched.
  thread_id:
    type: "string?"
    description: Extracted forum thread ID when channel is thread:<id>.
  item_id:
    type: "string?"
    description: Extracted work item ID when channel is item:<id>.
  command_args:
    type: string
    description: Trimmed text remaining after stripping the triggering @mention.
---

## Purpose
Allows humans and teammates to invoke chat-driven workflows (bug intake, release commands, ad-hoc digests) directly from `#general`, `#reviews`, `item:<id>`, or `thread:<id>` channels.

## Deterministic Binding
- Subscribes to `HubEvent::MessagePosted`.
- Automatically ignores `message.quiet == true` and `subagent:*` channels, plus `MessageSource::System` / `Dispatched` when `ignore_bots == true`.
- Deduplicates strictly by monotonically increasing global `message.seq`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), feeds `dry_run.mock_output` (or a custom test message string) into the workflow without posting replies.

## Error Handling
- `invalid_regex`: Rejected at compile/validation time if `regex_pattern` fails to compile.

## Examples
```yaml
trigger:
  use: bridge.thread_mention
  with:
    mention_handle: flow
    channels: [general, reviews]
    ignore_bots: true
```
