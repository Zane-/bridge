//! Server-side cross-model review outcome & mark computation for exact `head_sha`.

use std::collections::BTreeMap;

use bridge_core::{ItemStatus, ReviewRecord, ReviewVerdict, WorkItem};
use serde::{Deserialize, Serialize};

/// Blocking-priority sort bucket for the Reviews queue.
///
/// Ordered from most urgent blocker to ready-to-merge:
/// `NeedsZane` -> `NeedsReviewer` -> `NeedsAuthor` -> `Running` -> `Ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBucket {
    /// Blocked or explicitly waiting on operator decision.
    NeedsZane = 0,
    /// Needs a cross-model reviewer (fresh PR or new head after prior review).
    NeedsReviewer = 1,
    /// Reviewer requested changes or checks failed; author must respond.
    NeedsAuthor = 2,
    /// Checks running or active draft work in progress.
    Running = 3,
    /// Cross-model approved on exact `head_sha` with passing/absent checks.
    Ready = 4,
}

impl ReviewBucket {
    /// Numeric priority rank (`0` highest urgency .. `4` ready).
    #[must_use]
    pub const fn rank(self) -> u8 {
        self as u8
    }
}

/// Visual state for one fixed mark (`Neon`, `Tuppence`, or `Checks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkState {
    /// Approved or checks passing.
    Approved,
    /// Changes requested or checks failing.
    ChangesRequested,
    /// Commented without formal approval.
    Commented,
    /// Waiting for reviewer or checks pending.
    Waiting,
    /// Verdict applies to an older commit SHA (`old head`).
    Stale,
    /// This model/agent is the author of the PR.
    Author,
    /// Checks are currently running.
    Running,
    /// Checks failed.
    Failed,
    /// No checks reported.
    None,
}

/// One labeled mark rendered on the Reviews row (`icon + word`, never color alone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMark {
    /// Semantic state driving icon selection and subtle tint.
    pub state: MarkState,
    /// Plain-English label (e.g. `"Approved"`, `"Old head"`, `"Waiting"`, `"Passing"`).
    pub label: String,
    /// `true` when this verdict was recorded against an older or unverified `head_sha`.
    pub stale: bool,
}

/// Fixed-order three-mark summary (`Neon`, `Tuppence`, `Checks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMarks {
    /// Neon (Gemini / Antigravity) mark.
    pub neon: ReviewMark,
    /// Tuppence (Claude / Opus) mark.
    pub tuppence: ReviewMark,
    /// CI / presubmit checks mark.
    pub checks: ReviewMark,
}

/// Server-computed review outcome for a [`WorkItem`] at its exact current `head_sha`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// Plain-English status line (e.g. `"Ready to merge"`, `"Waiting for Neon"`, `"New head, review again"`).
    pub review_status: String,
    /// Blocking sort bucket (`needs_zane`, `needs_reviewer`, `needs_author`, `running`, `ready`).
    pub review_bucket: ReviewBucket,
    /// Fixed-order Neon / Tuppence / Checks marks.
    pub review_marks: ReviewMarks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewerSlot {
    Neon,
    Tuppence,
    Other,
}

fn classify_slot(model: Option<&str>, id: &str) -> ReviewerSlot {
    let probe = format!("{} {}", model.unwrap_or_default(), id).to_ascii_lowercase();
    if probe.contains("neon") || probe.contains("gemini") || probe.contains("antigravity") {
        ReviewerSlot::Neon
    } else if probe.contains("tuppence")
        || probe.contains("opus")
        || probe.contains("claude")
        || probe.contains("sonnet")
        || probe.contains("haiku")
    {
        ReviewerSlot::Tuppence
    } else {
        ReviewerSlot::Other
    }
}

fn is_cross_model_eligible(
    author_slot: ReviewerSlot,
    author_id: &str,
    review: &ReviewRecord,
) -> bool {
    let reviewer_slot = classify_slot(review.reviewer_model.as_deref(), &review.reviewer_id);
    match author_slot {
        ReviewerSlot::Neon => reviewer_slot != ReviewerSlot::Neon,
        ReviewerSlot::Tuppence => reviewer_slot != ReviewerSlot::Tuppence,
        ReviewerSlot::Other => !review
            .reviewer_id
            .trim()
            .eq_ignore_ascii_case(author_id.trim()),
    }
}

