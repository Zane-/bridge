//! Orchestrator dispatch-run, session-route, control, and subagent helpers for [`super::MockStore`].

use bridge_core::{
    BridgeError, BridgeResult, CreateSubagentTask, DispatchControl, DispatchRouteFilter,
    DispatchRun, DispatchRunFilter, HubEvent, MAX_SUBAGENT_DEPTH, RunEvent, RunEventData,
    SessionRoute, SteerMode, SubagentFilter, SubagentStatus, SubagentTask, UpdateSubagentTask,
    now_rfc3339, subagent_channel,
};
use uuid::Uuid;

use super::mock_store::MockStore;

impl MockStore {
    pub fn seed_run(&self, run: DispatchRun) -> BridgeResult<()> {
        self.lock_data()?.runs.insert(run.id.clone(), run);
        Ok(())
    }

    pub fn seed_run_events(&self, run_id: &str, events: Vec<RunEvent>) -> BridgeResult<()> {
        let mut data = self.lock_data()?;
        let count = i64::try_from(events.len()).unwrap_or(i64::MAX);
        if let Some(run) = data.runs.get_mut(run_id) {
            run.event_count = count;
        }
        data.run_events.insert(run_id.to_string(), events);
        Ok(())
    }

    pub fn seed_session_route(&self, route: SessionRoute) -> BridgeResult<()> {
        self.lock_data()?.session_routes.push(route);
        Ok(())
    }

    pub(super) fn op_get_dispatch_control(&self) -> BridgeResult<DispatchControl> {
        Ok(self
            .lock_data()?
            .dispatch_control
            .clone()
            .unwrap_or_else(|| DispatchControl {
                paused: false,
                updated_at: now_rfc3339(),
                updated_by: None,
                cursor_seq: None,
            }))
    }

    pub(super) fn op_set_dispatch_paused(
        &self,
        paused: bool,
        updated_by: &str,
    ) -> BridgeResult<DispatchControl> {
        let mut data = self.lock_data()?;
        let control = DispatchControl {
            paused,
            updated_at: now_rfc3339(),
            updated_by: Some(updated_by.to_string()),
            cursor_seq: data.dispatch_control.as_ref().and_then(|c| c.cursor_seq),
        };
        data.dispatch_control = Some(control.clone());
        let _ = self
            .tx
            .send(HubEvent::DispatchControlUpdated(control.clone()));
        Ok(control)
    }

