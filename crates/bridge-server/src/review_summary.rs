//! Server-side cross-model review outcome & mark computation for exact `head_sha`.

use std::collections::BTreeMap;

use bridge_core::{
    ItemStatus, ModelFamily, PrState, ReviewRecord, ReviewVerdict, WorkItem, known_model_family,
};
use serde::{Deserialize, Serialize};

/// Blocking-priority sort bucket for the Reviews queue.
///
/// Ordered from most urgent blocker to ready-to-merge:
/// `NeedsOwner` -> `NeedsReviewer` -> `NeedsAuthor` -> `Running` -> `Ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBucket {
    /// Blocked or explicitly waiting on operator decision.
    NeedsOwner = 0,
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

/// Visual state for one fixed mark (`Gemini`, `Claude`, or `Checks`).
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
    /// Exact commit SHA this mark was recorded against, when backed by a review record.
    #[serde(default)]
    pub reviewed_sha: Option<String>,
    /// Agent/user handle that produced this mark, when backed by a review record.
    #[serde(default)]
    pub reviewer_id: Option<String>,
    /// RFC 3339 timestamp of the verdict, when backed by a review record.
    #[serde(default)]
    pub reviewed_at: Option<String>,
    /// Number of structured findings attached to this verdict.
    #[serde(default)]
    pub findings_count: usize,
}

/// Fixed-order three-mark summary (`Gemini`, `Claude`, `Checks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMarks {
    /// Gemini (Google / Antigravity) mark.
    pub gemini: ReviewMark,
    /// Claude (Anthropic) mark.
    pub claude: ReviewMark,
    /// CI / presubmit checks mark.
    pub checks: ReviewMark,
}

/// Server-computed review outcome for a [`WorkItem`] at its exact current `head_sha`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// Plain-English status line (e.g. `"Ready to merge"`, `"Waiting for Gemini"`, `"New head, review again"`).
    pub review_status: String,
    /// Blocking sort bucket (`needs_owner`, `needs_reviewer`, `needs_author`, `running`, `ready`).
    pub review_bucket: ReviewBucket,
    /// Fixed-order Gemini / Claude / Checks marks.
    pub review_marks: ReviewMarks,
    /// Exact commit SHA that this summary is bound to.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// `true` when the item is a GitHub draft PR (`kind == Pr && status == InProgress`).
    #[serde(default)]
    pub is_draft: bool,
    /// `true` strictly when every merge gate passes on exact `head_sha` (approved + green checks + non-draft).
    #[serde(default)]
    pub merge_gate_passed: bool,
    /// Explicit plain-English blockers keeping the merge gate closed on `head_sha`.
    #[serde(default)]
    pub gate_blockers: Vec<String>,
    /// Next responsible actor (`"Gemini"`, `"Claude"`, `"Author"`, `"Owner"`, `"CI"`, or `"Merge ready"`).
    #[serde(default)]
    pub next_actor: Option<String>,
    /// Most recent eligible cross-model reviewed SHA (helps surface head-drift when `!= head_sha`).
    #[serde(default)]
    pub last_reviewed_sha: Option<String>,
    /// Findings nobody has marked fixed or dismissed, across every review of the item. A new head
    /// does not close them. Shown for information: it never holds the merge gate.
    #[serde(default)]
    pub open_findings: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewerSlot {
    Gemini,
    Claude,
    Other,
}

/// Display slot for the review summary marks. The recorded model decides when it maps to a
/// known vendor (shared [`known_model_family`] rules, so this never disagrees with the auto-merge
/// gate); otherwise the handle is used as a display-only hint (`gemini`, `claude`, ...).
fn classify_slot(model: Option<&str>, id: &str) -> ReviewerSlot {
    let slot_for = |family: ModelFamily| match family {
        ModelFamily::Google => ReviewerSlot::Gemini,
        ModelFamily::Anthropic => ReviewerSlot::Claude,
        ModelFamily::OpenAi => ReviewerSlot::Other,
    };
    if let Some(family) = model.and_then(known_model_family) {
        return slot_for(family);
    }
    let handle = id.trim().to_ascii_lowercase();
    known_model_family(&handle).map_or(ReviewerSlot::Other, slot_for)
}

fn is_cross_model_eligible(
    author_slot: ReviewerSlot,
    author_id: &str,
    review: &ReviewRecord,
) -> bool {
    let reviewer_slot = classify_slot(review.reviewer_model.as_deref(), &review.reviewer_id);
    match author_slot {
        ReviewerSlot::Gemini => reviewer_slot != ReviewerSlot::Gemini,
        ReviewerSlot::Claude => reviewer_slot != ReviewerSlot::Claude,
        ReviewerSlot::Other => !review
            .reviewer_id
            .trim()
            .eq_ignore_ascii_case(author_id.trim()),
    }
}

fn reviewer_key(review: &ReviewRecord) -> String {
    match classify_slot(review.reviewer_model.as_deref(), &review.reviewer_id) {
        ReviewerSlot::Gemini => "slot:gemini".to_string(),
        ReviewerSlot::Claude => "slot:claude".to_string(),
        ReviewerSlot::Other => format!("id:{}", review.reviewer_id.trim().to_ascii_lowercase()),
    }
}

fn empty_mark(state: MarkState, label: &str) -> ReviewMark {
    ReviewMark {
        state,
        label: label.to_string(),
        stale: false,
        reviewed_sha: None,
        reviewer_id: None,
        reviewed_at: None,
        findings_count: 0,
    }
}

fn short_sha_prefix(sha: &str) -> &str {
    let trimmed = sha.trim();
    let end = trimmed
        .char_indices()
        .nth(8)
        .map_or(trimmed.len(), |(idx, _)| idx);
    &trimmed[..end]
}

