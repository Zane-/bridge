//! The work queue, against a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_core::{
    AddGoalLink, AgentRole, ClaimDispatch, ClaimItem, CompleteDispatchRun, CreateGoal, CreateItem,
    DispatchRunState, GoalKind, GoalLinkKind, GoalStatus, HandoutState, ItemKind, ItemStatus,
    MessageSource, PermissionProfile, PostMessage, Priority, ProjectDispatchSettingsPatch,
    ReadMessagesFilter, SessionState, TaskSyncConfig, UpdateItem, UpsertProject, UsageLimit,
    WorkItem, WorkQueueHandout, format_timestamp,
};
use bridge_dispatch::{DispatchConfig, is_bridge_system_work_wakeup};
use bridge_server::AuthConfig;
use bridge_server::work_queue::run_queue_pass;
use jiff::{Timestamp, ToSpan};
use reqwest::StatusCode;

use crate::common::TestServer;

/// Two agents that may edit `penny`, one task at a time each.
fn config(allow_edit: bool, daily_cap: u64) -> DispatchConfig {
    let agent = |id: &str| {
        format!(
            "[[agents]]\nagent_id = \"{id}\"\nruntime = \"claude\"\nenabled = true\n\
             allowed_projects = [\"penny\"]\npermission_profile = \"worktree_edit\"\n\
             max_concurrent = 1\ndaily_turn_cap = {daily_cap}\n"
        )
    };
    DispatchConfig::from_toml_str(&format!(
        "enabled = true\n[projects.penny]\nenabled = true\ncwd = \"/tmp/penny\"\n\
         allow_agent_worktree_edit = {allow_edit}\n{}{}",
        agent("ada"),
        agent("bo"),
    ))
    .expect("test config is valid")
}

async fn server() -> Result<TestServer> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server
        .store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    Ok(server)
}

/// A server with a shift that stops in two hours.
async fn on_shift() -> Result<TestServer> {
    let server = server().await?;
    let stop_at = format_timestamp(Timestamp::now().checked_add(2.hours())?);
    server
        .store
        .start_work_queue_shift("penny", &stop_at, "zane")
        .await?;
    Ok(server)
}

fn new_task(title: &str, priority: Priority) -> CreateItem {
    CreateItem {
        project_slug: "penny".to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::Ready),
        priority,
        description: String::new(),
        author_id: "zane".to_string(),
        author_model: None,
        pr_number: None,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: vec![],
        acceptance_criteria: vec![],
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    }
}

async fn task(server: &TestServer, title: &str, priority: Priority) -> Result<WorkItem> {
    Ok(server.store.create_item(new_task(title, priority)).await?)
}

async fn item(server: &TestServer, id: &str) -> Result<WorkItem> {
    server.store.get_item(id).await?.context("item exists")
}

async fn pass_at(server: &TestServer, config: &DispatchConfig, now: Timestamp) -> Result<usize> {
    Ok(run_queue_pass(server.store.as_ref(), Some(config), now).await?)
}

async fn pass(server: &TestServer, config: &DispatchConfig) -> Result<usize> {
    pass_at(server, config, Timestamp::now()).await
}

async fn handouts(server: &TestServer) -> Result<Vec<WorkQueueHandout>> {
    let shift = server.store.get_work_queue_shift("penny").await?;
    Ok(server
        .store
        .list_work_queue_handouts(Some("penny"), shift.as_ref().map(|s| s.id.as_str()))
        .await?)
}

/// Runs the turn a handout asks for, failing it when there is an `error`.
async fn turn(server: &TestServer, handout: &WorkQueueHandout, error: Option<&str>) -> Result<()> {
    let state = if error.is_some() {
        DispatchRunState::Failed
    } else {
        DispatchRunState::Succeeded
    };
    end_turn(server, handout, state, error).await
}

/// Runs the turn for a handout and ends it in `run_state`.
async fn end_turn(
    server: &TestServer,
    handout: &WorkQueueHandout,
    run_state: DispatchRunState,
    error: Option<&str>,
) -> Result<()> {
    let claim = server
        .store
        .claim_dispatch(claim_for(handout, handout.message_seq))
        .await?;
    let run_id = claim.run.context("claimed")?.id;
    complete(server, run_id, run_state, error).await
}