fn reviewer_key(review: &ReviewRecord) -> String {
    match classify_slot(review.reviewer_model.as_deref(), &review.reviewer_id) {
        ReviewerSlot::Neon => "slot:neon".to_string(),
        ReviewerSlot::Tuppence => "slot:tuppence".to_string(),
        ReviewerSlot::Other => format!("id:{}", review.reviewer_id.trim().to_ascii_lowercase()),
    }
}

fn compute_checks_mark(checks_status: Option<&str>) -> ReviewMark {
    let normalized = checks_status
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    match normalized.as_deref() {
        Some("green" | "passing" | "pass" | "success") => ReviewMark {
            state: MarkState::Approved,
            label: "Passing".to_string(),
            stale: false,
        },
        Some("failed" | "failing" | "failure" | "error") => ReviewMark {
            state: MarkState::Failed,
            label: "Failed".to_string(),
            stale: false,
        },
        Some(_) => ReviewMark {
            state: MarkState::Running,
            label: "Running".to_string(),
            stale: false,
        },
        None => ReviewMark {
            state: MarkState::None,
            label: "No checks".to_string(),
            stale: false,
        },
    }
}

fn latest_review_for_slot<'a>(
    reviews: &'a [ReviewRecord],
    slot: ReviewerSlot,
    current_sha: Option<&str>,
) -> Option<&'a ReviewRecord> {
    let slot_reviews: Vec<(usize, &ReviewRecord)> = reviews
        .iter()
        .enumerate()
        .filter(|(_, r)| classify_slot(r.reviewer_model.as_deref(), &r.reviewer_id) == slot)
        .collect();

    if let Some(sha) = current_sha {
        let exact = slot_reviews
            .iter()
            .copied()
            .filter(|(_, r)| r.head_sha.trim().eq_ignore_ascii_case(sha))
            .max_by(|(a_idx, a), (b_idx, b)| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a_idx.cmp(b_idx))
            });
        if let Some((_, rev)) = exact {
            return Some(rev);
        }
    }

    slot_reviews
        .into_iter()
        .max_by(|(a_idx, a), (b_idx, b)| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a_idx.cmp(b_idx))
        })
        .map(|(_, rev)| rev)
}

fn compute_slot_mark(
    slot: ReviewerSlot,
    author_slot: ReviewerSlot,
    head_sha: Option<&str>,
    latest: Option<&ReviewRecord>,
) -> ReviewMark {
    // Author slot always stays "Author" — same-family self-reviews never overwrite it.
    if author_slot == slot {
        return ReviewMark {
            state: MarkState::Author,
            label: "Author".to_string(),
            stale: false,
        };
    }

    let Some(review) = latest else {
        return ReviewMark {
            state: MarkState::Waiting,
            label: "Waiting".to_string(),
            stale: false,
        };
    };

    let current_sha = head_sha.map(str::trim).filter(|s| !s.is_empty());
    let matches_exact_head =
        current_sha.is_some_and(|sha| sha.eq_ignore_ascii_case(review.head_sha.trim()));
    if !matches_exact_head {
        return ReviewMark {
            state: MarkState::Stale,
            label: "Old head".to_string(),
            stale: true,
        };
    }

    match review.verdict {
        ReviewVerdict::Approved => ReviewMark {
            state: MarkState::Approved,
            label: "Approved".to_string(),
            stale: false,
        },
        ReviewVerdict::ChangesRequested => ReviewMark {
            state: MarkState::ChangesRequested,
            label: "Changes".to_string(),
            stale: false,
        },
        ReviewVerdict::Commented => ReviewMark {
            state: MarkState::Commented,
            label: "Commented".to_string(),
            stale: false,
        },
    }
}