fn compute_checks_mark(checks_status: Option<&str>) -> ReviewMark {
    let normalized = checks_status
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    match normalized.as_deref() {
        Some("green" | "passing" | "pass" | "success") => {
            empty_mark(MarkState::Approved, "Passing")
        }
        Some("failed" | "failing" | "failure" | "error") => empty_mark(MarkState::Failed, "Failed"),
        Some(_) => empty_mark(MarkState::Running, "Running"),
        None => empty_mark(MarkState::None, "No checks"),
    }
}

/// Whether auto-merge ignores this verdict on the current head, because it was synced from GitHub
/// or predates Bridge recording where reviews came from. Change requests always count.
fn is_ignored_at_head(review: &ReviewRecord, head_sha: Option<&str>) -> bool {
    review.from_github_sync
        && review.verdict != ReviewVerdict::ChangesRequested
        && head_sha.is_some_and(|sha| sha.eq_ignore_ascii_case(review.head_sha.trim()))
}

fn latest_review_for_slot<'a>(
    reviews: &'a [ReviewRecord],
    slot: ReviewerSlot,
    current_sha: Option<&str>,
) -> Option<&'a ReviewRecord> {
    let slot_reviews: Vec<(usize, &ReviewRecord)> = reviews
        .iter()
        .enumerate()
        .filter(|(_, r)| !is_ignored_at_head(r, current_sha))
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
        return empty_mark(MarkState::Author, "Author");
    }

    let Some(review) = latest else {
        return empty_mark(MarkState::Waiting, "Waiting");
    };

    let current_sha = head_sha.map(str::trim).filter(|s| !s.is_empty());
    let matches_exact_head =
        current_sha.is_some_and(|sha| sha.eq_ignore_ascii_case(review.head_sha.trim()));
    let reviewed_sha = Some(review.head_sha.trim().to_string()).filter(|s| !s.is_empty());
    let reviewer_id = Some(review.reviewer_id.clone());
    let reviewed_at = Some(review.created_at.clone());
    let findings_count = review.findings.len();

    if !matches_exact_head {
        return ReviewMark {
            state: MarkState::Stale,
            label: "Old head".to_string(),
            stale: true,
            reviewed_sha,
            reviewer_id,
            reviewed_at,
            findings_count,
        };
    }

    let (state, label) = match review.verdict {
        ReviewVerdict::Approved => (MarkState::Approved, "Approved"),
        ReviewVerdict::ChangesRequested => (MarkState::ChangesRequested, "Changes"),
        ReviewVerdict::Commented => (MarkState::Commented, "Commented"),
    };
    ReviewMark {
        state,
        label: label.to_string(),
        stale: false,
        reviewed_sha,
        reviewer_id,
        reviewed_at,
        findings_count,
    }
}

