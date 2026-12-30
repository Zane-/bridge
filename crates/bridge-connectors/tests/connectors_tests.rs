//! Hermetic integration tests for `bridge-connectors` (GitHub CLI mock + loopback Axum Discord mock).

mod common;

use std::sync::Arc;
use std::time::Duration;

use bridge_connectors::github::GhStatusCheck;
use bridge_connectors::{
    CommandOutput, DiscordBridge, GitHubBridge, detect_author_model, format_cross_review_comment,
    is_bridge_mirror_message, normalize_reviewer_identity, parse_cross_review_comment,
    summarize_checks_status, truncate_discord_content,
};
use bridge_core::{
    BridgeError, BridgeStore, HubEvent, ItemStatus, MessageSource, PrMergeMethod, ReviewVerdict,
};
use common::InMemoryStore;
use common::fake_runner::FakeCommandRunner;
use common::fixtures::{
    changes_requested_submit, initial_open_prs_json, penny_project, post_msg,
    pr_view_with_comments_json, sample_findings, sample_review, sample_thread,
    updated_open_prs_json,
};
use common::mock_discord::MockDiscordServer;
use tokio::sync::watch;

fn ok_out(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

#[test]
fn github_detect_author_model_heuristics() {
    assert_eq!(
        detect_author_model("Author: Claude Opus 4.6\n\nFixes race.", "task/P1.2-fix"),
        "Claude"
    );
    assert_eq!(
        detect_author_model("**Author:** Antigravity (Neon)\nDetails", "claude/misc"),
        "Antigravity"
    );
    assert_eq!(
        detect_author_model("<!-- claude-projects-attribution -->", "feat/other"),
        "Claude"
    );
    assert_eq!(detect_author_model("Body", "claude/refactor-oms"), "Claude");
    assert_eq!(detect_author_model("Body", "task/P6.198"), "Antigravity");
    assert_eq!(detect_author_model("Body", "chore/deps"), "Antigravity");
    assert_eq!(detect_author_model("Body", "feature/human"), "Unknown");
}

#[test]
fn github_summarize_checks_status_variants() {
    assert_eq!(summarize_checks_status(&[]), None);

    let green = GhStatusCheck {
        typename: Some("StatusContext".to_string()),
        context: Some("presubmit/local".to_string()),
        state: Some("SUCCESS".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(std::slice::from_ref(&green)).as_deref(),
        Some("green")
    );

    let pending = GhStatusCheck {
        typename: Some("CheckRun".to_string()),
        name: Some("clippy".to_string()),
        status: Some("IN_PROGRESS".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(&[green.clone(), pending]).as_deref(),
        Some("pending")
    );

    let failed = GhStatusCheck {
        typename: Some("StatusContext".to_string()),
        context: Some("presubmit/local".to_string()),
        state: Some("FAILURE".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(&[green, failed]).as_deref(),
        Some("failed")
    );
}

#[tokio::test]
async fn github_sync_open_prs_upserts_and_reopens_on_sha_advance() {
    let store = InMemoryStore::new();
    let initial = initial_open_prs_json();
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(initial.clone())),
        Ok(ok_out(initial)),
        Ok(ok_out(updated_open_prs_json())),
    ]);
    let bridge = GitHubBridge::new(store.clone(), runner.clone());

    let r1 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!((r1.fetched, r1.created, r1.updated), (2, 2, 0));

    let pr101 = store.find_item_by_pr("penny", 101).await.unwrap().unwrap();
    assert_eq!(pr101.author_model.as_deref(), Some("Claude"));
    assert_eq!(pr101.checks_status.as_deref(), Some("green"));
    assert_eq!(pr101.status, ItemStatus::InReview);
    assert_eq!(pr101.external_id.as_deref(), Some("GH-101"));

    let pr102 = store.find_item_by_pr("penny", 102).await.unwrap().unwrap();
    assert_eq!(pr102.author_model.as_deref(), Some("Antigravity"));
    assert_eq!(pr102.checks_status, None);
    assert_eq!(pr102.status, ItemStatus::InProgress);

    let expected_args = [
        "pr",
        "list",
        "--repo",
        "org/penny",
        "--state",
        "open",
        "--limit",
        "50",
        "--json",
        "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup,comments,reviews,mergeable,isCrossRepository",
    ];
    assert_eq!(runner.calls()[0].program, "gh");
    assert_eq!(runner.calls()[0].args, expected_args);

    let r2 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!((r2.unchanged, r2.updated), (2, 0));

    store
        .submit_review(changes_requested_submit(&pr101.id, "aaaa1111bbbb2222"))
        .await
        .unwrap();

    let r3 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!(
        (r3.updated, r3.unchanged, r3.reopened_for_review),
        (1, 1, 1)
    );

    let refreshed = store.get_item(&pr101.id).await.unwrap().unwrap();
    assert_eq!(refreshed.status, ItemStatus::InReview);
    assert_eq!(refreshed.head_sha.as_deref(), Some("eeee5555ffff6666"));
    assert_eq!(refreshed.checks_status.as_deref(), Some("pending"));
    assert!(refreshed.title.contains("addressed review"));
}

#[tokio::test]
async fn github_sync_keeps_a_matching_verdict_reported_for_a_new_head() {
    let listing = |head: &str| {
        format!(
            r#"[{{"number": 7, "title": "T", "url": "https://github.com/org/penny/pull/7",
                "headRefName": "task/x", "headRefOid": "{head}", "isDraft": false, "body": "B",
                "statusCheckRollup": [{{"__typename": "StatusContext", "context": "ci",
                "state": "SUCCESS"}}], "comments": [], "reviews": []}}]"#
        )
    };
    let store = InMemoryStore::new();
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(listing("aaaa1111"))),
        Ok(ok_out(listing("bbbb2222"))),
    ]);
    let bridge = GitHubBridge::new(store.clone(), runner);
    for _ in 0..2 {
        bridge
            .sync_open_prs("penny", "org/penny", None)
            .await
            .unwrap();
    }

    let item = store.find_item_by_pr("penny", 7).await.unwrap().unwrap();
    assert_eq!(item.head_sha.as_deref(), Some("bbbb2222"));
    assert_eq!(item.checks_status.as_deref(), Some("green"));
}