/// Computes the exact-`head_sha` plain-English review outcome, sort bucket, and fixed marks.
#[must_use]
pub fn compute_review_summary(item: &WorkItem, reviews: &[ReviewRecord]) -> ReviewSummary {
    let author_slot = classify_slot(item.author_model.as_deref(), &item.author_id);
    let head_sha = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let neon_latest = latest_review_for_slot(reviews, ReviewerSlot::Neon, head_sha);
    let tuppence_latest = latest_review_for_slot(reviews, ReviewerSlot::Tuppence, head_sha);

    let neon_mark = compute_slot_mark(ReviewerSlot::Neon, author_slot, head_sha, neon_latest);
    let tuppence_mark = compute_slot_mark(
        ReviewerSlot::Tuppence,
        author_slot,
        head_sha,
        tuppence_latest,
    );
    let checks_mark = compute_checks_mark(item.checks_status.as_deref());

    // Only opposite-family / non-self reviews count toward cross-model review status.
    let eligible_reviews: Vec<(usize, &ReviewRecord)> = reviews
        .iter()
        .enumerate()
        .filter(|(_, r)| is_cross_model_eligible(author_slot, &item.author_id, r))
        .collect();

    // When `head_sha` is missing/empty, exact-head matching is impossible: current_reviews is empty.
    let mut latest_current_by_reviewer: BTreeMap<String, (usize, &ReviewRecord)> = BTreeMap::new();
    if let Some(sha) = head_sha {
        for &(idx, rev) in &eligible_reviews {
            if !rev.head_sha.trim().eq_ignore_ascii_case(sha) {
                continue;
            }
            let key = reviewer_key(rev);
            let replace =
                latest_current_by_reviewer
                    .get(&key)
                    .is_none_or(|&(existing_idx, existing)| {
                        (rev.created_at.as_str(), idx)
                            > (existing.created_at.as_str(), existing_idx)
                    });
            if replace {
                latest_current_by_reviewer.insert(key, (idx, rev));
            }
        }
    }

    let has_current_approval = latest_current_by_reviewer
        .values()
        .any(|(_, r)| r.verdict == ReviewVerdict::Approved);
    let has_current_changes = latest_current_by_reviewer
        .values()
        .any(|(_, r)| r.verdict == ReviewVerdict::ChangesRequested);
    let has_stale_head =
        head_sha.is_some() && !eligible_reviews.is_empty() && latest_current_by_reviewer.is_empty();

    let (review_status, review_bucket) = if item.status == ItemStatus::Merged {
        ("Merged".to_string(), ReviewBucket::Ready)
    } else if item.status == ItemStatus::Closed {
        ("Closed".to_string(), ReviewBucket::Ready)
    } else if item.status == ItemStatus::Blocked {
        ("Needs Zane".to_string(), ReviewBucket::NeedsZane)
    } else if head_sha.is_none() {
        ("No head SHA".to_string(), ReviewBucket::NeedsReviewer)
    } else if has_stale_head {
        (
            "New head, review again".to_string(),
            ReviewBucket::NeedsReviewer,
        )
    } else if has_current_changes
        || (item.status == ItemStatus::ChangesRequested && !has_current_approval)
    {
        ("Changes requested".to_string(), ReviewBucket::NeedsAuthor)
    } else if checks_mark.state == MarkState::Failed {
        ("Checks failed".to_string(), ReviewBucket::NeedsAuthor)
    } else if has_current_approval {
        if checks_mark.state == MarkState::Running {
            ("Checks running".to_string(), ReviewBucket::Running)
        } else {
            ("Ready to merge".to_string(), ReviewBucket::Ready)
        }
    } else if item.status == ItemStatus::InProgress && checks_mark.state == MarkState::Running {
        ("Checks running".to_string(), ReviewBucket::Running)
    } else {
        let waiting = match author_slot {
            ReviewerSlot::Tuppence => "Waiting for Neon",
            ReviewerSlot::Neon => "Waiting for Tuppence",
            ReviewerSlot::Other => {
                if neon_mark.state == MarkState::Waiting {
                    "Waiting for Neon"
                } else {
                    "Waiting for Tuppence"
                }
            }
        };
        (waiting.to_string(), ReviewBucket::NeedsReviewer)
    };

    ReviewSummary {
        review_status,
        review_bucket,
        review_marks: ReviewMarks {
            neon: neon_mark,
            tuppence: tuppence_mark,
            checks: checks_mark,
        },
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::{ItemKind, ItemStatus, Priority, ReviewRecord, ReviewVerdict, WorkItem};

    use super::{MarkState, ReviewBucket, compute_review_summary};

    fn sample_pr(author_id: &str, author_model: &str, status: ItemStatus) -> WorkItem {
        WorkItem {
            id: "pr-1".to_string(),
            project_slug: "penny".to_string(),
            external_id: Some("GH-1524".to_string()),
            title: "Fix OMS hedge accounting".to_string(),
            kind: ItemKind::Pr,
            status,
            priority: Priority::P1,
            description: String::new(),
            author_id: author_id.to_string(),
            author_model: Some(author_model.to_string()),
            assignee_id: None,
            claimed_at: None,
            lease_expires_at: None,
            lease_note: None,
            pr_number: Some(1524),
            pr_url: Some("https://github.com/Zane-/penny/pull/1524".to_string()),
            branch: Some("fix/oms".to_string()),
            head_sha: Some("1234567890abcdef".to_string()),
            checks_status: Some("passing".to_string()),
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            created_at: "2026-12-25T20:00:00Z".to_string(),
            updated_at: "2026-12-25T21:00:00Z".to_string(),
        }
    }

    fn sample_review(
        id: &str,
        reviewer_id: &str,
        reviewer_model: &str,
        sha: &str,
        verdict: ReviewVerdict,
        created_at: &str,
    ) -> ReviewRecord {
        ReviewRecord {
            id: id.to_string(),
            item_id: "pr-1".to_string(),
            reviewer_id: reviewer_id.to_string(),
            reviewer_model: Some(reviewer_model.to_string()),
            head_sha: sha.to_string(),
            verdict,
            summary: "Summary".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
            created_at: created_at.to_string(),
        }
    }

    #[test]
    fn waiting_for_opposite_cross_model_reviewer() {
        let tuppence_pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::InReview);
        let summary = compute_review_summary(&tuppence_pr, &[]);
        assert_eq!(summary.review_status, "Waiting for Neon");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.neon.state, MarkState::Waiting);
        assert_eq!(summary.review_marks.tuppence.state, MarkState::Author);
        assert_eq!(summary.review_marks.checks.label, "Passing");

        let neon_pr = sample_pr("neon-mac", "gemini-3-pro", ItemStatus::InReview);
        let summary2 = compute_review_summary(&neon_pr, &[]);
        assert_eq!(summary2.review_status, "Waiting for Tuppence");
        assert_eq!(summary2.review_marks.neon.state, MarkState::Author);
        assert_eq!(summary2.review_marks.tuppence.state, MarkState::Waiting);
    }

    #[test]
    fn ready_to_merge_and_checks_running_on_exact_head() {
        let mut pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::Approved);
        let rev = sample_review(
            "r1",
            "neon-mac",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let ready = compute_review_summary(&pr, std::slice::from_ref(&rev));
        assert_eq!(ready.review_status, "Ready to merge");
        assert_eq!(ready.review_bucket, ReviewBucket::Ready);
        assert_eq!(ready.review_marks.neon.label, "Approved");
        assert!(!ready.review_marks.neon.stale);

        pr.checks_status = Some("pending".to_string());
        let running = compute_review_summary(&pr, &[rev]);
        assert_eq!(running.review_status, "Checks running");
        assert_eq!(running.review_bucket, ReviewBucket::Running);
        assert_eq!(running.review_marks.checks.label, "Running");
    }

    #[test]
    fn old_head_turns_mark_stale_and_requests_rereview() {
        let pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::InReview);
        let stale_rev = sample_review(
            "r1",
            "neon-mac",
            "gemini-3-pro",
            "00000000oldhead0",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[stale_rev]);
        assert_eq!(summary.review_status, "New head, review again");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.neon.state, MarkState::Stale);
        assert_eq!(summary.review_marks.neon.label, "Old head");
        assert!(summary.review_marks.neon.stale);
    }

    #[test]
    fn null_head_sha_never_marks_ready_to_merge_and_marks_prior_reviews_old_head() {
        let mut pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::Approved);
        pr.head_sha = None;
        let rev = sample_review(
            "r1",
            "neon-mac",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[rev]);
        assert_ne!(summary.review_status, "Ready to merge");
        assert_eq!(summary.review_status, "No head SHA");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.neon.state, MarkState::Stale);
        assert_eq!(summary.review_marks.neon.label, "Old head");
        assert!(summary.review_marks.neon.stale);
    }

    #[test]
    fn latest_verdict_per_reviewer_on_same_sha_supersedes_earlier_verdict() {
        let pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::Approved);
        let first = sample_review(
            "r1",
            "neon-mac",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T21:05:00Z",
        );
        let second = sample_review(
            "r2",
            "neon-mac",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:15:00Z",
        );
        let summary = compute_review_summary(&pr, &[first, second]);
        assert_eq!(summary.review_status, "Ready to merge");
        assert_eq!(summary.review_bucket, ReviewBucket::Ready);
        assert_eq!(summary.review_marks.neon.state, MarkState::Approved);
    }

    #[test]
    fn same_family_self_approval_never_marks_ready_or_overwrites_author() {
        let pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::InReview);
        let self_rev = sample_review(
            "r1",
            "claude-cloud",
            "claude-sonnet-4-6",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[self_rev]);
        assert_eq!(summary.review_status, "Waiting for Neon");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.tuppence.state, MarkState::Author);
        assert_eq!(summary.review_marks.tuppence.label, "Author");
        assert_eq!(summary.review_marks.neon.state, MarkState::Waiting);
    }

    #[test]
    fn changes_requested_and_blocked_bucket_ordering() {
        let pr = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::ChangesRequested);
        let rev = sample_review(
            "r1",
            "neon-mac",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[rev]);
        assert_eq!(summary.review_status, "Changes requested");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsAuthor);
        assert_eq!(summary.review_marks.neon.state, MarkState::ChangesRequested);

        let blocked = sample_pr("opus-mac", "claude-opus-4-6", ItemStatus::Blocked);
        let blocked_summary = compute_review_summary(&blocked, &[]);
        assert_eq!(blocked_summary.review_status, "Needs Zane");
        assert_eq!(blocked_summary.review_bucket, ReviewBucket::NeedsZane);
        assert!(blocked_summary.review_bucket.rank() < summary.review_bucket.rank());
    }

    #[test]
    fn exact_head_review_wins_over_older_head_even_with_same_timestamp() {
        let pr = sample_pr("opus-mac", "Claude", ItemStatus::Approved);
        // Simulate burst GitHub sync importing an older-head review and a current-head review
        // in the same millisecond (with an intentionally lexicographically larger ID on the old review).
        let stale = sample_review(
            "zzzz-old",
            "neon-mac",
            "Gemini Neon",
            "0000oldhead",
            ReviewVerdict::ChangesRequested,
            "2026-12-26T08:00:00.123Z",
        );
        let current = sample_review(
            "0000-cur",
            "neon-mac",
            "Gemini Neon",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-26T08:00:00.123Z",
        );

        let summary = compute_review_summary(&pr, &[stale, current]);
        assert_eq!(summary.review_status, "Ready to merge");
        assert_eq!(summary.review_bucket, ReviewBucket::Ready);
        assert_eq!(summary.review_marks.neon.state, MarkState::Approved);
        assert_eq!(summary.review_marks.neon.label, "Approved");
        assert!(!summary.review_marks.neon.stale);
    }

    #[test]
    fn merged_and_closed_items_report_terminal_status() {
        let mut merged = sample_pr("opus-mac", "Claude", ItemStatus::Merged);
        let approved = sample_review(
            "r1",
            "neon-mac",
            "Gemini Neon",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-26T09:00:00Z",
        );
        let summary = compute_review_summary(&merged, &[approved]);
        assert_eq!(summary.review_status, "Merged");
        assert_eq!(summary.review_bucket, ReviewBucket::Ready);
        assert_eq!(summary.review_marks.neon.state, MarkState::Approved);
        assert_eq!(summary.review_marks.tuppence.state, MarkState::Author);

        // Even with missing head_sha or unreviewed history, merged/closed never claims
        // "Ready to merge" or "Waiting for Neon".
        merged.head_sha = None;
        let merged_no_sha = compute_review_summary(&merged, &[]);
        assert_eq!(merged_no_sha.review_status, "Merged");
        assert_eq!(merged_no_sha.review_bucket, ReviewBucket::Ready);

        let closed = sample_pr("neon-mac", "Gemini Neon", ItemStatus::Closed);
        let closed_summary = compute_review_summary(&closed, &[]);
        assert_eq!(closed_summary.review_status, "Closed");
        assert_eq!(closed_summary.review_bucket, ReviewBucket::Ready);
    }
}
