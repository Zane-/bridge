---
schema: bridge-flow-action/v1
id: http.request
version: "1.0.0"
kind: action
name: Typed HTTP Request
description: Executes an allowlisted outbound HTTPS/HTTP request with vault-injected credentials, SSRF guards, and redacted response capture.
category: dev
icon: globe
color: "#38bdf8"
runtime: deterministic
handler: "http://sandbox/request"
side_effects: external_write
sealed: true
tags:
  - dev
  - http
  - webhook
dry_run:
  mode: plan_only
  summary_template: "Would send HTTP {{inputs.method}} request to {{inputs.url}}"
  mock_output:
    status_code: 200
    ok: true
    headers:
      content-type: "application/json"
    body_json:
      ok: true
    body_text: '{"ok":true}'
    duration_ms: 42
inputs:
  method:
    type: "enum<GET|POST|PUT|PATCH|DELETE|HEAD>"
    required: true
    default: GET
    description: HTTP verb (GET and HEAD downgrade side_effects to read_only and dry_run to execute_readonly automatically).
    ui:
      widget: select
      group: Primary
  url:
    type: url
    required: true
    description: Target HTTPS URL matching project outbound host allowlist (private/loopback/metadata IPs blocked by default).
    ui:
      widget: text
      placeholder: "https://api.example.com/v1/releases"
      supports_magic_vars: true
      group: Primary
  headers:
    type: "map<string, string>"
    required: false
    default: {}
    description: Additional non-secret HTTP request headers.
    ui:
      widget: json_schema
      supports_magic_vars: true
      group: Request
  auth_secret:
    type: "secret?"
    required: false
    default: null
    description: Optional vault secret injected as Bearer Authorization header (never logged or persisted).
    ui:
      widget: secret_picker
      secret: true
      group: Security
  body:
    type: "json?"
    required: false
    default: null
    description: Optional JSON request body for POST/PUT/PATCH requests.
    ui:
      widget: json_schema
      supports_magic_vars: true
      group: Request
      depends_on: "method != 'GET' && method != 'HEAD'"
  timeout_secs:
    type: integer
    required: false
    default: 15
    description: HTTP request timeout in seconds (1..=120).
    validation:
      min: 1
      max: 120
    ui:
      widget: number
      group: Safety
  fail_on_http_error:
    type: boolean
    required: false
    default: true
    description: Fail the step if status_code is >= 400.
    ui:
      widget: toggle
      group: Safety
outputs:
  status_code:
    type: integer
    description: Numeric HTTP response status code.
  ok:
    type: boolean
    description: True when status_code is 2xx.
  headers:
    type: "map<string, string>"
    description: Redacted response headers.
  body_json:
    type: "json?"
    description: Parsed JSON response body when Content-Type is JSON.
  body_text:
    type: string
    description: Bounded, secret-redacted text response body (capped at 2 MiB).
  duration_ms:
    type: integer
    description: Round-trip request latency in milliseconds.
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on:
    - rate_limit
    - timeout
    - transient_io
---

## Purpose
Integrates external services (Slack, Linear, PagerDuty, internal release APIs) with strict SSRF protection, vault secret injection, and automatic redaction.

## Deterministic Binding
- Validates target URL host against project allowlist and blocks RFC 1918 / link-local / cloud metadata IPs unless explicitly owner-approved.
- Runs response text and headers through `redact_secrets` before persisting step outputs.

## Dry-Run Behavior
Under Dry Run, `GET`/`HEAD` requests execute read-only; mutating methods (`POST`/`PUT`/`PATCH`/`DELETE`) intercept under `mode: plan_only`, recording the redacted method, URL, and payload preview in the Mutation Plan.

## Error Handling
- `forbidden`: Target host is not allowlisted or resolved to a blocked private IP.
- `http_error`: Remote returned `>= 400` while `fail_on_http_error == true`.

## Examples
```yaml
- id: notify_release_hook
  use: http.request
  with:
    method: POST
    url: "https://hooks.example.com/releases"
    auth_secret: "{{secrets.RELEASE_HOOK_TOKEN}}"
    body:
      headline: "{{steps.digest.output.headline}}"
```