#[tokio::test]
async fn github_sync_specific_pr_imports_current_and_older_head_cross_reviews_without_duplicating()
{
    let store = InMemoryStore::new();
    let pr_json = pr_view_with_comments_json();
    let runner = FakeCommandRunner::new(vec![Ok(ok_out(pr_json.clone())), Ok(ok_out(pr_json))]);
    let bridge = GitHubBridge::new(store.clone(), runner);

    let r1 = bridge
        .sync_open_prs("penny", "org/penny", Some(&[42]))
        .await
        .unwrap();
    assert_eq!((r1.created, r1.reviews_imported), (1, 2));

    let item = store.find_item_by_pr("penny", 42).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Approved);
    let reviews = store.list_reviews(&item.id).await.unwrap();
    assert_eq!(reviews.len(), 2);
    // Older-head review imported first with its older SHA; current-head review imported second with full headRefOid.
    assert_eq!(reviews[0].reviewer_id, "opus-mac");
    assert_eq!(reviews[0].reviewer_model.as_deref(), Some("Claude Opus"));
    assert_eq!(reviews[0].head_sha, "1111222");
    assert_eq!(reviews[0].verdict, ReviewVerdict::ChangesRequested);

    assert_eq!(reviews[1].reviewer_id, "opus-mac");
    assert_eq!(reviews[1].reviewer_model.as_deref(), Some("Claude Opus"));
    assert_eq!(reviews[1].head_sha, "9999888877776666");
    assert_eq!(reviews[1].verdict, ReviewVerdict::Approved);

    let r2 = bridge
        .sync_open_prs("penny", "org/penny", Some(&[42]))
        .await
        .unwrap();
    assert_eq!(r2.reviews_imported, 0);
    assert_eq!(store.list_reviews(&item.id).await.unwrap().len(), 2);
}

