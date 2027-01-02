---
schema: bridge-flow-trigger/v1
id: schedule.cron
version: "1.0.0"
kind: trigger
name: Cron Schedule
description: Runs a flow on a recurring 5-field cron schedule with IANA timezone awareness and overlap protection.
category: core
icon: clock
color: "#38bdf8"
runtime: deterministic
handler: "builtin://flows/trigger/cron"
side_effects: none
sealed: true
tags:
  - core
  - schedule
  - autopilot
dry_run:
  mode: execute_readonly
  summary_template: "Simulated cron tick ({{inputs.cron}} {{inputs.timezone}}) for {{outputs.date}}"
  mock_output:
    scheduled_for: "2027-01-02T06:00:00Z"
    fired_at: "2027-01-02T06:00:01Z"
    date: "2027-01-01"
    timezone: "America/Los_Angeles"
    project_slug: bridge
    is_catchup: false
inputs:
  cron:
    type: string
    required: true
    default: "0 22 * * 1-5"
    description: Standard 5-field cron expression (minute hour day-of-month month day-of-week). Minimum cadence is 5 minutes.
    ui:
      widget: cron
      placeholder: "0 22 * * 1-5"
      supports_magic_vars: false
      group: Schedule
  timezone:
    type: string
    required: false
    default: UTC
    description: IANA timezone used to evaluate the cron expression and format trigger.date.
    ui:
      widget: select
      placeholder: "America/Los_Angeles"
      supports_magic_vars: false
      group: Schedule
  skip_if_running:
    type: boolean
    required: false
    default: true
    description: Skip a tick cleanly if a previous run of this flow is still active or waiting.
    ui:
      widget: toggle
      group: Safety
  respect_dispatch_pause:
    type: boolean
    required: false
    default: true
    description: Suppress automatic scheduled ticks while Bridge global dispatch is paused.
    ui:
      widget: toggle
      group: Safety
outputs:
  scheduled_for:
    type: datetime
    description: Nominal RFC 3339 UTC timestamp for this scheduled tick.
  fired_at:
    type: datetime
    description: Actual RFC 3339 UTC timestamp when execution began.
  date:
    type: string
    description: Calendar date (YYYY-MM-DD) in the configured timezone.
  timezone:
    type: string
    description: Resolved IANA timezone string.
  project_slug:
    type: string
    description: Owning Bridge project slug.
  is_catchup:
    type: boolean
    description: True if this tick fired after hub downtime rather than on-time.
---

## Purpose
Provides deterministic recurring execution for digests, workspace hygiene (`bridge.cleanup_worktrees`, `bridge.cleanup_caches`), health audits (`bridge.health_check`), and scheduled monitors. Elevates legacy `AutopilotTrigger::Schedule`.

## Deterministic Binding
- Compiled on save/publish into a validated `CronSchedule` entry persisted in `flow_trigger_state` (`next_fire_at`).
- Rejects cadences shorter than 5 minutes (`MIN_SCHEDULE_INTERVAL_MINS = 5`) and applies deterministic jitter (`0..=15s`).
- Respects `skip_if_running` and global `DispatchControl.paused` before launching a run.

## Dry-Run Behavior
Under Dry Run (`mode: execute_readonly`), synthesizes an immediate tick from wall-clock time without advancing `flow_trigger_state.next_fire_at`.

## Error Handling
- `invalid_cron`: Rejected at Flow validate/save time.
- `unknown_timezone`: Rejected at save time against the IANA tzdata registry.

## Examples
```yaml
trigger:
  use: schedule.cron
  with:
    cron: "0 22 * * 1-5"
    timezone: "America/Los_Angeles"
    skip_if_running: true
```
