//! Unit and integration tests for fail-closed live CI auto-merge checks and
//! [`bridge_mcp::execute_auto_merge_for_pr`].

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, CreateItem, ItemKind, ItemStatus,
    MessageSource, PrMergeMethod, Priority, ReadMessagesFilter, ReviewRecord, ReviewVerdict,
    SYSTEM_AUTHOR_ID, SubmitReview, UpdateItem, UpsertProject, WorkItem,
};
use bridge_mcp::{BridgeHooks, McpCaller, McpState, PullRequestState, execute_auto_merge_for_pr};
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use serde_json::{Value, json};

const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

type MergeCall = (String, u64, String, PrMergeMethod);

struct MergeHooks {
    live_state: Mutex<PullRequestState>,
    state_calls: Mutex<usize>,
    merge_calls: Mutex<Vec<MergeCall>>,
    sync_calls: Mutex<Vec<(String, Option<Vec<u64>>)>>,
}

impl MergeHooks {
    fn new(live: PullRequestState) -> Self {
        Self {
            live_state: Mutex::new(live),
            state_calls: Mutex::new(0),
            merge_calls: Mutex::new(Vec::new()),
            sync_calls: Mutex::new(Vec::new()),
        }
    }

    fn set_live(&self, live: PullRequestState) {
        *self.live_state.lock().unwrap() = live;
    }

    fn state_call_count(&self) -> usize {
        *self.state_calls.lock().unwrap()
    }