#[test]
fn github_parse_cross_review_formats_first_line_only_and_normalizes_identities() {
    // Canonical format with nested parentheses in reviewer name.
    let canon = parse_cross_review_comment(
        "\n  \nCROSS-REVIEW: APPROVED (reviewer: Antigravity (Gemini Neon), head: a1b2c3d)\n\nLooks solid.",
    )
    .unwrap();
    assert_eq!(canon.verdict, ReviewVerdict::Approved);
    assert_eq!(
        canon.reviewer_id.as_deref(),
        Some("Antigravity (Gemini Neon)")
    );
    assert_eq!(canon.head_sha.as_deref(), Some("a1b2c3d"));
    assert_eq!(canon.summary, "Looks solid.");

    // Canonical with CHANGES_REQUESTED and reversed key order + parentheses.
    let canon_cr = parse_cross_review_comment(
        "CROSS-REVIEW: CHANGES_REQUESTED (head: deadbeef, reviewer: Claude (Opus 5.6))\n\nFix race.",
    )
    .unwrap();
    assert_eq!(canon_cr.verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(canon_cr.reviewer_id.as_deref(), Some("Claude (Opus 5.6)"));
    assert_eq!(canon_cr.head_sha.as_deref(), Some("deadbeef"));

    // Shorthand format with nested parentheses & spaces.
    let short_neon = parse_cross_review_comment(
        "CROSS-REVIEW: APPROVED @ 7f8e9a0 by Antigravity (Gemini Neon)\n\nVerified live.",
    )
    .unwrap();
    assert_eq!(short_neon.verdict, ReviewVerdict::Approved);
    assert_eq!(
        short_neon.reviewer_id.as_deref(),
        Some("Antigravity (Gemini Neon)")
    );
    assert_eq!(short_neon.head_sha.as_deref(), Some("7f8e9a0"));
    assert_eq!(short_neon.summary, "Verified live.");

    let short_opus = parse_cross_review_comment(
        "CROSS-REVIEW: CHANGES REQUESTED @ 1234567 by Claude (Opus 5.6)",
    )
    .unwrap();
    assert_eq!(short_opus.verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(short_opus.reviewer_id.as_deref(), Some("Claude (Opus 5.6)"));
    assert_eq!(short_opus.head_sha.as_deref(), Some("1234567"));

    let short_commented =
        parse_cross_review_comment("CROSS-REVIEW: COMMENTED @ abc1234 by codex-bot").unwrap();
    assert_eq!(short_commented.verdict, ReviewVerdict::Commented);
    assert_eq!(short_commented.reviewer_id.as_deref(), Some("codex-bot"));
    assert_eq!(short_commented.head_sha.as_deref(), Some("abc1234"));

    // First non-empty line ONLY: ignore quoted `>`, inline backticks, code blocks, mid-body lines, prose.
    for ignored in [
        "> CROSS-REVIEW: APPROVED (reviewer: neon, head: a1b2c3d)",
        "`CROSS-REVIEW: APPROVED @ a1b2c3d by neon`",
        "```\nCROSS-REVIEW: APPROVED (reviewer: neon, head: a1b2c3d)\n```",
        "Thanks for the note!\n\nCROSS-REVIEW: APPROVED @ a1b2c3d by neon",
        "CROSS-REVIEW: APPROVED is the header format we use in Penny.",
        "CROSS-REVIEW: APPROVED (reviewer: unclosed",
    ] {
        assert_eq!(
            parse_cross_review_comment(ignored),
            None,
            "should ignore: {ignored}"
        );
    }

    // Reviewer normalization rules.
    assert_eq!(
        normalize_reviewer_identity("Antigravity (Gemini Neon)"),
        ("neon-mac".to_string(), Some("Gemini Neon".to_string()))
    );
    assert_eq!(
        normalize_reviewer_identity("neon"),
        ("neon-mac".to_string(), Some("Gemini Neon".to_string()))
    );
    assert_eq!(
        normalize_reviewer_identity("Claude (Opus 5.6)"),
        ("opus-mac".to_string(), Some("Claude Opus".to_string()))
    );
    assert_eq!(
        normalize_reviewer_identity("Tuppence"),
        ("opus-mac".to_string(), Some("Claude Opus".to_string()))
    );
    assert_eq!(
        normalize_reviewer_identity("external-human"),
        ("external-human".to_string(), None)
    );
}

fn lifecycle_sync1_open_json() -> String {
    serde_json::json!([
        {
            "number": 1518,
            "title": "P10.1: live stream reconnect",
            "url": "https://github.com/Zane-/penny/pull/1518",
            "headRefName": "claude/stream-reconnect",
            "headRefOid": "aaaa1111bbbb2222cccc3333",
            "isDraft": false,
            "body": "Author: Claude Opus",
            "statusCheckRollup": [{"__typename": "StatusContext", "context": "presubmit/local", "state": "SUCCESS"}],
            "comments": [
                {
                    "author": {"login": "Zane-"},
                    "authorAssociation": "OWNER",
                    "body": "> CROSS-REVIEW: CHANGES REQUESTED @ aaaa111 by Neon\n\nQuoting earlier note.",
                    "createdAt": "2026-12-25T10:00:00Z",
                    "url": "https://github.com/Zane-/penny/pull/1518#issuecomment-1"
                },
                {
                    "author": {"login": "Zane-"},
                    "authorAssociation": "OWNER",
                    "body": "CROSS-REVIEW: APPROVED @ aaaa111 by Antigravity (Gemini Neon)\n\nVerified clean.",
                    "createdAt": "2026-12-25T11:00:00Z",
                    "url": "https://github.com/Zane-/penny/pull/1518#issuecomment-2"
                }
            ],
            "reviews": [
                {
                    "author": {"login": "Zane-"},
                    "authorAssociation": "OWNER",
                    "body": "CROSS-REVIEW: COMMENTED (reviewer: external-auditor, head: aaaa111)\n\nNit checked.",
                    "state": "COMMENTED",
                    "submittedAt": "2026-12-25T10:30:00Z"
                },
                {
                    "author": {"login": "Zane-"},
                    "authorAssociation": "OWNER",
                    "body": "CROSS-REVIEW: APPROVED (reviewer: Gemini, head: aaaa111)\n\nDuplicate tuple in review.",
                    "state": "APPROVED",
                    "submittedAt": "2026-12-25T11:05:00Z"
                }
            ]
        },
        {
            "number": 1524,
            "title": "P10.2: stale-head PR waiting for re-review",
            "url": "https://github.com/Zane-/penny/pull/1524",
            "headRefName": "task/p10-2-stale",
            "headRefOid": "ffff9999eeee8888dddd7777",
            "isDraft": false,
            "body": "Author: Antigravity (Neon)",
            "statusCheckRollup": [],
            "comments": [],
            "reviews": [{
                "author": {"login": "Zane-"},
                "authorAssociation": "OWNER",
                "body": "CROSS-REVIEW: APPROVED (reviewer: Claude (Opus 5.6), head: 0000111)\n\nApproved earlier head.",
                "state": "APPROVED",
                "submittedAt": "2026-12-25T09:00:00Z"
            }]
        },
        {
            "number": 1530,
            "title": "P10.3: superseded PR to close",
            "url": "https://github.com/Zane-/penny/pull/1530",
            "headRefName": "claude/superseded",
            "headRefOid": "3333444455556666",
            "isDraft": true,
            "body": "Author: Claude Opus",
            "statusCheckRollup": [],
            "comments": [],
            "reviews": []
        }
    ])
    .to_string()
}

fn lifecycle_sync2_fixtures() -> (String, String, String) {
    let sync2_open = serde_json::json!([{
        "number": 1524,
        "title": "P10.2: stale-head PR waiting for re-review",
        "url": "https://github.com/Zane-/penny/pull/1524",
        "headRefName": "task/p10-2-stale",
        "headRefOid": "ffff9999eeee8888dddd7777",
        "isDraft": false,
        "body": "Author: Antigravity (Neon)",
        "statusCheckRollup": [],
        "comments": [{
            "author": {"login": "Zane-"},
            "authorAssociation": "OWNER",
            "body": "CROSS-REVIEW: APPROVED @ ffff999 by Tuppence\n\nRe-verified new head.",
            "createdAt": "2026-12-25T12:00:00Z"
        }],
        "reviews": [{
            "author": {"login": "Zane-"},
            "authorAssociation": "OWNER",
            "body": "CROSS-REVIEW: APPROVED (reviewer: Claude (Opus 5.6), head: 0000111)\n\nApproved earlier head.",
            "state": "APPROVED",
            "submittedAt": "2026-12-25T09:00:00Z"
        }]
    }])
    .to_string();

    let sync2_merged = serde_json::json!([{
        "number": 1518,
        "mergedAt": "2026-12-25T11:30:00Z",
        "headRefOid": "aaaa1111bbbb2222cccc3333"
    }])
    .to_string();

    let sync2_view_1530 = serde_json::json!({
        "number": 1530,
        "state": "CLOSED",
        "mergedAt": null,
        "headRefOid": "3333444455556666"
    })
    .to_string();

    (sync2_open, sync2_merged, sync2_view_1530)
}

#[tokio::test]
async fn github_sync_list_imports_comments_and_reviews_deduplicates_and_reconciles_merged_closed() {
    let store = InMemoryStore::new();
    let sync1_open = lifecycle_sync1_open_json();
    let (sync2_open, sync2_merged, sync2_view_1530) = lifecycle_sync2_fixtures();
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(sync1_open)),
        Ok(ok_out(sync2_open)),
        Ok(ok_out(sync2_merged)),
        Ok(ok_out(sync2_view_1530)),
    ]);
    let bridge = GitHubBridge::new(store.clone(), runner.clone());

    let r1 = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    assert_eq!(r1.created, 3);
    assert_eq!(r1.reviews_imported, 3);
    assert_eq!((r1.merged, r1.closed), (0, 0));

    let pr1518 = store.find_item_by_pr("penny", 1518).await.unwrap().unwrap();
    assert_eq!(pr1518.status, ItemStatus::Approved);
    let rev1518 = store.list_reviews(&pr1518.id).await.unwrap();
    assert_eq!(rev1518.len(), 2);
    assert_eq!(rev1518[0].reviewer_id, "external-auditor");
    assert_eq!(rev1518[0].reviewer_model, None);
    assert_eq!(rev1518[1].reviewer_id, "neon-mac");
    assert_eq!(rev1518[1].reviewer_model.as_deref(), Some("Gemini Neon"));
    assert_eq!(rev1518[1].head_sha, "aaaa1111bbbb2222cccc3333");

    // #1524 only had an older-head approval, so its live status stays InReview.
    let pr1524 = store.find_item_by_pr("penny", 1524).await.unwrap().unwrap();
    assert_eq!(pr1524.status, ItemStatus::InReview);
    let rev1524 = store.list_reviews(&pr1524.id).await.unwrap();
    assert_eq!(rev1524.len(), 1);
    assert_eq!(rev1524[0].reviewer_id, "opus-mac");
    assert_eq!(rev1524[0].head_sha, "0000111");

    // Sync 2 reconciles #1518 -> Merged, #1530 -> Closed, and imports #1524's current-head approval.
    let r2 = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    assert_eq!(r2.reviews_imported, 1);
    assert_eq!((r2.merged, r2.closed), (1, 1));

    assert_eq!(
        store
            .find_item_by_pr("penny", 1518)
            .await
            .unwrap()
            .unwrap()
            .status,
        ItemStatus::Merged
    );
    assert_eq!(
        store
            .find_item_by_pr("penny", 1530)
            .await
            .unwrap()
            .unwrap()
            .status,
        ItemStatus::Closed
    );
    let pr1524_after = store.find_item_by_pr("penny", 1524).await.unwrap().unwrap();
    assert_eq!(pr1524_after.status, ItemStatus::Approved);
    assert_eq!(store.list_reviews(&pr1524_after.id).await.unwrap().len(), 2);

    let calls = runner.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(
        calls[2].args,
        [
            "pr",
            "list",
            "--repo",
            "Zane-/penny",
            "--state",
            "merged",
            "--limit",
            "30",
            "--json",
            "number,mergedAt,headRefOid",
        ]
    );
    assert_eq!(
        calls[3].args,
        [
            "pr",
            "view",
            "1530",
            "--repo",
            "Zane-/penny",
            "--json",
            "number,state,mergedAt,headRefOid",
        ]
    );
}

