---
schema: bridge-flow-action/v1
id: agent.summarize
version: "1.0.0"
kind: action
name: Structured Summary & Digest
description: Synthesizes PR lists, work items, threads, or metrics into a concise headline, bullets, risks, and Markdown digest with zero tool access.
category: agent
icon: file-text
color: "#f59e0b"
runtime: agentic
handler: null
side_effects: none
sealed: true
tags:
  - agent
  - summarize
  - digest
dry_run:
  mode: execute_readonly
  summary_template: "Synthesizes {{inputs.audience}} digest (max {{inputs.max_words}} words, read-only)"
  mock_output:
    headline: "4 PRs Merged · 1 Blocker Flagged"
    bullets:
      - "Shipped Flows typed expression engine and embedded catalog."
      - "Hardened SQLite WAL busy timeouts under concurrent load."
    risks:
      - "P1 task item-398 blocked on webhook secret vault policy."
    markdown_body: "### Features\n- Flows typed expression engine\n\n### Risks\n- P1 blocker `item-398` needs review."
inputs:
  items:
    type: json
    required: true
    description: Structured JSON payload (items, PRs, metrics, or messages) to synthesize.
    ui:
      widget: magic_var
      placeholder: "{{steps.metrics.output.result}}"
      supports_magic_vars: true
      group: Primary
  audience:
    type: "enum<engineering|release_notes|executive|standup>"
    required: false
    default: engineering
    description: Tone and formatting preset for the generated digest.
    ui:
      widget: select
      group: Formatting
  focus_instructions:
    type: "markdown?"
    required: false
    default: null
    description: Optional grouping or emphasis instructions.
    ui:
      widget: textarea
      placeholder: "Group into Features, Fixes, and Risks."
      supports_magic_vars: true
      group: Formatting
  max_words:
    type: integer
    required: false
    default: 350
    description: Soft upper bound on digest word count (50..=1500).
    validation:
      min: 50
      max: 1500
    ui:
      widget: number
      group: Formatting
outputs:
  headline:
    type: string
    description: Single-line summary title.
  bullets:
    type: "string[]"
    description: Key bullet takeaways.
  risks:
    type: "string[]"
    description: Highlighted blockers, regressions, or release risks.
  markdown_body:
    type: markdown
    description: Ready-to-post formatted Markdown body.
model_policy:
  preferred_role: fast
  permission_profile: read_review_reply
  max_turns: 1
  max_cost_usd: 0.04
  timeout_secs: 45
  schema_retries: 2
retry_policy:
  max_attempts: 2
  backoff_secs: 2
  retry_on:
    - schema_violation
    - timeout
---

## Purpose
Zero-tool, zero-side-effect synthesis block turning deterministic Bridge queries into crisp release notes, standup digests, and executive rollups.

## Execution Prompt
You are summarizing structured engineering data for audience `{{inputs.audience}}` (max `{{inputs.max_words}}` words).
Ground every statement exclusively in the JSON data below — never invent PR numbers, authors, or statuses.

### Focus Instructions
{{inputs.focus_instructions}}

### Structured Data
{{inputs.items}}

Return STRICT JSON with keys `headline`, `bullets`, `risks`, and `markdown_body`.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), executes cleanly with zero mutations (or emits `dry_run.mock_output` when zero-token simulation is requested).

## Error Handling
- `schema_violation`: Retries up to `schema_retries` times before failing cleanly.

## Examples
```yaml
- id: digest
  use: agent.summarize
  with:
    items: "{{steps.metrics.output.result}}"
    audience: release_notes
    max_words: 320
```