    pub(super) fn op_list_session_routes(
        &self,
        filter: &DispatchRouteFilter,
    ) -> BridgeResult<Vec<SessionRoute>> {
        let data = self.lock_data()?;
        let mut out: Vec<SessionRoute> = data
            .session_routes
            .iter()
            .filter(|r| {
                filter
                    .project_slug
                    .as_deref()
                    .is_none_or(|p| r.project_slug == p)
                    && filter
                        .agent_id
                        .as_deref()
                        .is_none_or(|a| r.agent_id.eq_ignore_ascii_case(a))
                    && filter.scope_key.as_deref().is_none_or(|s| r.scope_key == s)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    pub(super) fn op_query_dispatch_runs(
        &self,
        filter: &DispatchRunFilter,
    ) -> BridgeResult<Vec<DispatchRun>> {
        let data = self.lock_data()?;
        let limit = filter.limit.unwrap_or(50).clamp(1, 200);
        let mut out: Vec<DispatchRun> = data
            .runs
            .values()
            .filter(|r| {
                filter
                    .project_slug
                    .as_deref()
                    .is_none_or(|p| r.project_slug == p)
                    && filter
                        .agent_id
                        .as_deref()
                        .is_none_or(|a| r.agent_id.eq_ignore_ascii_case(a))
                    && filter.scope_key.as_deref().is_none_or(|s| r.scope_key == s)
                    && filter.state.is_none_or(|st| r.state == st)
                    && (!filter.active_only || !r.state.is_terminal())
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at).then(b.id.cmp(&a.id)));
        out.truncate(limit);
        Ok(out)
    }

    pub(super) fn op_list_run_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let data = self.lock_data()?;
        let all = data.run_events.get(run_id).cloned().unwrap_or_default();
        let matching: Vec<RunEvent> = all.into_iter().filter(|e| e.seq > after_seq).collect();
        let has_more = matching.len() > limit;
        let page = matching.into_iter().take(limit).collect();
        Ok((page, has_more))
    }

    pub(super) fn op_list_run_events_tail(
        &self,
        run_id: &str,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let data = self.lock_data()?;
        let mut all = data.run_events.get(run_id).cloned().unwrap_or_default();
        all.sort_by_key(|e| e.seq);
        let has_earlier = all.len() > limit;
        let start = all.len().saturating_sub(limit);
        let page = all.split_off(start);
        Ok((page, has_earlier))
    }

    pub(super) fn op_request_run_cancel(
        &self,
        run_id: &str,
        requested_by: &str,
    ) -> BridgeResult<DispatchRun> {
        let mut data = self.lock_data()?;
        let run = data
            .runs
            .get_mut(run_id)
            .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;
        if run.state.is_terminal() {
            return Err(BridgeError::Conflict(format!(
                "dispatch run '{run_id}' is already terminal ({})",
                run.state
            )));
        }
        run.cancel_requested_at = Some(now_rfc3339());
        run.cancel_requested_by = Some(requested_by.to_string());
        Ok(run.clone())
    }

    pub(super) fn op_record_run_steer(
        &self,
        run_id: &str,
        author_id: &str,
        text: &str,
        mode: SteerMode,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        let mut data = self.lock_data()?;
        if !data.runs.contains_key(run_id) {
            return Err(BridgeError::NotFound(format!("dispatch run '{run_id}'")));
        }
        let next_seq = data
            .run_events
            .get(run_id)
            .and_then(|ev| ev.last())
            .map_or(1, |ev| ev.seq + 1);
        let event = RunEvent {
            run_id: run_id.to_string(),
            seq: next_seq,
            ts: now_rfc3339(),
            data: RunEventData::Steer {
                author_id: author_id.to_string(),
                text: text.to_string(),
                mode,
            },
        };
        data.run_events
            .entry(run_id.to_string())
            .or_default()
            .push(event.clone());
        let run = data
            .runs
            .get_mut(run_id)
            .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;
        run.event_count = next_seq;
        Ok((run.clone(), vec![event]))
    }

    pub(super) fn op_create_subagent(
        &self,
        input: CreateSubagentTask,
    ) -> BridgeResult<SubagentTask> {
        if input.depth > MAX_SUBAGENT_DEPTH {
            return Err(BridgeError::InvalidInput(format!(
                "subagent depth {} exceeds {MAX_SUBAGENT_DEPTH}",
                input.depth
            )));
        }
        let id = input.id.unwrap_or_else(|| {
            let hex: String = Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(8)
                .collect();
            format!("sub-{hex}")
        });
        let now = now_rfc3339();
        let sub = SubagentTask {
            channel: subagent_channel(&id),
            id: id.clone(),
            project_slug: input.project_slug,
            parent_run_id: input.parent_run_id,
            parent_agent_id: input.parent_agent_id,
            parent_item_id: input.parent_item_id,
            target_agent_id: input.target_agent_id,
            role: input.role,
            prompt: input.prompt,
            worktree_mode: input.worktree_mode,
            model_override: input.model_override,
            effort: input.effort,
            depth: input.depth,
            branch: None,
            child_run_id: None,
            status: SubagentStatus::Queued,
            result_summary: None,
            error: None,
            created_at: now.clone(),
            updated_at: now,
            finished_at: None,
        };
        let mut data = self.lock_data()?;
        if data.subagents.contains_key(&id) {
            return Err(BridgeError::Conflict(format!(
                "subagent '{id}' already exists"
            )));
        }
        data.subagents.insert(id, sub.clone());
        let _ = self.tx.send(HubEvent::SubagentUpdated(sub.clone()));
        Ok(sub)
    }

    pub(super) fn op_list_subagents(
        &self,
        filter: &SubagentFilter,
    ) -> BridgeResult<Vec<SubagentTask>> {
        let data = self.lock_data()?;
        let limit = filter.limit.unwrap_or(50).clamp(1, 200);
        let mut out: Vec<SubagentTask> = data
            .subagents
            .values()
            .filter(|s| {
                filter
                    .project_slug
                    .as_deref()
                    .is_none_or(|p| s.project_slug == p)
                    && filter
                        .parent_run_id
                        .as_deref()
                        .is_none_or(|r| s.parent_run_id.as_deref() == Some(r))
                    && filter
                        .parent_agent_id
                        .as_deref()
                        .is_none_or(|a| s.parent_agent_id.eq_ignore_ascii_case(a))
                    && filter
                        .target_agent_id
                        .as_deref()
                        .is_none_or(|a| s.target_agent_id.eq_ignore_ascii_case(a))
                    && (!filter.active_only || !s.status.is_terminal())
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        out.truncate(limit);
        Ok(out)
    }

    pub(super) fn op_update_subagent(
        &self,
        id: &str,
        patch: UpdateSubagentTask,
    ) -> BridgeResult<SubagentTask> {
        let mut data = self.lock_data()?;
        let sub = data
            .subagents
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("subagent '{id}'")))?;
        if let Some(status) = patch.status {
            sub.status = status;
        }
        if let Some(child_run_id) = patch.child_run_id {
            sub.child_run_id = child_run_id;
        }
        if let Some(branch) = patch.branch {
            sub.branch = branch;
        }
        if let Some(summary) = patch.result_summary {
            sub.result_summary = summary;
        }
        if let Some(error) = patch.error {
            sub.error = error;
        }
        let now = now_rfc3339();
        sub.updated_at.clone_from(&now);
        if sub.status.is_terminal() && sub.finished_at.is_none() {
            sub.finished_at = Some(now);
        }
        let updated = sub.clone();
        let _ = self.tx.send(HubEvent::SubagentUpdated(updated.clone()));
        Ok(updated)
    }

    pub(super) fn op_cancel_subagent(
        &self,
        id: &str,
        cancelled_by: &str,
        reason: Option<&str>,
    ) -> BridgeResult<SubagentTask> {
        let mut data = self.lock_data()?;
        let now = now_rfc3339();
        let (updated, linked_run_id) = {
            let sub = data
                .subagents
                .get_mut(id)
                .ok_or_else(|| BridgeError::NotFound(format!("subagent '{id}'")))?;
            if sub.status.is_terminal() {
                return Ok(sub.clone());
            }
            sub.status = SubagentStatus::Cancelled;
            sub.error = Some(reason.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
                || format!("cancelled by {cancelled_by}"),
                ToString::to_string,
            ));
            sub.updated_at.clone_from(&now);
            sub.finished_at = Some(now.clone());
            (sub.clone(), sub.child_run_id.clone())
        };
        if let Some(ref rid) = linked_run_id
            && let Some(run) = data.runs.get_mut(rid)
            && !run.state.is_terminal()
        {
            run.cancel_requested_at = Some(now);
            run.cancel_requested_by = Some(cancelled_by.to_string());
            let _ = self.tx.send(HubEvent::RunUpdated(run.clone()));
        }
        let _ = self.tx.send(HubEvent::SubagentUpdated(updated.clone()));
        Ok(updated)
    }

    pub(super) fn op_count_active_subagents_for_parent(
        &self,
        parent_run_id: Option<&str>,
        parent_agent_id: &str,
    ) -> BridgeResult<usize> {
        let data = self.lock_data()?;
        let count = data
            .subagents
            .values()
            .filter(|s| {
                if s.status.is_terminal() {
                    return false;
                }
                match parent_run_id.map(str::trim).filter(|r| !r.is_empty()) {
                    Some(rid) => s.parent_run_id.as_deref() == Some(rid),
                    None => s.parent_agent_id.eq_ignore_ascii_case(parent_agent_id),
                }
            })
            .count();
        Ok(count)
    }
}