#[tokio::test]
async fn github_sync_ignores_verdicts_from_outside_the_repository() {
    let head = "abcd1234ef567890";
    let sync = |association: Option<&str>| {
        let mut entry = serde_json::json!({
            "author": {"login": "someone"},
            "body": format!("CROSS-REVIEW: APPROVED (reviewer: neon-mac, head: {head})\n\nOk."),
        });
        if let Some(association) = association {
            entry["authorAssociation"] = association.into();
        }
        ["comments", "reviews"].map(|field| {
            let mut pr = serde_json::json!({
                "number": 1541, "title": "Feature", "headRefName": "claude/feature",
                "headRefOid": head, "isDraft": false, "body": "Author: Claude Opus"
            });
            pr[field] = serde_json::json!([entry]);
            ok_out(serde_json::json!([pr]).to_string())
        })
    };

    for (association, trusted) in [
        (None, false),
        (Some(""), false),
        (Some("NONE"), false),
        (Some("CONTRIBUTOR"), false),
        (Some("FIRST_TIME_CONTRIBUTOR"), false),
        (Some("COLLABORATOR"), true),
        (Some("MEMBER"), true),
        (Some("OWNER"), true),
    ] {
        for output in sync(association) {
            let store = InMemoryStore::new();
            let runner = FakeCommandRunner::new(vec![Ok(output)]);
            let report = GitHubBridge::new(store.clone(), runner)
                .sync_open_prs("penny", "Zane-/penny", None)
                .await
                .unwrap();
            let item = store.find_item_by_pr("penny", 1541).await.unwrap().unwrap();
            let reviews = store.list_reviews(&item.id).await.unwrap();
            assert_eq!(
                report.reviews_imported,
                usize::from(trusted),
                "{association:?}"
            );
            assert_eq!(reviews.len(), usize::from(trusted), "{association:?}");
            assert!(reviews.iter().all(|r| r.from_github_sync));
            let status = if trusted {
                ItemStatus::Approved
            } else {
                ItemStatus::InReview
            };
            assert_eq!(item.status, status, "{association:?}");
        }
    }
}

#[tokio::test]
async fn github_sync_preserves_verdict_reversals_on_same_head_sha() {
    let store = InMemoryStore::new();
    let pr_json = serde_json::json!([{
        "number": 1540,
        "title": "P10.4: verdict reversal test",
        "url": "https://github.com/Zane-/penny/pull/1540",
        "headRefName": "claude/reversal",
        "headRefOid": "abcd1234ef567890",
        "isDraft": false,
        "body": "Author: Claude Opus",
        "statusCheckRollup": [],
        "comments": [
            {
                "author": {"login": "Zane-"},
                "authorAssociation": "OWNER",
                "body": "CROSS-REVIEW: CHANGES REQUESTED @ abcd123 by Antigravity (Gemini Neon)\n\nInitial issue.",
                "createdAt": "2026-12-25T10:00:00Z",
                "url": "https://github.com/Zane-/penny/pull/1540#issuecomment-1"
            },
            {
                "author": {"login": "Zane-"},
                "authorAssociation": "OWNER",
                "body": "CROSS-REVIEW: APPROVED @ abcd123 by Antigravity (Gemini Neon)\n\nAuthor explained.",
                "createdAt": "2026-12-25T10:10:00Z",
                "url": "https://github.com/Zane-/penny/pull/1540#issuecomment-2"
            },
            {
                "author": {"login": "Zane-"},
                "authorAssociation": "OWNER",
                "body": "CROSS-REVIEW: CHANGES REQUESTED @ abcd123 by Antigravity (Gemini Neon)\n\nSpotted second bug.",
                "createdAt": "2026-12-25T10:20:00Z",
                "url": "https://github.com/Zane-/penny/pull/1540#issuecomment-3"
            }
        ],
        "reviews": []
    }])
    .to_string();

    let runner = FakeCommandRunner::new(vec![Ok(ok_out(pr_json.clone())), Ok(ok_out(pr_json))]);
    let bridge = GitHubBridge::new(store.clone(), runner);

    let r1 = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    assert_eq!(r1.reviews_imported, 3);

    let item = store.find_item_by_pr("penny", 1540).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::ChangesRequested);
    let reviews = store.list_reviews(&item.id).await.unwrap();
    assert_eq!(reviews.len(), 3);
    assert_eq!(reviews[0].verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(reviews[1].verdict, ReviewVerdict::Approved);
    assert_eq!(reviews[2].verdict, ReviewVerdict::ChangesRequested);

    // Re-sync is completely idempotent (0 new reviews).
    let r2 = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    assert_eq!(r2.reviews_imported, 0);
    assert_eq!(store.list_reviews(&item.id).await.unwrap().len(), 3);
}