    fn merge_calls(&self) -> Vec<MergeCall> {
        self.merge_calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl BridgeHooks for MergeHooks {
    async fn sync_github(
        &self,
        project: &str,
        pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        self.sync_calls
            .lock()
            .unwrap()
            .push((project.to_string(), pr_numbers.clone()));
        Ok(json!({ "synced": true, "project": project, "pr_numbers": pr_numbers }))
    }

    async fn post_github_review(
        &self,
        _item: &WorkItem,
        _review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }

    async fn github_pr_state(
        &self,
        _project: &str,
        _pr_number: u64,
    ) -> BridgeResult<PullRequestState> {
        *self.state_calls.lock().unwrap() += 1;
        Ok(self.live_state.lock().unwrap().clone())
    }

    async fn merge_github_pr(
        &self,
        project: &str,
        pr_number: u64,
        head_sha: &str,
        method: PrMergeMethod,
    ) -> BridgeResult<PullRequestState> {
        self.merge_calls.lock().unwrap().push((
            project.to_string(),
            pr_number,
            head_sha.to_string(),
            method,
        ));
        let mut merged = self.live_state.lock().unwrap().clone();
        merged.open = false;
        merged.merged = true;
        Ok(merged)
    }
}

fn live_pr(checks_status: Option<&str>, checks_count: usize) -> PullRequestState {
    PullRequestState {
        repo: "acme/alpha".to_string(),
        pr_number: 42,
        open: true,
        merged: false,
        is_draft: false,
        head_sha: SHA.to_string(),
        task_refs: vec!["task-12345678".to_string()],
        head_branch: "bridge/neon-mac/feature".to_string(),
        checks_status: checks_status.map(str::to_string),
        checks_count,
    }
}

async fn seed_pr_item(
    store: &Arc<MockStore>,
    item_checks_status: Option<&str>,
    has_conflicts: Option<bool>,
) -> WorkItem {
    store
        .upsert_project(UpsertProject {
            slug: "alpha".to_string(),
            name: "Alpha".to_string(),
            repo: Some("acme/alpha".to_string()),
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    store.set_project_auto_merge("alpha", true);

    let item = store
        .create_item(CreateItem {
            project_slug: "alpha".to_string(),
            external_id: None,
            title: "Feature PR".to_string(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P2,
            author_id: "neon-mac".to_string(),
            author_model: Some("gemini-3-pro".to_string()),
            description: String::new(),
            pr_number: Some(42),
            pr_url: Some("https://github.com/acme/alpha/pull/42".to_string()),
            branch: Some("bridge/neon-mac/feature".to_string()),
            head_sha: Some(SHA.to_string()),
            checks_status: item_checks_status.map(str::to_string),
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();

    if has_conflicts.is_some() {
        store
            .update_item(
                &item.id,
                UpdateItem {
                    has_conflicts,
                    ..UpdateItem::default()
                },
            )
            .await
            .unwrap();
    }

    store.get_item(&item.id).await.unwrap().unwrap()
}

async fn seed_ready_pr(
    store: &Arc<MockStore>,
    item_checks_status: Option<&str>,
    has_conflicts: Option<bool>,
) -> WorkItem {
    let item = seed_pr_item(store, item_checks_status, has_conflicts).await;
    store
        .submit_review(SubmitReview {
            item_id: item.id.clone(),
            reviewer_id: "opus-mac".to_string(),
            reviewer_model: Some("claude-opus-5-5".to_string()),
            head_sha: SHA.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "LGTM".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();
    store.get_item(&item.id).await.unwrap().unwrap()
}

fn system_caller() -> McpCaller {
    McpCaller::new(SYSTEM_AUTHOR_ID, AgentRole::Admin)
}

async fn run_system_auto_merge(state: &McpState) -> BridgeResult<Value> {
    execute_auto_merge_for_pr(
        state,
        &system_caller(),
        "alpha",
        42,
        SHA,
        PrMergeMethod::Merge,
        MessageSource::System,
    )
    .await
}

#[tokio::test]
async fn live_pending_and_failing_checks_are_rejected_even_when_cached_item_is_none_or_passing() {
    for cached in [None, Some("passing")] {
        for (live_status, expected_snippet) in [
            ("pending", "live GitHub checks are still running"),
            ("running", "live GitHub checks are still running"),
            ("failed", "live GitHub checks are not green"),
            ("failing", "live GitHub checks are not green"),
            ("timed_out", "live GitHub checks are not green"),
        ] {
            let store = Arc::new(MockStore::new());
            seed_ready_pr(&store, cached, None).await;
            let hooks = Arc::new(MergeHooks::new(live_pr(Some(live_status), 2)));
            let state = McpState::with_hooks(store.clone(), hooks.clone());

            let err = execute_auto_merge_for_pr(
                &state,
                &make_caller("neon-mac", AgentRole::Agent),
                "alpha",
                42,
                SHA,
                PrMergeMethod::Merge,
                MessageSource::Mcp,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, BridgeError::Conflict(_)),
                "cached={cached:?} live={live_status} should conflict, got {err:?}"
            );
            assert!(
                err.to_string().contains(expected_snippet),
                "cached={cached:?} live={live_status} unexpected error: {err}"
            );
            assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
        }
    }
}

#[tokio::test]
async fn live_none_checks_fail_closed_when_project_or_pr_uses_ci() {
    let cases = [
        (
            "project has observed CI checks",
            None,
            true,
            live_pr(None, 0),
            "live GitHub checks have not reported green yet (status: none)",
        ),
        (
            "live PR reports checks_count > 0",
            None,
            false,
            live_pr(None, 3),
            "live GitHub checks have not reported green yet (status: none)",
        ),
        (
            "item previously had checks_status",
            Some("passing"),
            false,
            live_pr(None, 0),
            "live GitHub checks have not reported green yet (status: none)",
        ),
        (
            "unrecognized non-empty live checks status",
            None,
            false,
            live_pr(Some("action_required"), 0),
            "(status: action_required)",
        ),
    ];

    for (label, item_checks, project_uses_ci, live, expected_snippet) in cases {
        let store = Arc::new(MockStore::new());
        seed_ready_pr(&store, item_checks, None).await;
        store.set_project_has_observed_ci_checks("alpha", project_uses_ci);
        let hooks = Arc::new(MergeHooks::new(live));
        let state = McpState::with_hooks(store, hooks.clone());

        let err = execute_auto_merge_for_pr(
            &state,
            &make_caller("neon-mac", AgentRole::Agent),
            "alpha",
            42,
            SHA,
            PrMergeMethod::Merge,
            MessageSource::Mcp,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, BridgeError::Conflict(_)),
            "{label}: expected conflict, got {err:?}"
        );
        assert!(
            err.to_string().contains(expected_snippet),
            "{label}: unexpected error: {err}"
        );
        assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
    }
}

#[tokio::test]
async fn live_none_checks_succeed_on_ci_less_repo_and_passing_checks_succeed_with_ci() {
    // CI-less repo: checks_status=None, checks_count=0, item checks_status=None,
    // project_has_observed_ci_checks=false.
    {
        let store = Arc::new(MockStore::new());
        seed_ready_pr(&store, None, None).await;
        let hooks = Arc::new(MergeHooks::new(live_pr(None, 0)));
        let state = McpState::with_hooks(store, hooks.clone());

        let out = execute_auto_merge_for_pr(
            &state,
            &make_caller("neon-mac", AgentRole::Agent),
            "alpha",
            42,
            SHA,
            PrMergeMethod::Squash,
            MessageSource::Mcp,
        )
        .await
        .unwrap();
        assert_eq!(out["merged"], true);
        assert_eq!(out["auto_merge"], true);
        assert_eq!(
            hooks.merge_calls(),
            vec![(
                "alpha".to_string(),
                42,
                SHA.to_string(),
                PrMergeMethod::Squash
            )]
        );
    }

    // Repo with CI: live checks_status=Some("passing") and project_has_observed_ci_checks=true.
    {
        let store = Arc::new(MockStore::new());
        seed_ready_pr(&store, Some("passing"), None).await;
        store.set_project_has_observed_ci_checks("alpha", true);
        let hooks = Arc::new(MergeHooks::new(live_pr(Some("passing"), 4)));
        let state = McpState::with_hooks(store, hooks.clone());

        let out = execute_auto_merge_for_pr(
            &state,
            &make_caller("neon-mac", AgentRole::Agent),
            "alpha",
            42,
            SHA,
            PrMergeMethod::Merge,
            MessageSource::Mcp,
        )
        .await
        .unwrap();
        assert_eq!(out["merged"], true);
        assert_eq!(hooks.merge_calls().len(), 1);
    }
}

#[tokio::test]
async fn item_with_merge_conflicts_is_rejected_before_calling_github() {
    let store = Arc::new(MockStore::new());
    seed_ready_pr(&store, Some("passing"), Some(true)).await;
    let hooks = Arc::new(MergeHooks::new(live_pr(Some("passing"), 2)));
    let state = McpState::with_hooks(store, hooks.clone());

    let err = execute_auto_merge_for_pr(
        &state,
        &make_caller("neon-mac", AgentRole::Agent),
        "alpha",
        42,
        SHA,
        PrMergeMethod::Merge,
        MessageSource::Mcp,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, BridgeError::Conflict(_)));
    assert!(
        err.to_string().contains("has merge conflicts"),
        "unexpected error: {err}"
    );
    assert_eq!(
        hooks.state_call_count(),
        0,
        "conflicting item should be rejected before querying GitHub"
    );
    assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
}

#[tokio::test]
async fn execute_auto_merge_for_pr_validates_caller_and_inputs() {
    let store = Arc::new(MockStore::new());
    seed_ready_pr(&store, Some("passing"), Some(false)).await;
    let hooks = Arc::new(MergeHooks::new(live_pr(Some("green"), 3)));
    let state = McpState::with_hooks(store, hooks.clone());
    let caller = system_caller();

    assert!(matches!(
        execute_auto_merge_for_pr(
            &state,
            &make_caller("reader", AgentRole::ReadOnly),
            "alpha",
            42,
            SHA,
            PrMergeMethod::Merge,
            MessageSource::System,
        )
        .await,
        Err(BridgeError::Forbidden)
    ));
    assert!(matches!(
        execute_auto_merge_for_pr(
            &state,
            &caller,
            "alpha",
            0,
            SHA,
            PrMergeMethod::Merge,
            MessageSource::System,
        )
        .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        execute_auto_merge_for_pr(
            &state,
            &caller,
            "alpha",
            42,
            "not-a-40-char-sha",
            PrMergeMethod::Merge,
            MessageSource::System,
        )
        .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        execute_auto_merge_for_pr(
            &state,
            &caller,
            "   ",
            42,
            SHA,
            PrMergeMethod::Merge,
            MessageSource::System,
        )
        .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
}

#[tokio::test]
async fn execute_auto_merge_for_pr_with_system_caller_enforces_paused_goal_delegated_and_ci() {
    let store = Arc::new(MockStore::new());
    seed_ready_pr(&store, Some("passing"), Some(false)).await;
    store.set_project_has_observed_ci_checks("alpha", true);
    let hooks = Arc::new(MergeHooks::new(live_pr(Some("green"), 3)));
    let state = McpState::with_hooks(store.clone(), hooks.clone());

    // Gate 1: dispatch paused.
    store.set_dispatch_paused(true, "admin").await.unwrap();
    let err = run_system_auto_merge(&state).await.unwrap_err();
    assert!(err.to_string().contains("paused"), "got: {err}");
    store.set_dispatch_paused(false, "admin").await.unwrap();

    // Gate 2: acting for others.
    store.set_acting_for_others(true);
    let err = run_system_auto_merge(&state).await.unwrap_err();
    assert!(err.to_string().contains("acting for someone"), "got: {err}");
    store.set_acting_for_others(false);

    // Gate 3: goal holding PR.
    store.set_goal_holding_pr("alpha", 42, Some("goal-9"));
    let err = run_system_auto_merge(&state).await.unwrap_err();
    assert!(err.to_string().contains("goal 'goal-9'"), "got: {err}");
    store.set_goal_holding_pr("alpha", 42, None);

    // Gate 4: delegated PR.
    store.set_delegated_pr("alpha", 42, true);
    let err = run_system_auto_merge(&state).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("work done for someone other than the hub owner"),
        "got: {err}"
    );
    store.set_delegated_pr("alpha", 42, false);

    // Gate 5: live CI pending blocks even when cached item is passing.
    hooks.set_live(live_pr(Some("pending"), 3));
    let err = run_system_auto_merge(&state).await.unwrap_err();
    assert!(err.to_string().contains("still running"), "got: {err}");
    assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
}

#[tokio::test]
async fn execute_auto_merge_for_pr_with_system_caller_enforces_cross_model_and_succeeds() {
    // Gate 6: same-family approval alone is rejected.
    let hooks = Arc::new(MergeHooks::new(live_pr(Some("green"), 3)));
    {
        let store = Arc::new(MockStore::new());
        let item = seed_pr_item(&store, Some("passing"), Some(false)).await;
        store
            .submit_review(SubmitReview {
                item_id: item.id,
                reviewer_id: "gem-2".to_string(),
                reviewer_model: Some("gemini-2.5-flash".to_string()),
                head_sha: SHA.to_string(),
                verdict: ReviewVerdict::Approved,
                summary: "same family".to_string(),
                findings: Vec::new(),
                github_comment_url: None,
                from_github_sync: false,
            })
            .await
            .unwrap();
        let state = McpState::with_hooks(store, hooks.clone());
        let err = run_system_auto_merge(&state).await.unwrap_err();
        assert!(
            err.to_string().contains("no cross-model approval"),
            "got: {err}"
        );
        assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());
    }

    // All gates pass: merges pinned to head_sha and posts [PR Auto-Merged] audit as SYSTEM_AUTHOR_ID.
    let store = Arc::new(MockStore::new());
    let item = seed_ready_pr(&store, Some("passing"), Some(false)).await;
    store.set_project_has_observed_ci_checks("alpha", true);
    let state = McpState::with_hooks(store.clone(), hooks.clone());

    let out = execute_auto_merge_for_pr(
        &state,
        &system_caller(),
        "alpha",
        42,
        &SHA.to_uppercase(),
        PrMergeMethod::Rebase,
        MessageSource::System,
    )
    .await
    .unwrap();
    assert_eq!(out["merged"], true);
    assert_eq!(out["auto_merge"], true);
    assert_eq!(out["merge_method"], "rebase");
    assert_eq!(out["review"]["reviewer_id"], "opus-mac");
    assert_eq!(
        hooks.merge_calls(),
        vec![(
            "alpha".to_string(),
            42,
            SHA.to_string(),
            PrMergeMethod::Rebase
        )]
    );
    assert!(
        store
            .recorded_pr_task_refs()
            .iter()
            .any(|(proj, pr, refs)| proj == "alpha"
                && *pr == 42
                && refs == &vec!["task-12345678".to_string()])
    );

    let audit_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some("merges".to_string()),
            ..ReadMessagesFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(audit_msgs.len(), 1);
    assert_eq!(audit_msgs[0].author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(audit_msgs[0].source, MessageSource::System);
    assert!(
        audit_msgs[0]
            .body
            .contains("[PR Auto-Merged] acme/alpha#42")
    );
    assert!(audit_msgs[0].body.contains("opus-mac"));
    assert_eq!(item.pr_number, Some(42));
}

#[tokio::test]
async fn mcp_bridge_pr_merge_enforces_live_ci_gate_end_to_end() {
    let store = Arc::new(MockStore::new());
    seed_ready_pr(&store, None, None).await;
    store.set_project_has_observed_ci_checks("alpha", true);
    let hooks = Arc::new(MergeHooks::new(live_pr(None, 0)));
    let state = Arc::new(McpState::with_hooks(store, hooks.clone()));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon-mac", AgentRole::Agent)))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Fail-closed when live checks are None on a CI repo.
    let (is_err, payload) = call_tool(
        &client,
        &base,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 42, "head_sha": SHA }),
    )
    .await
    .unwrap();
    assert!(is_err, "expected live CI fail-closed rejection: {payload}");
    assert!(
        payload.to_string().contains("not reported green yet"),
        "unexpected payload: {payload}"
    );
    assert_eq!(hooks.merge_calls(), Vec::<MergeCall>::new());

    // Succeeds once live checks turn green.
    hooks.set_live(live_pr(Some("green"), 2));
    let (is_err, payload) = call_tool(
        &client,
        &base,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 42, "head_sha": SHA }),
    )
    .await
    .unwrap();
    assert!(!is_err, "expected auto-merge success: {payload}");
    assert_eq!(payload["merged"], true);
    assert_eq!(hooks.merge_calls().len(), 1);
}