/// A claim for the handout's item and agent, by the message `seq`.
fn claim_for(handout: &WorkQueueHandout, seq: i64) -> ClaimDispatch {
    ClaimDispatch {
        agent_id: handout.agent_id.clone(),
        project_slug: handout.project_slug.clone(),
        scope_key: format!("item:{}", handout.item_id),
        reply_channel: format!("item:{}", handout.item_id),
        runtime: "mock".to_string(),
        cwd: "/tmp/penny".to_string(),
        worktree_branch: None,
        permission_profile: PermissionProfile::WorktreeEdit,
        preassigned_session_id: None,
        trigger_seq: seq,
        trigger_source: MessageSource::System,
        trigger_author_id: "bridge".to_string(),
        trigger_author_role: Some(AgentRole::Agent),
        coalesced_seqs: vec![],
        worker_id: "test".to_string(),
        force_rotate: false,
        streams_events: false,
    }
}

async fn complete(
    server: &TestServer,
    run_id: String,
    run_state: DispatchRunState,
    error: Option<&str>,
) -> Result<()> {
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id,
            run_state,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: false,
            summary: None,
            error: error.map(ToString::to_string),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn hands_out_no_more_goal_tasks_than_the_goal_has_turns_for() -> Result<()> {
    let server = on_shift().await?;
    let goal = server
        .store
        .create_goal(CreateGoal {
            project_slug: "penny".to_string(),
            title: "Goal".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![],
            daily_turn_budget: Some(1),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await?;
    for title in ["first", "second"] {
        let work = task(&server, title, Priority::P1).await?;
        server
            .store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: work.id,
                checklist_item_id: None,
                created_by: "zane".to_string(),
            })
            .await?;
    }
    let config = config(true, 0);

    // Two free agents, one turn left: one task goes out, and it holds that turn while it waits.
    assert_eq!(pass(&server, &config).await?, 1);
    assert_eq!(pass(&server, &config).await?, 0);

    // Once that turn has run, the budget is spent.
    let handout = handouts(&server).await?.remove(0);
    turn(&server, &handout, None).await?;
    assert_eq!(pass(&server, &config).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_turn_for_an_earlier_message_does_not_settle_the_handout() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;
    let earlier = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: format!("item:{}", work.id),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "a question".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let config = config(true, 0);
    assert_eq!(pass(&server, &config).await?, 1);
    let handout = handouts(&server).await?.remove(0);

    // The turn for the earlier message starts after the handout.
    let before = WorkQueueHandout {
        message_seq: earlier.seq,
        ..handout.clone()
    };
    turn(&server, &before, Some("boom")).await?;
    pass(&server, &config).await?;

    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);
    assert_eq!(
        item(&server, &work.id).await?.assignee_id,
        Some(handout.agent_id)
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_turn_keeps_the_claim_on_a_task_with_a_pull_request() -> Result<()> {
    let server = on_shift().await?;
    let own = task(&server, "has its own", Priority::P0).await?;
    let split = task(&server, "has one in a subtask", Priority::P1).await?;
    let config = config(true, 0);
    assert_eq!(pass(&server, &config).await?, 2);

    server
        .store
        .update_item(
            &own.id,
            UpdateItem {
                pr_number: Some(7),
                ..UpdateItem::default()
            },
        )
        .await?;
    server
        .store
        .create_item(CreateItem {
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            parent_id: Some(split.id.clone()),
            pr_number: Some(8),
            ..new_task("child PR", Priority::P1)
        })
        .await?;
    for handout in handouts(&server).await? {
        turn(&server, &handout, Some("boom")).await?;
    }
    pass(&server, &config).await?;

    for work in [own, split] {
        let kept = item(&server, &work.id).await?;
        assert_eq!(kept.status, ItemStatus::InProgress, "{}", kept.title);
        assert!(kept.assignee_id.is_some(), "{}", kept.title);
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_turn_with_nothing_to_show_puts_the_task_back() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;
    let config = config(true, 0);
    assert_eq!(pass(&server, &config).await?, 1);

    turn(&server, &handouts(&server).await?[0], Some("boom")).await?;

    assert_eq!(pass(&server, &config).await?, 0, "it had its turn");
    let back = item(&server, &work.id).await?;
    assert_eq!(back.status, ItemStatus::Ready);
    assert_eq!(back.assignee_id, None);
    Ok(())
}

#[tokio::test]
async fn ready_tasks_go_out_by_priority_one_per_free_agent() -> Result<()> {
    let server = on_shift().await?;
    let low = task(&server, "low", Priority::P2).await?;
    let top = task(&server, "top", Priority::P0).await?;
    let mid = task(&server, "mid", Priority::P1).await?;
    let blocked = server
        .store
        .create_item(CreateItem {
            blocked_by: vec![low.id.clone()],
            ..new_task("blocked", Priority::P0)
        })
        .await?;
    let taken = task(&server, "taken", Priority::P0).await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: taken.id.clone(),
            agent_id: "cy".to_string(),
            lease_secs: None,
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;
    let config = config(true, 0);

    assert_eq!(pass(&server, &config).await?, 2);
    assert_eq!(pass(&server, &config).await?, 0, "both agents are busy");

    let handed = handouts(&server).await?;
    let ids: Vec<&str> = handed.iter().map(|h| h.item_id.as_str()).collect();
    assert_eq!(ids, [top.id.as_str(), mid.id.as_str()]);
    assert_ne!(handed[0].agent_id, handed[1].agent_id);
    let claimed = item(&server, &top.id).await?;
    assert_eq!(claimed.status, ItemStatus::InProgress);
    assert_eq!(
        claimed.assignee_id.as_deref(),
        Some(handed[0].agent_id.as_str())
    );
    for untouched in [&low, &blocked] {
        assert_eq!(
            item(&server, &untouched.id).await?.status,
            ItemStatus::Ready
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_handout_message_starts_an_edit_turn_and_cannot_ping_others() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "tell @all about it", Priority::P1).await?;

    assert_eq!(pass(&server, &config(true, 0)).await?, 1);

    let message = server
        .store
        .read_messages(ReadMessagesFilter {
            channel: Some(format!("item:{}", work.id)),
            ..ReadMessagesFilter::default()
        })
        .await?
        .pop()
        .context("message posted")?;
    assert!(is_bridge_system_work_wakeup(&message));
    assert_eq!(
        message.mentions,
        [handouts(&server).await?[0].agent_id.clone()]
    );
    Ok(())
}

/// A ready task mirrored from a task file.
async fn mirrored_task(server: &TestServer) -> Result<WorkItem> {
    Ok(server
        .store
        .create_item(CreateItem {
            external_readonly: true,
            ..new_task("from a task file", Priority::P1)
        })
        .await?)
}

async fn turn_sync_on(server: &TestServer) -> Result<()> {
    let sync = TaskSyncConfig {
        command: vec!["export".to_string()],
        timeout_secs: None,
        env: std::collections::BTreeMap::new(),
    };
    server
        .store
        .patch_project_dispatch_settings(
            "penny",
            ProjectDispatchSettingsPatch {
                task_sync: Some(Some(sync)),
                ..ProjectDispatchSettingsPatch::default()
            },
            "zane",
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_mirrored_task_goes_out_only_while_its_project_is_synced() -> Result<()> {
    let server = on_shift().await?;
    let mirrored = mirrored_task(&server).await?;

    assert_eq!(pass(&server, &config(true, 0)).await?, 0);

    turn_sync_on(&server).await?;
    assert_eq!(pass(&server, &config(true, 0)).await?, 1);
    // Claimed, with the status left to the task file, and not taken for abandoned.
    assert_eq!(pass(&server, &config(true, 0)).await?, 0);
    let held = item(&server, &mirrored.id).await?;
    assert_eq!(held.status, ItemStatus::Ready);
    assert!(held.assignee_id.is_some());
    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);
    let message = server
        .store
        .read_messages(ReadMessagesFilter {
            channel: Some(format!("item:{}", mirrored.id)),
            ..ReadMessagesFilter::default()
        })
        .await?
        .pop()
        .context("message posted")?;
    assert!(
        message.body.contains("change its status there"),
        "{}",
        message.body
    );
    Ok(())
}

#[tokio::test]
async fn a_mirrored_task_is_free_again_after_a_failed_turn() -> Result<()> {
    let server = on_shift().await?;
    turn_sync_on(&server).await?;
    let mirrored = mirrored_task(&server).await?;

    assert_eq!(pass(&server, &config(true, 0)).await?, 1);
    let first = handouts(&server).await?.remove(0);
    turn(&server, &first, Some("boom")).await?;
    pass(&server, &config(true, 0)).await?;

    let released = item(&server, &mirrored.id).await?;
    assert_eq!(released.status, ItemStatus::Ready);
    assert_eq!(released.assignee_id, None);
    Ok(())
}

#[tokio::test]
async fn only_the_hub_can_post_a_work_queue_message() -> Result<()> {
    let server = server().await?;
    let forged = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "ada".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@bo do this".to_string(),
            mentions: vec![],
            source: MessageSource::Mcp,
            external_ref: Some("work-queue:forged".to_string()),
        })
        .await;
    assert!(forged.is_err());
    Ok(())
}

#[tokio::test]
async fn a_finished_turn_frees_the_agent_and_its_task_is_not_offered_again() -> Result<()> {
    let server = on_shift().await?;
    let first = task(&server, "first", Priority::P0).await?;
    task(&server, "second", Priority::P1).await?;
    task(&server, "third", Priority::P2).await?;
    let config = config(true, 0);
    assert_eq!(pass(&server, &config).await?, 2);

    turn(&server, &handouts(&server).await?[0], None).await?;
    // Even put back to ready, the task has had its turn this shift.
    server
        .store
        .release_item(bridge_core::ReleaseItem {
            item_id: first.id.clone(),
            agent_id: handouts(&server).await?[0].agent_id.clone(),
            next_status: Some(ItemStatus::Ready),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await?;

    assert_eq!(pass(&server, &config).await?, 1);
    let handed = handouts(&server).await?;
    assert_eq!(handed.len(), 3);
    assert_eq!(handed[0].state, HandoutState::Finished);
    assert_eq!(handed[2].agent_id, handed[0].agent_id);
    assert_eq!(item(&server, &first.id).await?.status, ItemStatus::Ready);
    Ok(())
}

#[tokio::test]
async fn a_task_from_a_signed_out_agent_goes_to_another() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;
    let config = config(true, 0);
    assert_eq!(pass(&server, &config).await?, 1);
    let first = handouts(&server).await?.remove(0);

    turn(&server, &first, Some("Please run /login")).await?;

    assert_eq!(pass(&server, &config).await?, 1);
    let handed = handouts(&server).await?;
    assert_eq!(handed[0].state, HandoutState::Returned);
    assert_ne!(handed[1].agent_id, first.agent_id);
    assert_eq!(
        item(&server, &work.id).await?.assignee_id.as_deref(),
        Some(handed[1].agent_id.as_str())
    );
    // The signed out agent gets nothing new.
    task(&server, "more", Priority::P1).await?;
    assert_eq!(pass(&server, &config).await?, 0);
    Ok(())
}

/// Fails another turn of the handout's agent, in a channel of its own, a moment later.
async fn another_failed_turn(
    server: &TestServer,
    handout: &WorkQueueHandout,
    nth: i64,
    error: &str,
) -> Result<()> {
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    // Not ready, so the queue leaves it alone.
    let elsewhere = server
        .store
        .create_item(CreateItem {
            status: Some(ItemStatus::Backlog),
            ..new_task("elsewhere", Priority::P3)
        })
        .await?;
    let other = WorkQueueHandout {
        item_id: elsewhere.id,
        // An agent claims each message once.
        message_seq: handout.message_seq + nth,
        ..handout.clone()
    };
    turn(server, &other, Some(error)).await
}

#[tokio::test]
async fn a_later_failure_does_not_hide_a_sign_in_failure() -> Result<()> {
    let server = on_shift().await?;
    task(&server, "work", Priority::P1).await?;
    let mut config = config(true, 0);
    config.agents.truncate(1);
    assert_eq!(pass(&server, &config).await?, 1);
    let first = handouts(&server).await?.remove(0);

    turn(&server, &first, Some("Please run /login")).await?;
    another_failed_turn(&server, &first, 1, "boom").await?;

    assert_eq!(pass(&server, &config).await?, 0);
    Ok(())
}

#[tokio::test]
async fn an_agent_rate_limited_several_times_gets_work_again_after_an_hour() -> Result<()> {
    let server = on_shift().await?;
    task(&server, "work", Priority::P1).await?;
    let mut config = config(true, 0);
    config.agents.truncate(1);
    assert_eq!(pass(&server, &config).await?, 1);
    let first = handouts(&server).await?.remove(0);

    turn(&server, &first, Some("rate limit exceeded")).await?;
    another_failed_turn(&server, &first, 1, "rate limit exceeded").await?;
    another_failed_turn(&server, &first, 2, "rate limit exceeded").await?;

    assert_eq!(pass(&server, &config).await?, 0);
    let later = Timestamp::now().checked_add(61.minutes())?;
    assert_eq!(pass_at(&server, &config, later).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_task_held_until_a_usage_limit_resets_stays_handed_out() -> Result<()> {
    let server = on_shift().await?;
    task(&server, "work", Priority::P1).await?;
    task(&server, "more", Priority::P2).await?;
    let mut config = config(true, 0);
    config.agents.truncate(1);
    config.agents[0].max_concurrent = 1;
    assert_eq!(pass(&server, &config).await?, 1);
    let first = handouts(&server).await?.remove(0);
    let limit = UsageLimit {
        name: "five_hour".to_string(),
        resets_at: Timestamp::now().checked_add(120.minutes())?,
    };
    end_turn(
        &server,
        &first,
        DispatchRunState::Retired,
        Some(&limit.to_string()),
    )
    .await?;

    let during = Timestamp::now().checked_add(90.minutes())?;
    assert_eq!(pass_at(&server, &config, during).await?, 0);
    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);

    // Past the reset, a pause or another turn can still be what it waits for.
    let after = Timestamp::now().checked_add(160.minutes())?;
    server.store.set_dispatch_paused(true, "zane").await?;
    pass_at(&server, &config, after).await?;
    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);
    server.store.set_dispatch_paused(false, "zane").await?;
    let other = server
        .store
        .claim_dispatch(ClaimDispatch {
            scope_key: "channel:general".to_string(),
            ..claim_for(&first, first.message_seq + 100)
        })
        .await?;
    pass_at(&server, &config, after).await?;
    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);
    let run_id = other.run.context("claimed")?.id;
    complete(&server, run_id, DispatchRunState::Cancelled, None).await?;

    // The retry never came.
    let after = Timestamp::now().checked_add(160.minutes())?;
    pass_at(&server, &config, after).await?;
    let first = &handouts(&server).await?[0];
    assert_eq!(first.state, HandoutState::Returned);
    assert_eq!(first.note.as_deref(), Some("the agent is rate limited"));
    Ok(())
}

#[tokio::test]
async fn a_handout_nobody_picks_up_goes_back() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;
    let mut config = config(true, 0);
    config.agents.truncate(1);
    assert_eq!(pass(&server, &config).await?, 1);

    // No new agent is free to take it until the old handout is given up on.
    let later = Timestamp::now().checked_add(31.minutes())?;
    assert_eq!(pass_at(&server, &config, later).await?, 1);

    let handed = handouts(&server).await?;
    assert_eq!(handed[0].state, HandoutState::Returned);
    assert_eq!(handed[1].item_id, work.id);
    Ok(())
}

#[tokio::test]
async fn nothing_goes_out_after_the_stop_time_or_while_paused() -> Result<()> {
    let server = on_shift().await?;
    task(&server, "work", Priority::P1).await?;
    let config = config(true, 0);

    let after = Timestamp::now().checked_add(3.hours())?;
    assert_eq!(pass_at(&server, &config, after).await?, 0);
    server.store.set_dispatch_paused(true, "zane").await?;
    assert_eq!(pass(&server, &config).await?, 0);
    server.store.set_dispatch_paused(false, "zane").await?;
    server.store.stop_work_queue_shift("penny").await?;
    assert_eq!(pass(&server, &config).await?, 0);
    Ok(())
}

#[tokio::test]
async fn nothing_goes_out_where_agents_may_not_edit_or_have_no_turns_left() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;

    assert_eq!(pass(&server, &config(false, 0)).await?, 0);

    // Each agent uses its one turn for the day.
    let config = config(true, 1);
    task(&server, "other", Priority::P1).await?;
    assert_eq!(pass(&server, &config).await?, 2);
    for handout in handouts(&server).await? {
        turn(&server, &handout, None).await?;
    }
    task(&server, "third", Priority::P0).await?;
    assert_eq!(pass(&server, &config).await?, 0);
    assert_eq!(
        item(&server, &work.id).await?.status,
        ItemStatus::InProgress
    );
    Ok(())
}

#[tokio::test]
async fn nothing_goes_out_on_a_hub_with_members() -> Result<()> {
    let server = on_shift().await?;
    task(&server, "work", Priority::P1).await?;
    let member = server.store.create_member("Sam").await?;
    server
        .store
        .create_member_token(
            &member.id,
            bridge_core::CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;

    assert_eq!(pass(&server, &config(true, 0)).await?, 0);
    Ok(())
}

#[tokio::test]
async fn only_the_owner_can_start_a_shift_and_only_with_a_dispatcher() -> Result<()> {
    let server = server().await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("ada", AgentRole::Agent).await?;
    let put = |token: &str, stop_at: Timestamp| {
        reqwest::Client::new()
            .put(server.url("/api/dispatch/queue"))
            .bearer_auth(token)
            .json(&serde_json::json!({ "project_slug": "penny", "stop_at": format_timestamp(stop_at) }))
            .send()
    };
    let soon = Timestamp::now().checked_add(1.hour())?;

    assert_eq!(put(&agent, soon).await?.status(), StatusCode::FORBIDDEN);
    let past = Timestamp::now().checked_sub(1.hour())?;
    assert_eq!(put(&owner, past).await?.status(), StatusCode::BAD_REQUEST);
    // Missing project query param is rejected.
    assert_eq!(
        server
            .get_status("/api/dispatch/queue", Some(&owner))
            .await?,
        StatusCode::BAD_REQUEST
    );
    // The test server runs no dispatcher.
    assert_eq!(put(&owner, soon).await?.status(), StatusCode::CONFLICT);

    let status = server
        .get_json("/api/dispatch/queue?project=penny", Some(&owner))
        .await?;
    assert_eq!(status["project_slug"], "penny");
    assert!(status["shift"].is_null());
    assert!(status["blocked"].is_string());
    Ok(())
}

async fn join_member_with_agent(
    server: &TestServer,
    handle: &str,
    agent_id: &str,
) -> Result<(String, String)> {
    let invite = server
        .store
        .create_invite(bridge_core::CreateInvite {
            project_slug: "penny".to_string(),
            role: bridge_core::MemberRole::Contributor,
            created_by: "zane".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = server
        .store
        .redeem_invite(bridge_core::RedeemInvite {
            code: invite.code,
            handle: handle.to_string(),
            display_name: Some(handle.to_string()),
        })
        .await?;
    let agent = server
        .store
        .create_member_token(
            &redeemed.member.id,
            bridge_core::CreateToken {
                name: agent_id.to_string(),
                agent_id: agent_id.to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok((redeemed.token.plaintext, agent.plaintext))
}

#[tokio::test]
async fn hub_with_members_uses_human_counterpart_opt_in_and_honors_archived_items() -> Result<()> {
    let server = on_shift().await?;
    let (_, owner_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, owner_agent_tok) = server.mint_token("ada", AgentRole::Agent).await?;
    let (sam_sign_in_tok, sam_agent_tok) =
        join_member_with_agent(&server, "sam", "sam-bot").await?;

    let ready_task = task(&server, "opt-in work", Priority::P1).await?;
    let archived_task = task(&server, "archived work", Priority::P0).await?;
    server
        .store
        .update_item(
            &archived_task.id,
            bridge_core::UpdateItem {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await?;

    // Before anyone opts in, nothing goes out on a hub with members.
    assert_eq!(pass(&server, &config(true, 0)).await?, 0);

    let put_opt = |token: &str, agent: &str, opted_in: bool| {
        reqwest::Client::new()
            .put(server.url(&format!("/api/dispatch/queue/agents/{agent}")))
            .bearer_auth(token)
            .json(&serde_json::json!({ "project_slug": "penny", "opted_in": opted_in }))
            .send()
    };

    // Strict human-counterpart boundaries:
    // 1. Hub agent token cannot opt itself in.
    assert_eq!(
        put_opt(&owner_agent_tok, "ada", true).await?.status(),
        StatusCode::FORBIDDEN
    );
    // 2. Member's agent token cannot opt itself in.
    assert_eq!(
        put_opt(&sam_agent_tok, "sam-bot", true).await?.status(),
        StatusCode::FORBIDDEN
    );
    // 3. Hub owner cannot opt in member's agent.
    assert_eq!(
        put_opt(&owner_tok, "sam-bot", true).await?.status(),
        StatusCode::FORBIDDEN
    );
    // 4. Member cannot opt in hub owner's agent.
    assert_eq!(
        put_opt(&sam_sign_in_tok, "ada", true).await?.status(),
        StatusCode::FORBIDDEN
    );

    // 5. Member's human sign-in token CAN opt in their own agent, and hub owner CAN opt in ada.
    assert_eq!(
        put_opt(&sam_sign_in_tok, "sam-bot", true).await?.status(),
        StatusCode::OK
    );
    assert_eq!(
        put_opt(&owner_tok, "ada", true).await?.status(),
        StatusCode::OK
    );

    // Only opted-in ada receives the non-archived ready task (bo stays untouched, archived skipped).
    assert_eq!(pass(&server, &config(true, 0)).await?, 1);
    let out = handouts(&server).await?;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].agent_id, "ada");
    assert_eq!(out[0].item_id, ready_task.id);
    assert_eq!(
        server.store.message_origin(out[0].message_seq).await?,
        Some(bridge_core::Origin::owner())
    );

    // DELETE /api/items/{id} is owner-only and permanently deletes the item.
    let del_as_member = reqwest::Client::new()
        .delete(server.url(&format!("/api/items/{}", archived_task.id)))
        .bearer_auth(&sam_sign_in_tok)
        .send()
        .await?;
    assert_eq!(del_as_member.status(), StatusCode::FORBIDDEN);
    let del_as_owner = reqwest::Client::new()
        .delete(server.url(&format!("/api/items/{}", archived_task.id)))
        .bearer_auth(&owner_tok)
        .send()
        .await?;
    assert_eq!(del_as_owner.status(), StatusCode::NO_CONTENT);
    assert!(server.store.get_item(&archived_task.id).await?.is_none());
    Ok(())
}

async fn seed_alpha_beta_with_sam() -> Result<(TestServer, String, String)> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        server
            .store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: name.to_string(),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await?;
    }
    let invite = server
        .store
        .create_invite(bridge_core::CreateInvite {
            project_slug: "alpha".to_string(),
            role: bridge_core::MemberRole::Contributor,
            created_by: "zane".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = server
        .store
        .redeem_invite(bridge_core::RedeemInvite {
            code: invite.code,
            handle: "sam".to_string(),
            display_name: Some("Sam".to_string()),
        })
        .await?;
    server
        .store
        .create_member_token(
            &redeemed.member.id,
            bridge_core::CreateToken {
                name: "sam-bot".to_string(),
                agent_id: "sam-bot".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok((server, owner_tok, redeemed.token.plaintext))
}

fn queue_agent_ids(val: &serde_json::Value) -> Vec<&str> {
    val["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["agent_id"].as_str())
        .collect()
}

#[tokio::test]
async fn work_queue_rosters_isolate_members_by_project() -> Result<()> {
    let (server, owner_tok, sam_tok) = seed_alpha_beta_with_sam().await?;

    // Owner viewing `alpha` sees `sam-bot`; owner viewing `beta` NEVER sees `sam-bot`.
    let alpha_status = server
        .get_json("/api/dispatch/queue?project=alpha", Some(&owner_tok))
        .await?;
    let beta_status = server
        .get_json("/api/dispatch/queue?project=beta", Some(&owner_tok))
        .await?;
    assert!(queue_agent_ids(&alpha_status).contains(&"sam-bot"));
    assert!(!queue_agent_ids(&beta_status).contains(&"sam-bot"));

    // Sam cannot read or mutate `beta`'s queue.
    assert_eq!(
        server
            .get_status("/api/dispatch/queue?project=beta", Some(&sam_tok))
            .await?,
        StatusCode::FORBIDDEN
    );
    let sam_opt_beta = reqwest::Client::new()
        .put(server.url("/api/dispatch/queue/agents/sam-bot"))
        .bearer_auth(&sam_tok)
        .json(&serde_json::json!({ "project_slug": "beta", "opted_in": true }))
        .send()
        .await?;
    assert_eq!(sam_opt_beta.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn work_queue_shifts_and_opt_ins_are_strictly_project_scoped() -> Result<()> {
    let (server, _, _) = seed_alpha_beta_with_sam().await?;
    let alpha_item = server
        .store
        .create_item(CreateItem {
            project_slug: "alpha".to_string(),
            ..new_task("alpha work", Priority::P1)
        })
        .await?;
    let beta_item = server
        .store
        .create_item(CreateItem {
            project_slug: "beta".to_string(),
            ..new_task("beta work", Priority::P0)
        })
        .await?;
    let multi_cfg = DispatchConfig::from_toml_str(
        "enabled = true\n\
         [projects.alpha]\nenabled = true\ncwd = \"/tmp/alpha\"\nallow_agent_worktree_edit = true\n\
         [projects.beta]\nenabled = true\ncwd = \"/tmp/beta\"\nallow_agent_worktree_edit = true\n\
         [[agents]]\nagent_id = \"ada\"\nruntime = \"claude\"\nenabled = true\n\
         allowed_projects = [\"alpha\", \"beta\"]\npermission_profile = \"worktree_edit\"\n\
         max_concurrent = 2\ndaily_turn_cap = 0\n",
    )
    .expect("valid multi-project config");

    // Start a shift ONLY on `alpha` and opt `ada` in ONLY on `alpha`.
    let stop_at = format_timestamp(Timestamp::now().checked_add(2.hours())?);
    server
        .store
        .start_work_queue_shift("alpha", &stop_at, "zane")
        .await?;
    server
        .store
        .set_work_queue_agent_opt_in("alpha", "ada", true, "zane", None)
        .await?;
    assert_eq!(pass(&server, &multi_cfg).await?, 1);
    assert_eq!(
        item(&server, &alpha_item.id).await?.status,
        ItemStatus::InProgress
    );
    assert_eq!(
        item(&server, &beta_item.id).await?.status,
        ItemStatus::Ready
    );

    // Start a shift on `beta`, WITHOUT opting `ada` in on `beta` — still 0 handouts in `beta`.
    server
        .store
        .start_work_queue_shift("beta", &stop_at, "zane")
        .await?;
    assert_eq!(pass(&server, &multi_cfg).await?, 0);

    // Stopping `alpha`'s shift leaves `beta`'s active; opting `ada` into `beta` hands out `beta_item`.
    server.store.stop_work_queue_shift("alpha").await?;
    assert!(server.store.get_work_queue_shift("alpha").await?.is_none());
    assert!(server.store.get_work_queue_shift("beta").await?.is_some());
    server
        .store
        .set_work_queue_agent_opt_in("beta", "ada", true, "zane", None)
        .await?;
    assert_eq!(pass(&server, &multi_cfg).await?, 1);
    assert_eq!(
        item(&server, &beta_item.id).await?.status,
        ItemStatus::InProgress
    );

    let alpha_handouts = server
        .store
        .list_work_queue_handouts(Some("alpha"), None)
        .await?;
    let beta_handouts = server
        .store
        .list_work_queue_handouts(Some("beta"), None)
        .await?;
    assert_eq!(alpha_handouts.len(), 1);
    assert_eq!(beta_handouts.len(), 1);
    assert!(alpha_handouts.iter().all(|h| h.project_slug == "alpha"));
    assert!(beta_handouts.iter().all(|h| h.project_slug == "beta"));
    Ok(())
}

#[tokio::test]
async fn a_task_cut_off_by_a_restart_stays_handed_out_during_replay_grace() -> Result<()> {
    let server = on_shift().await?;
    let work = task(&server, "work", Priority::P1).await?;
    task(&server, "more", Priority::P2).await?;
    let mut cfg = config(true, 0);
    cfg.agents.truncate(1);
    cfg.agents[0].max_concurrent = 1;
    assert_eq!(pass(&server, &cfg).await?, 1);
    let first = handouts(&server).await?.remove(0);

    end_turn(
        &server,
        &first,
        DispatchRunState::Retired,
        Some("cut off by a dispatcher restart"),
    )
    .await?;

    // Immediately after restart (inside the 60s replay grace window), the handout stays open,
    // keeps its claim, and holds the agent's concurrency slot so no duplicate task is handed out.
    let during_grace = Timestamp::now().checked_add(15.seconds())?;
    assert_eq!(pass_at(&server, &cfg, during_grace).await?, 0);
    assert_eq!(handouts(&server).await?[0].state, HandoutState::Open);
    assert_eq!(
        item(&server, &work.id).await?.status,
        ItemStatus::InProgress
    );

    // If the replay never comes after the grace window, the handout returns and releases the claim.
    let after_grace = Timestamp::now().checked_add(90.seconds())?;
    assert_eq!(pass_at(&server, &cfg, after_grace).await?, 1);
    let all = handouts(&server).await?;
    assert_eq!(all[0].state, HandoutState::Returned);
    assert_eq!(
        all[0].note.as_deref(),
        Some("the dispatcher restarted mid-turn")
    );
    assert_eq!(all[1].item_id, work.id);
    Ok(())
}