#[tokio::test]
async fn github_sync_reconcile_leaves_open_prs_untouched_on_open_view_or_gh_error() {
    let store = InMemoryStore::new();
    let initial = serde_json::json!([
        {
            "number": 1601,
            "title": "PR #1601 truncated beyond limit 50",
            "url": "https://github.com/Zane-/penny/pull/1601",
            "headRefName": "claude/p1601",
            "headRefOid": "1111aaaa",
            "isDraft": false,
            "body": "Author: Claude Opus",
            "statusCheckRollup": [],
            "comments": [],
            "reviews": []
        },
        {
            "number": 1602,
            "title": "PR #1602 transient gh view error",
            "url": "https://github.com/Zane-/penny/pull/1602",
            "headRefName": "claude/p1602",
            "headRefOid": "2222bbbb",
            "isDraft": false,
            "body": "Author: Claude Opus",
            "statusCheckRollup": [],
            "comments": [],
            "reviews": []
        }
    ])
    .to_string();

    let view_open = serde_json::json!({
        "number": 1601,
        "state": "OPEN",
        "mergedAt": null,
        "headRefOid": "1111aaaa"
    })
    .to_string();

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(initial)),
        Ok(ok_out("[]".to_string())), // neither PR in truncated open list
        Ok(ok_out("[]".to_string())), // neither PR in recent merged list
        Ok(ok_out(view_open)),        // #1601 is still OPEN
        Ok(CommandOutput {
            status_code: 1,
            stdout: String::new(),
            stderr: "API rate limit".to_string(),
        }), // #1602 view fails transiently
    ]);
    let bridge = GitHubBridge::new(store.clone(), runner);

    let _ = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    let r2 = bridge
        .sync_open_prs("penny", "Zane-/penny", None)
        .await
        .unwrap();
    assert_eq!((r2.merged, r2.closed), (0, 0));
    assert_eq!(
        store
            .find_item_by_pr("penny", 1601)
            .await
            .unwrap()
            .unwrap()
            .status,
        ItemStatus::InReview
    );
    assert_eq!(
        store
            .find_item_by_pr("penny", 1602)
            .await
            .unwrap()
            .unwrap()
            .status,
        ItemStatus::InReview
    );
}

#[tokio::test]
async fn discord_outbound_skips_github_imported_reviews_while_mirroring_bridge_reviews() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    store.upsert_project(penny_project()).await.unwrap();

    let discord = Arc::new(DiscordBridge::new(
        store.clone(),
        "chan-reviews".to_string(),
        "secret-bot-token".to_string(),
        Some(mock.base_url()),
        15,
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task_discord = Arc::clone(&discord);
    let outbound = tokio::spawn(async move { task_discord.run_outbound_until(shutdown_rx).await });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Import BOTH a comment (with URL) and a review (without URL) via GitHubBridge:
    // neither may spam Discord.
    let gh_json = serde_json::json!([{
        "number": 1700,
        "title": "PR with historical GitHub reviews",
        "url": "https://github.com/org/penny/pull/1700",
        "headRefName": "claude/p1700",
        "headRefOid": "9999aaaa8888bbbb",
        "isDraft": false,
        "body": "Author: Claude Opus",
        "statusCheckRollup": [],
        "comments": [{
            "author": {"login": "Zane-"},
            "authorAssociation": "OWNER",
            "body": "CROSS-REVIEW: APPROVED @ 9999aaa by Antigravity (Gemini Neon)\n\nFrom comment.",
            "createdAt": "2026-12-25T10:00:00Z",
            "url": "https://github.com/org/penny/pull/1700#issuecomment-5"
        }],
        "reviews": [{
            "author": {"login": "Zane-"},
            "authorAssociation": "OWNER",
            "body": "CROSS-REVIEW: COMMENTED (reviewer: external-bot, head: 1111000)\n\nOlder URL-less review.",
            "state": "COMMENTED",
            "submittedAt": "2026-12-25T09:00:00Z"
        }]
    }])
    .to_string();

    let gh = GitHubBridge::new(
        store.clone(),
        FakeCommandRunner::new(vec![Ok(ok_out(gh_json))]),
    );
    let report = gh.sync_open_prs("penny", "org/penny", None).await.unwrap();
    assert_eq!(report.reviews_imported, 2);

    // Wait briefly and verify zero Discord posts were emitted for GitHub backfill reviews.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(mock.recorded_posts().len(), 0);

    // Now submit a live Bridge-authored review -> MUST mirror to Discord.
    let item = store.find_item_by_pr("penny", 1700).await.unwrap().unwrap();
    store
        .submit_review(changes_requested_submit(&item.id, "9999aaaa8888bbbb"))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while mock.recorded_posts().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = shutdown_tx.send(true);
    outbound.await.unwrap().unwrap();

    let posts = mock.recorded_posts();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].content.contains("CROSS-REVIEW: CHANGES REQUESTED"));
}

#[tokio::test]
async fn github_format_parse_and_post_cross_review_via_stdin() {
    let review = sample_review(ReviewVerdict::ChangesRequested, sample_findings());

    let formatted = format_cross_review_comment(&review);
    assert!(
        formatted.starts_with("CROSS-REVIEW: CHANGES REQUESTED (reviewer: neon, head: 1a2b3c4)")
    );
    assert!(
        formatted.contains("1. **[CRITICAL]** `src/auth.rs:42` — Non-constant-time token check")
    );
    assert!(formatted.contains("   - **Trace:** verify() compares byte slices with =="));
    assert!(formatted.contains("   - **Fix:** Use subtle::ConstantTimeEq"));
    assert!(formatted.contains("2. **[LOW]** `src/lib.rs:9` — Clarify doc comment"));

    let parsed = parse_cross_review_comment(&formatted).unwrap();
    assert_eq!(parsed.verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(parsed.reviewer_id.as_deref(), Some("neon"));
    assert_eq!(parsed.head_sha.as_deref(), Some("1a2b3c4"));
    assert_eq!(parsed.summary, review.summary);

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(
            "https://github.com/org/penny/pull/1518#issuecomment-777\n".to_string(),
        )),
        Ok(CommandOutput {
            status_code: 1,
            stdout: String::new(),
            stderr: "HTTP 403 forbidden".to_string(),
        }),
    ]);

    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());
    let url = bridge
        .post_cross_review("org/penny", 1518, &review)
        .await
        .unwrap();
    assert_eq!(
        url,
        "https://github.com/org/penny/pull/1518#issuecomment-777"
    );

    let calls = runner.calls();
    assert_eq!(calls[0].program, "gh");
    assert_eq!(
        calls[0].args,
        [
            "pr",
            "comment",
            "1518",
            "--repo",
            "org/penny",
            "--body-file",
            "-"
        ]
    );
    assert_eq!(calls[0].stdin.as_deref(), Some(formatted.as_str()));

    let err = bridge
        .post_cross_review("org/penny", 1518, &review)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP 403 forbidden"));
}

#[test]
fn discord_debug_redacts_secret_and_truncates_utf8_cleanly() {
    let bridge = DiscordBridge::new(
        InMemoryStore::new(),
        "chan-99".to_string(),
        "super-secret-discord-token-xyz".to_string(),
        None,
        15,
    );

    let debug_str = format!("{bridge:?}");
    assert!(debug_str.contains("[REDACTED]"));
    assert!(!debug_str.contains("super-secret-discord-token-xyz"));
    assert_eq!(bridge.api_base(), "https://discord.com/api/v10");

    let truncated = truncate_discord_content(&"🚀".repeat(2_050), 2_000);
    assert_eq!(truncated.chars().count(), 2_000);
    assert!(truncated.ends_with("..."));

    assert!(is_bridge_mirror_message("**[opus · #general]** Hello"));
    assert!(is_bridge_mirror_message(
        "**[CROSS-REVIEW: APPROVED]** item-1 @ abc1234 by neon"
    ));
    assert!(!is_bridge_mirror_message("@neon please review PR #42"));
}

