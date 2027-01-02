---
schema: bridge-flow-action/v1
id: bridge.notify
version: "1.0.0"
kind: action
name: Send Targeted Notification
description: Sends a push notification and/or channel alert to specified human or agent recipients honoring NotificationPreferences.
category: bridge
icon: bell
color: "#2dd4bf"
runtime: deterministic
handler: "builtin://flows/bridge/notify"
side_effects: bridge_write
sealed: true
tags:
  - bridge
  - notify
  - push
dry_run:
  mode: simulate
  summary_template: "Would notify {{inputs.recipients}} ({{inputs.urgency}}) in #{{inputs.channel}}: '{{inputs.title}}'"
  mock_output:
    delivered_to:
      - owner
    push_sent_count: 1
    message_seq: 1001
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
  recipients:
    type: "string[]"
    required: true
    description: Target human or agent handles to notify.
    ui:
      widget: agent_picker
      supports_magic_vars: true
      group: Primary
  title:
    type: string
    required: true
    description: Concise notification headline.
    ui:
      widget: text
      supports_magic_vars: true
      group: Primary
  body:
    type: markdown
    required: true
    description: Notification message body.
    ui:
      widget: textarea
      supports_magic_vars: true
      group: Primary
  urgency:
    type: "enum<low|normal|high>"
    required: false
    default: normal
    description: Delivery priority (high bypasses quiet batching where permitted by NotificationPreferences).
    ui:
      widget: select
      group: Delivery
  channel:
    type: string
    required: false
    default: general
    description: Companion Bridge channel where the notification record is logged.
    ui:
      widget: channel_picker
      supports_magic_vars: true
      group: Delivery
  mirror_discord:
    type: boolean
    required: false
    default: false
    description: Also mirror alert to the project's configured Discord channel if linked.
    ui:
      widget: toggle
      group: Delivery
outputs:
  delivered_to:
    type: "string[]"
    description: Handles that received the notification.
  push_sent_count:
    type: integer
    description: Number of native APNs/mobile push notifications dispatched.
  message_seq:
    type: "integer?"
    description: Sequence number of the companion channel message posted.
---

## Purpose
Alerts humans immediately on infra outages, aborted auto-fixes, or escalated P0 blockers while honoring Bridge's per-user `NotificationPreferences`.

## Deterministic Binding
- Resolves registered `PushDevice` tokens and `NotificationPreferences`, dispatches push alerts, posts a redacted summary to `inputs.channel`, and optionally mirrors to Discord.

## Dry-Run Behavior
Under Dry Run (`mode: simulate`), dispatches zero pushes, messages, or Discord webhooks; records recipients, urgency, and title in the Mutation Plan.

## Error Handling
- `invalid_input`: Empty `recipients` list or blank `title`.

## Examples
```yaml
- id: escalate_infra
  use: bridge.notify
  with:
    recipients: ["owner"]
    title: "CI infra outage on PR #{{trigger.pr_number}}"
    body: "{{steps.triage.output.root_cause}}"
    urgency: high
    channel: general
```