fn expected_reviewer_name(author_slot: ReviewerSlot, gemini_mark: &ReviewMark) -> &'static str {
    match author_slot {
        ReviewerSlot::Claude => "Gemini",
        ReviewerSlot::Gemini => "Claude",
        ReviewerSlot::Other => {
            if gemini_mark.state == MarkState::Waiting {
                "Gemini"
            } else {
                "Claude"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadReviewState {
    Approved,
    ChangesRequested {
        findings_count: usize,
    },
    StaleHead,
    /// No counted verdict at the head. `unverified_approval` is set when it has a cross-model
    /// approval that auto-merge rejects.
    Pending {
        unverified_approval: bool,
    },
}

#[allow(clippy::struct_excessive_bools)] // Independent facts about the PR
struct GateContext<'a> {
    is_pr: bool,
    is_draft: bool,
    has_conflicts: bool,
    status: ItemStatus,
    pr_state: Option<PrState>,
    unchecked_ac_count: usize,
    has_open_dependency: bool,
    head_sha: Option<&'a str>,
    last_reviewed_sha: Option<&'a str>,
    head_review: HeadReviewState,
    checks_state: MarkState,
    expected_reviewer: &'static str,
}

fn classify_review_outcome(ctx: &GateContext<'_>) -> (String, ReviewBucket) {
    if ctx.status == ItemStatus::Merged {
        return ("Merged".to_string(), ReviewBucket::Ready);
    }
    if ctx.status == ItemStatus::Closed {
        return ("Closed".to_string(), ReviewBucket::Ready);
    }
    if ctx.pr_state == Some(PrState::Merged) {
        let label = if ctx.unchecked_ac_count > 0 {
            format!(
                "PR merged · {} AC{} remaining",
                ctx.unchecked_ac_count,
                if ctx.unchecked_ac_count == 1 { "" } else { "s" }
            )
        } else {
            "PR merged".to_string()
        };
        return (label, ReviewBucket::Ready);
    }
    if ctx.pr_state == Some(PrState::Closed) {
        return ("PR closed".to_string(), ReviewBucket::Ready);
    }
    if ctx.status == ItemStatus::Blocked {
        if ctx.has_open_dependency {
            return ("Waiting on dependencies".to_string(), ReviewBucket::Running);
        }
        return ("Needs owner".to_string(), ReviewBucket::NeedsOwner);
    }
    if ctx.head_sha.is_none() {
        return ("No head SHA".to_string(), ReviewBucket::NeedsReviewer);
    }
    match ctx.head_review {
        HeadReviewState::ChangesRequested { .. } => {
            ("Changes requested".to_string(), ReviewBucket::NeedsAuthor)
        }
        HeadReviewState::Pending { .. } if ctx.status == ItemStatus::ChangesRequested => {
            ("Changes requested".to_string(), ReviewBucket::NeedsAuthor)
        }
        // Resolving them makes a new head, so a review of this one would be wasted.
        _ if ctx.has_conflicts => ("Conflicts".to_string(), ReviewBucket::NeedsAuthor),
        HeadReviewState::StaleHead => (
            "New head, review again".to_string(),
            ReviewBucket::NeedsReviewer,
        ),
        HeadReviewState::Approved => {
            if ctx.checks_state == MarkState::Failed {
                ("Checks failed".to_string(), ReviewBucket::NeedsAuthor)
            } else if ctx.is_draft {
                (
                    "Draft · approved on head".to_string(),
                    ReviewBucket::Running,
                )
            } else if ctx.checks_state == MarkState::Running {
                ("Checks running".to_string(), ReviewBucket::Running)
            } else if ctx.is_pr && ctx.checks_state == MarkState::None {
                (
                    "Approved · awaiting checks".to_string(),
                    ReviewBucket::Running,
                )
            } else {
                ("Ready to merge".to_string(), ReviewBucket::Ready)
            }
        }
        HeadReviewState::Pending { .. } => {
            if ctx.checks_state == MarkState::Failed {
                ("Checks failed".to_string(), ReviewBucket::NeedsAuthor)
            } else if ctx.status == ItemStatus::InProgress && ctx.checks_state == MarkState::Running
            {
                ("Checks running".to_string(), ReviewBucket::Running)
            } else {
                (
                    format!("Waiting for {}", ctx.expected_reviewer),
                    ReviewBucket::NeedsReviewer,
                )
            }
        }
    }
}

fn pending_blocker(ctx: &GateContext<'_>, unverified_approval: bool) -> String {
    let reviewer = ctx.expected_reviewer;
    if unverified_approval {
        let head = ctx.head_sha.map_or("head", short_sha_prefix);
        format!("Approval on {head} was not submitted in Bridge; awaiting approval from {reviewer}")
    } else {
        format!("Awaiting cross-model approval from {reviewer}")
    }
}

#[allow(clippy::too_many_lines)] // One block per blocker
fn compute_gate_details(ctx: &GateContext<'_>) -> (bool, Vec<String>, Option<String>) {
    if matches!(ctx.status, ItemStatus::Merged | ItemStatus::Closed)
        || ctx.pr_state.is_some_and(PrState::is_terminal)
    {
        return (false, Vec::new(), None);
    }

    let mut blockers = Vec::new();
    if ctx.status == ItemStatus::Blocked {
        if ctx.has_open_dependency {
            blockers.push("Waiting on open upstream dependency".to_string());
        } else {
            blockers.push("Blocked — requires operator decision".to_string());
        }
    }
    if ctx.is_draft {
        blockers.push("PR is still a draft".to_string());
    }
    if ctx.has_conflicts {
        blockers.push("Conflicts with the base branch".to_string());
    }
    if ctx.head_sha.is_none() {
        blockers.push("Missing commit head SHA".to_string());
    } else {
        match ctx.head_review {
            HeadReviewState::StaleHead => {
                let msg = ctx.last_reviewed_sha.map_or_else(
                    || "Head advanced since prior review".to_string(),
                    |old| format!("Prior review was on older head {}", short_sha_prefix(old)),
                );
                blockers.push(msg);
            }
            HeadReviewState::ChangesRequested { findings_count } => {
                let sha_suffix = ctx
                    .head_sha
                    .map_or(String::new(), |s| format!(" on {}", short_sha_prefix(s)));
                let findings_suffix = if findings_count > 0 {
                    let noun = if findings_count == 1 {
                        "finding"
                    } else {
                        "findings"
                    };
                    format!(" ({findings_count} {noun})")
                } else {
                    String::new()
                };
                blockers.push(format!("Changes requested{sha_suffix}{findings_suffix}"));
            }
            HeadReviewState::Pending { .. } if ctx.status == ItemStatus::ChangesRequested => {
                let sha_suffix = ctx
                    .head_sha
                    .map_or(String::new(), |s| format!(" on {}", short_sha_prefix(s)));
                blockers.push(format!("Changes requested{sha_suffix}"));
            }
            HeadReviewState::Pending {
                unverified_approval,
            } => {
                blockers.push(pending_blocker(ctx, unverified_approval));
            }
            HeadReviewState::Approved => {}
        }
    }

    match ctx.checks_state {
        MarkState::Failed => {
            let sha_suffix = ctx
                .head_sha
                .map_or(String::new(), |s| format!(" on {}", short_sha_prefix(s)));
            blockers.push(format!("Checks failing{sha_suffix}"));
        }
        MarkState::Running => {
            blockers.push("Checks still running on head".to_string());
        }
        MarkState::None if ctx.is_pr => {
            blockers.push("Presubmit/checks not reported green on head".to_string());
        }
        _ => {}
    }

    let merge_gate_passed = blockers.is_empty();
    let is_approved = ctx.head_review == HeadReviewState::Approved;
    let is_changes = matches!(ctx.head_review, HeadReviewState::ChangesRequested { .. });
    let next_actor = if merge_gate_passed {
        Some("Merge ready".to_string())
    } else if ctx.status == ItemStatus::Blocked {
        if ctx.has_open_dependency {
            Some("Upstream".to_string())
        } else {
            Some("Owner".to_string())
        }
    } else if is_changes
        || ctx.has_conflicts
        || ctx.checks_state == MarkState::Failed
        || (ctx.status == ItemStatus::ChangesRequested && !is_approved)
        || (ctx.is_draft && is_approved)
    {
        Some("Author".to_string())
    } else if is_approved
        && (ctx.checks_state == MarkState::Running
            || (ctx.is_pr && ctx.checks_state == MarkState::None))
    {
        Some("CI".to_string())
    } else if !is_approved {
        Some(ctx.expected_reviewer.to_string())
    } else {
        Some("Author".to_string())
    };

    (merge_gate_passed, blockers, next_actor)
}

fn evaluate_head_reviews(
    eligible_reviews: &[(usize, &ReviewRecord)],
    head_sha: Option<&str>,
    unverified_approval: bool,
) -> (HeadReviewState, Option<String>) {
    // When `head_sha` is missing/empty, exact-head matching is impossible.
    let mut latest_current_by_reviewer: BTreeMap<String, (usize, &ReviewRecord)> = BTreeMap::new();
    let mut current_head_changes: Vec<&ReviewRecord> = Vec::new();
    if let Some(sha) = head_sha {
        for &(idx, rev) in eligible_reviews {
            if !rev.head_sha.trim().eq_ignore_ascii_case(sha) {
                continue;
            }
            if rev.verdict == ReviewVerdict::ChangesRequested {
                current_head_changes.push(rev);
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
    // Fail closed on conflicting verdicts at the exact same `head_sha` (matching `bridge_pr_merge`):
    // any `changes_requested` at this SHA keeps the review state in ChangesRequested until a new
    // commit is pushed.
    let has_current_changes = !current_head_changes.is_empty();
    let current_findings_count: usize = current_head_changes.iter().map(|r| r.findings.len()).sum();
    let has_stale_head =
        head_sha.is_some() && !eligible_reviews.is_empty() && latest_current_by_reviewer.is_empty();
    let head_review = if has_stale_head {
        HeadReviewState::StaleHead
    } else if has_current_changes {
        HeadReviewState::ChangesRequested {
            findings_count: current_findings_count,
        }
    } else if has_current_approval {
        HeadReviewState::Approved
    } else {
        HeadReviewState::Pending {
            unverified_approval,
        }
    };
    let last_reviewed_sha = eligible_reviews
        .iter()
        .max_by(|(a_idx, a), (b_idx, b)| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a_idx.cmp(b_idx))
        })
        .map(|(_, r)| r.head_sha.trim().to_string())
        .filter(|s| !s.is_empty());

    (head_review, last_reviewed_sha)
}

/// Returns `true` when `item` lists at least one `blocked_by` upstream item whose status is still
/// open (neither `Merged` nor `Closed`). Dependency-blocked tasks are part of a normal task chain
/// and should NOT be escalated as `Needs owner` / `Needs You`.
#[must_use]
pub fn has_open_dependency_blocker(
    item: &WorkItem,
    status_by_id: &BTreeMap<&str, ItemStatus>,
) -> bool {
    item.blocked_by.iter().any(|bid| {
        status_by_id
            .get(bid.as_str())
            .is_some_and(|st| !matches!(st, ItemStatus::Merged | ItemStatus::Closed))
    })
}

/// Computes the exact-`head_sha` plain-English review outcome, sort bucket, and fixed marks.
#[must_use]
pub fn compute_review_summary(item: &WorkItem, reviews: &[ReviewRecord]) -> ReviewSummary {
    compute_review_summary_with_dependency_state(item, reviews, false)
}

/// Computes the exact-`head_sha` review summary while distinguishing tasks waiting on open
/// upstream `blocked_by` dependencies from items genuinely blocked on operator input (`Needs owner`).
#[must_use]
pub fn compute_review_summary_with_dependency_state(
    item: &WorkItem,
    reviews: &[ReviewRecord],
    has_open_dependency: bool,
) -> ReviewSummary {
    let author_slot = classify_slot(item.author_model.as_deref(), &item.author_id);
    let head_sha = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let gemini_latest = latest_review_for_slot(reviews, ReviewerSlot::Gemini, head_sha);
    let claude_latest = latest_review_for_slot(reviews, ReviewerSlot::Claude, head_sha);

    let gemini_mark = compute_slot_mark(ReviewerSlot::Gemini, author_slot, head_sha, gemini_latest);
    let claude_mark = compute_slot_mark(ReviewerSlot::Claude, author_slot, head_sha, claude_latest);
    let checks_mark = compute_checks_mark(item.checks_status.as_deref());

    // Only opposite-family / non-self reviews count toward cross-model review status, and of
    // those synced to the current head only change requests.
    let (ignored_reviews, eligible_reviews): (Vec<_>, Vec<_>) = reviews
        .iter()
        .enumerate()
        .filter(|(_, r)| is_cross_model_eligible(author_slot, &item.author_id, r))
        .partition(|(_, r)| is_ignored_at_head(r, head_sha));
    let unverified_approval = ignored_reviews
        .iter()
        .any(|(_, r)| r.verdict == ReviewVerdict::Approved);
    let (head_review, last_reviewed_sha) =
        evaluate_head_reviews(&eligible_reviews, head_sha, unverified_approval);

    let is_pr = item.kind == bridge_core::ItemKind::Pr;
    let pr_terminal = item.pr_state.is_some_and(PrState::is_terminal);
    let is_draft =
        is_pr && !pr_terminal && (item.is_draft || item.status == ItemStatus::InProgress);
    let expected_reviewer = expected_reviewer_name(author_slot, &gemini_mark);
    let unchecked_ac_count = item
        .acceptance_criteria
        .iter()
        .filter(|ac| !ac.done)
        .count();

    let ctx = GateContext {
        is_pr,
        is_draft,
        has_conflicts: item.has_conflicts == Some(true) && !pr_terminal,
        status: item.status,
        pr_state: item.pr_state,
        unchecked_ac_count,
        has_open_dependency,
        head_sha,
        last_reviewed_sha: last_reviewed_sha.as_deref(),
        head_review,
        checks_state: checks_mark.state,
        expected_reviewer,
    };
    let (review_status, review_bucket) = classify_review_outcome(&ctx);
    let (merge_gate_passed, gate_blockers, next_actor) = compute_gate_details(&ctx);

    ReviewSummary {
        review_status,
        review_bucket,
        review_marks: ReviewMarks {
            gemini: gemini_mark,
            claude: claude_mark,
            checks: checks_mark,
        },
        head_sha: head_sha.map(ToString::to_string),
        is_draft,
        merge_gate_passed,
        gate_blockers,
        next_actor,
        last_reviewed_sha,
        open_findings: reviews.iter().map(ReviewRecord::open_findings).sum(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use bridge_core::{
        ItemKind, ItemStatus, PrState, Priority, ReviewRecord, ReviewVerdict, WorkItem,
    };

    use super::{MarkState, ReviewBucket, compute_review_summary};

    fn sample_pr(author_id: &str, author_model: &str, status: ItemStatus) -> WorkItem {
        WorkItem {
            id: "pr-1".to_string(),
            project_slug: "orbit".to_string(),
            external_id: Some("GH-1524".to_string()),
            title: "Fix webhook retry accounting".to_string(),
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
            claim_scope: None,
            pr_number: Some(1524),
            pr_url: Some("https://github.com/acme/orbit/pull/1524".to_string()),
            pr_state: Some(match status {
                ItemStatus::Merged => PrState::Merged,
                ItemStatus::Closed => PrState::Closed,
                _ => PrState::Open,
            }),
            branch: Some("fix/retry".to_string()),
            head_sha: Some("1234567890abcdef".to_string()),
            checks_status: Some("passing".to_string()),
            is_draft: false,
            is_fork: false,
            has_conflicts: None,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            archived_at: None,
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
            finding_updates: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
            created_at: created_at.to_string(),
        }
    }

    #[test]
    fn waiting_for_opposite_cross_model_reviewer() {
        let claude_pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::InReview);
        let summary = compute_review_summary(&claude_pr, &[]);
        assert_eq!(summary.review_status, "Waiting for Gemini");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.gemini.state, MarkState::Waiting);
        assert_eq!(summary.review_marks.claude.state, MarkState::Author);
        assert_eq!(summary.review_marks.checks.label, "Passing");

        let gemini_pr = sample_pr("gemini-dev", "gemini-3-pro", ItemStatus::InReview);
        let summary2 = compute_review_summary(&gemini_pr, &[]);
        assert_eq!(summary2.review_status, "Waiting for Claude");
        assert_eq!(summary2.review_marks.gemini.state, MarkState::Author);
        assert_eq!(summary2.review_marks.claude.state, MarkState::Waiting);
    }

    #[test]
    fn ready_to_merge_and_checks_running_on_exact_head() {
        let mut pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::Approved);
        let rev = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let ready = compute_review_summary(&pr, std::slice::from_ref(&rev));
        assert_eq!(ready.review_status, "Ready to merge");
        assert_eq!(ready.review_bucket, ReviewBucket::Ready);
        assert_eq!(ready.review_marks.gemini.label, "Approved");
        assert!(!ready.review_marks.gemini.stale);

        pr.checks_status = Some("pending".to_string());
        let running = compute_review_summary(&pr, &[rev]);
        assert_eq!(running.review_status, "Checks running");
        assert_eq!(running.review_bucket, ReviewBucket::Running);
        assert_eq!(running.review_marks.checks.label, "Running");
    }

    #[test]
    fn approvals_not_submitted_in_bridge_never_make_a_pr_ready() {
        let pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::Approved);
        let bridge = |verdict| {
            sample_review(
                "r1",
                "gemini-dev",
                "gemini-3-pro",
                "1234567890abcdef",
                verdict,
                "2026-12-25T21:10:00Z",
            )
        };
        let synced = |verdict| ReviewRecord {
            id: "r2".to_string(),
            from_github_sync: true,
            created_at: "2026-12-25T21:20:00Z".to_string(),
            ..bridge(verdict)
        };

        let only_synced = compute_review_summary(&pr, &[synced(ReviewVerdict::Approved)]);
        assert_eq!(only_synced.review_status, "Waiting for Gemini");
        assert_eq!(only_synced.review_bucket, ReviewBucket::NeedsReviewer);
        assert!(!only_synced.merge_gate_passed);
        assert_eq!(only_synced.next_actor.as_deref(), Some("Gemini"));
        assert_eq!(only_synced.review_marks.gemini.state, MarkState::Waiting);
        assert_eq!(
            only_synced.gate_blockers,
            ["Approval on 12345678 was not submitted in Bridge; awaiting approval from Gemini"]
        );

        // It does not hide an approval submitted in Bridge.
        let both = [
            bridge(ReviewVerdict::Approved),
            synced(ReviewVerdict::Approved),
        ];
        let ready = compute_review_summary(&pr, &both);
        assert_eq!(ready.review_status, "Ready to merge");
        assert_eq!(ready.review_marks.gemini.state, MarkState::Approved);

        // Nor does a synced comment.
        let commented = [
            bridge(ReviewVerdict::Approved),
            synced(ReviewVerdict::Commented),
        ];
        let ready = compute_review_summary(&pr, &commented);
        assert_eq!(ready.review_status, "Ready to merge");
        assert_eq!(ready.review_marks.gemini.state, MarkState::Approved);

        // A synced change request still blocks.
        let blocked = [
            bridge(ReviewVerdict::Approved),
            synced(ReviewVerdict::ChangesRequested),
        ];
        let summary = compute_review_summary(&pr, &blocked);
        assert_eq!(summary.review_status, "Changes requested");
        assert!(!summary.merge_gate_passed);
    }

    #[test]
    fn old_head_turns_mark_stale_and_requests_rereview() {
        let pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::InReview);
        let stale_rev = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "00000000oldhead0",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[stale_rev]);
        assert_eq!(summary.review_status, "New head, review again");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.gemini.state, MarkState::Stale);
        assert_eq!(summary.review_marks.gemini.label, "Old head");
        assert!(summary.review_marks.gemini.stale);
    }

    #[test]
    fn null_head_sha_never_marks_ready_to_merge_and_marks_prior_reviews_old_head() {
        let mut pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::Approved);
        pr.head_sha = None;
        let rev = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[rev]);
        assert_ne!(summary.review_status, "Ready to merge");
        assert_eq!(summary.review_status, "No head SHA");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.gemini.state, MarkState::Stale);
        assert_eq!(summary.review_marks.gemini.label, "Old head");
        assert!(summary.review_marks.gemini.stale);
    }

    #[test]
    fn conflicting_changes_requested_and_approved_on_same_sha_fails_closed() {
        let pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::Approved);
        let first = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T21:05:00Z",
        );
        let second = sample_review(
            "r2",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:15:00Z",
        );
        let summary = compute_review_summary(&pr, &[first, second]);
        assert_eq!(summary.review_status, "Changes requested");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsAuthor);
        assert!(!summary.merge_gate_passed);

        // Once a new commit is pushed and approved, earlier changes_requested on the old SHA clears.
        let prior_sha = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "0000000000000000",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T21:05:00Z",
        );
        let new_sha = sample_review(
            "r2",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:15:00Z",
        );
        let cleared = compute_review_summary(&pr, &[prior_sha, new_sha]);
        assert_eq!(cleared.review_status, "Ready to merge");
        assert_eq!(cleared.review_bucket, ReviewBucket::Ready);
        assert!(cleared.merge_gate_passed);
    }

    #[test]
    fn same_family_self_approval_never_marks_ready_or_overwrites_author() {
        let pr = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::InReview);
        let self_rev = sample_review(
            "r1",
            "claude-cloud",
            "claude-sonnet-4-6",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[self_rev]);
        assert_eq!(summary.review_status, "Waiting for Gemini");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsReviewer);
        assert_eq!(summary.review_marks.claude.state, MarkState::Author);
        assert_eq!(summary.review_marks.claude.label, "Author");
        assert_eq!(summary.review_marks.gemini.state, MarkState::Waiting);
    }

    #[test]
    fn changes_requested_and_blocked_bucket_ordering() {
        let pr = sample_pr(
            "claude-dev",
            "claude-opus-4-6",
            ItemStatus::ChangesRequested,
        );
        let rev = sample_review(
            "r1",
            "gemini-dev",
            "gemini-3-pro",
            "1234567890abcdef",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T21:10:00Z",
        );
        let summary = compute_review_summary(&pr, &[rev]);
        assert_eq!(summary.review_status, "Changes requested");
        assert_eq!(summary.review_bucket, ReviewBucket::NeedsAuthor);
        assert_eq!(
            summary.review_marks.gemini.state,
            MarkState::ChangesRequested
        );

        let blocked = sample_pr("claude-dev", "claude-opus-4-6", ItemStatus::Blocked);
        let blocked_summary = compute_review_summary(&blocked, &[]);
        assert_eq!(blocked_summary.review_status, "Needs owner");
        assert_eq!(blocked_summary.review_bucket, ReviewBucket::NeedsOwner);
        assert!(blocked_summary.review_bucket.rank() < summary.review_bucket.rank());
    }

    #[test]
    fn exact_head_review_wins_over_older_head_even_with_same_timestamp() {
        let pr = sample_pr("claude-dev", "Claude", ItemStatus::Approved);
        // Simulate burst GitHub sync importing an older-head review and a current-head review
        // in the same millisecond (with an intentionally lexicographically larger ID on the old review).
        let stale = sample_review(
            "zzzz-old",
            "gemini-dev",
            "Gemini",
            "0000oldhead",
            ReviewVerdict::ChangesRequested,
            "2026-12-26T08:00:00.123Z",
        );
        let current = sample_review(
            "0000-cur",
            "gemini-dev",
            "Gemini",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-26T08:00:00.123Z",
        );

        let summary = compute_review_summary(&pr, &[stale, current]);
        assert_eq!(summary.review_status, "Ready to merge");
        assert_eq!(summary.review_bucket, ReviewBucket::Ready);
        assert_eq!(summary.review_marks.gemini.state, MarkState::Approved);
        assert_eq!(summary.review_marks.gemini.label, "Approved");
        assert!(!summary.review_marks.gemini.stale);
    }

    #[test]
    fn merged_and_closed_items_report_terminal_status() {
        let mut merged = sample_pr("claude-dev", "Claude", ItemStatus::Merged);
        let approved = sample_review(
            "r1",
            "gemini-dev",
            "Gemini",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-26T09:00:00Z",
        );
        let summary = compute_review_summary(&merged, &[approved]);
        assert_eq!(summary.review_status, "Merged");
        assert_eq!(summary.review_bucket, ReviewBucket::Ready);
        assert_eq!(summary.review_marks.gemini.state, MarkState::Approved);
        assert_eq!(summary.review_marks.claude.state, MarkState::Author);

        // Even with missing head_sha or unreviewed history, merged/closed never claims
        // "Ready to merge" or "Waiting for Gemini".
        merged.head_sha = None;
        let merged_no_sha = compute_review_summary(&merged, &[]);
        assert_eq!(merged_no_sha.review_status, "Merged");
        assert_eq!(merged_no_sha.review_bucket, ReviewBucket::Ready);

        let closed = sample_pr("gemini-dev", "Gemini", ItemStatus::Closed);
        let closed_summary = compute_review_summary(&closed, &[]);
        assert_eq!(closed_summary.review_status, "Closed");
        assert_eq!(closed_summary.review_bucket, ReviewBucket::Ready);
        assert!(!closed_summary.merge_gate_passed);
        assert_eq!(closed_summary.gate_blockers, Vec::<String>::new());
    }

    #[test]
    fn pr_missing_checks_or_draft_never_passes_merge_gate() {
        let mut pr = sample_pr("claude-dev", "Claude Opus 5.6", ItemStatus::Approved);
        pr.checks_status = None;
        let rev = sample_review(
            "r1",
            "gemini-dev",
            "Gemini",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-26T10:00:00Z",
        );

        let missing_checks = compute_review_summary(&pr, std::slice::from_ref(&rev));
        assert_eq!(missing_checks.review_status, "Approved · awaiting checks");
        assert_eq!(missing_checks.review_bucket, ReviewBucket::Running);
        assert!(!missing_checks.merge_gate_passed);
        assert_eq!(missing_checks.next_actor.as_deref(), Some("CI"));
        assert!(
            missing_checks
                .gate_blockers
                .iter()
                .any(|b| b.contains("Presubmit/checks"))
        );

        // Even with green checks AND status == Approved, explicit `is_draft = true` keeps PR gated.
        pr.checks_status = Some("passing".to_string());
        pr.is_draft = true;
        let approved_but_still_draft = compute_review_summary(&pr, std::slice::from_ref(&rev));
        assert_eq!(
            approved_but_still_draft.review_status,
            "Draft · approved on head"
        );
        assert_eq!(
            approved_but_still_draft.review_bucket,
            ReviewBucket::Running
        );
        assert!(!approved_but_still_draft.merge_gate_passed);
        assert!(approved_but_still_draft.is_draft);
        assert_eq!(
            approved_but_still_draft.next_actor.as_deref(),
            Some("Author")
        );
        assert!(
            approved_but_still_draft
                .gate_blockers
                .iter()
                .any(|b| b.contains("draft"))
        );
        pr.is_draft = false;

        // Even with green checks, a draft PR stays gated until marked ready.
        pr.checks_status = Some("passing".to_string());
        pr.status = ItemStatus::InProgress;
        let draft_approved = compute_review_summary(&pr, &[rev]);
        assert!(draft_approved.is_draft);
        assert_eq!(draft_approved.review_status, "Draft · approved on head");
        assert_eq!(draft_approved.review_bucket, ReviewBucket::Running);
        assert!(!draft_approved.merge_gate_passed);
        assert_eq!(draft_approved.next_actor.as_deref(), Some("Author"));
        assert!(
            draft_approved
                .gate_blockers
                .iter()
                .any(|b| b.contains("draft"))
        );
    }

    #[test]
    fn head_drift_and_findings_populate_mark_and_gate_provenance() {
        let pr = sample_pr("claude-dev", "Claude Opus 5.6", ItemStatus::InReview);
        let old_rev = sample_review(
            "r1",
            "gemini-dev",
            "Gemini",
            "9999888877776666",
            ReviewVerdict::Approved,
            "2026-12-26T09:00:00Z",
        );
        let drifted = compute_review_summary(&pr, &[old_rev]);
        assert!(!drifted.merge_gate_passed);
        assert_eq!(drifted.head_sha.as_deref(), Some("1234567890abcdef"));
        assert_eq!(
            drifted.last_reviewed_sha.as_deref(),
            Some("9999888877776666")
        );
        assert_eq!(
            drifted.review_marks.gemini.reviewed_sha.as_deref(),
            Some("9999888877776666")
        );
        assert_eq!(drifted.next_actor.as_deref(), Some("Gemini"));
        assert!(drifted.gate_blockers.iter().any(|b| b.contains("99998888")));
    }

    #[test]
    fn open_findings_count_across_heads_and_never_hold_the_gate() {
        use bridge_core::{FindingSeverity, FindingState, FindingUpdate, ReviewFinding};

        let finding = ReviewFinding {
            severity: FindingSeverity::Low,
            file_line: "a.rs:1".to_string(),
            summary: "Nit".to_string(),
            trace: None,
            fix: None,
        };
        let pr = sample_pr("claude-dev", "claude-opus-5-6", ItemStatus::Approved);
        let review = |id: &str, sha: &str, verdict, at: &str| ReviewRecord {
            findings: vec![finding.clone(), finding.clone()],
            ..sample_review(id, "gemini-dev", "gemini-3-pro", sha, verdict, at)
        };
        let mut old = review(
            "r1",
            "0000000000000000",
            ReviewVerdict::ChangesRequested,
            "2026-12-25T20:30:00Z",
        );
        old.finding_updates.push(FindingUpdate {
            index: 0,
            state: FindingState::Fixed,
            note: None,
            updated_by: "claude-dev".to_string(),
            updated_at: "2026-12-25T20:40:00Z".to_string(),
        });
        let current = review(
            "r2",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:00:00Z",
        );
        let summary = compute_review_summary(&pr, &[old, current]);
        assert_eq!(summary.open_findings, 3);
        assert!(summary.merge_gate_passed);
    }

    #[test]
    fn dependency_blocked_items_never_classify_as_needs_owner() {
        use super::{compute_review_summary_with_dependency_state, has_open_dependency_blocker};

        let mut upstream = sample_pr("claude-dev", "claude-opus-5-6", ItemStatus::InProgress);
        upstream.id = "item-upstream".to_string();

        let mut downstream = sample_pr("claude-dev", "claude-opus-5-6", ItemStatus::Blocked);
        downstream.id = "item-downstream".to_string();
        downstream.blocked_by = vec![upstream.id.clone()];

        let open_map = BTreeMap::from([
            (upstream.id.as_str(), ItemStatus::InProgress),
            (downstream.id.as_str(), ItemStatus::Blocked),
        ]);
        assert!(has_open_dependency_blocker(&downstream, &open_map));

        let dep_summary = compute_review_summary_with_dependency_state(&downstream, &[], true);
        assert_eq!(dep_summary.review_status, "Waiting on dependencies");
        assert_eq!(dep_summary.review_bucket, ReviewBucket::Running);
        assert_eq!(dep_summary.next_actor.as_deref(), Some("Upstream"));

        // Once the upstream blocker is merged, an explicitly blocked item DOES need operator input.
        let merged_map = BTreeMap::from([
            (upstream.id.as_str(), ItemStatus::Merged),
            (downstream.id.as_str(), ItemStatus::Blocked),
        ]);
        assert!(!has_open_dependency_blocker(&downstream, &merged_map));

        let op_summary = compute_review_summary_with_dependency_state(&downstream, &[], false);
        assert_eq!(op_summary.review_status, "Needs owner");
        assert_eq!(op_summary.review_bucket, ReviewBucket::NeedsOwner);
        assert_eq!(op_summary.next_actor.as_deref(), Some("Owner"));
    }

    #[test]
    fn a_conflicting_pr_waits_for_its_author_whatever_its_reviews_say() {
        const HEAD: &str = "1234567890abcdef";
        let review = |sha: &str, verdict| {
            sample_review(
                "r1",
                "gemini-dev",
                "Gemini",
                sha,
                verdict,
                "2026-12-25T21:00:00Z",
            )
        };
        let mut pr = sample_pr("claude-dev", "Claude Opus", ItemStatus::InReview);
        let approved = [review(HEAD, ReviewVerdict::Approved)];
        for no_conflicts in [None, Some(false)] {
            pr.has_conflicts = no_conflicts;
            let summary = compute_review_summary(&pr, &approved);
            assert_eq!(summary.review_status, "Ready to merge");
        }

        pr.has_conflicts = Some(true);
        for (reviews, status) in [
            (approved.to_vec(), "Conflicts"),
            (Vec::new(), "Conflicts"),
            (vec![review("0ld", ReviewVerdict::Approved)], "Conflicts"),
            (
                vec![review(HEAD, ReviewVerdict::ChangesRequested)],
                "Changes requested",
            ),
        ] {
            let summary = compute_review_summary(&pr, &reviews);
            assert_eq!(summary.review_status, status);
            assert_eq!(summary.review_bucket, ReviewBucket::NeedsAuthor);
            assert_eq!(summary.next_actor.as_deref(), Some("Author"));
            assert!(!summary.merge_gate_passed);
            assert!(
                summary
                    .gate_blockers
                    .contains(&"Conflicts with the base branch".to_string())
            );
        }
    }

    #[test]
    fn merged_pr_kept_open_for_acs_never_reports_ready_to_merge() {
        let mut task = sample_pr("opus-mac", "Claude Opus", ItemStatus::Ready);
        task.kind = ItemKind::Task;
        task.pr_state = Some(PrState::Merged);
        task.is_draft = true;
        task.has_conflicts = Some(true);
        task.acceptance_criteria = vec![
            bridge_core::AcceptanceCriterion {
                id: "ac-1".to_string(),
                text: "Unit tests".to_string(),
                done: true,
                proof: None,
            },
            bridge_core::AcceptanceCriterion {
                id: "ac-2".to_string(),
                text: "Manual QA".to_string(),
                done: false,
                proof: None,
            },
        ];
        let rev = sample_review(
            "r1",
            "neon-mac",
            "Gemini",
            "1234567890abcdef",
            ReviewVerdict::Approved,
            "2026-12-25T21:00:00Z",
        );

        let one_ac = compute_review_summary(&task, std::slice::from_ref(&rev));
        assert_eq!(one_ac.review_status, "PR merged · 1 AC remaining");
        assert!(!one_ac.merge_gate_passed);
        assert_eq!(one_ac.gate_blockers, Vec::<String>::new());
        assert_eq!(one_ac.next_actor, None);
        assert!(!one_ac.is_draft);

        task.acceptance_criteria
            .push(bridge_core::AcceptanceCriterion {
                id: "ac-3".to_string(),
                text: "Release notes".to_string(),
                done: false,
                proof: None,
            });
        let two_acs = compute_review_summary(&task, std::slice::from_ref(&rev));
        assert_eq!(two_acs.review_status, "PR merged · 2 ACs remaining");
        assert!(!two_acs.merge_gate_passed);

        for ac in &mut task.acceptance_criteria {
            ac.done = true;
        }
        let zero_acs = compute_review_summary(&task, std::slice::from_ref(&rev));
        assert_eq!(zero_acs.review_status, "PR merged");
        assert!(!zero_acs.merge_gate_passed);

        task.pr_state = Some(PrState::Closed);
        let closed = compute_review_summary(&task, &[rev]);
        assert_eq!(closed.review_status, "PR closed");
        assert!(!closed.merge_gate_passed);
        assert_eq!(closed.gate_blockers, Vec::<String>::new());
        assert_eq!(closed.next_actor, None);
    }
}