#[tokio::test]
async fn discord_outbound_mirrors_events_honors_429_and_avoids_echo_loop() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    mock.queue_post_429_json(0.02);
    mock.queue_post_429_header(0.02);

    let bridge = Arc::new(DiscordBridge::new(
        store.clone(),
        "chan-42".to_string(),
        "secret-bot-token".to_string(),
        Some(mock.base_url()),
        15,
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task_bridge = Arc::clone(&bridge);
    let outbound = tokio::spawn(async move { task_bridge.run_outbound_until(shutdown_rx).await });
    tokio::time::sleep(Duration::from_millis(20)).await;

    store
        .post_message(post_msg(
            "opus",
            "Shipped PR #101 @neon",
            MessageSource::Mcp,
            None,
        ))
        .await
        .unwrap();

    // Must NEVER echo back to Discord.
    store
        .post_message(post_msg(
            "zane",
            "Checking from phone",
            MessageSource::Discord,
            Some("discord:500"),
        ))
        .await
        .unwrap();

    store.broadcast(HubEvent::ReviewSubmitted(sample_review(
        ReviewVerdict::Approved,
        Vec::new(),
    )));
    store.broadcast(HubEvent::ThreadUpdated(sample_thread()));
    // Subsequent update to the same thread (e.g. pin/lock) must NOT re-mirror.
    let mut pinned = sample_thread();
    pinned.pinned = true;
    store.broadcast(HubEvent::ThreadUpdated(pinned));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while mock.recorded_posts().len() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = shutdown_tx.send(true);
    outbound.await.unwrap().unwrap();

    let posts = mock.recorded_posts();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].channel_id, "chan-42");
    assert_ne!(posts[0].assigned_id, "");
    assert_eq!(
        posts[0].authorization.as_deref(),
        Some("Bot secret-bot-token")
    );
    assert_eq!(
        posts[0].content,
        "**[opus · #general]** Shipped PR #101 @neon"
    );
    assert_eq!(
        posts[1].content,
        "**[CROSS-REVIEW: APPROVED]** item-42 @ 1a2b3c4 by neon — Verified locking semantics and error handling."
    );
    assert_eq!(
        posts[2].content,
        "**[Forum · #architecture] New thread by opus:** Architecture\nDiscuss"
    );
}

#[tokio::test]
async fn discord_inbound_seeds_history_ingests_human_mentions_and_deduplicates() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    store.upsert_project(penny_project()).await.unwrap();

    mock.push_message("100", "u1", "zane", Some("Zane"), "Old history 1");
    mock.push_message("101", "u1", "zane", Some("Zane"), "Old history 2");
    mock.push_message("102", "u1", "zane", Some("Zane"), "Old history 3");

    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-99".to_string(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    let seed = bridge.poll_once().await.unwrap();
    assert!(seed.seeded);
    assert_eq!(
        (seed.ingested, seed.last_message_id.as_deref()),
        (0, Some("102"))
    );
    assert_eq!(store.all_messages().len(), 0);

    let empty = bridge.poll_once().await.unwrap();
    assert_eq!(empty.fetched, 0);
    let gets = mock.recorded_gets();
    assert_eq!(gets[0].after, None);
    assert_eq!(gets[1].channel_id, "chan-99");
    assert_eq!(gets[1].authorization.as_deref(), Some("Bot bot-tok"));
    assert_eq!(gets[1].after.as_deref(), Some("102"));
    assert_eq!(gets[1].limit, Some(25));

    let _ = bridge
        .send_channel_message("**[opus · #general]** Outbound mirror")
        .await
        .unwrap();
    mock.push_message(
        "1005",
        "bot",
        "bridge-bot",
        None,
        "**[claude · #reviews]** Prior mirror",
    );
    mock.push_message(
        "1006",
        "u1",
        "zane",
        Some("Zane"),
        "@neon @opus please review PR #42",
    );
    mock.push_message("1007", "u1", "zane", Some("Zane"), "Thanks!");
    mock.queue_get_429_json(0.02);

    let mut live_rx = store.subscribe();
    let ingest = bridge.poll_once().await.unwrap();
    assert_eq!((ingest.ingested, ingest.skipped), (2, 2));
    assert_eq!(ingest.last_message_id.as_deref(), Some("1007"));

    let stored = store.all_messages();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].project_slug, "penny");
    assert_eq!(stored[0].channel, "general");
    assert_eq!(stored[0].author_id, "zane");
    assert_eq!(stored[0].source, MessageSource::Discord);
    assert_eq!(stored[0].external_ref.as_deref(), Some("discord:1006"));
    assert_eq!(stored[0].mentions, vec!["neon", "opus"]);

    assert!(matches!(
        live_rx.try_recv(),
        Ok(HubEvent::MessagePosted(ref m)) if m.external_ref.as_deref() == Some("discord:1006")
    ));

    // Pre-existing external_ref is deduplicated cleanly during poll_once.
    store
        .post_message(post_msg(
            "zane",
            "Already persisted",
            MessageSource::Discord,
            Some("discord:1008"),
        ))
        .await
        .unwrap();
    mock.push_message("1008", "u1", "zane", Some("Zane"), "Already persisted");
    let dedup = bridge.poll_once().await.unwrap();
    assert_eq!((dedup.fetched, dedup.ingested, dedup.skipped), (1, 0, 1));
    assert_eq!(store.all_messages().len(), 3);
}

#[tokio::test]
async fn discord_inbound_empty_channel_ingests_first_message_after_seed() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-empty".to_string(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    )
    .with_default_project("bridge");

    let seed = bridge.poll_once().await.unwrap();
    assert!(seed.seeded);
    assert_eq!(seed.last_message_id, None);

    mock.push_message("2001", "u1", "zane", None, "First message @neon");
    let next = bridge.poll_once().await.unwrap();
    assert!(!next.seeded);
    assert_eq!(
        (next.ingested, next.last_message_id.as_deref()),
        (1, Some("2001"))
    );

    let msgs = store.all_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].project_slug, "bridge");
    assert_eq!(msgs[0].mentions, vec!["neon"]);
}

