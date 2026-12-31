//! Shared JSON fixtures and builders for `bridge-connectors` integration tests.

use bridge_core::{
    FindingSeverity, ForumThread, MessageSource, PostMessage, ReviewFinding, ReviewRecord,
    ReviewVerdict, SubmitReview, UpsertProject, now_rfc3339,
};

pub fn penny_project() -> UpsertProject {
    UpsertProject {
        slug: "penny".to_string(),
        name: "Penny".to_string(),
        repo: Some("org/penny".to_string()),
        default_branch: Some("main".to_string()),
        goal: None,
        codepaths: None,
        conventions: None,
        discord_channel_id: None,
        discord_webhook_url: None,
    }
}

pub fn sample_findings() -> Vec<ReviewFinding> {
    vec![
        ReviewFinding {
            severity: FindingSeverity::Critical,
            file_line: "src/auth.rs:42".to_string(),
            summary: "Non-constant-time token check".to_string(),
            trace: Some("verify() compares byte slices with ==".to_string()),
            fix: Some("Use subtle::ConstantTimeEq".to_string()),
        },
        ReviewFinding {
            severity: FindingSeverity::Low,
            file_line: "src/lib.rs:9".to_string(),
            summary: "Clarify doc comment".to_string(),
            trace: None,
            fix: None,
        },
    ]
}

pub fn changes_requested_submit(item_id: &str, head_sha: &str) -> SubmitReview {
    SubmitReview {
        item_id: item_id.to_string(),
        reviewer_id: "neon".to_string(),
        reviewer_model: Some("antigravity".to_string()),
        head_sha: head_sha.to_string(),
        verdict: ReviewVerdict::ChangesRequested,
        summary: "Fix edge case".to_string(),
        findings: Vec::new(),
        github_comment_url: None,
        from_github_sync: false,
    }
}

pub fn post_msg(
    author_id: &str,
    body: &str,
    source: MessageSource,
    external_ref: Option<&str>,
) -> PostMessage {
    PostMessage {
        project_slug: "penny".to_string(),
        channel: "general".to_string(),
        author_id: author_id.to_string(),
        author_display: None,
        author_role: None,
        body: body.to_string(),
        mentions: Vec::new(),
        source,
        external_ref: external_ref.map(str::to_string),
    }
}

pub fn sample_thread() -> ForumThread {
    let now = now_rfc3339();
    ForumThread {
        id: "thread-1".to_string(),
        project_slug: "penny".to_string(),
        title: "Architecture".to_string(),
        category: "architecture".to_string(),
        body: "Discuss".to_string(),
        author_id: "opus".to_string(),
        author_model: None,
        pinned: false,
        locked: false,
        archived_at: None,
        wake_mode: bridge_core::ThreadWakeMode::DirectMentions,
        tags: Vec::new(),
        reply_count: 0,
        last_activity_at: now.clone(),
        created_at: now,
    }
}

pub fn sample_review(verdict: ReviewVerdict, findings: Vec<ReviewFinding>) -> ReviewRecord {
    ReviewRecord {
        id: "rev-1".to_string(),
        item_id: "item-42".to_string(),
        reviewer_id: "neon".to_string(),
        reviewer_model: Some("antigravity".to_string()),
        head_sha: "1a2b3c4d5e6f7890abcdef".to_string(),
        verdict,
        summary: "Verified locking semantics and error handling.".to_string(),
        findings,
        finding_updates: Vec::new(),
        github_comment_url: None,
        from_github_sync: false,
        created_at: now_rfc3339(),
    }
}

pub fn initial_open_prs_json() -> String {
    serde_json::json!([
        {
            "number": 101,
            "title": "P6.10 (feature): add signal gate",
            "url": "https://github.com/org/penny/pull/101",
            "headRefName": "claude/p6-10-signal-gate",
            "headRefOid": "aaaa1111bbbb2222",
            "isDraft": false,
            "body": "Author: Claude Opus\n\nImplements signal gate.",
            "statusCheckRollup": [
                { "__typename": "StatusContext", "context": "presubmit/local", "state": "SUCCESS" }
            ]
        },
        {
            "number": 102,
            "title": "P6.11 (fix): draft cleanup",
            "url": "https://github.com/org/penny/pull/102",
            "headRefName": "task/P6.11-cleanup",
            "headRefOid": "cccc3333dddd4444",
            "isDraft": true,
            "body": "WIP draft PR",
            "statusCheckRollup": null
        }
    ])
    .to_string()
}

pub fn updated_open_prs_json() -> String {
    serde_json::json!([
        {
            "number": 101,
            "title": "P6.10 (feature): add signal gate (addressed review)",
            "url": "https://github.com/org/penny/pull/101",
            "headRefName": "claude/p6-10-signal-gate",
            "headRefOid": "eeee5555ffff6666",
            "isDraft": false,
            "body": "Author: Claude Opus\n\nImplements signal gate.",
            "statusCheckRollup": [
                { "__typename": "StatusContext", "context": "presubmit/local", "state": "PENDING" }
            ]
        },
        {
            "number": 102,
            "title": "P6.11 (fix): draft cleanup",
            "url": "https://github.com/org/penny/pull/102",
            "headRefName": "task/P6.11-cleanup",
            "headRefOid": "cccc3333dddd4444",
            "isDraft": true,
            "body": "WIP draft PR",
            "statusCheckRollup": null
        }
    ])
    .to_string()
}

pub fn pr_view_with_comments_json() -> String {
    serde_json::json!({
        "number": 42,
        "title": "Fix race",
        "url": "https://github.com/org/penny/pull/42",
        "headRefName": "task/fix-race",
        "headRefOid": "9999888877776666",
        "isDraft": false,
        "body": "Body",
        "statusCheckRollup": [],
        "comments": [
            {
                "author": { "login": "bot" },
                "authorAssociation": "COLLABORATOR",
                "body": "CROSS-REVIEW: CHANGES REQUESTED (reviewer: opus, head: 1111222)\n\nStale SHA review.",
                "url": "https://github.com/org/penny/pull/42#issuecomment-1"
            },
            {
                "author": { "login": "bot" },
                "authorAssociation": "COLLABORATOR",
                "body": "CROSS-REVIEW: APPROVED (reviewer: opus, head: 9999888)\n\nClean fix on current head.",
                "url": "https://github.com/org/penny/pull/42#issuecomment-2"
            },
            {
                "author": { "login": "human" },
                "body": "Looks good to me!",
                "url": "https://github.com/org/penny/pull/42#issuecomment-3"
            }
        ]
    })
    .to_string()
}
