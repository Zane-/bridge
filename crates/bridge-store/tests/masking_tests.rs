//! Agent-written text is masked on its way into the store, whichever method it arrives through.

#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use bridge_core::{
    AcceptanceCriterion, AgentRole, ApprovalKind, ApprovalOptionInput, ApprovalOptionSpec,
    BridgeStore, CreateApproval, CreateAttachment, CreateItem, CreateMilestone, CreateThread,
    FindingSeverity, FindingState, HubEvent, ItemKind, MessageSource, PostMessage, Priority,
    ReviewFinding, ReviewVerdict, SubmitReview, UpdateFinding, UpdateItem, UpdateThread,
    UpsertProject, typed_by_person,
};
use bridge_store::SqliteStore;

const LEAK: &str = "hunter2hunter2";
const HEAD: &str = "e30bf3dee584d768cddd6ee061242dce91e6537d";

fn leak(what: &str) -> String {
    format!("{what}: API_KEY={LEAK} at {HEAD}")
}

fn post(author: &str) -> PostMessage {
    PostMessage {
        project_slug: "p".into(),
        channel: "general".into(),
        author_id: author.into(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: leak("message"),
        mentions: Vec::new(),
        source: MessageSource::Mcp,
        external_ref: None,
    }
}

async fn store_with_project() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .upsert_project(UpsertProject {
            slug: "p".into(),
            name: "P".into(),
            repo: None,
            default_branch: None,
            goal: Some(leak("goal")),
            codepaths: None,
            conventions: Some(leak("conventions")),
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    store
}

fn item() -> CreateItem {
    serde_json::from_value(serde_json::json!({
        "project_slug": "p",
        "title": leak("title"),
        "kind": ItemKind::Task,
        "priority": Priority::P2,
        "description": leak("description"),
        "author_id": "agent",
        "branch": "bridge/agent/work",
        "head_sha": HEAD,
    }))
    .unwrap()
}

#[tokio::test]
async fn everything_an_agent_writes_is_stored_and_broadcast_masked() {
    let store = store_with_project().await;
    let mut events = store.subscribe();
    let mut stored = vec![serde_json::to_string(&store.list_projects().await.unwrap()).unwrap()];

    store.post_message(post("agent")).await.unwrap();
    let created = store.create_item(item()).await.unwrap();
    store
        .update_item(
            &created.id,
            UpdateItem {
                description: Some(leak("edited")),
                acceptance_criteria: Some(vec![AcceptanceCriterion {
                    id: String::new(),
                    text: leak("criterion"),
                    done: true,
                    proof: Some(leak("proof")),
                }]),
                ..UpdateItem::default()
            },
        )
        .await
        .unwrap();
    let review = store
        .submit_review(SubmitReview {
            item_id: created.id.clone(),
            reviewer_id: "reviewer".into(),
            reviewer_model: None,
            head_sha: HEAD.into(),
            verdict: ReviewVerdict::ChangesRequested,
            summary: leak("review"),
            findings: vec![ReviewFinding {
                severity: FindingSeverity::High,
                file_line: "src/lib.rs:1".into(),
                summary: leak("finding"),
                trace: Some(leak("trace")),
                fix: Some(leak("fix")),
            }],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();
    let review = store
        .update_finding(UpdateFinding {
            item_id: created.id.clone(),
            review_id: review.id,
            index: 0,
            state: FindingState::Dismissed,
            note: Some(leak("note")),
            updated_by: "agent".into(),
        })
        .await
        .unwrap();
    assert_eq!(review.finding_updates.len(), 1);
    let thread = store
        .create_thread(CreateThread {
            project_slug: "p".into(),
            title: leak("thread"),
            body: leak("body"),
            category: None,
            author_id: "agent".into(),
            author_model: None,
            tags: Vec::new(),
            pinned: false,
        })
        .await
        .unwrap();
    store
        .update_thread(
            &thread.id,
            UpdateThread {
                body: Some(leak("new body")),
                ..UpdateThread::default()
            },
        )
        .await
        .unwrap();
    store
        .create_milestone(CreateMilestone {
            project_slug: "p".into(),
            title: leak("milestone"),
            description: leak("plan"),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "agent".into(),
        })
        .await
        .unwrap();
    let option = |label: &str| {
        ApprovalOptionInput::Structured(ApprovalOptionSpec {
            label: label.into(),
            approves: None,
            description: Some(leak("option")),
            recommended: false,
        })
    };
    store
        .create_approval(CreateApproval {
            project_slug: "p".into(),
            channel: "general".into(),
            requester_id: "agent".into(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: String::new(),
            title: leak("card"),
            target: String::new(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: leak("details"),
            options: vec![option("One"), option("Two")],
            ttl_secs: None,
            post_message: true,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await
        .unwrap();

    let mut kinds = 0;
    while let Ok(event) = events.try_recv() {
        kinds += usize::from(matches!(event, HubEvent::MessagePosted(_)));
        stored.push(serde_json::to_string(&event).unwrap());
    }
    assert!(kinds >= 2, "the post and the card's message were broadcast");
    let item = store.get_item(&created.id).await.unwrap().unwrap();
    assert_eq!(item.head_sha.as_deref(), Some(HEAD));
    assert_eq!(item.description, format!("edited: API_KEY=*** at {HEAD}"));
    stored.push(serde_json::to_string(&item).unwrap());
    stored.push(serde_json::to_string(&review).unwrap());
    stored.push(serde_json::to_string(&store.get_thread(&thread.id).await.unwrap()).unwrap());
    for text in stored {
        assert!(!text.contains(LEAK), "{text}");
    }
}

#[tokio::test]
async fn a_text_file_is_masked_and_its_size_matches() {
    let store = store_with_project().await;
    // Put together here so that no scanner takes it for a real token.
    let token = ["gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"].concat();
    let meta = store
        .create_attachment(CreateAttachment {
            project_slug: "p".into(),
            uploader_id: "agent".into(),
            filename: "run.log".into(),
            content_type: "text/plain".into(),
            data: format!("pushed with {token}\n").into_bytes(),
        })
        .await
        .unwrap();
    let file = store.get_attachment(&meta.id).await.unwrap();
    assert_eq!(file.data, b"pushed with ghp_***\n");
    assert_eq!(meta.size_bytes, file.data.len() as u64);
}

#[tokio::test]
async fn a_person_can_still_hand_over_a_key() {
    let store = store_with_project().await;
    typed_by_person("sam".to_string(), async {
        let typed = |author| PostMessage {
            source: MessageSource::Web,
            ..post(author)
        };
        let own = store.post_message(typed("sam")).await.unwrap();
        assert!(own.body.contains(LEAK));
        let as_agent = store.post_message(typed("agent")).await.unwrap();
        assert!(!as_agent.body.contains(LEAK));
    })
    .await;
}
