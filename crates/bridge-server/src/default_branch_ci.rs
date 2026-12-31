//! Default-branch CI watcher sync, cache freshness, and deduped `#general` alerts.

use bridge_connectors::GitHubBridge;
use bridge_core::{
    AgentRole, BridgeStore, ChecksStatusClass, DefaultBranchChecks, ItemFilter, ItemKind,
    ItemStatus, MessageSource, PostMessage, SYSTEM_AUTHOR_ID, WorkItem, classify_checks_status,
    now_utc, parse_timestamp,
};
use jiff::SignedDuration;
use tracing::warn;

use crate::autopilot_health::{is_valid_mention_handle, resolve_item_author_handle};
use crate::autopilots::sanitize_untrusted_snippet;
use crate::hooks::BridgeRuntimeStatus;

/// Cache TTL for live default-branch CI checks queried during `bridge_pr_merge`.
pub(crate) const DEFAULT_BRANCH_CHECKS_CACHE_TTL_SECS: i64 = 60;

/// Normalizes a project's configured default branch, falling back to `"main"` when blank.
pub(crate) fn normalize_default_branch(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "main".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns `true` when `checks` matches `expected_branch` and was recorded within the cache TTL.
pub(crate) fn is_fresh_default_branch_checks(
    checks: &DefaultBranchChecks,
    expected_branch: &str,
) -> bool {
    if checks.branch.trim() != expected_branch.trim() {
        return false;
    }
    let Some(checked_at) = checks.checked_at.as_deref() else {
        return false;
    };
    let Ok(ts) = parse_timestamp(checked_at) else {
        return false;
    };
    let age = now_utc().duration_since(ts);
    age >= SignedDuration::ZERO
        && age <= SignedDuration::from_secs(DEFAULT_BRANCH_CHECKS_CACHE_TTL_SECS)
}

/// Extracts a pull request number from standard GitHub squash-merge (`... (#123)`) or
/// merge-commit (`Merge pull request #123 from ...`) first-line summaries.
pub(crate) fn extract_pr_number_from_commit_summary(summary: &str) -> Option<u64> {
    let trimmed = summary.trim();
    if let Some(without_paren) = trimmed.strip_suffix(')')
        && let Some((_, digits)) = without_paren.rsplit_once("(#")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && let Ok(num) = digits.parse::<u64>()
        && num > 0
    {
        return Some(num);
    }
    if let Some(rest) = trimmed.strip_prefix("Merge pull request #") {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty()
            && let Ok(num) = digits.parse::<u64>()
            && num > 0
        {
            return Some(num);
        }
    }
    None
}

fn short_sha(sha: &str) -> String {
    sha.trim().chars().take(7).collect()
}

fn defang_branch(raw: &str) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let defanged = single_line.replace('@', "@\u{200B}").replace('`', "'");
    if defanged.is_empty() {
        "main".to_string()
    } else {
        defanged
    }
}

async fn is_alert_mention_allowed(store: &dyn BridgeStore, project_slug: &str) -> bool {
    if store
        .get_dispatch_control()
        .await
        .is_ok_and(|control| control.paused)
    {
        return false;
    }
    let project_disabled = store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|row| row.project_slug.eq_ignore_ascii_case(project_slug))
        .is_some_and(|row| row.enabled == Some(false));
    !project_disabled
}

async fn find_breaking_pr_item(
    store: &dyn BridgeStore,
    project_slug: &str,
    checks: &DefaultBranchChecks,
) -> (Option<u64>, Option<WorkItem>) {
    let parsed_pr = checks
        .commit_summary
        .as_deref()
        .and_then(extract_pr_number_from_commit_summary);
    if let Some(pr_num) = parsed_pr
        && let Ok(Some(item)) = store.find_item_by_pr(project_slug, pr_num).await
    {
        return (Some(pr_num), Some(item));
    }

    let sha = checks.sha.trim();
    if !sha.is_empty()
        && let Ok(merged) = store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                kind: Some(ItemKind::Pr),
                status: Some(ItemStatus::Merged),
                limit: Some(50),
                ..ItemFilter::default()
            })
            .await
        && let Some(item) = merged.into_iter().find(|item| {
            item.head_sha
                .as_deref()
                .is_some_and(|head| head.trim().eq_ignore_ascii_case(sha))
        })
    {
        let pr_num = item.pr_number.or(parsed_pr);
        return (pr_num, Some(item));
    }

    (parsed_pr, None)
}

