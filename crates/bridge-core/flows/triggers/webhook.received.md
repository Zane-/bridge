---
schema: bridge-flow-trigger/v1
id: webhook.received
version: "1.0.0"
kind: trigger
name: Inbound Webhook
description: Exposes an authenticated project-scoped HTTPS webhook endpoint with HMAC-SHA256 verification and JSON validation.
category: core
icon: webhook
color: "#38bdf8"
runtime: deterministic
handler: "builtin://flows/trigger/webhook"
side_effects: none
sealed: true
tags:
  - core
  - webhook
  - http
dry_run:
  mode: mock_output
  summary_template: "Simulated inbound webhook delivery {{outputs.delivery_id}} ({{outputs.event_type}})"
  mock_output:
    delivery_id: "wh-dryrun-0001"
    event_type: "release.published"
    headers:
      content-type: "application/json"
      x-github-event: "release"
    body:
      tag_name: "v0.14.0"
      prerelease: false
    received_at: "2027-01-01T19:00:00Z"
inputs:
  secret:
    type: secret
    required: true
    description: Vault secret used for constant-time HMAC-SHA256 signature verification.
    ui:
      widget: secret_picker
      secret: true
      supports_magic_vars: false
      group: Security
  signature_header:
    type: string
    required: false
    default: "X-Hub-Signature-256"
    description: HTTP header containing the hex HMAC-SHA256 digest.
    ui:
      widget: text
      supports_magic_vars: false
      group: Security
  event_header:
    type: "string?"
    required: false
    default: "X-GitHub-Event"
    description: Optional HTTP header naming the inbound event type.
    ui:
      widget: text
      placeholder: "X-GitHub-Event"
      supports_magic_vars: false
      group: Filters
  allowed_events:
    type: "string[]"
    required: false
    default: []
    description: Optional allowlist of event_header values (empty accepts all verified deliveries).
    ui:
      widget: multiselect
      supports_magic_vars: false
      group: Filters
  payload_schema:
    type: "json?"
    required: false
    default: null
    description: Optional JSON Schema validated against the parsed body before starting a run.
    ui:
      widget: json_schema
      supports_magic_vars: false
      group: Advanced
outputs:
  delivery_id:
    type: string
    description: Unique delivery / idempotency identifier.
  event_type:
    type: "string?"
    description: Extracted value of inputs.event_header.
  headers:
    type: "map<string, string>"
    description: Lowercased allowlisted headers (authorization and signature headers stripped).
  body:
    type: json
    description: Parsed JSON payload (capped at 1 MiB, secret-redacted in logs).
  received_at:
    type: datetime
    description: RFC 3339 UTC timestamp when the webhook arrived.
---

## Purpose
Receives authenticated external events at `POST /api/flows/webhooks/{project}/{hook_id}` so external CI, monitoring, or release tools can trigger Bridge Flows safely.

## Deterministic Binding
- Verifies `inputs.signature_header` against `inputs.secret` using constant-time `subtle` HMAC-SHA256 before parsing JSON.
- Caps payload size at 1 MiB, strips credential headers, applies `allowed_events` and `payload_schema` filters, and deduplicates by `delivery_id`.

## Dry-Run Behavior
Under Dry Run (`mode: mock_output`), feeds `dry_run.mock_output` (or an operator-supplied JSON fixture) into downstream steps without opening a live HTTP listener.

## Error Handling
- `unauthorized`: Missing or invalid HMAC signature (returns HTTP 401; does not start a FlowRun).
- `invalid_input`: Body is not valid JSON or fails `payload_schema` (returns HTTP 400).

## Examples
```yaml
trigger:
  use: webhook.received
  with:
    secret: "{{secrets.RELEASE_WEBHOOK_SECRET}}"
    event_header: "X-Release-Event"
    allowed_events: ["release.published"]
```
