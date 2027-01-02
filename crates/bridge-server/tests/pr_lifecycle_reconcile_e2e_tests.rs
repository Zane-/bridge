//! End-to-end tests for native PR lifecycle reconciliation:
//! - On-view debounced background single-PR reconciliation on `GET /api/items/{id}`.
//! - `review_summaries` never showing `"Ready to merge"` or `"Gate passed"` for merged PRs
//!   kept open for unchecked acceptance criteria.
//! - Immediate auto-cancellation of stale `merge_pr` approval cards on terminal `pr_state`.
//! - Native AC-completion auto-close via `PATCH /api/items/{id}`.
//! - Stall watchdog silence on `pr_state == Merged` without relying on legacy marker messages.

#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use bridge_connectors::CommandOutput;
use bridge_core::{
    AcceptanceCriterion, AgentRole, ApprovalKind, ApprovalState, CreateApproval, CreateItem,
    ItemKind, ItemStatus, MessageSource, PrState, Priority, RegisterAgent, ReviewVerdict,
    SubmitReview, UpsertProject,
};
use bridge_server::state::PrViewReconciler;
use bridge_server::{AuthConfig, stall_watchdog};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const HEAD_SHA: &str = "1354659e00000000000000000000000000000000";

fn merged_pr_view(pr_number: u64) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout: json!({
            "number": pr_number,
            "title": "PR actions on the PR page",
            "url": format!("https://github.com/acme/demo/pull/{pr_number}"),
            "headRefName": "bridge/opus-mac/pr-actions",
            "headRefOid": HEAD_SHA,
            "isDraft": false,
            "isCrossRepository": false,
            "body": "Shipped PR actions.",
            "state": "MERGED",
            "mergedAt": "2026-12-31T05:49:31Z",
            "statusCheckRollup": [{"conclusion": "SUCCESS", "state": "COMPLETED"}],
            "comments": [],
            "reviews": []
        })
        .to_string(),
        stderr: String::new(),
    }
}