fn format_red_alert_body(
    checks: &DefaultBranchChecks,
    breaking_pr: Option<u64>,
    breaking_item: Option<&WorkItem>,
    mention_target: Option<&str>,
    resolved_author: Option<&str>,
) -> String {
    let safe_branch = defang_branch(&checks.branch);
    let short = short_sha(&checks.sha);
    let safe_summary = checks
        .commit_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_untrusted_snippet(s, 140));

    let source_context = match (breaking_pr, safe_summary) {
        (Some(pr), Some(summary)) => format!(" (PR #{pr}: {summary})"),
        (Some(pr), None) => {
            if let Some(title) = breaking_item
                .map(|i| i.title.trim())
                .filter(|t| !t.is_empty())
            {
                format!(" (PR #{pr}: {})", sanitize_untrusted_snippet(title, 140))
            } else {
                format!(" (PR #{pr})")
            }
        }
        (None, Some(summary)) => format!(" (commit: {summary})"),
        (None, None) => String::new(),
    };

    let (prefix, paused_author_note) = match (mention_target, resolved_author) {
        (Some(handle), _) => (format!("@{handle} "), String::new()),
        (None, Some(handle)) => (String::new(), format!(" (author: {handle})")),
        (None, None) => (String::new(), String::new()),
    };

    let failed_line = if checks.failed_checks.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = checks
            .failed_checks
            .iter()
            .map(|name| sanitize_untrusted_snippet(name, 80))
            .collect();
        format!("\nFailed checks: {}.", names.join(", "))
    };

    format!(
        "{prefix}[Main CI Failed] `{safe_branch}` CI is failing @ {short}{source_context}{paused_author_note}.{failed_line}\nAuto-merge is paused until `{safe_branch}` turns green. Fix `{safe_branch}` or raise a human `merge_pr` approval card."
    )
}

fn format_green_recovery_body(checks: &DefaultBranchChecks) -> String {
    let safe_branch = defang_branch(&checks.branch);
    let short = short_sha(&checks.sha);
    format!("[Main CI Recovered] `{safe_branch}` CI is green @ {short}; auto-merge has resumed.")
}