const MERGE_SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

fn pr_state_json(state: &str, head: &str, draft: bool) -> String {
    serde_json::json!({
        "number": 2,
        "state": state,
        "mergedAt": null,
        "headRefOid": head,
        "isDraft": draft,
    })
    .to_string()
}

#[tokio::test]
async fn github_clone_repo_guards_destination_and_uses_argv_only() {
    let runner = FakeCommandRunner::new(vec![Ok(ok_out(String::new()))]);
    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());

    // Relative paths, existing destinations and malformed names never reach `gh`.
    assert!(
        bridge
            .clone_repo("acme/widget", std::path::Path::new("widget"))
            .await
            .is_err()
    );
    let existing = std::env::temp_dir();
    assert!(matches!(
        bridge.clone_repo("acme/widget", &existing).await,
        Err(BridgeError::Conflict(_))
    ));
    let dest = std::env::temp_dir().join(format!("bridge-clone-{}", std::process::id()));
    assert!(bridge.clone_repo("--upload-pack=x", &dest).await.is_err());
    assert!(bridge.clone_repo("acme/-rf", &dest).await.is_err());
    assert_eq!(runner.calls().len(), 0);

    bridge
        .clone_repo("acme/widget", &dest)
        .await
        .expect("clone succeeds");
    let calls = runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].args,
        [
            "repo".to_string(),
            "clone".to_string(),
            "acme/widget".to_string(),
            dest.display().to_string(),
        ]
    );
}

#[tokio::test]
async fn github_merge_pr_pins_head_sha_and_never_uses_admin() {
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(pr_state_json("OPEN", MERGE_SHA, false))),
        Ok(ok_out(String::new())),
    ]);
    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());
    let merged = bridge
        .merge_pr(
            "Zane-/bridge",
            2,
            &MERGE_SHA.to_uppercase(),
            PrMergeMethod::Squash,
        )
        .await
        .expect("merge succeeds");
    assert!(merged.merged);
    assert!(!merged.open);

    let calls = runner.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].args[..2], ["pr".to_string(), "view".to_string()]);
    assert_eq!(
        calls[1].args,
        [
            "pr",
            "merge",
            "2",
            "--repo",
            "Zane-/bridge",
            "--squash",
            "--match-head-commit",
            MERGE_SHA,
        ]
        .map(str::to_string)
    );
    assert!(
        !calls[1]
            .args
            .iter()
            .any(|a| a == "--admin" || a == "--delete-branch")
    );
}

#[tokio::test]
async fn github_merge_pr_refuses_moved_head_drafts_closed_and_short_shas_without_merging() {
    let other = "0".repeat(40);
    for (label, view) in [
        ("moved head", pr_state_json("OPEN", &other, false)),
        ("draft", pr_state_json("OPEN", MERGE_SHA, true)),
        ("closed", pr_state_json("CLOSED", MERGE_SHA, false)),
        ("merged", pr_state_json("MERGED", MERGE_SHA, false)),
    ] {
        let runner = FakeCommandRunner::new(vec![Ok(ok_out(view))]);
        let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());
        let err = bridge
            .merge_pr("Zane-/bridge", 2, MERGE_SHA, PrMergeMethod::Merge)
            .await
            .expect_err(label);
        assert!(matches!(err, BridgeError::Conflict(_)), "{label}: {err}");
        assert_eq!(
            runner.calls().len(),
            1,
            "{label}: must not reach gh pr merge"
        );
    }

    let runner = FakeCommandRunner::new(Vec::new());
    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());
    let err = bridge
        .merge_pr("Zane-/bridge", 2, "e413050", PrMergeMethod::Merge)
        .await
        .expect_err("short sha");
    assert!(matches!(err, BridgeError::InvalidInput(_)));
    assert_eq!(runner.calls().len(), 0);
}

#[tokio::test]
async fn github_pr_state_populates_checks_status_and_count() {
    let cases = [
        (
            "green checks",
            serde_json::json!([
                {"__typename": "CheckRun", "name": "ci / test", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"__typename": "StatusContext", "context": "lint", "state": "SUCCESS"}
            ]),
            Some("green"),
            2usize,
        ),
        (
            "pending checks",
            serde_json::json!([
                {"__typename": "CheckRun", "name": "ci / test", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"__typename": "CheckRun", "name": "ci / build", "status": "IN_PROGRESS", "conclusion": null}
            ]),
            Some("pending"),
            2usize,
        ),
        (
            "failed checks",
            serde_json::json!([
                {"__typename": "CheckRun", "name": "ci / test", "status": "COMPLETED", "conclusion": "FAILURE"},
                {"__typename": "CheckRun", "name": "ci / build", "status": "IN_PROGRESS", "conclusion": null}
            ]),
            Some("failed"),
            2usize,
        ),
        ("empty rollup", serde_json::json!([]), None, 0usize),
        ("null rollup", serde_json::Value::Null, None, 0usize),
    ];

    for (label, rollup, expected_status, expected_count) in cases {
        let payload = serde_json::json!({
            "number": 7,
            "state": "OPEN",
            "mergedAt": null,
            "headRefOid": MERGE_SHA,
            "isDraft": false,
            "headRefName": "feat/checks",
            "body": "",
            "statusCheckRollup": rollup,
        })
        .to_string();
        let runner = FakeCommandRunner::new(vec![Ok(ok_out(payload))]);
        let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());

        let state = bridge.pr_state("acme/widget", 7).await.expect(label);
        assert_eq!(state.checks_status.as_deref(), expected_status, "{label}");
        assert_eq!(state.checks_count, expected_count, "{label}");

        let calls = runner.calls();
        assert_eq!(calls.len(), 1, "{label}");
        let json_flag_idx = calls[0]
            .args
            .iter()
            .position(|a| a == "--json")
            .expect("--json flag");
        assert!(
            calls[0].args[json_flag_idx + 1].contains("statusCheckRollup"),
            "{label}: expected statusCheckRollup in --json fields"
        );
    }
}

#[tokio::test]
async fn system_runner_reads_are_capped_and_report_failures() {
    use bridge_connectors::{CommandRunner, SystemGhRunner};

    let sh = |script: &str| vec!["-c".to_string(), script.to_string()];
    let runner = SystemGhRunner::new();

    // `yes` never exits by itself, so this only finishes if the cap stops it.
    let capped = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_read("yes", &[], 100_000),
    )
    .await
    .expect("capped read must stop the command")
    .expect("run yes");
    assert!(capped.is_success());
    assert_eq!(capped.stdout.len(), 100_000);

    let short = runner
        .run_read("sh", &sh("printf out; printf err >&2"), 100)
        .await
        .expect("run sh");
    assert!(short.is_success());
    assert_eq!(
        (short.stdout.as_str(), short.stderr.as_str()),
        ("out", "err")
    );

    let failed = runner
        .run_read("sh", &sh("printf nope >&2; exit 3"), 100)
        .await
        .expect("run sh");
    assert_eq!(failed.status_code, 3);
    assert_eq!(failed.stderr, "nope");
}