#[tokio::test]
async fn viewing_stale_merged_pr_reconciles_natively_and_finishing_acs_autoclose() {
    let srv = TestServer::spawn_with(
        AuthConfig::fail_closed(),
        vec![merged_pr_view(267)],
        |state| {
            state.with_pr_view_reconciler(Arc::new(PrViewReconciler::with_cooldown(
                Duration::from_secs(60),
            )))
        },
    )
    .await
    .unwrap();

    srv.store
        .upsert_project(UpsertProject {
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            repo: Some("acme/demo".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    for (id, model) in [
        ("opus-mac", "claude-opus-4-6"),
        ("neon-mac", "gemini-3-pro"),
    ] {
        srv.store
            .register_agent(RegisterAgent {
                agent_id: id.to_string(),
                display_name: id.to_string(),
                model: model.to_string(),
                environment: "mac".to_string(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await
            .unwrap();
    }

    let (_, admin_token) = srv.mint_token("owner", AgentRole::Admin).await.unwrap();

    let task = srv
        .store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "PR actions on the PR page".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Approved),
            priority: Priority::P1,
            description: "Shipped PR actions.".to_string(),
            author_id: "opus-mac".to_string(),
            author_model: Some("claude-opus-4-6".to_string()),
            pr_number: Some(267),
            pr_url: Some("https://github.com/acme/demo/pull/267".to_string()),
            branch: Some("bridge/opus-mac/pr-actions".to_string()),
            head_sha: Some(HEAD_SHA.to_string()),
            checks_status: Some("green".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: vec![
                AcceptanceCriterion {
                    id: "ac-1".to_string(),
                    text: "Merge actions work".to_string(),
                    done: true,
                    proof: None,
                },
                AcceptanceCriterion {
                    id: "ac-2".to_string(),
                    text: "Manual QA on iPhone".to_string(),
                    done: false,
                    proof: None,
                },
            ],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();

    srv.store
        .submit_review(SubmitReview {
            item_id: task.id.clone(),
            reviewer_id: "neon-mac".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: HEAD_SHA.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Looks good".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();

    let approval = srv
        .store
        .create_approval(CreateApproval {
            project_slug: "demo".to_string(),
            channel: "general".to_string(),
            requester_id: "opus-mac".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Approval,
            action_kind: "merge_pr".to_string(),
            title: "Merge PR #267".to_string(),
            target: format!("acme/demo PR #267 @ {}", &HEAD_SHA[..12]),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Ready to merge".to_string(),
            options: Vec::new(),
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await
        .unwrap();

    // Opening the item via GET /api/items/{id} triggers non-blocking single-PR reconciliation.
    let res = srv
        .client
        .get(srv.url(&format!("/api/items/{}", task.id)))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Wait briefly for the spawned background sync to persist pr_state = Merged.
    let mut reconciled = None;
    for _ in 0..40 {
        let current = srv.store.get_item(&task.id).await.unwrap().unwrap();
        if current.pr_state == Some(PrState::Merged) {
            reconciled = Some(current);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let reconciled = reconciled.expect("background on-view PR sync should mark pr_state=merged");
    assert_eq!(reconciled.status, ItemStatus::Ready);
    assert_eq!(reconciled.pr_state, Some(PrState::Merged));

    // Stale merge approval card was auto-cancelled natively with zero autopilots enabled.
    let approval_after = srv.store.get_approval(&approval.id).await.unwrap().unwrap();
    assert_eq!(approval_after.state, ApprovalState::Cancelled);

    // Bootstrap review summary reports "PR merged · 1 AC remaining" and merge_gate_passed = false.
    let boot: Value = srv
        .client
        .get(srv.url("/api/bootstrap?project=demo"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let summary = &boot["review_summaries"][&task.id];
    assert_eq!(summary["review_status"], "PR merged · 1 AC remaining");
    assert_eq!(summary["merge_gate_passed"], false);
    assert!(summary["next_actor"].is_null());

    // A second GET /api/items/{id} does not trigger another gh call (terminal pr_state + cooldown).
    let calls_before_second_get = srv.gh_runner.calls().len();
    let res2 = srv
        .client
        .get(srv.url(&format!("/api/items/{}", task.id)))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(res2.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(srv.gh_runner.calls().len(), calls_before_second_get);

    // Checking off the final acceptance criterion via PATCH /api/items/{id} auto-closes the task.
    let patch_res = srv
        .client
        .patch(srv.url(&format!("/api/items/{}", task.id)))
        .bearer_auth(&admin_token)
        .json(&json!({
            "acceptance_criteria": [
                { "id": "ac-1", "text": "Merge actions work", "done": true },
                { "id": "ac-2", "text": "Manual QA on iPhone", "done": true }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), StatusCode::OK);
    let patched: Value = patch_res.json().await.unwrap();
    assert_eq!(patched["status"], "merged");
    assert_eq!(patched["pr_state"], "merged");
}

#[tokio::test]
async fn stall_watchdog_skips_pr_stalls_when_pr_state_is_terminal_without_legacy_note() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new())
        .await
        .unwrap();
    srv.store
        .upsert_project(UpsertProject {
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            repo: Some("acme/demo".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    for (id, model) in [
        ("opus-mac", "claude-opus-4-6"),
        ("neon-mac", "gemini-3-pro"),
    ] {
        srv.store
            .register_agent(RegisterAgent {
                agent_id: id.to_string(),
                display_name: id.to_string(),
                model: model.to_string(),
                environment: "mac".to_string(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await
            .unwrap();
    }

    let task = srv
        .store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Already merged PR".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: Some("claude-opus-4-6".to_string()),
            pr_number: Some(290),
            pr_url: None,
            branch: Some("bridge/opus-mac/speech".to_string()),
            head_sha: Some(HEAD_SHA.to_string()),
            checks_status: Some("green".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: vec![AcceptanceCriterion {
                id: "ac-1".to_string(),
                text: "Manual check".to_string(),
                done: false,
                proof: None,
            }],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();

    srv.store
        .submit_review(SubmitReview {
            item_id: task.id.clone(),
            reviewer_id: "neon-mac".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: HEAD_SHA.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Approved".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();

    // Mark pr_state = Merged WITHOUT posting any legacy `ac-open-on-merge` system message.
    srv.store
        .update_item(
            &task.id,
            bridge_core::UpdateItem {
                pr_state: Some(PrState::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let far_future = bridge_core::now_utc() + jiff::SignedDuration::from_hours(4);
    let stalled =
        stall_watchdog::detect_stalled_items(srv.store.as_ref(), Some("demo"), far_future)
            .await
            .unwrap();
    assert!(
        stalled.iter().all(|s| s.item_id != task.id),
        "terminal pr_state must suppress all PR stall alerts: {stalled:?}"
    );
}
