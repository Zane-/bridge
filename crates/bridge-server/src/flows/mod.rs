//! Bridge Flows execution engine, modular [`ActionExecutor`] registry, first-class Dry Run
//! & Replay engines, "Debug with Agent", background trigger listener, and MCP runtime bridge.

pub mod debug;
pub mod engine;
pub mod executor;
pub mod triggers;

use async_trait::async_trait;
use bridge_core::{BridgeResult, CrystallizeResult, FlowFixtureSuiteResult, FlowRunWithEvents};
use bridge_mcp::{
    CrystallizeBlockHookOptions, FlowDraftDryRunHookOptions, FlowRunHookOptions, FlowRuntimeHooks,
};
use serde_json::Value;

pub use debug::{DebugRunRequest, DebugRunResult, debug_failed_run};
pub use engine::{
    AutomatedRunOutcome, CrystallizeBlockOptions, DryRunDraftOptions, FlowEngine, RunOptions,
};
pub use executor::{
    ActionContext, ActionExecutor, ActionExecutorRegistry, ActionOutcome, StepTraceEntry,
};
pub use triggers::{
    cron_matches_utc, handle_flow_hub_event, handle_webhook, run_flow_trigger_worker,
};

use crate::state::AppState;

/// [`FlowRuntimeHooks`] adapter wiring `bridge-mcp` Flow tools directly into `bridge-server`'s
/// [`FlowEngine`] and [`debug_failed_run`].
pub struct ServerFlowRuntimeHooks {
    state: AppState,
}

impl ServerFlowRuntimeHooks {
    /// Wraps `state` so MCP Flow tools execute directly against the Hub's [`FlowEngine`].
    #[must_use]
    pub const fn new(state: AppState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl FlowRuntimeHooks for ServerFlowRuntimeHooks {
    async fn run_flow(
        &self,
        project_slug: &str,
        flow_id: &str,
        actor_id: &str,
        opts: FlowRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        self.state
            .flow_engine
            .run_flow(
                &self.state,
                project_slug,
                flow_id,
                RunOptions {
                    actor_id: actor_id.to_string(),
                    dry_run: opts.dry_run,
                    inputs: opts.inputs,
                    use_last_real_event: opts.use_last_real_event,
                    replay_trigger_from_run_id: opts.replay_trigger_from_run_id,
                    override_budget: opts.override_budget,
                    ..RunOptions::default()
                },
            )
            .await
    }

    async fn dry_run_draft(
        &self,
        draft_id: &str,
        actor_id: &str,
        opts: FlowDraftDryRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        self.state
            .flow_engine
            .dry_run_draft(
                &self.state,
                draft_id,
                actor_id,
                DryRunDraftOptions {
                    inputs: opts.inputs,
                    run_agentic_in_dry_run: false,
                    use_last_real_event: opts.use_last_real_event,
                    replay_trigger_from_run_id: opts.replay_trigger_from_run_id,
                },
            )
            .await
    }

    async fn replay_flow_run(
        &self,
        run_id: &str,
        from_step_id: &str,
        input_overrides: Option<Value>,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<FlowRunWithEvents> {
        self.state
            .flow_engine
            .replay_from_step(
                &self.state,
                run_id,
                from_step_id,
                input_overrides,
                dry_run,
                actor_id,
            )
            .await
    }

    async fn debug_flow_run(
        &self,
        run_id: &str,
        step_id: Option<&str>,
        agent_id: Option<&str>,
        force_new: bool,
        note: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<Value> {
        let res = debug_failed_run(
            &self.state,
            run_id,
            actor_id,
            DebugRunRequest {
                step_id: step_id.map(ToString::to_string),
                agent_id: agent_id.map(ToString::to_string),
                force_new,
                note: note.map(ToString::to_string),
            },
        )
        .await?;
        serde_json::to_value(res).map_err(|e| bridge_core::BridgeError::Storage(e.to_string()))
    }

    async fn test_flow_block(
        &self,
        project_slug: &str,
        block_id: Option<&str>,
        markdown: Option<&str>,
        inputs: Value,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<Value> {
        self.state
            .flow_engine
            .test_block(
                &self.state,
                project_slug,
                block_id,
                markdown,
                inputs,
                dry_run,
                actor_id,
            )
            .await
    }

    async fn crystallize_block(
        &self,
        project_slug: &str,
        block_id: &str,
        actor_id: &str,
        opts: CrystallizeBlockHookOptions,
    ) -> BridgeResult<CrystallizeResult> {
        self.state
            .flow_engine
            .crystallize_block(
                &self.state,
                project_slug,
                block_id,
                actor_id,
                CrystallizeBlockOptions {
                    handler: opts.handler,
                    markdown: opts.markdown,
                    dry_run_only: opts.dry_run_only,
                    force: opts.force,
                },
            )
            .await
    }

    async fn run_flow_fixtures(
        &self,
        project_slug: &str,
        flow_id: &str,
        draft_id: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<FlowFixtureSuiteResult> {
        self.state
            .flow_engine
            .run_fixtures_suite(&self.state, project_slug, flow_id, draft_id, actor_id)
            .await
    }
}