#[tokio::test]
async fn system_runner_kills_a_read_that_times_out() {
    use bridge_connectors::{CommandRunner, SystemGhRunner};

    let pid_file =
        std::env::temp_dir().join(format!("bridge-gh-read-timeout-{}", std::process::id()));
    let _ = std::fs::remove_file(&pid_file);
    let args = vec![
        "-c".to_string(),
        "echo $$ > \"$0\"; exec sleep 60".to_string(),
        pid_file.to_string_lossy().into_owned(),
    ];
    let runner = SystemGhRunner::new();
    let started = async {
        loop {
            let pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break pid.trim().to_string();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    // Dropping the read once the command is running is what a timeout does.
    let pid = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::select! {
            pid = started => Some(pid),
            _ = runner.run_read("sh", &args, 100) => None,
        }
    })
    .await
    .expect("command must start")
    .expect("command must not end by itself");
    let _ = std::fs::remove_file(&pid_file);

    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run kill")
            .success()
    };
    let mut running = alive();
    for _ in 0..500 {
        if !running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        running = alive();
    }
    assert!(!running, "process {pid} outlived its dropped read");
}

#[tokio::test]
async fn create_branch_from_base_creates_cleanly_and_never_overwrites() {
    use bridge_connectors::SystemGhRunner;
    use std::fs;
    use std::process::Command as StdCommand;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let make_dir = |label: &str| {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bridge-gh-branch-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir temp");
        dir
    };
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@bridge.local")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@bridge.local")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let origin = make_dir("origin");
    let repo = make_dir("repo");
    git(&origin, &["init", "--bare", "-b", "main"]);
    git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "hi\n").expect("write readme");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-u", "origin", "main"]);

    let bridge = GitHubBridge::new(InMemoryStore::new(), Arc::new(SystemGhRunner::new()));

    // Rejects non-bridge/* branches.
    let bad = bridge.create_branch_from_base(&repo, "main", "main").await;
    assert!(matches!(bad, Err(BridgeError::InvalidInput(_))));

    // Creates a fresh bridge/<agent>/<name> branch off origin/main.
    let created = bridge
        .create_branch_from_base(&repo, "bridge/opus-mac/fresh-branch", "main")
        .await
        .expect("create branch");
    assert_eq!(created.branch, "bridge/opus-mac/fresh-branch");
    assert_eq!(created.base, "origin/main");
    assert!(bridge_connectors::is_full_sha(&created.base_sha));

    // Refuses to overwrite or force-reset an existing branch.
    let dup = bridge
        .create_branch_from_base(&repo, "bridge/opus-mac/fresh-branch", "main")
        .await;
    assert!(matches!(dup, Err(BridgeError::Conflict(_))));

    let _ = fs::remove_dir_all(&origin);
    let _ = fs::remove_dir_all(&repo);
}

#[tokio::test]
async fn github_sync_keeps_githubs_last_definite_answer_on_conflicts() {
    let listing = |head: &str, mergeable: &str| {
        Ok(ok_out(format!(
            r#"[{{"number": 7, "title": "T", "url": "https://github.com/org/penny/pull/7",
                "headRefName": "task/x", "headRefOid": "{head}", "isDraft": false, "body": "B",
                "statusCheckRollup": [], "comments": [], "reviews": [],
                "mergeable": "{mergeable}", "isCrossRepository": false}}]"#
        )))
    };
    let steps = [
        ("aaaa1111", "UNKNOWN", None, 0),
        ("aaaa1111", "CONFLICTING", Some(true), 1),
        ("aaaa1111", "CONFLICTING", Some(true), 0),
        ("bbbb2222", "UNKNOWN", Some(true), 1),
        ("bbbb2222", "MERGEABLE", Some(false), 1),
        ("bbbb2222", "UNKNOWN", Some(false), 0),
        ("bbbb2222", "CONFLICTING", Some(true), 1),
    ];
    let mut outputs: Vec<_> = steps.iter().map(|s| listing(s.0, s.1)).collect();
    // Then the PR is gone from the open list because it merged.
    outputs.push(Ok(ok_out("[]".to_string())));
    outputs.push(Ok(ok_out(
        r#"[{"number": 7, "mergedAt": "2026-12-29T00:00:00Z", "headRefOid": "bbbb2222"}]"#
            .to_string(),
    )));
    let store = InMemoryStore::new();
    let bridge = GitHubBridge::new(store.clone(), FakeCommandRunner::new(outputs));

    for (step, (_, _, conflicts, updated)) in steps.into_iter().enumerate() {
        let report = bridge
            .sync_open_prs("penny", "org/penny", None)
            .await
            .unwrap();
        let item = store.find_item_by_pr("penny", 7).await.unwrap().unwrap();
        assert_eq!(item.has_conflicts, conflicts, "step {step}");
        assert_eq!(report.updated, updated, "step {step}");
    }

    bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    let item = store.find_item_by_pr("penny", 7).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Merged);
    assert_eq!(item.has_conflicts, Some(false));
}

#[tokio::test]
async fn create_pr_with_draft_false_marks_existing_draft_pr_ready() {
    let existing_draft = ok_out(
        r#"[{
            "number": 12,
            "url": "https://github.com/org/demo/pull/12",
            "headRefName": "bridge/opus-mac/item-1",
            "baseRefName": "main",
            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "isDraft": true
        }]"#
        .to_string(),
    );
    let runner = FakeCommandRunner::new(vec![Ok(existing_draft), Ok(ok_out(String::new()))]);
    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());

    let pr = bridge
        .create_pr(
            "org/demo",
            "bridge/opus-mac/item-1",
            "main",
            "Ready PR",
            "Body",
            false,
        )
        .await
        .expect("mark existing draft ready");
    assert_eq!(pr.pr_number, 12);
    assert!(!pr.is_draft);
    assert!(!pr.created);

    let calls = runner.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].program, "gh");
    assert_eq!(
        calls[1].args,
        vec![
            "pr".to_string(),
            "ready".to_string(),
            "12".to_string(),
            "--repo".to_string(),
            "org/demo".to_string(),
        ]
    );
}