async fn post_red_alert_once(
    store: &dyn BridgeStore,
    project_slug: &str,
    checks: &DefaultBranchChecks,
) {
    let external_ref = format!("main-ci-red:{project_slug}:{}", checks.sha);
    if store
        .message_exists_by_external_ref(MessageSource::System, &external_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }

    let (breaking_pr, breaking_item) = find_breaking_pr_item(store, project_slug, checks).await;
    let agents = store.list_agents().await.unwrap_or_default();
    let resolved_author = breaking_item
        .as_ref()
        .and_then(|item| resolve_item_author_handle(&agents, item))
        .filter(|handle| is_valid_mention_handle(handle));
    let mention_target = if is_alert_mention_allowed(store, project_slug).await {
        resolved_author.clone()
    } else {
        None
    };

    let body = format_red_alert_body(
        checks,
        breaking_pr,
        breaking_item.as_ref(),
        mention_target.as_deref(),
        resolved_author.as_deref(),
    );
    let post = PostMessage {
        project_slug: project_slug.to_string(),
        channel: "general".to_string(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions: mention_target.into_iter().collect(),
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    if let Err(err) = store.post_message(post).await {
        warn!(
            project = project_slug,
            branch = %checks.branch,
            sha = %checks.sha,
            error = %err,
            "failed to post default-branch red CI alert"
        );
    }
}

async fn post_green_recovery_once(
    store: &dyn BridgeStore,
    project_slug: &str,
    checks: &DefaultBranchChecks,
) {
    let external_ref = format!("main-ci-green:{project_slug}:{}", checks.sha);
    if store
        .message_exists_by_external_ref(MessageSource::System, &external_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }

    let post = PostMessage {
        project_slug: project_slug.to_string(),
        channel: "general".to_string(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::ReadOnly),
        body: format_green_recovery_body(checks),
        mentions: Vec::new(),
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    if let Err(err) = store.post_message(post).await {
        warn!(
            project = project_slug,
            branch = %checks.branch,
            sha = %checks.sha,
            error = %err,
            "failed to post default-branch green CI recovery message"
        );
    }
}

/// Records the polled default-branch CI snapshot on `status` and posts deduped red/recovery
/// alerts to `#general` for `project_slug`.
pub(crate) async fn record_and_notify_default_branch_checks(
    store: &dyn BridgeStore,
    status: &BridgeRuntimeStatus,
    project_slug: &str,
    repo: &str,
    next: Option<DefaultBranchChecks>,
) -> Option<DefaultBranchChecks> {
    let slug = project_slug.trim();
    let (prev, had_unrecovered_failure) =
        status.record_github_main_checks_with_red_state(repo, next.clone());

    let Some(ref checks) = next else {
        return next;
    };
    match classify_checks_status(Some(&checks.status)) {
        ChecksStatusClass::Failed => {
            post_red_alert_once(store, slug, checks).await;
        }
        ChecksStatusClass::Green
            if had_unrecovered_failure
                || prev.as_ref().is_some_and(|p| {
                    classify_checks_status(Some(&p.status)) == ChecksStatusClass::Failed
                }) =>
        {
            post_green_recovery_once(store, slug, checks).await;
        }
        ChecksStatusClass::Green | ChecksStatusClass::Pending | ChecksStatusClass::Unknown => {}
    }

    next
}

/// Polls default-branch CI checks for `repo` at `default_branch`, updates runtime status, and
/// posts deduped red/recovery alerts to `#general`.
///
/// Never fails the caller's PR sync if the commit-status lookup errors: logs a warning and
/// returns the previously cached snapshot instead.
pub(crate) async fn sync_default_branch_checks(
    store: &dyn BridgeStore,
    bridge: &GitHubBridge,
    status: &BridgeRuntimeStatus,
    project_slug: &str,
    repo: &str,
    default_branch: &str,
) -> Option<DefaultBranchChecks> {
    let slug = project_slug.trim();
    let branch = normalize_default_branch(default_branch);
    let next = match bridge.default_branch_checks(repo, &branch).await {
        Ok(checks) => checks,
        Err(err) => {
            warn!(
                project = slug,
                repo,
                branch = %branch,
                error = %err,
                "failed to sync default-branch CI checks; keeping cached snapshot"
            );
            return status.cached_github_main_checks(repo);
        }
    };

    record_and_notify_default_branch_checks(store, status, slug, repo, next).await
}

#[cfg(test)]
mod tests {
    use bridge_core::{extract_mentions, format_timestamp};

    use super::*;

    #[test]
    fn extracts_pr_numbers_from_squash_and_merge_commit_summaries() {
        assert_eq!(
            extract_pr_number_from_commit_summary("Fix scheduler deadlock (#142)"),
            Some(142)
        );
        assert_eq!(
            extract_pr_number_from_commit_summary("feat(core): add parser (#7)  "),
            Some(7)
        );
        assert_eq!(
            extract_pr_number_from_commit_summary("Merge pull request #88 from org/fix-ci"),
            Some(88)
        );
        assert_eq!(extract_pr_number_from_commit_summary("plain commit"), None);
        assert_eq!(extract_pr_number_from_commit_summary("invalid (#0)"), None);
        assert_eq!(
            extract_pr_number_from_commit_summary("not a pr (#abc)"),
            None
        );
    }

    #[test]
    fn cache_freshness_respects_branch_and_60_second_ttl() {
        let now = now_utc();
        let fresh = DefaultBranchChecks {
            branch: "main".to_string(),
            sha: "a".repeat(40),
            status: "green".to_string(),
            failed_checks: Vec::new(),
            commit_summary: None,
            checked_at: Some(format_timestamp(now - SignedDuration::from_secs(30))),
        };
        assert!(is_fresh_default_branch_checks(&fresh, "main"));
        assert!(!is_fresh_default_branch_checks(&fresh, "develop"));

        let stale = DefaultBranchChecks {
            checked_at: Some(format_timestamp(now - SignedDuration::from_secs(61))),
            ..fresh.clone()
        };
        assert!(!is_fresh_default_branch_checks(&stale, "main"));

        let missing_ts = DefaultBranchChecks {
            checked_at: None,
            ..fresh
        };
        assert!(!is_fresh_default_branch_checks(&missing_ts, "main"));
    }

    #[test]
    fn red_alert_defangs_untrusted_mentions_and_respects_suppressed_mention() {
        let checks = DefaultBranchChecks {
            branch: "release@all".to_string(),
            sha: "abcdef1234567890abcdef1234567890abcdef12".to_string(),
            status: "failing".to_string(),
            failed_checks: vec!["ci @all".to_string(), "lint @opus-mac".to_string()],
            commit_summary: Some("Break build ping @all and @admin (#55)".to_string()),
            checked_at: None,
        };

        let body_paused = format_red_alert_body(&checks, Some(55), None, None, Some("neon-mac"));
        assert!(extract_mentions(&body_paused).is_empty(), "{body_paused}");
        assert!(body_paused.contains("PR #55"), "{body_paused}");
        assert!(body_paused.contains("abcdef1"), "{body_paused}");

        let body_active =
            format_red_alert_body(&checks, Some(55), None, Some("neon-mac"), Some("neon-mac"));
        assert_eq!(
            extract_mentions(&body_active),
            vec!["neon-mac".to_string()],
            "{body_active}"
        );
    }
}
