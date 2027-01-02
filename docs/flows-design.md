# Bridge Flows — Systems Architecture & Design Specification

> **Status**: Proposed Architecture (`bridge-flow/v1`)
> **Owner**: Flows Systems Architecture
> **Related Deliverables**:
> - [flows-catalog.md](./flows-catalog.md) — Unified YAML+Markdown Trigger & Action specification, complete built-in library, custom block authoring & worked example Flows
> - [flows-mockup.html](./flows-mockup.html) — Self-contained interactive Mobile-first & Desktop prototype

---

## Table of Contents

1. [Vision & Product Architecture](#1-vision--product-architecture)
   - [1.1 From Autopilots to Flows](#11-from-autopilots-to-flows)
   - [1.2 Design Pillars](#12-design-pillars)
   - [1.3 Grounding in Bridge's Current Codebase](#13-grounding-in-bridges-current-codebase)
   - [1.4 Zero-Downtime Autopilots Migration & Backwards Compatibility](#14-zero-downtime-autopilots-migration--backwards-compatibility)
2. [Modular Plugin & Extension Architecture](#2-modular-plugin--extension-architecture)
   - [2.1 Crate & Module Boundaries](#21-crate--module-boundaries)
   - [2.2 Core Rust Trait Contracts](#22-core-rust-trait-contracts)
   - [2.3 Layered Discovery & Override Precedence](#23-layered-discovery--override-precedence)
   - [2.4 Frontend Plugin Architecture (`SchemaDrivenCardRenderer`)](#24-frontend-plugin-architecture-schemadrivencardrenderer)
3. [Typed State Machine & Workflow IR](#3-typed-state-machine--workflow-ir)
   - [3.1 Unified YAML + Markdown Frontmatter Contract](#31-unified-yaml--markdown-frontmatter-contract)
   - [3.2 Flow Definition Schema (`bridge-flow/v1`)](#32-flow-definition-schema-bridge-flowv1)
   - [3.3 Type System (`FlowType`) & Magic Variables](#33-type-system-flowtype--magic-variables)
   - [3.4 Compile-Time & Live Graph Validation](#34-compile-time--live-graph-validation)
   - [3.5 Control-Flow Primitives](#35-control-flow-primitives)
   - [3.6 Node & Run Lifecycle State Machine](#36-node--run-lifecycle-state-machine)
   - [3.7 Idempotency, Retries, Concurrency, Loop Guards & Trust Boundaries](#37-idempotency-retries-concurrency-loop-guards--trust-boundaries)
   - [3.8 Deterministic-First Execution Ladder & Crystallization](#38-deterministic-first-execution-ladder--crystallization)
4. [Conversational Flow Drafting, Iterative Refinement & Seamless Manual Editing](#4-conversational-flow-drafting-iterative-refinement--seamless-manual-editing)
   - [4.1 Elevating `AgentPromptCreator` into the Flow Draft Studio](#41-elevating-agentpromptcreator-into-the-flow-draft-studio)
   - [4.2 `FlowDraft` Session Model & Draft-Scoped Custom Blocks](#42-flowdraft-session-model--draft-scoped-custom-blocks)
   - [4.3 Unified Structured Patch Protocol (`FlowPatchOp`)](#43-unified-structured-patch-protocol-flowpatchop)
   - [4.4 Bidirectional Human ↔ Agent Sync & Optimistic Conflict Resolution](#44-bidirectional-human--agent-sync--optimistic-conflict-resolution)
   - [4.5 End-to-End Draft Lifecycle Sequence](#45-end-to-end-draft-lifecycle-sequence)
5. [Dry Run, Execution History, Replay Stepper & Value Inspector](#5-dry-run-execution-history-replay-stepper--value-inspector)
   - [5.1 Side-Effects Taxonomy & First-Class Dry Run Semantics](#51-side-effects-taxonomy--first-class-dry-run-semantics)
   - [5.2 Event-Sourced SQLite Schema, Redaction & Retention](#52-event-sourced-sqlite-schema-redaction--retention)
   - [5.3 Replay Stepper, Time Travel & Forked Re-Runs](#53-replay-stepper-time-travel--forked-re-runs)
   - [5.4 Value Inspector Specification](#54-value-inspector-specification)
6. [Bottom Tab ("Flows") & UX Architecture](#6-bottom-tab-flows--ux-architecture)
   - [6.1 Navigation Integration (Mobile 5-Tab Bar & Desktop 276px Rail)](#61-navigation-integration-mobile-5-tab-bar--desktop-276px-rail)
   - [6.2 Flows Tab Information Architecture & Legacy Settings Migration](#62-flows-tab-information-architecture--legacy-settings-migration)
   - [6.3 Visual Builder Ergonomics (Cards ↔ State Graph, Magic Variables, Draft Drawer)](#63-visual-builder-ergonomics-cards--state-graph-magic-variables-draft-drawer)
   - [6.4 Visual Identity & Category Palette](#64-visual-identity--category-palette)
7. [API, SSE Stream, MCP Tools & Implementation Roadmap](#7-api-sse-stream-mcp-tools--implementation-roadmap)
   - [7.1 REST Endpoints & Webhooks](#71-rest-endpoints--webhooks)
   - [7.2 Live SSE `HubEvent` Extensions](#72-live-sse-hubevent-extensions)
   - [7.3 `bridge_flow_*` MCP Tool Suite & RBAC Authority](#73-bridge_flow_-mcp-tool-suite--rbac-authority)
   - [7.4 Phased Implementation Roadmap](#74-phased-implementation-roadmap)

---

## 1. Vision & Product Architecture

### 1.1 From Autopilots to Flows

Bridge's current **Autopilots** (`crates/bridge-core/src/autopilot.rs`, `crates/bridge-server/src/autopilots.rs`, `app/src/components/autopilots-view.tsx`) proved the value of hub-executed, deterministic, auditable automation: watching `HubEvent` transitions (`pr_head_updated`, `checks_failed`, `verification_passed`, `changes_requested`, `schedule`) and safely running hub actions (`run_verify`, `post_wakeup`, `health_check`, `auto_merge`, `cleanup_worktrees`, `cleanup_caches`) without ever bypassing cross-model review, verification suites, or global pause gates.

However, Autopilots are structurally limited to **single-hop, statically-enumerated `1 Trigger → 1 Action` rules** tucked deep inside `Settings → Projects → Automations → Autopilots`:
- Adding a new trigger or action requires editing Rust enums across `bridge-core`, `bridge-store`, `bridge-server`, `bridge-mcp`, and TypeScript unions in `app/src/types/bridge.ts` and `autopilots-view.tsx`.
- Multi-step workflows (e.g., *fetch PR diff → run deterministic verify suite → agentic security/architecture review → branch on critical findings → post inline findings & pause for human approval*) cannot be expressed without brittle chained wakeups.
- There is no typed data piping between steps, no safe Dry Run mutation preview, no step-by-step execution trace or time-travel replay, and no live collaborative authoring loop with an agent.

**Bridge Flows** elevates Autopilots into a **first-class, Apple Shortcuts-inspired, strongly-typed agentic state machine workflow system** in its own primary bottom tab (**Flows**):

```mermaid
flowchart LR
    subgraph Today["Today: Autopilots (Settings Sub-view)"]
        A1["Hardcoded Enum Trigger<br/>(7 variants)"] --> A2["Hardcoded Enum Action<br/>(6 variants)"]
        A2 --> A3["Flat Audit Row<br/>(autopilot_runs, 200 cap)"]
    end

    subgraph Tomorrow["Tomorrow: Bridge Flows (First-Class Bottom Tab)"]
        F1["Layered Trigger Catalog<br/>(YAML+MD: Built-in, Repo, Plugin, Draft)"] --> F2["Typed State Machine DAG<br/>(Magic Vars · Branches · Loops · Parallel · Approvals)"]
        F2 --> F3["Deterministic-First Ladder<br/>(Rust/MCP/Shell/HTTP → Hybrid → Agentic)"]
        F3 --> F4["Event-Sourced Ledger<br/>(Dry Run Plan · Replay Stepper · Value Inspector)"]
        F5["Conversational Draft Studio<br/>(Agent Refinement ↔ Manual Visual Canvas)"] -.->|"Revisioned FlowPatchOp"| F2
    end

    Today ==>|"Zero-downtime 1:1 projection<br/>+ legacy API/MCP compat"| Tomorrow
```

### 1.2 Design Pillars

1. **Apple Shortcuts Ergonomics**: Workflows read top-to-bottom as tactile stacked cards connected by typed **Magic Variables** (`{{trigger.pr.number}}`, `{{steps.review_diff.output.findings}}`). Tapping any card opens a clean schema-driven configuration sheet. Users can toggle effortlessly between **Cards (Shortcuts)** view and **State Graph** view.
2. **Strongly-Typed State Machine Rigor**: Every trigger and action declares typed input/output ports that compile to JSON Schema Draft 2020-12. The compiler verifies DAG dominance, type assignability, secret tainting, concurrency, loop bounds, and explicit state transitions (`queued | running | waiting_approval | waiting_event | succeeded | failed | skipped | cancelled | simulated`) before a single step runs.
3. **Deterministic-First, Agentically Extensible**: Deterministic Rust, MCP, shell, and HTTP blocks run first at zero LLM cost. Where judgment is genuinely needed (`agent.review_diff`, `agent.triage_failure`, `agent.implement_fix`), **agentic** and **hybrid** blocks are authored as **YAML frontmatter + Markdown prompts** with strict JSON Schema output validation — and can later be **crystallized** into deterministic code without changing their contract or breaking any Flow.
4. **Conversational Drafting + Iterative Refinement + Seamless Manual Editing**: Users describe a workflow in plain English; an agent builds a live **Flow Draft** (synthesizing any missing custom YAML+Markdown triggers/actions in draft scope on the fly). Users can keep refining conversationally in the same session, jump directly into drag-and-drop manual canvas editing, and return to the same agent — all synchronized via revisioned `FlowPatchOp` patches over Bridge's real-time SSE bus.
5. **First-Class Safety, Dry Run & Time-Travel Debugging**: Every action declares its `side_effects` taxonomy and `dry_run` mode. Dry Runs produce an exact **Mutation Plan** without mutating GitHub or Bridge state. Event-sourced execution history powers a **Replay Stepper** (scrub any step, inspect raw vs. resolved Magic Variables, view agent tool traces, "Replay from Step N", or "Fork Run with Edited Input").

### 1.3 Grounding in Bridge's Current Codebase

Flows directly builds upon — rather than re-inventing — proven Bridge subsystems:

| Existing Bridge Subsystem | Source Files | How Flows Reuses & Extends It |
|---|---|---|
| **Autopilots Engine** | `crates/bridge-core/src/autopilot.rs`, `autopilot_recipes.rs`, `crates/bridge-store/src/autopilots.rs`, `crates/bridge-server/src/autopilots.rs`, `autopilot_checks.rs`, `autopilot_health.rs`, `autopilot_maintenance.rs` | Existing 7 triggers, 6 actions, deduplication (`trigger_ref`), cooldown scoping (`scope_key`), and language-aware `ToolchainPreset` recipes project 1:1 into Flows. |
| **YAML + Markdown Skills (`bridge-skill/v2`)** | `crates/bridge-core/src/skill.rs`, `skill/v2.rs`, `skill/yaml.rs`, `crates/bridge-server/src/skill_engine/` | Reuses Bridge's trusted-source YAML frontmatter + Markdown parser, default-branch `.bridge/` discovery security model (never reading untrusted PR heads!), and eval-case patterns. |
| **Modular Trait Registries** | `crates/bridge-core/src/context_hooks.rs`, `crates/bridge-server/src/context/mod.rs` | Follows the exact `bridge-core` pure-trait + `bridge-server` registry pattern (`ContextHook` / `ContextHookRegistry`) for `TriggerProvider`, `ActionExecutor`, and `DefinitionLoader`. |
| **Live Event Bus & SSE** | `crates/bridge-core/src/types/models.rs` (`HubEvent`), `crates/bridge-server/src/routes/events.rs` | Flow triggers subscribe directly to `state.store.subscribe()` (`HubEvent`); live Flow runs, step events, and draft patches stream to clients over existing `GET /api/events`. |
| **First-Class Approvals** | `crates/bridge-core/src/types/models.rs` (`ApprovalRequest`, `ApprovalState`), `crates/bridge-server/src/routes/approvals.rs` | `logic.approval_gate` creates a real `apr-<uuid>` Bridge approval card and resumes the Flow when `HubEvent::ApprovalUpdated` transitions it to `approved`/`rejected`/`decided`/`expired`. |
| **Secret Redaction & Cost Metering** | `crates/bridge-core/src/masking.rs` (`redact_secrets`), `crates/bridge-core/src/runs.rs` (`UsdCost`, `RunUsage`, `RunEvent`) | Every step input/output/trace/artifact passes through `redact_secrets` + typed `secret` port scrubbing before SQLite insert or SSE broadcast; agentic steps record micro-dollar `UsdCost` and token counts. |
| **Dispatched Agent & Subagent Sandbox** | `crates/bridge-core/src/subagent.rs`, `crates/bridge-dispatch/src/runner.rs`, `worktree.rs` | Agentic actions execute inside Bridge's existing `read_only` or `isolated` git worktree runner with `bridge-mcp` access and `dispatch_control.paused` enforcement. |
| **GitHub & Verification Connectors** | `crates/bridge-connectors/src/github.rs`, `crates/bridge-server/src/verify.rs`, `crates/bridge-mcp/src/tools/merge.rs` | `github.*` and `tests.run_suite` actions wrap `GitHubBridge`, `start_verifications`, and `execute_auto_merge_for_pr` (preserving fail-closed cross-model, verification, and live CI merge gates!). |
| **App Navigation & Agent Creator** | `app/src/app/(tabs)/_layout.tsx`, `_layout.web.tsx`, `app/src/components/settings/agent-prompt-creator.tsx`, `app/src/theme/colors.ts` | Adds `Flows` as the 5th primary tab on mobile & desktop rail, elevates `AgentPromptCreator` into the live Draft Studio, and uses `darkPalette`/`lightPalette` tokens verbatim. |

### 1.4 Zero-Downtime Autopilots Migration & Backwards Compatibility

Existing projects with rows in `autopilot_rules`, `autopilot_runs`, and `autopilot_fired_refs` must continue working without disruption, and existing external scripts or agents calling `/api/autopilots/*` or `bridge_autopilot_*` MCP tools must keep functioning seamlessly.

#### 1:1 Semantic Mapping Table

| Legacy `AutopilotTrigger` | Canonical Flows Trigger + Filter | Notes |
|---|---|---|
| `pr_head_updated` | `github.pr_event` (`events: ["opened", "synchronize"]`, `ignore_drafts: true`) | Same 40-char `head_sha` validation & dedup `pr:<item>:<sha>`. |
| `checks_failed` | `github.ci_status` (`status: "failed"`) | Uses existing `classify_checks_status` classifier. |
| `checks_passed` | `github.ci_status` (`status: "passed"`) | Mirrors `on_pr_checks_changed` green transition. |
| `verification_failed` | `bridge.run_finished` (`run_kind: "verification"`, `outcomes: ["failed", "timed_out"]`) | Sets `allow_worktree_wakeup` provenance flag. |
| `verification_passed` | `bridge.run_finished` (`run_kind: "verification"`, `require_all_suites_passed: true`) | Reuses `all_required_suites_passed_for_sha`. |
| `changes_requested` | `github.pr_event` (`events: ["changes_requested"]`) | Triggered via `ReviewSubmitted`; preserves `!review.from_github_sync` trust check. |
| `schedule` | `schedule.cron` (`cron: "*/N * * * *"`) | Compiled from `schedule_interval_mins` (`MIN_SCHEDULE_INTERVAL_MINS = 5`) alongside full 5-field cron + timezone support. |

| Legacy `AutopilotAction` | Canonical Flows Action | Notes |
|---|---|---|
| `run_verify` | `tests.run_suite` (`suites: [...]`, `sha: "{{trigger.pr.head_sha}}"`) | Wraps `bridge_mcp::start_verifications`. |
| `post_wakeup` | `bridge.thread_post` (`channel`, `mentions`, `wake: true`, `external_ref: "autopilot:..." \| "autopilot-work:..."`) | Legacy `{pr}`, `{title}`, `{sha}`, `{suite}`, `{agent}`, `{project}` placeholders auto-compile to `{{trigger.*}}`. |
| `health_check` | `bridge.health_check` | Direct zero-LLM wrapper over `autopilot_health::execute_health_check`. |
| `auto_merge` | `github.merge_pr` (`pr_number: "{{trigger.pr.number}}"`, omit `approval_id` for auto-merge) | Always delegates to `execute_auto_merge_for_pr` — cannot bypass cross-model, verification, or live CI gates. |
| `cleanup_worktrees` | `bridge.cleanup_worktrees` | Direct wrapper over `autopilot_maintenance::execute_cleanup_worktrees`. |
| `cleanup_caches` | `bridge.cleanup_caches` (`toolchain: <parsed filter>`) | Direct wrapper over `autopilot_maintenance::execute_cleanup_caches`. |

#### Ported Built-In Autopilot Flows Inventory (13 Recipes + 3 Flagship Flows = 16 Built-Ins)

Every single existing Autopilot recipe in `crates/bridge-core/src/autopilot_recipes.rs` is ported into a first-class, embedded Built-in Flow (`crates/bridge-core/flows/workflows/*.flow.yaml`, `source: builtin`, plus deterministic fallback projection in `crates/bridge-core/src/flow/legacy.rs`) so teams see all existing automations immediately under **Flows → Built-ins** while legacy `/api/autopilots/*` endpoints and tests stay 100% green:

| Built-In Flow ID | Category | Trigger | Core Action(s) | Toolchain |
|---|---|---|---|---|
| `pr-guardian` | `github` | `github.pr_event` | `github.fetch_pr` → `git.diff_summary` → `tests.run_suite` → `agent.review_diff` → `logic.if_else` + `logic.approval_gate` | Universal (Flagship) |
| `ci-failure-self-healer` | `agent` | `github.ci_status` | `github.ci_checks` → `agent.triage_failure` → `logic.switch` (`flaky` / `regression` + `logic.try_catch` / `default`) | Universal (Flagship) |
| `nightly-release-digest` | `bridge` | `schedule.cron` | `logic.parallel` (`bridge.item_list`) → `logic.transform` → `logic.if_else` (`logic.stop`) → `agent.summarize` → `bridge.item_upsert` + `bridge.thread_post` + `bridge.memory_record` | Universal (Flagship) |
| `auto-verify-prs` | `dev` | `github.pr_event` | `tests.run_suite` | Universal (Autopilot) |
| `wake-author-verify-fail` | `bridge` | `bridge.run_finished` | `bridge.thread_post` (`wake: true`, `@author`) | Universal (Autopilot) |
| `wake-reviewer-verified` | `bridge` | `bridge.run_finished` | `bridge.thread_post` (`wake: true`, `@opposite_reviewer`) | Universal (Autopilot) |
| `wake-author-ci-fail` | `bridge` | `github.ci_status` | `bridge.thread_post` (`wake: true`, `@author`) | Universal (Autopilot) |
| `auto-merge-ci-green` | `github` | `github.ci_status` | `github.merge_pr` (hub-gated) | Universal (Autopilot) |
| `wake-author-changes` | `bridge` | `github.pr_event` | `bridge.thread_post` (`wake: true`, `@author`) | Universal (Autopilot) |
| `daily-health` | `bridge` | `schedule.cron` | `bridge.health_check` | Universal (Autopilot) |
| `cleanup-worktrees` | `bridge` | `schedule.cron` | `bridge.cleanup_worktrees` | Universal (Autopilot) |
| `rust-cleanup-caches` | `bridge` | `schedule.cron` | `bridge.cleanup_caches` (`toolchain: rust`) | `rust` (Autopilot) |
| `node-cleanup-caches` | `bridge` | `schedule.cron` | `bridge.cleanup_caches` (`toolchain: node`) | `node` (Autopilot) |
| `python-cleanup-caches` | `bridge` | `schedule.cron` | `bridge.cleanup_caches` (`toolchain: python`) | `python` (Autopilot) |
| `swift-cleanup-caches` | `bridge` | `schedule.cron` | `bridge.cleanup_caches` (`toolchain: swift_ios`) | `swift_ios` (Autopilot) |
| `go-cleanup-caches` | `bridge` | `schedule.cron` | `bridge.cleanup_caches` (`toolchain: go`) | `go` (Autopilot) |

#### Three-Stage Compatibility Strategy

1. **Dual-Read / Auto-Projection (Phase 1–2)**: On hub startup or when `GET /api/flows` is queried, any `autopilot_rules` row not yet migrated is deterministically projected in-memory (or lazily materialized into `flows` with `origin = 'legacy_autopilot'` and `legacy_rule_id = <rule.id>`). Toggling `enabled`, editing, or deleting via either `/api/autopilots/{id}` or `/api/flows/{id}` stays synchronized in one transaction.
2. **Legacy API & MCP Facade (Phase 1–4)**: `GET/POST/PATCH/DELETE /api/autopilots*` and `bridge_autopilot_{list,create,update,delete}` remain active as thin adapters over the Flows engine. Single-step flows with `origin = 'legacy_autopilot'` continue writing compact summary rows to `autopilot_runs` (or projecting from `flow_runs`) so older clients stay happy.
3. **One-Click Upgrade to Full Flow**: In the Flows UI, legacy autopilot cards display a subtle `Legacy Rule` badge with **"Upgrade to Full Flow"** — cloning the projected 1-step rule into an editable multi-step `bridge-flow/v1` Flow (with branching, dry run, and conversational editing) while archiving the old `autopilot_rules` row cleanly. Language-aware onboarding (`POST /api/autopilots/onboard` → `POST /api/flows/onboard`) installs the same `ToolchainPreset`-tailored Flows (`rust`, `node`, `python`, `swift_ios`, `go`).

---

## 2. Modular Plugin & Extension Architecture

A hard architectural invariant of Bridge Flows is **Zero Core Rewrites for Extensions**: adding a new Trigger, Action, Execution Runtime, Data Type, Storage Backend, or Frontend Config Widget requires registering a single modular component — never editing central `match` blocks or recompiling UI forms.

### 2.1 Crate & Module Boundaries

```mermaid
flowchart TB
    subgraph Core["crates/bridge-core/src/flow/ (Pure · Zero I/O · Serde + Validation)"]
        IR["ir.rs<br/>FlowDefinition, StepNode, Edge, FlowPatchOp"]
        Types["types.rs<br/>FlowType, FlowValue, JSON Schema Compiler"]
        Frontmatter["frontmatter.rs<br/>YAML+MD Parser (reuses skill/yaml.rs)"]
        Validate["validate.rs<br/>DAG Dominance, Type & Secret Taint Checker"]
        Traits["traits.rs<br/>TriggerProvider, ActionExecutor, DefinitionLoader,<br/>ExpressionEngine, StateMachineEngine, DryRunInterceptor,<br/>ReplayEngine, FlowStore"]
    end

    subgraph Runtime["crates/bridge-server/src/flow/ (or crates/bridge-flows)"]
        Loader["loader.rs<br/>Layered DefinitionLoader<br/>(builtin < plugin < user < repo < db < draft)"]
        Expr["expr.rs<br/>Safe Pure ExpressionEngine"]
        Engine["engine.rs<br/>Durable StateMachineEngine + Scheduler"]
        DryRun["dry_run.rs<br/>DryRunInterceptor + MutationPlan"]
        Replay["replay.rs<br/>ReplayEngine + State Reconstructor"]
        Draft["draft.rs<br/>FlowDraftService + Patch/Conflict Engine"]
        TrigReg["triggers/<br/>TriggerRegistry + Built-in TriggerProviders"]
        ActReg["actions/<br/>ActionRegistry + RuntimeAdapters<br/>(Rust Native, MCP, Shell, HTTP, Agentic)"]
    end

    subgraph Store["crates/bridge-store/src/flows.rs"]
        SQLite["SqliteFlowStore<br/>(flows, flow_versions, flow_drafts, flow_blocks,<br/>flow_runs, flow_step_events, flow_artifacts, flow_triggers_state)"]
    end

    subgraph Surfaces["Surfaces"]
        REST["bridge-server/src/routes/flows.rs<br/>REST + Webhooks + SSE HubEvent"]
        MCP["bridge-mcp/src/tools/flows.rs<br/>20 bridge_flow_* MCP Tools"]
        UI["app/src/features/flows/<br/>SchemaDrivenCardRenderer + WidgetRegistry<br/>+ Flow Draft Studio + Replay Stepper"]
    end

    Runtime --> Core
    Store --> Core
    REST --> Runtime
    MCP --> Runtime
    MCP --> Store
    UI --> REST
```

### 2.2 Core Rust Trait Contracts

All runtime components live behind `Arc<dyn Trait>` boundaries registered on `AppState` (exact same architecture as `AppState::context_hooks: Arc<ContextHookRegistry>` in `crates/bridge-server/src/state.rs`):

```rust
// crates/bridge-core/src/flow/traits.rs

use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;

/// 1. TriggerProvider: converts external/internal signals (HubEvent, Cron, Webhook,
///    Git push, Agentic Condition Watch) into typed, deduplicated FlowTriggerFire events.
#[async_trait]
pub trait TriggerProvider: Send + Sync {
    /// Canonical block ID this provider serves (e.g., "github.pr_event", "schedule.cron")
    /// or wildcard prefix for generic YAML+MD triggers (e.g., "agent.condition_watch").
    fn trigger_id(&self) -> &str;

    /// Validate trigger-specific config against the block's typed input schema.
    fn validate_config(&self, config: &Value) -> BridgeResult<()>;

    /// Subscribe / arm a flow's trigger instance (register cron cursor, webhook secret,
    /// or HubEvent matcher). Idempotent across restarts.
    async fn arm(&self, reg: &TriggerRegistration, ctx: &TriggerContext) -> BridgeResult<()>;

    /// Disarm when a flow is disabled, updated, or deleted.
    async fn disarm(&self, registration_id: &str, ctx: &TriggerContext) -> BridgeResult<()>;

    /// Evaluate an incoming signal (HubEvent / Webhook / Timer tick) and emit zero or more
    /// typed trigger payloads with deterministic `trigger_ref` deduplication keys.
    async fn evaluate(
        &self,
        reg: &TriggerRegistration,
        signal: &TriggerSignal,
        ctx: &TriggerContext,
    ) -> BridgeResult<Option<TriggerEmission>>;
}

/// 2. ActionExecutor: executes one step invocation for a given runtime adapter
///    (`builtin://`, `mcp://`, `shell://`, `http://`, `agentic`, `hybrid`) or control-flow op.
#[async_trait]
pub trait ActionExecutor: Send + Sync {
    /// Unique handler scheme or canonical action ID (e.g. "builtin://github.fetch_pr",
    /// "mcp://", "shell://", "http://", "runtime://agentic").
    fn handles(&self, block: &FlowBlockDefinition) -> bool;

    /// Execute the action with resolved, type-checked inputs and return typed outputs,
    /// trace entries, artifact refs, and optional LLM cost/token usage.
    async fn execute(
        &self,
        invocation: ActionInvocation<'_>,
    ) -> BridgeResult<ActionExecutionOutcome>;
}

/// 3. DefinitionLoader: discovers, parses, caches, and layers YAML+Markdown Flow,
///    Trigger, and Action definitions across scopes without coupling to a single backend.
#[async_trait]
pub trait DefinitionLoader: Send + Sync {
    /// Precedence rank (higher wins unless overridden target is `sealed: true`).
    fn layer(&self) -> DefinitionLayer;

    /// Load all trigger/action block definitions visible to `(project_slug, draft_id)`.
    async fn load_blocks(
        &self,
        project_slug: &str,
        draft_id: Option<&str>,
    ) -> BridgeResult<Vec<FlowBlockDefinition>>;

    /// Load Flow definitions from this layer (e.g., `.bridge/flows/*.flow.yaml`).
    async fn load_flows(&self, project_slug: &str) -> BridgeResult<Vec<FlowDefinition>>;
}

/// 4. ExpressionEngine: pure, side-effect-free parser, static type-checker, secret-taint
///    analyzer, and runtime evaluator for `{{ ... }}` Magic Variable templates & conditions.
pub trait ExpressionEngine: Send + Sync {
    /// Parse a template or predicate expression into a validated AST.
    fn parse(&self, expr: &str) -> BridgeResult<ExprAst>;

    /// Static compile-time check: resolve all `{{trigger.*}}` / `{{steps.<id>.output.*}}`
    /// references against the dominating symbol table, infer resulting `FlowType`, and
    /// detect secret taint propagation.
    fn typecheck(
        &self,
        ast: &ExprAst,
        scope: &StaticTypeScope,
    ) -> Result<TypedExprInfo, Vec<FlowValidationDiagnostic>>;

    /// Evaluate a template or expression against immutable runtime step outputs.
    fn evaluate(&self, ast: &ExprAst, env: &RuntimeEvalEnv) -> BridgeResult<FlowValue>;
}

/// 5. DryRunInterceptor: wraps every `ActionExecutor` call during Dry Run executions,
///    routing `execute_readonly | simulate | mock_output | plan_only` and collecting
///    structured Mutation Plan entries with zero unintended external side effects.
#[async_trait]
pub trait DryRunInterceptor: Send + Sync {
    async fn intercept(
        &self,
        invocation: ActionInvocation<'_>,
        executor: &dyn ActionExecutor,
        policy: &DryRunPolicy,
    ) -> BridgeResult<DryRunInterceptResult>;
}

/// 6. StateMachineEngine: drives durable step state transitions, persists append-only
///    `flow_step_events`, manages branches/parallel joins/wait correlation/approvals,
///    and enforces concurrency, retry, timeout, and loop-guard invariants.
#[async_trait]
pub trait StateMachineEngine: Send + Sync {
    /// Start a new live or dry-run Flow execution from a trigger emission.
    async fn start_run(&self, req: StartFlowRunRequest) -> BridgeResult<FlowRun>;

    /// Resume a `waiting_approval` or `waiting_event` run when its correlated signal arrives.
    async fn resume_run(&self, run_id: &str, signal: ResumeSignal) -> BridgeResult<FlowRun>;

    /// Cancel an active or waiting run cleanly (propagating cancellation to child runs/subagents).
    async fn cancel_run(&self, run_id: &str, actor_id: &str, reason: &str) -> BridgeResult<FlowRun>;
}

/// 7. ReplayEngine: reconstructs exact workflow state snapshots at any historical event
///    sequence `k`, and launches forked/resumed runs from Step N with optional input overrides.
#[async_trait]
pub trait ReplayEngine: Send + Sync {
    /// Reconstruct every step's state, resolved/raw inputs, outputs, variables, and trace
    /// at event sequence `at_seq` (time-travel scrubber backing store).
    async fn reconstruct_snapshot(
        &self,
        run_id: &str,
        at_seq: Option<i64>,
    ) -> BridgeResult<FlowRunSnapshot>;

    /// Create a child `FlowRun` copying immutable outputs for steps dominating `from_step_id`,
    /// applying optional `input_overrides`, and executing from `from_step_id` forward.
    async fn replay_from_step(&self, req: ReplayFromStepRequest) -> BridgeResult<FlowRun>;
}

/// 8. FlowStore: pluggable persistence boundary for flows, immutable versions, conversational
///    drafts, project-DB blocks, event-sourced runs/steps, artifacts, and trigger cursors.
///    Default implementation: `SqliteFlowStore` in `crates/bridge-store/src/flows.rs`.
#[async_trait]
pub trait FlowStore: Send + Sync {
    async fn upsert_flow(&self, flow: &FlowRecord, version: &FlowVersionRecord) -> BridgeResult<()>;
    async fn get_flow_version(&self, flow_id: &str, version: u32) -> BridgeResult<Option<FlowVersionRecord>>;
    async fn create_draft(&self, draft: &FlowDraft) -> BridgeResult<FlowDraft>;
    async fn patch_draft_atomic(
        &self,
        draft_id: &str,
        base_revision: u64,
        next: &FlowDraft,
        rev_record: &FlowDraftRevision,
    ) -> BridgeResult<FlowDraft>;
    async fn create_run(&self, run: &FlowRun) -> BridgeResult<FlowRun>;
    async fn append_step_event(&self, event: &FlowStepEventRecord) -> BridgeResult<i64>;
    async fn list_step_events(&self, run_id: &str, up_to_seq: Option<i64>) -> BridgeResult<Vec<FlowStepEventRecord>>;
    async fn put_artifact(&self, artifact: &FlowArtifactRecord) -> BridgeResult<()>;
    async fn upsert_trigger_state(&self, state: &FlowTriggerStateRecord) -> BridgeResult<()>;
}
```

#### Extension Check: Adding Anything Without Touching Core

| Extension Scenario | Files / Artifacts Added | Core Engine Edits Required |
|---|---|---|
| **New Agentic or Hybrid Action/Trigger** (e.g., `custom.flaky_trace`) | Drop 1 YAML+MD file in `.bridge/flows/actions/` (or synthesize via Draft Agent) | **Zero** — loaded by `WorkspaceDefinitionLoader`, executed by `AgenticRuntimeAdapter`, rendered by `SchemaDrivenCardRenderer`. |
| **New MCP / HTTP / Shell Deterministic Action** | Drop 1 YAML+MD file with `runtime: deterministic` and `handler: mcp://...` / `http://...` / `shell://...` | **Zero** — generic runtime adapters resolve inputs, validate output JSON Schema, and obey `dry_run`. |
| **New Native Rust Trigger or Action** | 1 struct implementing `TriggerProvider` or `ActionExecutor` + 1 embedded `.md` manifest + 1 registration line in plugin init | **Zero** edits to `StateMachineEngine`, `ExpressionEngine`, SQLite schema, or UI. |
| **New Custom Frontend Input Widget** (e.g., `diff_path_glob_picker`) | Register 1 React component in `WidgetRegistry.register('diff_path_glob_picker', ...)` | **Zero** edits to card renderer or builder canvas. |
| **New Storage Backend** (e.g., PostgreSQL for multi-hub) | Implement `FlowStore` trait | **Zero** edits to `bridge-core` or `StateMachineEngine`. |

### 2.3 Layered Discovery & Override Precedence

Mirrors `SkillSource::precedence()` (`crates/bridge-core/src/skill.rs`) while adding plugin packs and ephemeral draft scoping:

```
Lowest Priority ──────────────────────────────────────────────────────────► Highest Priority
builtin://  <  plugin://  <  ~/.bridge/flows/  <  .bridge/flows/  <  db://project/<slug>  <  draft://<draft_id>
```

Security invariants enforced by `CompositeDefinitionLoader`:
1. **Default-Branch Trust Only**: Repo blocks and flows in `.bridge/flows/` are always read from the project's configured default branch (`origin/<default_branch>` or trusted local HEAD), **never** from an unmerged PR branch or untrusted worktree — closing prompt-injection and command-execution vectors identical to Bridge's `SKILL.md` trust rule.
2. **Sealed Security Primitives**: Security-critical built-ins (`logic.approval_gate`, `github.merge_pr` gated mode, `logic.stop`) carry `sealed: true` and cannot be shadowed by workspace, plugin, or draft definitions.
3. **Draft Isolation**: Blocks in `draft://<draft_id>` are visible **only** inside that draft session and its draft dry-runs until explicitly promoted on Publish.

### 2.4 Frontend Plugin Architecture (`SchemaDrivenCardRenderer`)

Every Trigger and Action block — whether compiled into Rust or synthesized 3 seconds ago by an agent as YAML+Markdown — renders identically in the visual builder through a schema-driven React Native + Web component contract:

```typescript
// app/src/features/flows/registry/widget-registry.ts

export type FlowWidgetKind =
  | 'text'
  | 'textarea'
  | 'select'
  | 'multiselect'
  | 'toggle'
  | 'number'
  | 'code'
  | 'cron'
  | 'magic_var'
  | 'agent_picker'
  | 'channel_picker'
  | 'secret_picker'
  | 'json_schema';

export interface FieldWidgetProps<T = unknown> {
  fieldKey: string;
  schema: FlowPortSpec;
  value: T;
  onChange: (next: T) => void;
  availableVars: UpstreamMagicVar[]; // typed upstream ports dominating current step
  validationErrors: FlowValidationDiagnostic[];
  disabled?: boolean;
}

export interface FlowWidgetPlugin {
  kind: FlowWidgetKind | (string & {});
  render: React.ComponentType<FieldWidgetProps>;
}

/**
 * SchemaDrivenCardRenderer inspects any FlowBlockDefinition's `inputs`, `outputs`,
 * `category`, `icon`, `color`, `runtime`, and `side_effects` to render:
 * 1. Compact Apple-Shortcuts card pill on the canvas (with Magic Variable chips inline)
 * 2. Full schema-driven Config Sheet grouped by `ui.group` and conditionally shown via `ui.depends_on`
 * 3. Live type-compatibility & dominance badges on every wired port
 */
export interface SchemaDrivenCardRendererProps {
  step: FlowStepNode;
  block: FlowBlockDefinition;
  stepState?: StepState;          // live or replay state highlight
  diffBadge?: 'added' | 'updated' | 'draft_block' | null;
  diagnostics: FlowValidationDiagnostic[];
  onOpenConfig: (stepId: string) => void;
  onInspectValue?: (stepId: string) => void;
}
```

---

## 3. Typed State Machine & Workflow IR

### 3.1 Unified YAML + Markdown Frontmatter Contract

Triggers (`schema: bridge-flow-trigger/v1`) and Actions (`schema: bridge-flow-action/v1`) share one identical YAML frontmatter + structured Markdown contract (full catalog and examples live in [flows-catalog.md](./flows-catalog.md)):

```markdown
---
schema: bridge-flow-action/v1     # bridge-flow-action/v1 | bridge-flow-trigger/v1
id: agent.review_diff             # <namespace>.<snake_name>, globally unique
version: 1.0.0                    # semver
kind: action                      # action | trigger
name: Cross-Model Diff Review
description: Performs a bounded, skill-aware security, architecture, and correctness review using an opposite model family and emits strict ReviewFinding[].
category: agent                   # core | logic | github | dev | bridge | agent | custom
icon: scan-search                 # logical icon key mapped to SF Symbol + Material + SVG
color: "#f59e0b"                  # dark/light token-paired category accent
runtime: hybrid                   # deterministic | hybrid | agentic
handler: builtin://flows/agent/review_diff # builtin://... | mcp://... | shell://... | http://... | null
side_effects: read_only           # none | read_only | workspace_write | bridge_write | external_write | human_gate
dry_run:
  mode: execute_readonly          # execute_readonly | simulate | mock_output | plan_only
  summary_template: "Executes live read-only cross-model review over {{inputs.diff.total_files}} files (+{{inputs.diff.total_additions}}/-{{inputs.diff.total_deletions}})"
  mock_output:
    verdict: changes_requested
    summary: "[Mock] Diff reviewed cleanly."
    findings: []
    max_severity: none
    risk_score: 12
    reviewer_model: "mock-reviewer"
inputs:
  diff:
    type: DiffSummary
    required: true
    description: Bounded, secret-redacted diff output from git.diff_summary.
    ui:
      widget: magic_var
      placeholder: "{{steps.diff.output.diff}}"
      supports_magic_vars: true
      secret: false
      group: Primary
  pr:
    type: PullRequest?
    required: false
    default: null
    description: Optional PullRequest metadata (title, body, author_model) for context and cross-model selection.
    ui:
      widget: magic_var
      placeholder: "{{trigger.pr}}"
      supports_magic_vars: true
      group: Primary
  focus_areas:
    type: enum<security|architecture|correctness|performance|tests|migrations>[]
    required: false
    default: [security, architecture, correctness]
    description: Review lenses prioritized during analysis.
    ui:
      widget: multiselect
      group: Review Scope
  cross_model_from:
    type: string?
    required: false
    default: "{{trigger.pr.author_model}}"
    description: Author model ID to avoid; Bridge automatically picks an opposite-family reviewer model.
    ui:
      widget: magic_var
      supports_magic_vars: true
      group: Model Policy
  custom_rubric:
    type: markdown?
    required: false
    default: null
    description: Optional project-specific review checklist appended alongside triggered bridge-skill/v2 review skills.
    ui:
      widget: textarea
      placeholder: "Verify every new REST route adds a ROUTE_ACCESS rule..."
      supports_magic_vars: true
      group: Review Scope
      depends_on: "len(focus_areas) > 0"
outputs:
  verdict:
    type: enum<approved|changes_requested|commented>
    description: Recommended review verdict (matches Bridge ReviewVerdict).
  summary:
    type: markdown
    description: Concise architectural & risk summary suitable for github.post_review.
  findings:
    type: ReviewFinding[]
    description: Strictly typed defect list anchored to exact diff file_line locations.
  max_severity:
    type: enum<none|low|medium|high|critical>
    description: Highest severity across findings (computed deterministically post-LLM).
  risk_score:
    type: integer
    description: Normalized 0..=100 risk score for routing gates and analytics.
  reviewer_model:
    type: string
    description: Exact model identifier that produced the review.
model_policy:                     # agentic / hybrid only
  preferred_role: reviewer        # builder | reviewer | fast | reasoning
  cross_model_from: "{{inputs.cross_model_from}}" # enforces Bridge cross-model review discipline
  permission_profile: read_review_reply           # read_review_reply | worktree_edit
  max_turns: 4
  max_cost_usd: 0.45
  timeout_secs: 180
  skills_mode: review             # optional SkillMode: build | review | plan | health_check
  schema_retries: 2
retry_policy:
  max_attempts: 2
  backoff_secs: 5
  retry_on: [schema_violation, timeout]
crystallized_from: null           # optional { id, version, promoted_at, golden_run_ids } when promoted from agentic
---
## Purpose
Deterministic diff chunking + cross-model agentic code review returning strictly typed `ReviewFinding[]`.

## Deterministic Binding
Pre-stage extracts changed paths from `inputs.diff`, matches `bridge-skill/v2` review playbooks, and selects an opposite-family model; post-stage validates `ReviewFinding[]` schema, deterministically recomputes `max_severity`, and scrubs secrets via `redact_secrets`.

## Execution Prompt
Review the pull request diff in `{{inputs.diff}}` with focus areas `{{inputs.focus_areas}}`.
Emit ONLY valid JSON matching the `outputs` schema. Cite exact file paths and line numbers.

## Dry-Run Behavior
Read-only: executes normally when `run_agentic_in_dry_run=true`, or returns `dry_run.mock_output` when instant zero-token simulation is requested.

## Error Handling
Retries malformed JSON output up to `model_policy.schema_retries` times with schema error feedback before failing the step with `schema_violation`.

## Examples
...
```

### 3.2 Flow Definition Schema (`bridge-flow/v1`)

A Flow is authored as `.flow.yaml` (or `.flow.md` with YAML frontmatter + Markdown overview) using concise `use:` / `with:` block bindings (`action:` / `inputs:` accepted as serde aliases in compiled IR) and stored as an immutable versioned snapshot in SQLite (`flows` + `flow_versions`). Below is the canonical IR shape demonstrated with the shared **PR Guardian** (`pr-guardian`) workflow:

```yaml
schema: bridge-flow/v1
id: pr-guardian
name: PR Guardian
description: Verify new PR commits, run cross-model review, post findings, and gate high-risk changes.
project_slug: bridge
enabled: true
origin: native                    # native | legacy_autopilot | template
tags: ["github", "reviews", "ci"]

concurrency:
  key: "pr:{{trigger.pr.number}}"
  policy: cancel_previous         # allow | queue | cancel_previous | skip_if_running
  max_active: 4

limits:
  max_steps_executed: 100         # loop guard
  max_duration_secs: 1800
  max_subflow_depth: 3
  cooldown_secs: 60
  max_runs_per_day: 40            # UTC-day non-dry-run cap
  max_daily_cost_usd: 15.0        # UTC-day USD cap across agentic/hybrid steps
  on_budget_exceeded: skip        # skip | pause | fail

trigger:
  use: github.pr_event
  with:
    events: ["opened", "synchronize"]
    ignore_drafts: true
    path_globs: ["crates/**", "app/src/**"]

steps:
  - id: fetch_pr
    use: github.fetch_pr
    name: Fetch Live PR Snapshot
    with:
      project_slug: "{{flow.project_slug}}"
      pr_number: "{{trigger.pr.number}}"

  - id: diff
    use: git.diff_summary
    name: Compute Redacted Diff Summary
    with:
      item_id: "{{trigger.pr.item_id}}"
      head_sha: "{{steps.fetch_pr.output.pr.head_sha}}"
      max_files: 50

  - id: verify
    use: tests.run_suite
    name: Run Hub Verification Suites
    with:
      sha: "{{steps.fetch_pr.output.pr.head_sha}}"
      suites: [lint, unit]
      force: false
      wait_for_completion: true
    retry_policy:
      max_attempts: 2
      backoff_secs: 5
      retry_on: [timeout, transient_io]

  - id: review
    use: agent.review_diff
    name: Cross-Model Security & Architecture Review
    with:
      diff: "{{steps.diff.output.diff}}"
      pr: "{{steps.fetch_pr.output.pr}}"
      focus_areas: [security, architecture, correctness]
      cross_model_from: "{{steps.fetch_pr.output.pr.author_model}}"

  - id: risk_gate
    use: logic.if_else
    name: High-Severity or Test Failure Gate
    with:
      condition: >-
        !steps.verify.output.all_passed ||
        steps.review.output.max_severity in ["critical", "high"]
    branches:
      then:
        - id: post_changes
          use: github.post_review
          name: Request Changes on GitHub & Bridge
          with:
            item_id: "{{trigger.pr.item_id}}"
            head_sha: "{{steps.fetch_pr.output.pr.head_sha}}"
            verdict: changes_requested
            summary: "{{steps.review.output.summary}}"
            findings: "{{steps.review.output.findings}}"
            post_to_github: true

        - id: record_findings
          use: logic.for_each
          name: Track Individual Findings
          with:
            items: "{{steps.review.output.findings}}"
            max_concurrency: 1
            max_iterations: 20
            on_item_error: continue
          body:
            - id: add_finding
              use: bridge.finding_add
              name: Register Finding
              with:
                item_id: "{{trigger.pr.item_id}}"
                review_id: "{{steps.post_changes.output.review_id}}"
                severity: "{{item.severity}}"
                file_line: "{{item.file_line}}"
                summary: "{{item.summary}}"
                fix: "{{item.fix}}"
                state: open

        - id: human_signoff
          use: logic.approval_gate
          name: Request Human Override Sign-Off
          with:
            kind: approval
            action_kind: override_pr_block
            channel: "item:{{trigger.pr.item_id}}"
            title: "Review PR Guardian block on PR #{{trigger.pr.number}}"
            target: "{{trigger.repo}} PR #{{trigger.pr.number}} @ {{steps.fetch_pr.output.pr.head_sha}}"
            details: "{{steps.review.output.summary}}"
            options:
              - { label: "Acknowledge & Keep Blocked", approves: false, recommended: true }
              - { label: "Override Gate", approves: true }
            ttl_secs: 86400
            on_reject: continue
      else:
        - id: post_approve
          use: github.post_review
          name: Submit Cross-Model Approval
          with:
            item_id: "{{trigger.pr.item_id}}"
            head_sha: "{{steps.fetch_pr.output.pr.head_sha}}"
            verdict: approved
            summary: "All hub verification suites passed and cross-model review found no high-severity issues."
            findings: "{{steps.review.output.findings}}"
            post_to_github: true

        - id: notify_ready
          use: bridge.thread_post
          name: Announce Ready in #reviews
          with:
            channel: reviews
            body: "PR #{{trigger.pr.number}} passed PR Guardian and is ready."
            wake: false
```

#### Compiled Execution Graph IR

When saved or validated, the nested Shortcuts-friendly tree (`steps`, `branches`, `body`, `try`/`catch`/`finally`) compiles deterministically into a flat indexed **Typed State Machine IR** (`CompiledFlowGraph`) with explicit `StepNode`s, `GraphEdge`s (`normal | branch_then | branch_else | switch_case | loop_body | parallel_fork | parallel_join | catch | finally`), dominator sets, and compiled JSON Schemas for every step's input/output ports. The visual builder edits the clean tree; the runtime executes the compiled graph; toggling **Cards ↔ State Graph** is a pure projection of the exact same IR.

### 3.3 Type System (`FlowType`) & Magic Variables

#### Canonical `FlowType` Grammar

Every port compiles 1:1 into JSON Schema Draft 2020-12:

| Category | Types | Semantics & Validation |
|---|---|---|
| **Primitives** | `string`, `number`, `integer`, `boolean`, `datetime` (RFC 3339), `duration` (ISO/ms), `markdown`, `filepath` (normalized relative path, no `..` traversal), `url` (`http`/`https`), `sha` (40-char lowercase hex), `secret` (taint-tracked opaque credential), `json` (explicit escape hatch) | Strict coercion rules: e.g., `sha` is assignable to `string`, never vice versa without validation; `secret` is **never** implicitly assignable to `string` or `markdown`. |
| **Containers** | `T[]` (`array<T>`), `map<string, T>`, `T?` (`nullable<T>`), `enum<a\|b\|c>`, `object` (typed properties) | Structural subtyping on `object`; element-wise checking on `T[]`. |
| **Bridge Domain Types** | `PullRequest`, `WorkItem`, `VerificationRun`, `ReviewFinding`, `CheckRun`, `ApprovalResult`, `ThreadMessage`, `AgentRunResult`, `DiffSummary`, `ArtifactRef` | Canonical structs matching `bridge-core` wire models, enabling rich UI previews in the Value Inspector and Magic Variable autocomplete on nested fields (e.g., `trigger.pr.head_sha: sha`). |

#### Magic Variable Namespaces & Expression Language

Magic Variables use `{{ ... }}` delimiters (matching Handlebars/GitHub Actions ergonomics while avoiding shell `$VAR` ambiguity):

| Namespace | Scope & Type | Example |
|---|---|---|
| `{{trigger.*}}` | Output schema of the Flow's trigger | `{{trigger.pr.number}}` (`integer`) |
| `{{steps.<step_id>.output.*}}` | Output schema of any strictly dominating upstream step | `{{steps.review_diff.output.findings}}` (`ReviewFinding[]`) |
| `{{steps.<step_id>.meta.*}}` | Execution metadata (`state`, `duration_ms`, `attempt`, `cost_usd`) | `{{steps.run_tests.meta.duration_ms}}` (`integer`) |
| `{{vars.<name>}}` | Flow-scoped typed variables declared via `logic.set_var` | `{{vars.retry_count}}` (`integer`) |
| `{{item}}`, `{{index}}` | Current item (`T`) & 0-based index (`integer`) inside `logic.for_each` | `{{item.file}}` (`filepath`) |
| `{{flow.*}}` | Read-only run metadata (`id`, `version`, `run_id`, `project_slug`, `dry_run`) | `{{flow.project_slug}}` (`string`) |
| `{{secrets.<KEY>}}` | Project/Hub secret resolved only inside sandboxed executors; type `secret` | `{{secrets.SLACK_WEBHOOK_URL}}` (`secret`) |

Pure deterministic built-in expression operators (evaluated in Rust with bounded step/memory budgets — **no arbitrary JS/eval**):
- Boolean & comparison: `==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`, `||`, `!`, `in`, `contains`, `matches`
- Collection & string helpers: `len(x)`, `any(arr, x => pred)`, `all(arr, x => pred)`, `filter(arr, x => pred)`, `count(arr, x => pred)`, `map(arr, x => expr)`, `join(arr, sep)`, `starts_with(s, p)`, `glob_match(paths, pattern)`, `coalesce(a, b)`
- **Exact type preservation & expression ports**: When an entire input value is a single expression (e.g., `findings: "{{steps.review.output.findings}}"`), the evaluator preserves the exact typed value (`ReviewFinding[]`). When interpolated inside surrounding text (e.g., `"PR #{{trigger.pr.number}}"`), each expression formats cleanly into a `string`/`markdown`. On dedicated expression ports (such as `logic.if_else` `condition:` or `logic.switch` `expression:`), surrounding `{{ ... }}` delimiters are optional — both `"!steps.verify.output.all_passed"` and `"{{!steps.verify.output.all_passed}}"` parse identically into the same typed AST.

### 3.4 Compile-Time & Live Graph Validation

The compiler runs both synchronously on every visual canvas drag/edit (returning live inline diagnostics in `< 5 ms`) and strictly before Publish or Run:

| Diagnostic Code | Severity | Trigger Condition | Visual Builder Feedback |
|---|---|---|---|
| `E_UNRESOLVED_UPSTREAM_REF` | Error | Step B references `{{steps.A.output.*}}`, but A does not strictly dominate B (e.g., user dragged B above A, or A lives inside a sibling `else` branch). | Red broken-chip outline on the Magic Variable pill + tooltip `"Step 'review_diff' runs after this step"`. |
| `E_TYPE_MISMATCH` | Error | Expression resolves to type `X` which is not assignable to input port type `Y` (e.g., `ReviewFinding[]` → `integer`). | Inline port badge `"Expected integer, got ReviewFinding[]"`. |
| `E_SECRET_LEAK` | Error | A `secret`-typed value flows into a non-`secret` port (`bridge.thread_post.body`, `agent.*` prompt, or log output). | Shield-lock error badge blocking Publish. |
| `E_MISSING_REQUIRED_INPUT` | Error | Required input port has no value and no default. | Amber/red dot on card header; allowed in `FlowDraft`, blocked on Publish. |
| `E_UNKNOWN_BLOCK` | Error | Referenced trigger/action ID does not exist in active catalog layers. | Offers 1-click **"Synthesize Custom Block with Agent"** action! |
| `E_CYCLE_OR_DEPTH` | Error | Graph contains a cycle or static subflow recursion exceeding `max_subflow_depth` (default `3`). | Highlights offending edge in State Graph view. |
| `W_HIGH_SIDE_EFFECT_UNGATED` | Warning | `external_write` action (`github.merge_pr`, `http.request` POST) follows an `agentic` step without a deterministic guard or `logic.approval_gate`. | Suggests inserting `logic.approval_gate` (1-click quick-fix). |

### 3.5 Control-Flow Primitives

All 11 control-flow blocks are `runtime: deterministic` (`category: logic`, `side_effects: none` except `logic.approval_gate` which is `human_gate`):

| Block ID | Purpose & State Machine Semantics |
|---|---|
| `logic.if_else` | Evaluates boolean predicate `condition`; executes `then` or `else` lane, marking the untaken lane's nodes `skipped`. |
| `logic.switch` | Matches `expression` against ordered `cases` + optional `default`; untaken case lanes marked `skipped`. |
| `logic.for_each` | Deterministic fan-out over `items: T[]` with `max_iterations` (`1..=200`, default `50`), `max_concurrency` (`1..=6`, default `1`), and `on_item_error: enum<fail_fast\|continue>`. Exposes `{{item}}` and `{{index}}` inside `body` and aggregates typed `results: R[]`. |
| `logic.parallel` | Executes 2+ named concurrent branches simultaneously with `join: enum<all\|any\|settled>` and per-branch outputs addressable after the join barrier. |
| `logic.wait_event` | Transitions step & run to `waiting_event`, registers a durable correlation row in `flow_triggers_state` (e.g., wait for `github.ci_status` matching `head_sha == {{steps.push.output.sha}}`), and sleeps with zero busy-polling until event arrival or `timeout: duration` (e.g., `"24h"`, `on_timeout: fail \| continue`). |
| `logic.approval_gate` | Creates a real Bridge `ApprovalRequest` (`apr-<uuid>`) in `channel` with `ttl_secs`, transitions step & run to `waiting_approval`, and resumes automatically on `HubEvent::ApprovalUpdated` (`on_reject: enum<fail\|continue>`, where `continue` yields `approved=false` for downstream branching). Outputs typed `ApprovalResult` (`approved \| rejected \| decided \| expired \| cancelled`). |
| `logic.call_flow` | Invokes another Flow (`flow.subflow_called` trigger) with typed inputs, propagating `root_run_id`, `parent_run_id`, and `subflow_depth + 1` (enforcing `max_subflow_depth`), and returning its declared outputs. |
| `logic.try_catch` | Runs `try` lane; on step error, executes `catch` lane (including Saga compensation/rollback steps, e.g., deleting a temp branch on failed PR creation) with `{{error.*}}` (`code`, `message`, `step_id`), followed by optional `finally` cleanup lane. |
| `logic.transform` | Pure deterministic projection/filtering/mapping of upstream JSON/domain objects into a typed output object. |
| `logic.set_var` | Assigns a typed Flow-scoped variable under `{{vars.<name>}}`. |
| `logic.stop` | Terminates the current run early with explicit `outcome: enum<succeeded\|cancelled\|failed>` (aligned with `FlowRunState`, marking remaining downstream steps `skipped`) and human-readable `reason` (e.g., quiet no-op exit when `nightly-release-digest` finds zero items). |

### 3.6 Node & Run Lifecycle State Machine

Both individual steps (`StepState`) and runs (`FlowRunState`) follow one canonical, strictly enforced state machine:

- **`StepState`**: `queued | running | waiting_approval | waiting_event | succeeded | failed | skipped | cancelled | simulated`
- **`FlowRunState`**: `queued | running | waiting_approval | waiting_event | succeeded | failed | cancelled | simulated`

```mermaid
stateDiagram-v2
    [*] --> queued: Run scheduled / Step enqueued

    queued --> running: Worker claims lease
    queued --> skipped: Untaken branch / guard false
    queued --> cancelled: Run cancelled / kill switch

    running --> waiting_approval: logic.approval_gate creates apr-UUID
    running --> waiting_event: logic.wait_event registers waiter
    running --> succeeded: Live execution succeeded & output schema valid
    running --> simulated: Dry run intercepted (simulate / mock_output / plan_only)
    running --> failed: Unrecoverable error / retries exhausted / timeout
    running --> cancelled: User cancel / cancel_previous concurrency

    waiting_approval --> running: Approved/decided, or rejected with on_reject=continue (approved=false)
    waiting_approval --> failed: Rejected (on_reject=fail) or expired
    waiting_approval --> cancelled: Run or approval cancelled

    waiting_event --> running: Correlated event matched
    waiting_event --> skipped: Timeout with on_timeout=continue
    waiting_event --> failed: Timeout with on_timeout=fail
    waiting_event --> cancelled: Run cancelled

    succeeded --> [*]
    simulated --> [*]
    failed --> [*]
    skipped --> [*]
    cancelled --> [*]
```

#### Explicit State Transition Guards

| Transition | Guard / Invariant | Emitted Event |
|---|---|---|
| `queued → running` | `dispatch_control.paused == false` (unless manual dry-run or `allow_while_paused: true`); concurrency slot acquired; all incoming dominating edges terminal (`succeeded \| simulated \| skipped`). | `step_started` (with `attempt`, resolved inputs redacted) |
| `running → running` (retry) | Error is retryable (`transient_io`, `rate_limit`, `timeout`, `schema_violation`) and `attempt < retry_policy.max_attempts`; waits `backoff_secs * 2^(attempt-1) + jitter`. | `step_retrying` (records error + delay) |
| `running → simulated` | Run has `mode == dry_run` and `DryRunInterceptor` handled the step via `simulate`, `mock_output`, or `plan_only`. (Note: `execute_readonly` steps in a dry run record `succeeded` on the step, while the overall dry-run `FlowRun` completes as `simulated` once all steps finish without error.) | `step_simulated` (with `mutation_plan_entry?`) |
| `waiting_approval → running` | Authenticated admin resolved `apr-<uuid>` (reusing Bridge's single-use approval consumption rule). | `step_resumed` (with `ApprovalResult`) |
| Any terminal state | Immutable! Replaying or retrying a finished run NEVER mutates terminal rows; instead `ReplayEngine` spawns a new child `FlowRun` linked via `parent_run_id`. | `run_finished` |

### 3.7 Idempotency, Retries, Concurrency, Loop Guards & Trust Boundaries

1. **Idempotency & Deduplication**:
   - Every trigger emission computes a deterministic `trigger_ref` (e.g., `pr:item_42:9f8c...` or `cron:2027-01-02T08:00Z`).
   - `flow_triggers_state` enforces a unique constraint on `(flow_id, trigger_ref)` (preserving `autopilot_fired_refs` semantics even after old `flow_runs` are pruned!).
   - Every step execution generates an `idempotency_key = sha256(run_id, step_id, loop_index)` passed to side-effecting executors (e.g., `bridge.thread_post` sets `external_ref = "flow:<run_id>:<step_id>"` so hub restarts never double-post!).
2. **Retry, Backoff & Timeout Policies**:
   - Declared at three cascading levels: global defaults → block frontmatter `retry_policy` → per-step override in Flow YAML.
   - `timeout_secs` cancels the step's Tokio task / child subprocess / agent run cleanly and marks the attempt `timeout`.
3. **Concurrency Policies**:
   - Scoped by evaluated `concurrency.key` (e.g., `"pr:{{trigger.pr.number}}"`):
     - `allow`: run concurrently up to `max_active`
     - `queue`: FIFO wait behind active run for the same key
     - `cancel_previous`: gracefully cancel any older active run for the same key (ideal for `pr-guardian` when a new commit pushes!)
     - `skip_if_running`: drop duplicate trigger while one run is active
4. **Per-Flow Daily Cost / Run Budgets & Cooldowns (`FlowLimitsConfig` / `FlowBudgetPolicy`)**:
   - Flows declare optional `limits.max_runs_per_day`, `limits.max_daily_cost_usd`, `limits.cooldown_secs`, and `limits.on_budget_exceeded: skip | pause | fail` (default `skip`).
   - `BridgeStore::get_flow_daily_usage` computes UTC-day non-dry-run execution count, USD spend, `cooldown_remaining_secs`, and `budget_status` (`ok`, `warning` at ≥ 80%, `exceeded` at ≥ 100%), hydrating `FlowUsageSummary` onto every `FlowRecord` for live budget meters on Flow cards and inside the Builder.
   - Automated triggers enforce budgets & cooldowns fail-closed (disabling the Flow when `on_budget_exceeded == pause`); Dry Runs never consume budget, and manual runs support explicit `override_budget: true`.
5. **Loop Guards & Self-Trigger Prevention**:
   - Hard per-run ceiling `limits.max_steps_executed` (default `100`, hard max `500`), per-`for_each` ceiling (`max_iterations`, default `50`, hard max `200`), and `max_subflow_depth` (`3`).
   - **Origin Causality Tracking**: Every Bridge message, item mutation, or GitHub comment written by a Flow carries `external_ref = "flow:<root_run_id>:<run_id>:<step_id>"` and metadata `flow_origin_id`. By default, a Flow's trigger ignores events whose `flow_origin_id == flow.id` (blocking infinite self-trigger loops unless explicitly opted in with `allow_self_trigger: true` + mandatory `max_chain_depth: 3`).
5. **Bridge Trust & Escalation Boundaries**:
   - Honors `dispatch_control.paused` kill switch globally.
   - Preserves Bridge's `allow_worktree_wakeup` invariant from `crates/bridge-server/src/autopilots.rs`: external/untrusted GitHub comments or fork PR events start with `trust_level = external_untrusted`, restricting agentic steps to `worktree_mode: read_only` unless an authenticated human `logic.approval_gate` or trusted internal Bridge event escalates it.
   - `github.merge_pr` always executes through `bridge_mcp::execute_auto_merge_for_pr` (enforcing project `auto_merge` opt-in, exact-head cross-model approval, required verification suites, and fail-closed live CI checks).

### 3.8 Deterministic-First Execution Ladder & Crystallization

Bridge Flows enforces a clear **Execution Ladder** — always picking the cheapest, fastest, most auditable tier that solves the step:

```mermaid
flowchart LR
    T1["Tier 1: Deterministic<br/>runtime: deterministic<br/>• builtin:// (native Rust)<br/>• mcp:// (79 Bridge MCP tools)<br/>• shell:// (sandboxed argv)<br/>• http:// (typed HTTP)<br/>⚡ ~5–500ms · $0.00"]
    T2["Tier 2: Hybrid<br/>runtime: hybrid<br/>• Deterministic gather/filter<br/>• Bounded LLM reasoning<br/>• Deterministic schema + rule check<br/>⚡ ~2–15s · Low cost"]
    T3["Tier 3: Agentic<br/>runtime: agentic<br/>• YAML+MD Prompt Block<br/>• Strict JSON Schema Output<br/>• Auto-repair retries (≤2)<br/>• Optional isolated worktree<br/>✦ ~5–120s · Metered UsdCost"]

    T1 -->|"Only when semantic judgment<br/>is required"| T2
    T2 -->|"Only when open-ended synthesis<br/>or code authoring is needed"| T3
    T3 -.->|"Crystallization<br/>(bridge_flow_block_crystallize)<br/>Same ID & I/O Schema · Zero Flow breakage!"| T1
```

#### Strict Typed Output Validation for Agentic Steps

Every `agentic` and `hybrid` action MUST declare an `outputs` schema:
1. The `AgenticRuntimeAdapter` compiles `outputs` to JSON Schema Draft 2020-12 and injects it into the agent turn's structured-output constraint (or constrained `bridge_flow_emit_output` tool call).
2. On completion, the hub validates the returned JSON against the compiled schema via `validate_block_output(block, output)` and runs `redact_secrets`.
3. If validation fails (`schema_violation`), the adapter formats a targeted repair instruction via `format_schema_repair_prompt(block, invalid_output, violations)` and automatically retries up to `model_policy.schema_retries` (default `2`), streaming live `FlowStepTraceEntry` events (`tool_call`, `schema_validation`, `schema_retry`) via `append_flow_step_trace` + `HubEvent::FlowStepTraceAppended` (`flow_step_trace_appended`). If still invalid, the step fails deterministically with `schema_violation` — downstream steps **never** receive malformed garbage.

#### Crystallization (Agentic → Deterministic Promotion)

When an `agentic` block (e.g., `custom.parse_flaky_playwright` synthesized during drafting) runs reliably across dozens of runs and its logic stabilizes into deterministic rules:
1. Operator or agent calls `bridge_flow_block_crystallize` (or clicks **"Crystallize to Deterministic"** in the Blocks tab).
2. Bridge exports recorded historical `(inputs, outputs)` pairs from `flow_step_events` as golden regression test fixtures.
3. The block is upgraded to `runtime: deterministic` (`handler: shell://...`, `mcp://...`, or `builtin://...`) while **keeping the exact same `id`, `inputs`, and `outputs` contract**, recording `crystallized_from: { id, version, promoted_at, golden_run_ids }`.
4. All golden fixtures execute against the new deterministic handler; once 100% pass, the new version replaces the agentic one with **zero changes to any Flow** and instant drop to $0.00 token cost.

---

## 4. Conversational Flow Drafting, Iterative Refinement & Seamless Manual Editing

### 4.1 Elevating `AgentPromptCreator` into the Flow Draft Studio

Today, Bridge's "With Agent" tab (`app/src/components/settings/agent-prompt-creator.tsx`, `app/src/lib/agent-prompt-creators.ts`) fires a one-shot `@agent` message into `#general` asking the agent to call `bridge_autopilot_create` or `bridge_skill_create`. That works for a flat 1-trigger/1-action rule, but multi-step Flows demand **iterative, visual, human-in-the-loop co-authoring**:

- **Natural-language creation**: Describe what you want (*"When a PR touches `crates/`, run cargo tests, ask an opposite-family agent to review the diff, and if there are critical findings request changes and ping me for approval"*). The agent constructs a live **Flow Draft** right on the visual canvas — even synthesizing missing custom YAML+Markdown triggers or actions on the fly in draft scope.
- **Iterative conversational refinement**: Keep chatting in the same draft session (*"Add a branch that skips review for dependabot PRs"*, *"Only notify `#releases` if tests failed twice"*). Watch live structural diff chips (`+ Added`, `~ Updated`, `✦ New Draft Block`) animate directly onto the Shortcuts cards.
- **Seamless manual editing + continued AI refinement**: Switch immediately to dragging cards, editing Magic Variable chips, deleting a step, or tweaking a timeout by hand — then send another message to the **same** agent session (*"Now add a retry loop around the step I just moved"*). The agent seamlessly sees every manual edit with zero lost work and zero merge-conflict headaches.

### 4.2 `FlowDraft` Session Model & Draft-Scoped Custom Blocks

```rust
// crates/bridge-core/src/flow/draft.rs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDraftStatus {
    Active,
    Publishing,
    Published,
    Discarded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowDraft {
    /// Unique draft identifier (`draft-<uuid>`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Existing flow ID if editing an already-published Flow; `None` for new Flows.
    pub flow_id: Option<String>,
    /// Monotonically increasing optimistic concurrency revision (`1, 2, 3...`).
    pub revision: u64,
    /// Lifecycle status.
    pub status: FlowDraftStatus,
    /// Linked Bridge ForumThread (`category: "flows"`, channel `thread:<thread_id>`)
    /// storing the persistent multi-turn conversation and `[Canvas Edit]` sync notes.
    pub thread_id: String,
    /// Currently assigned authoring agent handle (e.g. "claude-code", "codex", "gemini").
    pub assigned_agent_id: Option<String>,
    /// Live working FlowDefinition (incomplete required fields allowed as warnings while drafting).
    pub spec: FlowDefinition,
    /// Custom YAML+Markdown Triggers/Actions synthesized on the fly in `draft://<draft_id>` scope.
    pub draft_blocks: Vec<DraftBlockEntry>,
    /// Latest validation result computed synchronously on every revision bump.
    pub validation: FlowValidationReport,
    /// Structured diff summary from the previous revision (drives live canvas diff badges).
    pub last_patch: Option<FlowDraftPatchSummary>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftBlockEntry {
    /// Block ID (e.g. "custom.detect_flaky_trace").
    pub block_id: String,
    /// Raw YAML+Markdown source editable in the Draft Block Inspector.
    pub markdown: String,
    /// Parsed & validated definition.
    pub definition: FlowBlockDefinition,
    /// Where this block will be promoted when the Flow is published.
    pub promote_target: DraftBlockPromoteTarget, // WorkspaceRepo | ProjectDb | KeepInline
}
```

### 4.3 Unified Structured Patch Protocol (`FlowPatchOp`)

Both the visual builder UI (`PATCH /api/flows/drafts/{id}`) and the authoring agent (`bridge_flow_draft_patch`) mutate a `FlowDraft` through the **exact same atomic patch operations** checked against `base_revision`:

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FlowPatchOp {
    SetMeta {
        name: Option<String>,
        description: Option<String>,
        concurrency: Option<FlowConcurrencyConfig>,
        limits: Option<FlowLimitsConfig>,
        tags: Option<Vec<String>>,
    },
    SetTrigger {
        trigger_id: String,
        config: serde_json::Value,
    },
    InsertStep {
        step: FlowStepNode,
        /// Parent control-flow step ID (`None` = top-level root lane).
        parent_step_id: Option<String>,
        /// Lane inside parent (`"then"`, `"else"`, `"body"`, `"try"`, `"catch"`, `"case:<k>"`, `"branch:<k>"`).
        branch: Option<String>,
        /// Insert immediately after this step ID (`None` = prepend to lane).
        after_step_id: Option<String>,
    },
    UpdateStep {
        step_id: String,
        name: Option<String>,
        inputs: Option<BTreeMap<String, serde_json::Value>>,
        retry_policy: Option<RetryPolicy>,
        dry_run_override: Option<DryRunMode>,
    },
    MoveStep {
        step_id: String,
        target_parent_id: Option<String>,
        branch: Option<String>,
        after_step_id: Option<String>,
    },
    RemoveStep {
        step_id: String,
    },
    UpsertDraftBlock {
        /// Complete `bridge-flow-trigger/v1` or `bridge-flow-action/v1` YAML+Markdown document.
        block_markdown: String,
        promote_target: Option<DraftBlockPromoteTarget>,
    },
    RemoveDraftBlock {
        block_id: String,
    },
}
```

Every accepted patch:
1. Verifies `request.base_revision == draft.revision` inside a SQLite transaction.
2. Applies all `ops` atomically and validates the resulting graph.
3. Increments `draft.revision += 1` and stores a compact snapshot in `flow_draft_revisions` (enabling instant 1-click **Undo / Revert to `rN`** for either human or agent edits!).
4. Computes `FlowDraftPatchSummary { from_revision, to_revision, actor_kind: Human | Agent, actor_id, added_steps, updated_steps, removed_steps, moved_steps, synthesized_blocks, summary_line }`.
5. Broadcasts `HubEvent::FlowDraftUpdated` over SSE.

### 4.4 Bidirectional Human ↔ Agent Sync & Optimistic Conflict Resolution

How the visual canvas and the agent conversation stay effortlessly in sync:

1. **Human Manual Edit → Agent Context**:
   - When the user drags a card, edits a field, or wires a Magic Variable on the canvas, the UI sends `PATCH /api/flows/drafts/{id}` with `base_revision` and `actor_kind = human`.
   - In addition to updating `flow_drafts` and broadcasting `HubEvent::FlowDraftUpdated`, the server appends a lightweight, system-authored structural delta message (`MessageSource::System`, `external_ref: "flow-draft-edit:<draft_id>:r<rev>"`) into the linked draft thread (`thread:<thread_id>`):
     > `[Canvas Edit r4 → r5 by @zane] Moved 'human_signoff' before 'post_changes'; updated trigger github.pr_event path_globs=['crates/**']`
   - Coalescing: rapid drag/typing edits within a 2-second debounce window are batched into a single clean revision & thread summary so the agent's context stays crisp and noise-free.
   - When the user sends their next conversational refinement message, the dispatcher automatically injects the latest `draft.revision`, `draft.spec`, and recent `[Canvas Edit]` summaries into the agent's turn context (and the agent can call `bridge_flow_draft_get` at any moment).

2. **Agent Refinement → Live Canvas Diffs**:
   - The agent calls `bridge_flow_draft_patch(draft_id, base_revision, ops)` (and optionally `bridge_flow_draft_dry_run` to self-verify its own edit!).
   - The UI receives `HubEvent::FlowDraftUpdated` over SSE, transitions the canvas smoothly to the new revision, and highlights touched cards with ephemeral diff chips (`+ Added by @claude-code`, `~ Updated`, `✦ New Draft Block`) plus a **"Revert to r5"** pill in the draft header.

3. **Optimistic Conflict Resolution (`409 Conflict`)**:
   - If a human edits the canvas while the agent is mid-turn holding stale `base_revision = 4` (now `5`), the server rejects the stale patch with HTTP `409 Conflict` / MCP `E_REVISION_CONFLICT` carrying `{ current_revision: 5, latest_spec, recent_diffs: [...] }`.
   - **Agent side**: The MCP tool error explicitly instructs the agent to inspect `recent_diffs` (preserving the user's manual edits!) and re-submit `bridge_flow_draft_patch` against `base_revision: 5`.
   - **UI side**: If a human drag conflicts with an agent patch that landed milliseconds earlier, the UI auto-rebases non-overlapping ops (e.g., editing step B while the agent updated step A) silently onto `r6`, or prompts a crisp inline toast if the exact same step was modified.

### 4.5 End-to-End Draft Lifecycle Sequence

```mermaid
sequenceDiagram
    actor User as Human (Flows Studio)
    participant UI as Visual Canvas + Draft Chat
    participant Hub as Bridge Hub (FlowDraftService + SSE)
    participant Agent as Authoring Agent (MCP)

    User->>UI: "Create a flow: on PR open, check flaky tests & gate high-severity findings"
    UI->>Hub: POST /api/flows/drafts (prompt, agent="claude-code")
    Hub-->>UI: FlowDraft r1 + linked thread_id
    Hub->>Agent: Wake on thread:<thread_id> with catalog summary + draft r1

    Agent->>Hub: bridge_flow_block_list()
    Note over Agent: Needs custom block for Playwright trace flake detection
    Agent->>Hub: bridge_flow_draft_patch(r1 → r2, [SetTrigger, UpsertDraftBlock("custom.flaky_trace"), InsertStep...])
    Hub-->>UI: SSE HubEvent::FlowDraftUpdated (r2, diff: +5 steps, +1 draft block)
    UI-->>User: Live cards animate in with "+ Added" & "✦ Draft Block" badges

    Note over User,UI: User seamlessly switches to manual visual editing
    User->>UI: Drag "human_signoff" before "post_changes" & edit path_globs=["crates/**"]
    UI->>Hub: PATCH /api/flows/drafts/{id} (base_revision=2, [MoveStep, SetTrigger])
    Hub->>Hub: Bump r2 → r3 + append "[Canvas Edit r2→r3]" to thread:<thread_id>
    Hub-->>UI: 200 OK (r3, validation=OK)

    Note over User,Agent: User continues refining in the same agent session
    User->>UI: "Also post a summary to #releases if the override is approved"
    UI->>Hub: POST /api/messages (thread:<thread_id>)
    Hub->>Agent: Wake with r3 spec + "[Canvas Edit r2→r3]" delta
    Agent->>Hub: bridge_flow_draft_patch(base_revision=3, [InsertStep("notify_releases")])
    Hub-->>UI: SSE HubEvent::FlowDraftUpdated (r4, diff: +1 step)

    User->>UI: Click "Dry Run Draft"
    UI->>Hub: POST /api/flows/drafts/{id}/dry-run
    Hub-->>UI: Simulated Trace + Mutation Plan (executes custom.flaky_trace safely!)

    User->>UI: Click "Publish" (promote custom.flaky_trace → .bridge/flows/actions/)
    UI->>Hub: POST /api/flows/drafts/{id}/publish
    Hub->>Hub: Strict validate → promote draft_blocks → commit flow_versions v1 → arm trigger
    Hub-->>UI: Flow Published & Armed!
```

---

## 5. Dry Run, Execution History, Replay Stepper & Value Inspector

### 5.1 Side-Effects Taxonomy & First-Class Dry Run Semantics

Every Action declares one primary `side_effects` classification in its YAML frontmatter. The `DryRunInterceptor` enforces fail-closed safety guarantees based on `(side_effects, dry_run.mode, run_policy)`:

| `side_effects` | Meaning | Examples | Default `dry_run.mode` |
|---|---|---|---|
| `none` | Pure in-memory transform or control-flow | `logic.if_else`, `logic.switch`, `logic.transform`, `logic.set_var` | `execute_readonly` |
| `read_only` | Reads Git, GitHub, SQLite, local tests, or read-only LLM review | `github.fetch_pr`, `git.diff_summary`, `tests.run_suite`, `agent.review_diff`, `bridge.item_list` | `execute_readonly` (or `mock_output` when `run_agentic_in_dry_run: false`) |
| `workspace_write` | Mutates local git branches, worktrees, or files | `git.branch_create`, `agent.implement_fix`, `shell.run_command` (writable), `bridge.cleanup_worktrees` | `simulate` (or `plan_only`) |
| `bridge_write` | Mutates Bridge Hub state (items, threads, findings, memory, notifications) | `bridge.item_upsert`, `bridge.thread_post`, `bridge.finding_add`, `bridge.memory_record`, `bridge.notify` | `simulate` |
| `external_write` | Mutates external systems (GitHub reviews/PRs/merges, outbound HTTP POST/PUT/DELETE) | `github.post_review`, `github.create_pr`, `github.merge_pr`, `http.request` (non-GET) | `simulate` or `plan_only` |
| `human_gate` | Creates a blocking Bridge `ApprovalRequest` card | `logic.approval_gate` | `simulate` (auto-resolves using dry-run fixture choice, e.g. `"Approve"`, so downstream branches can be simulated!) |

#### The Four `dry_run.mode` Behaviors

1. **`execute_readonly`**: Runs the real read-only executor so downstream branches evaluate against authentic live PR metadata, diffs, and test outcomes. Blocked at runtime if an action declares `side_effects` stronger than `read_only`!
2. **`simulate`**: Does **not** execute any write. Renders `dry_run.summary_template` with resolved Magic Variables, appends a structured `MutationPlanItem` to the run's **Mutation Plan**, and synthesizes a schema-valid output object (from `dry_run.mock_output` merged with resolved inputs) so downstream steps continue cleanly.
3. **`mock_output`**: Immediately returns the block's declared `dry_run.mock_output` fixture (or a user-supplied per-step fixture override) without touching external APIs or spending LLM tokens.
4. **`plan_only`**: Records a high-visibility entry in the **Mutation Plan** (marked `requires_live_execution: true`) and transitions the step to `simulated` with minimal typed stub outputs (default for irreversible actions like `github.merge_pr`).

#### Structured Mutation Plan Output

Every Dry Run produces a first-class `MutationPlan` stored on `flow_runs.mutation_plan_json` and rendered immediately after simulation:

```json
{
  "run_id": "frun-01J9...",
  "flow_id": "pr-guardian",
  "flow_version": 3,
  "mode": "dry_run",
  "mutations_prevented": 3,
  "entries": [
    {
      "step_id": "post_changes",
      "action_id": "github.post_review",
      "side_effects": "external_write",
      "dry_run_mode": "simulate",
      "target": "github:zane/bridge#142",
      "summary": "Would post GitHub PR review (changes_requested) on PR #142 with 2 inline findings",
      "payload_preview": { "verdict": "changes_requested", "finding_count": 2 }
    },
    {
      "step_id": "add_finding",
      "action_id": "bridge.finding_add",
      "side_effects": "bridge_write",
      "dry_run_mode": "simulate",
      "target": "bridge:item:itm_88a1",
      "summary": "Would attach 2 ReviewFinding records (1 high, 1 medium) to item itm_88a1",
      "payload_preview": { "severities": ["high", "medium"] }
    },
    {
      "step_id": "human_signoff",
      "action_id": "logic.approval_gate",
      "side_effects": "human_gate",
      "dry_run_mode": "simulate",
      "target": "bridge:channel:item:itm_88a1",
      "summary": "Would pause for human approval card in item:itm_88a1 (simulated choice: Override Gate)",
      "payload_preview": { "simulated_state": "approved" }
    }
  ]
}
```

### 5.2 Event-Sourced SQLite Schema, Redaction & Retention

All Flow state lives in `bridge-store` SQLite alongside existing tables (`crates/bridge-store/src/schema.rs`) using WAL mode and strict foreign keys:

```sql
-- 1. Flow metadata & active pointer
CREATE TABLE IF NOT EXISTS flows (
    id TEXT PRIMARY KEY NOT NULL,                 -- slug or UUID (e.g. "pr-guardian")
    project_slug TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    origin TEXT NOT NULL DEFAULT 'native',        -- native | legacy_autopilot | template
    legacy_rule_id TEXT,                          -- optional FK link to autopilot_rules.id
    active_version INTEGER NOT NULL DEFAULT 1,
    trigger_id TEXT NOT NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    created_by TEXT NOT NULL,
    last_run_id TEXT,
    last_run_state TEXT,
    last_run_at TEXT,
    run_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_flows_project ON flows (project_slug, enabled, updated_at DESC);

-- 2. Immutable published Flow versions (replay ALWAYS binds to exact version snapshot)
CREATE TABLE IF NOT EXISTS flow_versions (
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    schema_version TEXT NOT NULL DEFAULT 'bridge-flow/v1',
    source_yaml TEXT NOT NULL,                    -- canonical YAML / .flow.md
    compiled_ir_json TEXT NOT NULL,               -- pre-validated CompiledFlowGraph
    checksum_sha256 TEXT NOT NULL,
    published_by TEXT NOT NULL,
    change_summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (flow_id, version)
);

-- 3. Conversational Flow Drafts & Revision History
CREATE TABLE IF NOT EXISTS flow_drafts (
    id TEXT PRIMARY KEY NOT NULL,                 -- draft-<uuid>
    project_slug TEXT NOT NULL,
    flow_id TEXT REFERENCES flows(id) ON DELETE SET NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',        -- active | publishing | published | discarded
    thread_id TEXT NOT NULL,                      -- linked Bridge forum_threads.id
    assigned_agent_id TEXT,
    spec_json TEXT NOT NULL,
    draft_blocks_json TEXT NOT NULL DEFAULT '[]',
    validation_json TEXT NOT NULL DEFAULT '{}',
    last_patch_json TEXT,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_flow_drafts_project ON flow_drafts (project_slug, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS flow_draft_revisions (
    draft_id TEXT NOT NULL REFERENCES flow_drafts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    actor_kind TEXT NOT NULL,                     -- human | agent | system
    actor_id TEXT NOT NULL,
    ops_json TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    draft_blocks_json TEXT NOT NULL DEFAULT '[]',
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (draft_id, revision)
);

-- 4. Project-DB custom Trigger & Action blocks (db://project/<slug> layer)
CREATE TABLE IF NOT EXISTS flow_blocks (
    id TEXT NOT NULL,                             -- e.g. "custom.flaky_trace"
    project_slug TEXT NOT NULL,                   -- or "__hub__" for Hub-global
    kind TEXT NOT NULL,                           -- trigger | action
    version TEXT NOT NULL,
    runtime TEXT NOT NULL,                        -- deterministic | hybrid | agentic
    markdown_source TEXT NOT NULL,
    compiled_manifest_json TEXT NOT NULL,
    crystallized_from_json TEXT,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, id)
);

-- 5. Flow execution runs (live, dry_run, draft_dry_run, replayed/forked)
CREATE TABLE IF NOT EXISTS flow_runs (
    id TEXT PRIMARY KEY NOT NULL,                 -- frun-<uuid>
    flow_id TEXT NOT NULL,                        -- flow id or draft id when draft_id is set
    flow_version INTEGER NOT NULL,
    draft_id TEXT,                                -- non-null for Dry-Run in Draft
    draft_revision INTEGER,
    project_slug TEXT NOT NULL,
    mode TEXT NOT NULL,                           -- live | dry_run
    state TEXT NOT NULL,                          -- queued | running | waiting_approval | waiting_event | succeeded | failed | cancelled | simulated
    trigger_id TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    trigger_payload_json TEXT NOT NULL,           -- secret-redacted typed trigger payload
    concurrency_key TEXT NOT NULL DEFAULT '',
    parent_run_id TEXT REFERENCES flow_runs(id) ON DELETE SET NULL,
    root_run_id TEXT,
    forked_from_step_id TEXT,
    subflow_depth INTEGER NOT NULL DEFAULT 0,
    failed_step_id TEXT,
    error_code TEXT,
    error_message TEXT,
    mutation_plan_json TEXT,                      -- populated on dry_run
    total_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_output_tokens INTEGER NOT NULL DEFAULT 0,
    started_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_flow_runs_project_created ON flow_runs (project_slug, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_flow_runs_flow_created ON flow_runs (flow_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_flow_runs_state ON flow_runs (state, updated_at DESC);

-- 6. Event-sourced append-only step ledger (powers Replay Stepper & Value Inspector)
CREATE TABLE IF NOT EXISTS flow_step_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES flow_runs(id) ON DELETE CASCADE,
    step_seq INTEGER NOT NULL,                    -- 1-based monotonic per-run event sequence
    step_id TEXT NOT NULL,
    action_id TEXT NOT NULL,
    iteration_path TEXT NOT NULL DEFAULT '',      -- e.g. "record_findings[2]" for for_each
    attempt INTEGER NOT NULL DEFAULT 1,
    event_kind TEXT NOT NULL,                     -- step_queued | step_started | step_retrying | step_waiting_approval | step_waiting_event | step_resumed | step_succeeded | step_simulated | step_failed | step_skipped | step_cancelled | var_set
    step_state TEXT NOT NULL,                     -- canonical StepState
    raw_inputs_json TEXT,                         -- unexpanded {{template}} expressions
    resolved_inputs_json TEXT,                    -- evaluated & secret-redacted typed inputs
    output_json TEXT,                             -- validated & secret-redacted typed output (or ArtifactRef if > 32 KB)
    trace_json TEXT,                              -- command/HTTP log OR agent tool calls/prompt/reasoning summary
    error_json TEXT,                              -- { code, message, retryable, schema_errors? }
    cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER,
    secrets_redacted_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE (run_id, step_seq)
);
CREATE INDEX IF NOT EXISTS idx_flow_step_events_run_seq ON flow_step_events (run_id, step_seq ASC);

-- 7. Content-addressed artifacts (large diffs, test logs, full agent transcripts)
CREATE TABLE IF NOT EXISTS flow_artifacts (
    id TEXT PRIMARY KEY NOT NULL,                 -- fart-<uuid>
    run_id TEXT NOT NULL REFERENCES flow_runs(id) ON DELETE CASCADE,
    step_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    content_blob BLOB NOT NULL,                   -- zstd-compressed, secret-redacted payload
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_flow_artifacts_run ON flow_artifacts (run_id, step_id);

-- 8. Durable trigger cursors, dedup refs, cooldowns & active wait_event / approval correlations
CREATE TABLE IF NOT EXISTS flow_triggers_state (
    flow_id TEXT NOT NULL,
    state_kind TEXT NOT NULL,                     -- fired_ref | cron_cursor | cooldown | wait_event | wait_approval | webhook_secret
    state_key TEXT NOT NULL,                      -- trigger_ref | scope_key | correlation_key | approval_id
    run_id TEXT,
    step_id TEXT,
    payload_json TEXT NOT NULL DEFAULT '{}',
    expires_at TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (flow_id, state_kind, state_key)
);
CREATE INDEX IF NOT EXISTS idx_flow_triggers_waiters ON flow_triggers_state (state_kind, state_key)
    WHERE state_kind IN ('wait_event', 'wait_approval');
```

#### Mandatory Secret Redaction & Retention Policy

- **Zero-Trust Redaction Pipeline**: Every payload entering `flow_runs`, `flow_step_events`, `flow_artifacts`, or `HubEvent` passes through a two-stage sanitizer:
  1. **Typed Secret Scrub**: Any port declared `type: secret` or referencing `{{secrets.*}}` is replaced with `"***"` and increments `secrets_redacted_count`.
  2. **Pattern Masking**: All remaining strings pass through `bridge_core::masking::redact_secrets` (masking `ghp_`, `sk-ant-`, `brg_`, JWTs, URL passwords, private keys, and labelled secrets) and increment `secrets_redacted_count`.
- **Bounded Retention**:
  - `flow_runs` retains the newest `500` runs per Flow (configurable; pinned/failed runs protected up to 30 days).
  - `flow_artifacts` blobs expire after 14 days (configurable), leaving lightweight metadata tombstones in `flow_step_events`.
  - `flow_triggers_state` rows with `state_kind = 'fired_ref'` survive `flow_runs` pruning (mirroring `autopilot_fired_refs` so deduplication never regresses!).

### 5.3 Replay Stepper, Time Travel & Forked Re-Runs

Because `flow_step_events` is strictly append-only and `flow_versions` is immutable, `ReplayEngine` delivers deterministic time-travel debugging:

1. **Time-Travel Snapshot Reconstruction (`GET /api/flows/runs/{id}/snapshot?at_seq=k`)**:
   - Replays `flow_step_events` for `step_seq <= k` in memory to compute the exact state of every step (`StepState`), every active branch, all `{{vars.*}}`, accumulated `UsdCost`, and the exact step highlighted at tick `k`.
   - Scrubbing the Replay Stepper slider (`0..=N`) or clicking **Prev / Next / Play / Jump to Error** instantaneously highlights the completed path, skipped branches, active node, and error node on the visual canvas (both Cards and State Graph views).
2. **Replay from Step N (`POST /api/flows/runs/{id}/replay`)**:
   - Accepts `{ from_step_id, mode: "live" | "dry_run", input_overrides?: Map<string, Value>, use_latest_flow_version?: bool }`.
   - Computes the dominator set `D` of `from_step_id` in the compiled graph.
   - Spawns a **new** child `flow_run` (`parent_run_id = original.id`, `forked_from_step_id = from_step_id`), copies the immutable `output_json` and `vars` of every step in `D` as pre-hydrated synthetic `step_succeeded (replayed)` events (zero re-execution cost for expensive upstream steps!), applies any `input_overrides` to `from_step_id` (or `trigger_payload_json` when replaying from step 0), and resumes execution from `from_step_id` forward!
3. **Fork Run with Edited Input**:
   - In the Value Inspector on any historical or failed step, the user clicks **"Edit Input & Fork Run"** — editing e.g. a branch name, test filter, or prompt parameter — and runs either a **Dry Run** or **Live Run** of the fork, with a built-in side-by-side **Diff** tab comparing the forked step output against the parent run!
4. **First-Class "Debug with Agent" (`POST /api/flows/runs/{run_id}/debug` & `bridge_flow_run_debug`)**:
   - Every failed run in **Runs (Execution History)**, the **Replay Stepper** header bar, and the **Value Inspector** error callout surfaces a prominent **"Debug with Agent"** button.
   - Clicking it calls `POST /api/flows/runs/{run_id}/debug` (`{ step_id?, agent_id?, force_new?, note? }`), which builds a complete, secret-redacted `FlowDebugContext` (Flow YAML, failing step spec + block definition, raw `{{...}}` expressions vs. resolved inputs, structured error, execution trace, and upstream step outputs), creates (or reuses existing `flow_runs.debug_thread_id` unless `force_new: true`) a dedicated Bridge thread (`category: "flows"`, tag `"flow-debug"`), wakes the assigned agent to diagnose and patch the Flow draft (`bridge_flow_draft_patch`) or doctor a repository code fix, and navigates directly to `/thread/<debug_thread_id>` (labeled **"Open Debug Thread"** once linked).

### 5.4 Value Inspector Specification

Clicking any step in a Dry Run, Live Run, or Replay Stepper opens the **Value Inspector** (bottom sheet on mobile, resizable right pane on desktop) with five structured tabs:

| Tab | Contents |
|---|---|
| **Overview** | Step name, block ID + version, `runtime` badge (`Deterministic` / `Hybrid` / `Agentic`), `side_effects` chip, `StepState` pill, attempt counter, wall-clock duration (`ms`), `UsdCost` + token counts, and `Secrets Redacted (N)` audit badge. |
| **Inputs** | Segmented toggle: **Resolved** (exact typed values passed to executor, with type chips like `PullRequest`, `DiffSummary`) ↔ **Raw** (exact `{{trigger.*}}` / `{{steps.*}}` expressions + clickable provenance chips jumping straight to the producing upstream step). Includes **"Edit Input & Fork Run"** button. |
| **Outputs** | Expandable typed JSON tree + rich domain cards (PR summary card, severity-colored `ReviewFinding[]` list, pass/fail `VerificationRun` chips, Markdown renderer for `markdown` outputs) + artifact download link when offloaded to `flow_artifacts`. |
| **Trace** | Runtime-specific execution log: for `deterministic` blocks, exact argv/exit code/stdout tail or sanitized HTTP request/response headers; for `agentic` / `hybrid` blocks, rendered prompt preview, model & family (`opposite_author_family`), ordered tool calls (`bridge_item_diff`, `grep`, etc.), schema validation / auto-repair attempts, and link to the underlying Bridge `DispatchRun`. |
| **Diff** | Side-by-side structural JSON & text diff comparing this step's inputs/outputs against the parent run (when forked/replayed) or against the previous successful run of the same Flow. |

---

## 6. Bottom Tab ("Flows") & UX Architecture

### 6.1 Navigation Integration (Mobile 5-Tab Bar & Desktop 276px Rail)

Bridge currently defines 4 primary tabs in `app/src/app/(tabs)/_layout.tsx` (`NativeTabs` on iOS/Android) and `app/src/app/(tabs)/_layout.web.tsx` (`PRIMARY_TABS` on Mobile `< 900px` and the 276px Desktop Left Navigation Rail `>= 900px`): `Activity`, `Chat`, `Reviews`, and `Work`.

Flows becomes the **5th primary tab** — sitting comfortably within Apple's iOS HIG 5-tab ceiling while preserving 100% of existing muscle memory:

| Pos | Key | Route (`app/src/app/(tabs)/`) | Label | SF Symbol (iOS) | Material Icon (Android) | Bridge `IconName` | Badge Source |
|---|---|---|---|---|---|---|---|
| 1 | `now` | `index.tsx` (`/`) | Activity | `bolt` / `bolt.fill` | `bolt` | `now` | `needsYou.activity` |
| 2 | `chat` | `chat.tsx` (`/chat`) | Chat | `bubble.left.and.bubble.right` (+ `.fill`) | `forum` | `chat` | `totalUnread` |
| 3 | `reviews` | `reviews.tsx` (`/reviews`) | Reviews | `checkmark.shield` (+ `.fill`) | `verified_user` | `reviews` | `needsYou.reviews` |
| 4 | `board` | `board.tsx` (`/board`) | Work | `list.bullet.rectangle` (+ `.fill`) | `assignment` | `board` | — |
| **5** | **`flows`** | **`flows.tsx` (`/flows`)** | **Flows** | **`arrow.triangle.branch`** | **`account_tree`** | **`flows`** | **`needsYou.flows`** |

- **`needsYou.flows` Badge Semantics** (added to `app/src/state/use-needs-you-counts.ts` & `app/src/lib/needs-you.ts`): counts active Flow runs in `waiting_approval` awaiting the signed-in admin plus unacknowledged failed runs on enabled Flows — surfacing urgent Flow gates immediately without noise from routine healthy runs.
- **Native Tab Integration (`_layout.tsx`)**: Adds a 5th `<NativeTabs.Trigger name="flows">` with `<NativeTabs.Trigger.Icon sf={{ default: 'arrow.triangle.branch', selected: 'arrow.triangle.branch' }} md="account_tree" />` and badge.
- **Desktop Rail Integration (`_layout.web.tsx`)**: Adds `{ key: 'flows', href: '/flows', label: 'Flows', icon: 'flows' }` to `PRIMARY_TABS`, rendering automatically in both the 276px left rail (`variant="rail"`) and the `< 900px` web bottom bar (`variant="bottom"`).

### 6.2 Flows Tab Information Architecture & Legacy Settings Migration

Inside the **Flows** tab, a crisp top segmented control mirrors Bridge's `CreatorTabSwitcher` pattern (**`Flows` | `Runs` | `Blocks`**):

1. **Flows** (with top filter pill bar **`All` | `My Flows` | `Built-ins`**):
   - **Quick Draft Bar ("Describe a Flow…")**: Prominent conversational composer at the top of the tab — typing a plain-English goal immediately opens the **Flow Draft Studio** with an assigned online agent building the live Flow.
   - **Filter Pills (`All` | `My Flows` | `Built-ins`)**: Lets users view all project Flows together, isolate user-authored/cloned Flows (`My Flows`), or browse the full embedded **Built-ins** catalog (the 3 flagship dev Flows + all 13 ported Autopilot recipes, each showing a `Built-in` badge, Enable/Disable toggle, **Clone to My Flows**, Dry Run, Run Live, and Edit/Inspect).
   - **Flow Cards**: Trigger pill, mini color-coded pipeline strip (category step icons), runtime badge (`Deterministic` / `Hybrid` / `Agentic`), last run status + relative timestamp, enabled toggle (`BridgeSwitch`), and tactile actions (`Dry Run`, `Run`, `Edit`).
   - **Active Drafts Strip**: Resumable in-progress `FlowDraft` cards showing revision (`r4`) and agent status.
2. **Runs (Execution History)**:
   - Filterable list across all project Flows (`All`, `Waiting Approval`, `Failed`, `Dry Runs`, `Succeeded`) showing Flow name, trigger badge, mode pill (`Live` vs `Dry Run`), duration, token cost (`$0.012`), failed-step preview, and a direct **"Debug with Agent"** quick-action button on every failed run row.
   - Tapping any run opens the **Replay Stepper + Value Inspector** directly on that run's exact `flow_versions` snapshot.
3. **Blocks (Triggers & Actions Catalog)**:
   - Searchable, category-filtered library (`Core`, `Logic`, `GitHub`, `Dev`, `Bridge`, `Agent`, `Custom`) showing layer badge (`Built-in`, `Workspace`, `Custom`), `runtime`, and `side_effects` chip.
   - Tap any block to inspect its real **YAML + Markdown** source, typed I/O ports, and dry-run fixture — or run a 1-click block unit test.
   - **"+ Create Custom Block with Agent"** button synthesizes a brand-new `bridge-flow-trigger/v1` or `bridge-flow-action/v1` YAML+Markdown block interactively, validates its schema, dry-runs it with fixtures, and registers it into the live library.

#### Legacy Settings Migration (`project-settings-section.tsx`, `project-detail-view.tsx` & `autopilots-view.tsx`)

- `Settings → Projects → Automations → Autopilots` (summary row in `app/src/components/settings/project-detail-view.tsx`, mounting `<AutopilotsView projectSlug={selectedProject.slug} embedded />` via `app/src/components/settings/project-settings-section.tsx:156`) replaces the buried full editor with a compact summary row (`Flows & Autopilots — N active flows`) that navigates straight to `/flows?project=<slug>` (retaining a collapsible "Legacy Rules Compatibility" footer only if un-upgraded `origin: legacy_autopilot` rules exist).
- Project onboarding (`POST /api/flows/onboard`) remains accessible from both project creation and the Flows empty state, offering toolchain-tailored starter Flows (`pr-guardian`, `ci-failure-self-healer`, `nightly-release-digest`, plus language cache & worktree hygiene Flows).

### 6.3 Visual Builder Ergonomics (Cards ↔ State Graph, Magic Variables, Draft Drawer)

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ DESKTOP FLOW STUDIO (>= 900px: 276px Bridge Rail + 3-Pane Workspace)         │
├──────────┬─────────────────────────────────┬─────────────────────────────────┤
│ Bridge   │  Canvas Header:                 │  Right Context Pane (Tabbed):   │
│ Left     │  [Cards | State Graph]          │  • Draft Agent Chat (Live Sync) │
│ Rail     │  [Draft r4] [Dry Run] [Publish] │  • Step Config Sheet (Schema)   │
│ (276px)  │  ─────────────────────────────  │  • Value Inspector (Replay)     │
│          │  ┌───────────────────────────┐  │  • Mutation Plan (Dry Run)      │
│ Activity │  │ ⚡ Trigger: PR Event      │  │                                 │
│ Chat     │  └─────────────┬─────────────┘  │  [Agent Thread: #flow-draft-42] │
│ Reviews  │        (+) insert step          │  User: "add approval gate..."   │
│ Work     │  ┌─────────────▼─────────────┐  │  Agent: Patched r3 → r4 (+1)    │
│ ▸ Flows  │  │ ⚙ Fetch PR Metadata       │  │  System: [Canvas Edit r4→r5]    │
│          │  └─────────────┬─────────────┘  │  ┌───────────────────────────┐  │
│ Online   │  ┌─────────────▼─────────────┐  │  │ Ask @claude-code to refine│  │
│ Agents   │  │ ✦ Cross-Model Review  [+A]│  │  └───────────────────────────┘  │
│          │  └─────────────┬─────────────┘  │                                 │
│          │  ┌─ If/Else ───▼─────────────┐  │                                 │
│          │  │ Then: Request Changes...  │  │                                 │
│          │  │ Else: Approve & Notify    │  │                                 │
│          │  └───────────────────────────┘  │                                 │
│          │  ═══ Replay Scrubber (when inspecting a run) ═══════════════════  │
└──────────┴─────────────────────────────────┴─────────────────────────────────┘
```

- **Mobile-First Layout (390px viewport)**:
  - Full-width tactile vertical **Cards** stack with generous 44px touch targets (`MIN_TOUCH_TARGET`), `+` insertion buttons between every card, **native long-press-to-drag reordering** (`Gesture.Pan().activateAfterLongPress(240)` + Reanimated 120fps spring lift/sibling shift + `Haptics.impactAsync`/`selectionAsync` slot crossing ticks, alongside HTML5 web drag and accessible `↑`/`↓` buttons), and clean horizontal-scroll-free wrapping.
  - Builder header includes a **Limits / Budget** pill + editor (`max_runs_per_day`, `max_daily_cost_usd`, `cooldown_secs`, `on_budget_exceeded`) and **"Dry Run w/ Last Event"** whenever a historical real trigger event exists (`GET /api/flows/{id}/last-event` or `GET /api/flows/drafts/{draft_id}/last-event`).
  - Docked bottom **"Refine with Agent…"** prompt bar expands into a half/full-height **Draft Chat Sheet** without losing scroll position on the canvas.
  - Tapping a card opens a native-feeling bottom **Schema-Driven Config Sheet** with an inline **Magic Variable Pill Bar** above the keyboard listing compatible upstream outputs (`trigger.pr.number · integer`, `steps.review_diff.output.findings · ReviewFinding[]`).
  - During Dry Run or Replay, a slim floating **Replay Stepper Bar** docks above Bridge's 5-tab bottom bar with a scrubber, Prev/Next/Play, Jump to Error, and swipe-up **Value Inspector Sheet**.

### 6.4 Visual Identity & Category Palette

Strictly aligned with Bridge's `app/src/theme/colors.ts` (`darkPalette` canvas `#0b0f19` / surface `#111827` / accent `#38bdf8`; `lightPalette` canvas `#f4f6fa` / surface `#ffffff` / accent `#075985`, WCAG AA ≥ 4.5:1 contrast):

| Category Key | Label | Icon Key | Dark Accent | Light Accent | Canonical Built-In Triggers (12) & Actions (36) |
|---|---|---|---|---|---|
| `core` | Core & Triggers | `zap` | `#38bdf8` | `#075985` | **Triggers (4):** `manual.run`, `schedule.cron`, `webhook.received`, `flow.subflow_called` |
| `logic` | Control Flow | `git-branch` | `#64748b` | `#475569` | **Actions (11):** `logic.if_else`, `logic.switch`, `logic.for_each`, `logic.parallel`, `logic.wait_event`, `logic.approval_gate`, `logic.transform`, `logic.set_var`, `logic.call_flow`, `logic.try_catch`, `logic.stop` |
| `github` | Git & GitHub | `git-pull-request` | `#a78bfa` | `#6d28d9` | **Triggers (3):** `github.pr_event`, `github.ci_status`, `git.branch_push` · **Actions (7):** `git.branch_create`, `git.diff_summary`, `github.fetch_pr`, `github.post_review`, `github.create_pr`, `github.merge_pr`, `github.ci_checks` |
| `dev` | Dev & Sandbox | `terminal` | `#38bdf8` | `#075985` | **Actions (3):** `shell.run_command`, `tests.run_suite`, `http.request` |
| `bridge` | Bridge Native | `layers` | `#2dd4bf` | `#0f766e` | **Triggers (4):** `bridge.item_event`, `bridge.run_finished`, `bridge.thread_mention`, `bridge.approval_resolved` · **Actions (6 core + 3 compat):** `bridge.item_list`, `bridge.item_upsert`, `bridge.thread_post`, `bridge.memory_record`, `bridge.notify`, `bridge.finding_add`, `bridge.health_check`, `bridge.cleanup_worktrees`, `bridge.cleanup_caches` |
| `agent` | Agentic AI | `sparkles` | `#f59e0b` | `#92400e` | **Trigger (1):** `agent.condition_watch` · **Actions (6):** `agent.run_task`, `agent.review_diff`, `agent.triage_failure`, `agent.summarize`, `agent.extract_structured`, `agent.implement_fix` |
| `custom` | Custom YAML+MD | `puzzle` | `#38bdf8` | `#075985` | Workspace `.bridge/flows/`, `db://project/<slug>`, `plugin://`, & `draft://<draft_id>` synthesized blocks |

---

## 7. API, SSE Stream, MCP Tools & Implementation Roadmap

### 7.1 REST Endpoints & Webhooks

Mounted in `crates/bridge-server/src/routes/mod.rs` alongside existing routes (preserving `/api/autopilots/*` for full backwards compatibility). **Mandatory RBAC Registration**: every new `/api/flows/*` route MUST also be registered with an explicit access rule in `crates/bridge-server/src/access.rs` (`ROUTE_ACCESS`), enforced at test time by `every_rest_route_has_exactly_one_member_access_rule`:

| Method & Path | Role Gate | Purpose |
|---|---|---|
| `GET /api/flows?project=&filter=all\|user\|builtin` | Viewer | List project Flows (merging user flows, embedded built-ins, and projected legacy autopilots) plus active drafts and `counts: { all, user, builtin, needs_you }`. |
| `POST /api/flows` | Admin | Create/import a Flow directly from `bridge-flow/v1` YAML/JSON. |
| `POST /api/flows/onboard` | Admin | Idempotently onboard toolchain-aware starter Flows (`pr-guardian`, `ci-failure-self-healer`, maintenance Flows). |
| `GET /api/flows/{id}` | Viewer | Get Flow metadata, active compiled IR, raw YAML, and version history. |
| `PUT /api/flows/{id}` / `PATCH /api/flows/{id}` | Admin | Update Flow spec/metadata, toggle `enabled`, or publish a new version. |
| `POST /api/flows/{id}/toggle` | Admin | Enable or disable a user Flow or per-project Built-in Flow override. |
| `POST /api/flows/{id}/clone` | Admin | Clone a Built-in Flow into an editable user Flow (`source: user`). |
| `DELETE /api/flows/{id}` | Admin | Disarm triggers and delete Flow (cascades runs or soft-archives). |
| `POST /api/flows/{id}/validate` | Viewer | Compile-time DAG, Magic Variable, type, and secret-taint validation. |
| `GET /api/flows/{id}/last-event` | Viewer | Return `{ available, event?: FlowLastTriggerEvent }` for **"Dry Run with Last Real Event"** (falls back to latest real run matching `trigger_id`). |
| `POST /api/flows/{id}/run` | Admin | Trigger a live or dry run (`dry_run: bool`, `inputs`, `use_last_real_event`, `replay_trigger_from_run_id`, `override_budget`, `mock_overrides`, `run_agentic_in_dry_run`). |
| `POST /api/flows/{id}/dry-run` | Viewer/Admin | Execute a safe Dry Run (`run_agentic_in_dry_run`, `use_last_real_event`, step fixture overrides) returning trace + `MutationPlan`. |
| **Conversational Drafts** | | |
| `GET /api/flows/drafts?project=` | Viewer | List active `FlowDraft` sessions for a project. |
| `POST /api/flows/drafts` | Admin | Create a new `FlowDraft` (from NL prompt, blank, or cloned from `flow_id`), creating its linked `ForumThread` and waking `assigned_agent_id`. |
| `GET /api/flows/drafts/{draft_id}` | Viewer | Fetch current `FlowDraft` (`revision`, `spec`, `draft_blocks`, `validation`, `last_patch`). |
| `GET /api/flows/drafts/{draft_id}/last-event` | Admin (OwnerOnly) | Return `{ available, event?: FlowLastTriggerEvent }` matching the draft's current trigger for live draft testing. |
| `POST /api/flows/drafts/{draft_id}/patch` (alias `PATCH`) | Admin | Apply atomic `FlowPatchOp[]` against `base_revision` (returns `409 Conflict` if stale; appends `[Canvas Edit]` note to draft thread when human-initiated). |
| `POST /api/flows/drafts/{draft_id}/revert` | Admin | Revert draft to any prior `revision` from `flow_draft_revisions`. |
| `POST /api/flows/drafts/{draft_id}/dry-run` | Admin | Dry-run the draft including its `draft://<draft_id>` custom blocks. |
| `POST /api/flows/drafts/{draft_id}/publish` | Admin | Strictly validate, promote chosen `draft_blocks`, commit immutable `flow_versions`, and optionally arm triggers. |
| `POST /api/flows/drafts/{draft_id}/discard` (alias `DELETE`) | Admin | Discard draft cleanly. |
| **Execution History, Replay & Debug** | | |
| `GET /api/flows/runs?project=&flow_id=&status=&dry_run=&limit=` | Viewer | List Flow runs with filtering, pagination, and `needs_you` badge counts. |
| `GET /api/flows/runs/{run_id}` | Viewer | Get full run detail, `MutationPlan`, cost totals, and ordered `flow_step_events`. |
| `GET /api/flows/runs/{run_id}/snapshot?at_seq=` | Viewer | Time-travel state snapshot reconstructed at event sequence `at_seq`. |
| `GET /api/flows/runs/{run_id}/artifacts/{artifact_id}` | Viewer | Fetch secret-redacted artifact payload. |
| `POST /api/flows/runs/{run_id}/replay` | Admin | Replay from Step N or fork run with edited inputs (`live` or `dry_run`). |
| `POST /api/flows/runs/{run_id}/approve` | Admin | Resolve an active `waiting_approval` gate (`approved`, `decision`, `note`) and resume execution. |
| `POST /api/flows/runs/{run_id}/cancel` | Admin | Cancel an active or waiting run. |
| `POST /api/flows/runs/{run_id}/debug` | Admin | **"Debug with Agent"**: build secret-redacted `FlowDebugContext`, create/reuse linked Bridge debug thread (`category: "flows"`, tag `"flow-debug"`), wake agent, and return `{ thread_id, run_id, message_id, reused }`. |
| **Blocks Catalog & Webhooks** | | |
| `GET /api/flows/blocks?project=&draft_id=&kind=&category=` | Viewer | List merged Triggers & Actions across all discovery layers. |
| `GET /api/flows/blocks/{block_id}?project=&draft_id=` | Viewer | Inspect block YAML+Markdown source, JSON Schemas, and provenance. |
| `PUT /api/flows/blocks/{block_id}` | Admin | Create or update a custom YAML+Markdown block in `db://project/<slug>` (or export PR to `.bridge/flows/`). |
| `POST /api/flows/blocks/{block_id}/test` | Admin | Unit-test a single Trigger or Action block against fixture inputs. |
| `POST /api/flows/blocks/{block_id}/crystallize` | Admin | Promote an `agentic` block to `deterministic` and run golden fixture regression checks. |
| `POST /api/flows/webhooks/{project}/{hook_id}` | HMAC Token | Inbound webhook receiver for `webhook.received` triggers (HMAC-SHA256 verified, rate-limited, secret-redacted). |

### 7.2 Live SSE `HubEvent` Extensions

Added to `HubEvent` in `crates/bridge-core/src/types/models.rs` and streamed automatically over existing `GET /api/events?project=<slug>` (respecting Bridge's per-project RBAC `member_receives` filter):

```rust
pub enum HubEvent {
    // ... existing variants preserved verbatim ...
    FlowUpdated(FlowSummary),
    FlowDeleted { project_slug: String, flow_id: String },
    FlowDraftUpdated {
        project_slug: String,
        draft_id: String,
        revision: u64,
        last_patch: FlowDraftPatchSummary,
    },
    FlowRunUpdated(FlowRunSummary),
    FlowStepEvent {
        project_slug: String,
        flow_id: String,
        run_id: String,
        event: FlowStepEventRecord,
    },
    FlowBlockUpdated {
        project_slug: String,
        block_id: String,
        kind: BlockKind,
    },
    FlowStepTraceAppended {
        project_slug: String,
        flow_id: String,
        run_id: String,
        step_id: String,
        entry: serde_json::Value,
    },
}
```

### 7.3 `bridge_flow_*` MCP Tool Suite & RBAC Authority

All 20 canonical MCP tools follow Bridge's exact authority model (`crates/bridge-mcp/src/tools/config_authority.rs`): **Read tools** (`list`, `get`, `validate`, `inspect`) require `require_readable_project`; **Write, Run, Draft Patch, Publish & Block Mutation tools** require `require_owner_config_authority` (or an active Draft Session token scoped strictly to `draft_id` when the hub owner assigned that agent to the draft!).

| Group | MCP Tool Name | Description |
|---|---|---|
| **Core & Execution** | `bridge_flow_list` | List Flows (including projected legacy autopilots and optional templates) for a project. |
| | `bridge_flow_get` | Read a Flow's YAML/IR definition, active version, and trigger status. |
| | `bridge_flow_validate` | Validate a Flow YAML/IR statically (DAG dominance, types, Magic Variables, secret taint). |
| | `bridge_flow_run` | Trigger a live execution of a published Flow. |
| | `bridge_flow_dry_run` | Execute a Flow in Dry Run mode and return simulated step trace + `MutationPlan`. |
| | `bridge_flow_run_list` | List recent Flow runs filtered by flow, state, or mode. |
| | `bridge_flow_run_inspect` | Inspect a run's step events, raw/resolved inputs, outputs, traces, cost, or snapshot at `at_seq`. |
| | `bridge_flow_run_replay` | Replay a historical run from Step N or fork with edited inputs (`live` or `dry_run`). |
| | `bridge_flow_run_cancel` | Cancel an active or waiting Flow run. |
| | `bridge_flow_run_debug` | Launch **"Debug with Agent"** on a failed run: builds redacted `FlowDebugContext`, creates/reuses linked Bridge debug thread, and wakes an agent to diagnose and patch the Flow or codebase. |
| **Conversational Drafting** | `bridge_flow_draft_create` | Create a `FlowDraft` (new or cloned) bound to a Bridge forum thread. |
| | `bridge_flow_draft_get` | Read current `FlowDraft` (`revision`, `spec`, `draft_blocks`, `validation`, recent human `[Canvas Edit]` deltas). |
| | `bridge_flow_draft_patch` | Apply atomic `FlowPatchOp[]` against `base_revision` (returns new `revision`, `diff_summary`, `validation`; returns `E_REVISION_CONFLICT` with latest spec on stale revision). |
| | `bridge_flow_draft_dry_run` | Dry-run the draft including draft-scoped custom blocks without publishing. |
| | `bridge_flow_draft_publish` | Strictly validate, promote chosen `draft_blocks`, commit immutable `flow_versions`, and optionally enable triggers. |
| | `bridge_flow_draft_discard` | Discard an active `FlowDraft`. |
| **Blocks & Crystallization** | `bridge_flow_block_list` | List available Triggers & Actions across all catalog layers (`builtin`, `plugin`, `user`, `workspace`, `project_db`, `draft`). |
| | `bridge_flow_block_get` | Fetch full YAML+Markdown source and compiled JSON Schemas for a Trigger or Action. |
| | `bridge_flow_block_upsert` | Create or update a custom YAML+Markdown Trigger or Action block with schema & dry-run validation. |
| | `bridge_flow_block_test` | Execute a single Trigger or Action block in isolation against fixture inputs (accepts either `block_id` OR inline `markdown` source). |
| | `bridge_flow_block_crystallize` | Promote an `agentic` block to `deterministic`, verifying recorded golden run fixtures pass 100%. |

### 7.4 Phased Implementation Roadmap

| Phase | Scope & Deliverables | Verification Gate |
|---|---|---|
| **Phase 1: Core IR, Type System & Layered Loader** | `crates/bridge-core/src/flow/` (`FlowDefinition`, `FlowType`, JSON Schema compiler, YAML+MD frontmatter parser reusing `skill/yaml.rs`, `ExpressionEngine`, DAG dominance + secret-taint validator, core traits). SQLite migrations in `bridge-store/src/schema.rs` & `flows.rs`. | 100% unit test coverage on type assignability, Magic Variable dominance, secret tainting, and `bridge-flow/v1` round-trip serialization. |
| **Phase 2: State Machine Engine, Built-in Blocks & Autopilots Projection** | `StateMachineEngine`, `DryRunInterceptor` + `MutationPlan`, `TriggerRegistry` (all 12 built-in triggers), `ActionRegistry` (all 33 core + 3 autopilot-compat actions across deterministic/hybrid/agentic adapters), `ApprovalRequest` bridge, and 1:1 legacy `AutopilotRule` auto-projection + `/api/autopilots/*` facade. | Existing `autopilot_*_e2e_tests.rs` pass unchanged; new E2E tests prove `pr-guardian`, `ci-failure-self-healer`, and `nightly-release-digest` dry-run & live execution with zero unintended mutations in Dry Run. |
| **Phase 3: Replay Stepper, Value Inspector & `bridge_flow_*` MCP Tools** | `ReplayEngine` (time-travel snapshot projection, Replay from Step N, Fork with Edited Input), content-addressed `flow_artifacts` + `redact_secrets` audit enforcement, REST routes, SSE `HubEvent` streaming, and all 20 `bridge_flow_*` MCP tools. | E2E tests verifying replay snapshot fidelity, forked child run immutability, secret redaction count, and RBAC owner authority checks on every MCP tool. |
| **Phase 4: Conversational Flow Draft Studio & Bidirectional Sync** | `FlowDraftService`, unified `FlowPatchOp` engine with `base_revision` optimistic concurrency, automatic `[Canvas Edit]` thread sync notes, draft-scoped custom block synthesis (`draft://<id>`), draft dry-run, and Publish/Promote flow. | Concurrency E2E tests simulating interleaved human canvas edits and agent `bridge_flow_draft_patch` calls, verifying conflict detection, auto-rebase, and draft block promotion. |
| **Phase 5: Bottom Tab ("Flows") UI, Visual Builder & Crystallization** | Add 5th tab (`app/src/app/(tabs)/flows.tsx`, `_layout.tsx`, `_layout.web.tsx`, `useNeedsYouCounts`), `SchemaDrivenCardRenderer` + `WidgetRegistry`, Cards ↔ State Graph canvas with drag-and-drop & Magic Variable picker, Replay Stepper + Value Inspector sheets, legacy Settings deep-link migration, and `bridge_flow_block_crystallize` golden fixture runner. | Mobile (390px) & Desktop (>=900px) contrast/layout verification in both dark & light themes; zero regressions on existing 4 tabs. |
