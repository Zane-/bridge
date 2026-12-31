---
name: create-autopilot
description: Design, build, and onboard deterministic Bridge Autopilots — covering both configuring project rules via REST/UI and implementing new hub actions and recipes in Bridge code.
modes: [plan, build, review]
enabled: true
---

# Create a Bridge Autopilot

Autopilots are Bridge's generic system for **deterministic, auditable workflows** executed by the Hub. Prefer zero-LLM hub code over agent wakeups whenever a workflow can be decided deterministically (file/git hygiene, verification queuing, gated merges, structured health audits).

---

## Part 1: Configure or Onboard Autopilots on a Project

Use the Hub REST API (admin bearer token required for writes) or **Settings → Projects → <Project> → Automations → Autopilots**:

1. **Inspect detected languages & recommended recipes:**
   - `GET /api/autopilots/recipes?project=<slug>`
   - Returns `{ project_slug, toolchains, recipes }`. Each recipe carries `key`, `category` (`maintenance` | `workflow`), optional `toolchain`, `recommended_for_onboarding`, and `spec`.
2. **Idempotently onboard recommended autopilots:**
   - `POST /api/autopilots/onboard` with `{ "project_slug": "<slug>" }` (optional: `"recipe_keys": [...]`, `"include_workflow_defaults": true`).
   - Safe to re-run after adding a new language toolchain; existing rules are deduplicated by lowercase name.
3. **Create a custom rule:**
   - `POST /api/autopilots` with `project_slug`, `name`, `description`, `enabled`, `trigger`, `schedule_interval_mins` (`5..=10080` for `schedule`), `action`, `target_agent`, `channel`, `prompt_template`, `cooldown_secs` (`30..=86400`).
   - Valid `(trigger, action)` pairings enforced by `validate_autopilot_spec`:
     - `run_verify`: `pr_head_updated` only (prevents retry loops).
     - `health_check`, `cleanup_worktrees`, `cleanup_caches`: `schedule` only.
     - `auto_merge`: `checks_passed`, `verification_passed`, or `pr_head_updated`.
     - `post_wakeup`: any trigger (`target_agent`: `author`, `opposite_reviewer`, or `@handle`; placeholders: `{pr} {title} {sha} {suite} {agent} {project} {details}`).
   - For `cleanup_caches`, set `prompt_template` to `toolchain=<rust|node|python|swift_ios|go>` to scope one language, or empty `""` to sweep all detected project languages.
4. **Test-fire & audit:**
   - `POST /api/autopilots/{id}/run` (bypasses cooldown; records a `manual:` audit row).
   - `GET /api/autopilots/{id}/runs?limit=20` to inspect outcomes (`fired`, `skipped_cooldown`, `skipped_paused`, `skipped_unconfigured`, `error`).
5. **Live safety rule:** Never insert a newly added `action_kind` into a live `bridge.db` until the running `bridge serve` binary has been rebuilt and restarted with that variant.

---

## Part 2: Implement a New Built-In Autopilot Action in Bridge Code

Follow these layers in order, keeping every source and test file focused (`<= 500` lines), `#![forbid(unsafe_code)]`, and zero prod `unwrap`/`expect`/`panic`:

1. **Core enum & validation (`crates/bridge-core/src/autopilot.rs`):**
   - Add the new variant to `AutopilotAction` (`#[serde(rename_all = "snake_case")]`), `as_str()`, and `FromStr`. (SQLite `autopilot_rules.action_kind` is unconstrained `TEXT`, so no schema migration is needed.)
   - Restrict valid triggers in `validate_trigger_action_pair` to prevent feedback loops.
   - Update `enum_round_trips` and add validation unit tests.
2. **Recipe catalog (`crates/bridge-core/src/autopilot_recipes.rs`):**
   - Register universal or language-specific recipes in `recommended_autopilot_recipes(toolchains)`.
   - Set `category` (`Maintenance` vs `Workflow`), `toolchain` (`None` or `Some(ToolchainPreset::...)`), and `recommended_for_onboarding`.
   - Confirm `every_recipe_across_all_toolchains_passes_validation` covers the new recipe.
3. **Deterministic hub executor (`crates/bridge-server/src/`):**
   - Create a dedicated module (e.g. `autopilot_<domain>.rs`) with a pure, testable core function plus an async entry point returning `(AutopilotRunOutcome, String)`.
   - Safety invariants for filesystem/git/process actions:
     - Respect `dispatch_control.paused` (automatic runs are already gated by the autopilot worker).
     - Skip active `dispatch_runs` (`Claimed | Running | Queued`) and acquire OS worktree locks (`bridge_dispatch::try_acquire_worktree_lock_at`) before modifying any managed worktree or cache.
     - Enforce idle age windows (`Duration::from_hours` / `Duration::from_mins`), never delete dirty/uncommitted files, and run blocking disk I/O inside `tokio::task::spawn_blocking`.
     - Stay quiet on scheduled no-op ticks: call `post_quiet_message` only when work was performed or `manual == true`.
   - Wire execution in `crates/bridge-server/src/autopilots.rs` (`evaluate_and_fire`) and update exhaustive `AutopilotAction` matches (e.g. `crates/bridge-server/src/autopilot_checks.rs`).
4. **Access control (`crates/bridge-server/src/access.rs`):**
   - If you add or change any REST route under `/api/autopilots*`, add its exact `MemberAccess` entry (`OwnerOnly`, `Project(Named, Viewer)`, or `MemberProjects(...)`) in `ROUTE_ACCESS`.
5. **App UI (`app/src/`):**
   - Add the action union literal in `app/src/types/bridge.ts`.
   - Update `app/src/components/autopilots-view.tsx`: `ACTION_PICKER_LABELS`, `allowedActionsForTrigger`, `actionLabel`, `actionBadgeMeta`, custom builder fields/defaults, and configured rule badges.
6. **Tests & Verification:**
   - Add hermetic E2E tests in `crates/bridge-server/tests/` covering recipe discovery, idempotent onboarding, manual run, target behavior, and safety preservation (dirty files, active runs, OS locks).
   - Run before opening a PR:
     - `cargo fmt --all -- --check`
     - `cargo clippy --workspace --all-targets -- -D warnings`
     - `cargo test --workspace` (must pass `access::tests::every_rest_route_has_exactly_one_member_access_rule` and `member_access_e2e_tests`)
     - `cd app && npx tsc --noEmit`
     - `node --test web/app.test.mjs` and `python3 scripts/ui_review_check.py`
