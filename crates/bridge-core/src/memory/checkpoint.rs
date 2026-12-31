//! Structured `checkpoint` and `playbook` memory templates, trigger extraction,
//! pinned token budget evaluation, and overflow decision card construction.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::{
    MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TRIGGER_CHARS, MAX_MEMORY_TRIGGERS, MemoryConfidence,
    MemoryRecallMode, MemorySource, PINNED_BUDGET_DECISION_ACTION_KIND, PINNED_BUDGET_OPT_COMPACT,
    PINNED_BUDGET_OPT_DISCARD, PINNED_BUDGET_OPT_EVICT, PINNED_BUDGET_OPT_KEEP_AMBIENT,
    ProjectMemory, estimate_memory_pinned_chars, estimate_tokens, validate_memory_slug,
};
use crate::error::{BridgeError, BridgeResult};
use crate::masking::redact_secrets;
use crate::store::{CreateApproval, SYSTEM_AUTHOR_ID};
use crate::types::{
    AgentRole, ApprovalKind, ApprovalOptionInput, ApprovalOptionSpec, MessageSource,
};

const CHECKPOINT_SLUG_PREFIX: &str = "checkpoint-";
const PLAYBOOK_SLUG_PREFIX: &str = "playbook-";
const DECISION_TARGET_PREFIX: &str = "memory:";
const DECISION_CHANNEL: &str = "general";
const MAX_DECISION_TITLE_CHARS: usize = 200;
const MAX_OPTION_DESC_CHARS: usize = 480;

/// Structured Markdown sections for a `checkpoint` memory capturing compacted workstream state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSections {
    /// High-level objective of the workstream.
    #[serde(default)]
    pub goal: String,
    /// Current verified progress and status.
    #[serde(default)]
    pub current_state: String,
    /// Key architectural or implementation decisions already made.
    #[serde(default)]
    pub key_decisions: Vec<String>,
    /// Relevant files and symbols touched by the workstream.
    #[serde(default)]
    pub touched_files: Vec<String>,
    /// Known risks, edge cases, or unresolved blockers.
    #[serde(default)]
    pub open_risks: Vec<String>,
    /// Concrete next steps for the next session or teammate.
    #[serde(default)]
    pub next_steps: Vec<String>,
}

impl CheckpointSections {
    /// Returns `true` when every section is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.goal.trim().is_empty()
            && self.current_state.trim().is_empty()
            && self.key_decisions.iter().all(|s| s.trim().is_empty())
            && self.touched_files.iter().all(|s| s.trim().is_empty())
            && self.open_risks.iter().all(|s| s.trim().is_empty())
            && self.next_steps.iter().all(|s| s.trim().is_empty())
    }
}

/// Structured Markdown sections for a `playbook` memory capturing a debugging or operational runbook.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookSections {
    /// Observable failure symptom and error signatures.
    #[serde(default)]
    pub symptom: String,
    /// Verified root cause explanation.
    #[serde(default)]
    pub root_cause: String,
    /// Ordered steps to reproduce or diagnose the issue.
    #[serde(default)]
    pub diagnostic_steps: Vec<String>,
    /// Proven remediation / fix pattern.
    #[serde(default)]
    pub fix_pattern: String,
    /// Regression tests or verification commands covering the fix.
    #[serde(default)]
    pub regression_tests: Vec<String>,
}

impl PlaybookSections {
    /// Returns `true` when every section is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.symptom.trim().is_empty()
            && self.root_cause.trim().is_empty()
            && self.diagnostic_steps.iter().all(|s| s.trim().is_empty())
            && self.fix_pattern.trim().is_empty()
            && self.regression_tests.iter().all(|s| s.trim().is_empty())
    }
}

/// Summary of an active pinned memory contributing to the project's pinned token budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedBudgetEntry {
    /// Unique memory ID.
    pub id: String,
    /// Project-unique memory slug.
    pub slug: String,
    /// Memory title.
    pub title: String,
    /// Priority rank (`0..=100`).
    pub priority: u8,
    /// Estimated rendered character footprint in `[PINNED MEMORIES]`.
    pub estimated_chars: usize,
    /// Estimated token footprint (`estimate_tokens(estimated_chars)`).
    pub estimated_tokens: usize,
    /// `true` when sourced from `.bridge/memories/` in Git (not evictable via Hub DB demotion).
    pub is_repo: bool,
}

/// Budget check outcome for proposing or updating a `pinned` memory against the pinned cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedBudgetCheck {
    /// Total estimated characters of active existing pinned memories (excluding `candidate_id`).
    pub current_chars: usize,
    /// Estimated tokens of active existing pinned memories.
    pub current_tokens: usize,
    /// Estimated characters of the proposed memory.
    pub proposed_chars: usize,
    /// Estimated tokens of the proposed memory.
    pub proposed_tokens: usize,
    /// Configured pinned character budget.
    pub budget_chars: usize,
    /// Estimated pinned token budget (`estimate_tokens(budget_chars)`).
    pub budget_tokens: usize,
    /// Projected total characters (`current_chars + proposed_chars`).
    pub projected_chars: usize,
    /// Projected total tokens (`estimate_tokens(projected_chars)`).
    pub projected_tokens: usize,
    /// Estimated token overflow above `budget_chars` (`0` when within budget).
    pub overflow_tokens: usize,
    /// `true` when `projected_chars > budget_chars`.
    pub exceeds_budget: bool,
    /// Active existing pinned memories contributing to `current_chars`.
    pub existing_pinned: Vec<PinnedBudgetEntry>,
    /// Greedy eviction plan of non-repo pinned memory IDs that frees enough room for the candidate.
    pub recommended_eviction_ids: Vec<String>,
}

fn normalize_prefixed_slug(prefix: &str, raw: &str, label: &str) -> BridgeResult<String> {
    let scrubbed = redact_secrets(raw);
    let trimmed = scrubbed.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }

    let mut base = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            base.push(lower);
            prev_dash = false;
        } else if !base.is_empty() && !prev_dash {
            base.push('-');
            prev_dash = true;
        }
    }

    let mut stem = base.trim_matches('-');
    while let Some(rest) = stem.strip_prefix(prefix) {
        stem = rest.trim_matches('-');
    }
    if stem.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "{label} must contain at least one ASCII letter or digit"
        )));
    }

    let max_stem = MAX_MEMORY_SLUG_CHARS.saturating_sub(prefix.len());
    let clipped = stem.get(..stem.len().min(max_stem)).unwrap_or(stem);
    let final_stem = clipped.trim_end_matches('-');
    if final_stem.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "{label} could not be normalized into a valid slug"
        )));
    }

    validate_memory_slug(&format!("{prefix}{final_stem}"))
}

/// Normalizes a workstream name into a deterministic, valid `checkpoint-<slug>` memory slug
/// bounded to [`MAX_MEMORY_SLUG_CHARS`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `workstream` contains no ASCII alphanumeric characters.
pub fn normalize_checkpoint_slug(workstream: &str) -> BridgeResult<String> {
    normalize_prefixed_slug(CHECKPOINT_SLUG_PREFIX, workstream, "checkpoint workstream")
}

/// Normalizes a topic name into a deterministic, valid `playbook-<slug>` memory slug
/// bounded to [`MAX_MEMORY_SLUG_CHARS`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `topic` contains no ASCII alphanumeric characters.
pub fn normalize_playbook_slug(topic: &str) -> BridgeResult<String> {
    normalize_prefixed_slug(PLAYBOOK_SLUG_PREFIX, topic, "playbook topic")
}

fn push_prose_section(blocks: &mut Vec<String>, heading: &str, raw: &str) {
    let normalized = raw.replace("\r\n", "\n");
    let scrubbed = redact_secrets(&normalized);
    let clean = scrubbed.trim();
    if !clean.is_empty() {
        blocks.push(format!("## {heading}\n{clean}"));
    }
}

fn strip_list_marker(line: &str) -> &str {
    let trimmed = line.trim();
    for prefix in ["- ", "* ", "• "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    let digit_count = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digit_count)
        && let Some(after_digits) = trimmed.get(digit_count..)
        && let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
    {
        return rest.trim();
    }
    trimmed
}

fn push_list_section(blocks: &mut Vec<String>, heading: &str, items: &[String]) {
    let mut rendered = Vec::new();
    for raw in items {
        let normalized = raw.replace("\r\n", "\n");
        let scrubbed = redact_secrets(&normalized);
        let item = strip_list_marker(scrubbed.trim());
        if !item.is_empty() {
            rendered.push(format!("- {item}"));
        }
    }
    if !rendered.is_empty() {
        blocks.push(format!("## {heading}\n{}", rendered.join("\n")));
    }
}

/// Renders [`CheckpointSections`] into canonical, secret-redacted Markdown.
#[must_use]
pub fn format_checkpoint_body(sections: &CheckpointSections) -> String {
    let mut blocks = Vec::new();
    push_prose_section(&mut blocks, "Goal", &sections.goal);
    push_prose_section(&mut blocks, "Current State", &sections.current_state);
    push_list_section(&mut blocks, "Key Decisions", &sections.key_decisions);
    push_list_section(&mut blocks, "Touched Files", &sections.touched_files);
    push_list_section(&mut blocks, "Open Risks", &sections.open_risks);
    push_list_section(&mut blocks, "Next Steps", &sections.next_steps);
    blocks.join("\n\n")
}

/// Renders [`PlaybookSections`] into canonical, secret-redacted Markdown.
#[must_use]
pub fn format_playbook_body(sections: &PlaybookSections) -> String {
    let mut blocks = Vec::new();
    push_prose_section(&mut blocks, "Symptom", &sections.symptom);
    push_prose_section(&mut blocks, "Root Cause", &sections.root_cause);
    push_list_section(&mut blocks, "Diagnostic Steps", &sections.diagnostic_steps);
    push_prose_section(&mut blocks, "Fix Pattern", &sections.fix_pattern);
    push_list_section(&mut blocks, "Regression Tests", &sections.regression_tests);
    blocks.join("\n\n")
}

fn parse_heading_key(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let clean = rest
        .trim()
        .trim_end_matches('#')
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

fn is_code_fence_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

fn split_markdown_sections(body: &str) -> Vec<(String, String)> {
    let normalized = body.replace("\r\n", "\n");
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_key: Option<String> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in normalized.lines() {
        if is_code_fence_line(line) {
            in_fence = !in_fence;
            if current_key.is_some() {
                current_lines.push(line);
            }
            continue;
        }
        if !in_fence && let Some(key) = parse_heading_key(line) {
            if let Some(prev_key) = current_key.take() {
                sections.push((prev_key, current_lines.join("\n").trim().to_string()));
                current_lines.clear();
            }
            current_key = Some(key);
            continue;
        }
        if current_key.is_some() {
            current_lines.push(line);
        }
    }

    if let Some(last_key) = current_key {
        sections.push((last_key, current_lines.join("\n").trim().to_string()));
    }
    sections
}

fn parse_list_lines(content: &str) -> Vec<String> {
    content
        .lines()
        .filter_map(|line| {
            let clean = strip_list_marker(line);
            (!clean.is_empty()).then(|| clean.to_string())
        })
        .collect()
}

/// Parses a structured Markdown `checkpoint` body into [`CheckpointSections`].
#[must_use]
pub fn parse_checkpoint_sections(body: &str) -> CheckpointSections {
    let mut out = CheckpointSections::default();
    for (heading, content) in split_markdown_sections(body) {
        if content.is_empty() {
            continue;
        }
        match heading.as_str() {
            "goal" | "objective" => out.goal = content,
            "current state" | "state" | "status" => out.current_state = content,
            "key decisions" | "decisions" => out.key_decisions.extend(parse_list_lines(&content)),
            "touched files"
            | "touched files & symbols"
            | "touched files and symbols"
            | "files"
            | "files & symbols" => out.touched_files.extend(parse_list_lines(&content)),
            "open risks" | "risks" | "blockers" | "open risks & blockers" => {
                out.open_risks.extend(parse_list_lines(&content));
            }
            "next steps" | "next" | "todo" => out.next_steps.extend(parse_list_lines(&content)),
            _ => {}
        }
    }
    out
}

/// Parses a structured Markdown `playbook` body into [`PlaybookSections`].
#[must_use]
pub fn parse_playbook_sections(body: &str) -> PlaybookSections {
    let mut out = PlaybookSections::default();
    for (heading, content) in split_markdown_sections(body) {
        if content.is_empty() {
            continue;
        }
        match heading.as_str() {
            "symptom"
            | "symptoms"
            | "symptom & error signatures"
            | "symptom and error signatures"
            | "error signatures" => out.symptom = content,
            "root cause" | "verified root cause" | "cause" => out.root_cause = content,
            "diagnostic steps" | "diagnostics" | "diagnosis" | "reproduction" => {
                out.diagnostic_steps.extend(parse_list_lines(&content));
            }
            "fix pattern" | "fix" | "resolution" | "remediation" => out.fix_pattern = content,
            "regression tests" | "regression test" | "tests" | "verification" => {
                out.regression_tests.extend(parse_list_lines(&content));
            }
            _ => {}
        }
    }
    out
}

fn sanitize_single_line_text(raw: &str) -> String {
    let scrubbed = redact_secrets(raw);
    let mut out = String::with_capacity(scrubbed.len());
    let mut prev_space = false;
    for ch in scrubbed.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control()
            && !matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim().to_string()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

fn push_bounded_trigger(raw: &str, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
    if out.len() >= MAX_MEMORY_TRIGGERS {
        return;
    }
    let clean = sanitize_single_line_text(raw);
    if clean.is_empty() {
        return;
    }
    let bounded = truncate_chars(&clean, MAX_MEMORY_TRIGGER_CHARS);
    let trimmed = bounded.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = trimmed.to_ascii_lowercase();
    if seen.insert(key) {
        out.push(trimmed.to_string());
    }
}

fn normalize_path_trigger(raw: &str) -> Option<String> {
    let clean = sanitize_single_line_text(raw).replace('\\', "/");
    let stripped = clean
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    if stripped.is_empty() {
        return None;
    }
    if stripped.chars().count() <= MAX_MEMORY_TRIGGER_CHARS {
        return Some(stripped.to_string());
    }
    // Keep trailing path segments prefixed with `**/` so glob matching still works on long paths.
    let segments: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut len = 3_usize; // "**/"
    for seg in segments.iter().rev() {
        let seg_len = seg.chars().count();
        let sep = usize::from(!kept.is_empty());
        if len + sep + seg_len <= MAX_MEMORY_TRIGGER_CHARS {
            kept.push(seg);
            len += sep + seg_len;
        } else {
            break;
        }
    }
    if !kept.is_empty() {
        kept.reverse();
        return Some(format!("**/{}", kept.join("/")));
    }
    segments
        .last()
        .map(|leaf| truncate_chars(leaf, MAX_MEMORY_TRIGGER_CHARS))
}

fn push_prefixed_id_trigger(
    prefix: &str,
    id: Option<&str>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    let Some(raw) = id else {
        return;
    };
    let clean = sanitize_single_line_text(raw);
    if clean.is_empty() {
        return;
    }
    let value = if clean
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    {
        clean
    } else {
        format!("{prefix}{clean}")
    };
    push_bounded_trigger(&value, seen, out);
}

/// Builds a deduplicated, secret-redacted list of recall triggers (bounded to
/// [`MAX_MEMORY_TRIGGERS`]) for a workstream checkpoint or playbook memory.
#[must_use]
pub fn build_checkpoint_triggers(
    workstream: &str,
    touched_files: &[String],
    milestone_id: Option<&str>,
    item_id: Option<&str>,
    thread_id: Option<&str>,
    extra_triggers: &[String],
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    push_bounded_trigger(workstream, &mut seen, &mut out);
    if let Ok(slug) = normalize_checkpoint_slug(workstream) {
        push_bounded_trigger(&slug, &mut seen, &mut out);
    }

    push_prefixed_id_trigger("milestone:", milestone_id, &mut seen, &mut out);
    push_prefixed_id_trigger("item:", item_id, &mut seen, &mut out);
    push_prefixed_id_trigger("thread:", thread_id, &mut seen, &mut out);

    for extra in extra_triggers {
        push_bounded_trigger(extra, &mut seen, &mut out);
    }

    for path in touched_files {
        if let Some(norm) = normalize_path_trigger(path) {
            push_bounded_trigger(&norm, &mut seen, &mut out);
        }
    }

    out
}

fn is_repo_memory(memory: &ProjectMemory) -> bool {
    memory.source == MemorySource::Repo || memory.id.starts_with("repo:")
}

/// Evaluates whether adding or updating a `pinned` memory fits within `budget_chars`, and computes
/// a deterministic lowest-priority greedy eviction plan over non-repo pinned memories when needed.
#[must_use]
pub fn evaluate_pinned_budget(
    existing_memories: &[ProjectMemory],
    candidate_id: Option<&str>,
    candidate_title: &str,
    candidate_body: &str,
    budget_chars: usize,
) -> PinnedBudgetCheck {
    let exclude_id = candidate_id.map(str::trim).filter(|s| !s.is_empty());

    let mut active: Vec<(&ProjectMemory, PinnedBudgetEntry)> = existing_memories
        .iter()
        .filter(|m| {
            m.recall == MemoryRecallMode::Pinned
                && m.confidence != MemoryConfidence::NeedsReview
                && exclude_id != Some(m.id.as_str())
        })
        .map(|m| {
            let estimated_chars = estimate_memory_pinned_chars(&m.title, &m.body);
            let entry = PinnedBudgetEntry {
                id: m.id.clone(),
                slug: m.slug.clone(),
                title: m.title.clone(),
                priority: m.priority,
                estimated_chars,
                estimated_tokens: estimate_tokens(estimated_chars),
                is_repo: is_repo_memory(m),
            };
            (m, entry)
        })
        .collect();

    // Canonical display order: highest priority first, newest first, slug ASC, id ASC.
    active.sort_by(|(a, _), (b, _)| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.slug.cmp(&b.slug))
            .then_with(|| a.id.cmp(&b.id))
    });

    let current_chars = active
        .iter()
        .fold(0_usize, |acc, (_, e)| acc.saturating_add(e.estimated_chars));
    let current_tokens = estimate_tokens(current_chars);

    let proposed_chars = estimate_memory_pinned_chars(candidate_title, candidate_body);
    let proposed_tokens = estimate_tokens(proposed_chars);
    let budget_tokens = estimate_tokens(budget_chars);
    let projected_chars = current_chars.saturating_add(proposed_chars);
    let projected_tokens = estimate_tokens(projected_chars);
    let overflow_chars = projected_chars.saturating_sub(budget_chars);
    let exceeds_budget = projected_chars > budget_chars;
    let overflow_tokens = estimate_tokens(overflow_chars);

    let recommended_eviction_ids = if exceeds_budget && proposed_chars <= budget_chars {
        let mut evictable: Vec<(&ProjectMemory, &PinnedBudgetEntry)> = active
            .iter()
            .filter(|(_, e)| !e.is_repo)
            .map(|(m, e)| (*m, e))
            .collect();
        evictable.sort_by(|(am, ae), (bm, be)| {
            ae.priority
                .cmp(&be.priority)
                .then_with(|| am.updated_at.cmp(&bm.updated_at))
                .then_with(|| be.estimated_chars.cmp(&ae.estimated_chars))
                .then_with(|| ae.slug.cmp(&be.slug))
                .then_with(|| ae.id.cmp(&be.id))
        });

        let mut freed_chars = 0_usize;
        let mut selected = Vec::new();
        for (_, entry) in evictable {
            if freed_chars >= overflow_chars {
                break;
            }
            freed_chars = freed_chars.saturating_add(entry.estimated_chars);
            selected.push(entry.id.clone());
        }
        if freed_chars >= overflow_chars {
            selected
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let existing_pinned = active.into_iter().map(|(_, e)| e).collect();

    PinnedBudgetCheck {
        current_chars,
        current_tokens,
        proposed_chars,
        proposed_tokens,
        budget_chars,
        budget_tokens,
        projected_chars,
        projected_tokens,
        overflow_tokens,
        exceeds_budget,
        existing_pinned,
        recommended_eviction_ids,
    }
}

/// Formats the canonical decision target for a pinned memory budget overflow card
/// (`memory:<project_slug>:<memory_id>`).
#[must_use]
pub fn build_pinned_budget_decision_target(project_slug: &str, memory_id: &str) -> String {
    format!(
        "{DECISION_TARGET_PREFIX}{}:{}",
        project_slug.trim().to_ascii_lowercase(),
        memory_id.trim()
    )
}

/// Parses a pinned memory budget decision target (`memory:<project_slug>:<memory_id>`)
/// into `(project_slug, memory_id)`.
#[must_use]
pub fn parse_pinned_budget_decision_target(target: &str) -> Option<(&str, &str)> {
    let trimmed = target.trim();
    let rest = trimmed.strip_prefix(DECISION_TARGET_PREFIX)?;
    let (project_slug, memory_id) = rest.split_once(':')?;
    if project_slug.is_empty()
        || memory_id.is_empty()
        || project_slug.chars().any(char::is_whitespace)
        || memory_id.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some((project_slug, memory_id))
}

fn decision_option(label: &str, description: &str, recommended: bool) -> ApprovalOptionInput {
    ApprovalOptionInput::Structured(ApprovalOptionSpec {
        label: label.to_string(),
        approves: None,
        description: Some(truncate_chars(
            &sanitize_single_line_text(description),
            MAX_OPTION_DESC_CHARS,
        )),
        recommended,
    })
}

fn escape_md_cell(raw: &str) -> String {
    sanitize_single_line_text(raw).replace('|', "\\|")
}

fn build_evict_description(candidate_slug: &str, check: &PinnedBudgetCheck) -> String {
    let mut slugs = Vec::new();
    let mut freed_chars = 0_usize;
    for id in &check.recommended_eviction_ids {
        if let Some(entry) = check.existing_pinned.iter().find(|e| e.id == *id) {
            slugs.push(entry.slug.as_str());
            freed_chars = freed_chars.saturating_add(entry.estimated_chars);
        }
    }
    let freed_tokens = estimate_tokens(freed_chars);

    let mut slug_summary = String::new();
    for (shown, slug) in slugs.iter().enumerate() {
        let sep = if shown == 0 { "" } else { ", " };
        if slug_summary.len() + sep.len() + slug.len() > 240 && shown > 0 {
            let remaining = slugs.len().saturating_sub(shown);
            let _ = write!(slug_summary, ", +{remaining} more");
            break;
        }
        slug_summary.push_str(sep);
        slug_summary.push_str(slug);
    }

    format!(
        "Demote lowest-priority pinned memories ({slug_summary}; frees ~{freed_tokens} tokens) to Ambient and pin '{candidate_slug}'."
    )
}

fn build_budget_details_markdown(candidate: &ProjectMemory, check: &PinnedBudgetCheck) -> String {
    let evict_set: BTreeSet<&str> = check
        .recommended_eviction_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut details = String::new();
    let _ = writeln!(
        details,
        "Pinning **{}** (`{}` · `{}` · priority {}) would exceed the project pinned memory budget.",
        escape_md_cell(&candidate.title),
        escape_md_cell(&candidate.slug),
        escape_md_cell(&candidate.kind),
        candidate.priority,
    );
    let _ = writeln!(details);
    let _ = writeln!(
        details,
        "- **Current pinned:** ~{} tokens ({} chars across {} memories)",
        check.current_tokens,
        check.current_chars,
        check.existing_pinned.len(),
    );
    let _ = writeln!(
        details,
        "- **Proposed memory:** +~{} tokens ({} chars)",
        check.proposed_tokens, check.proposed_chars,
    );
    let _ = writeln!(
        details,
        "- **Projected total:** ~{} tokens ({} chars) vs budget **~{} tokens** ({} chars) — overflow **+~{} tokens**",
        check.projected_tokens,
        check.projected_chars,
        check.budget_tokens,
        check.budget_chars,
        check.overflow_tokens,
    );

    if check.recommended_eviction_ids.is_empty() {
        let _ = writeln!(details);
        if check.proposed_chars > check.budget_chars {
            let _ = writeln!(
                details,
                "_Note: The proposed memory alone (~{} tokens) exceeds the entire ~{} token pinned budget, so automatic eviction cannot fit it._",
                check.proposed_tokens, check.budget_tokens,
            );
        } else {
            let _ = writeln!(
                details,
                "_Note: Existing repo-managed pinned memories (`.bridge/memories/`) cannot be automatically evicted to free enough budget._"
            );
        }
    }

    if !check.existing_pinned.is_empty() {
        let _ = writeln!(details);
        let _ = writeln!(
            details,
            "| Slug | Title | Priority | Est. Tokens | Source | Plan |"
        );
        let _ = writeln!(details, "| --- | --- | ---: | ---: | --- | --- |");
        for entry in &check.existing_pinned {
            let source = if entry.is_repo { "repo" } else { "hub" };
            let plan = if evict_set.contains(entry.id.as_str()) {
                "evict to ambient"
            } else if entry.is_repo {
                "fixed (repo)"
            } else {
                "keep"
            };
            let _ = writeln!(
                details,
                "| `{}` | {} | {} | ~{} | {} | {} |",
                escape_md_cell(&entry.slug),
                escape_md_cell(&entry.title),
                entry.priority,
                entry.estimated_tokens,
                source,
                plan,
            );
        }
    }

    details
}

/// Builds a Needs-You [`ApprovalKind::Decision`] card ([`CreateApproval`]) when pinning
/// `candidate` would exceed the project's pinned token budget.
#[must_use]
pub fn build_pinned_budget_decision_request(
    project_slug: &str,
    requester_id: &str,
    candidate: &ProjectMemory,
    check: &PinnedBudgetCheck,
) -> CreateApproval {
    let clean_project = project_slug.trim().to_ascii_lowercase();
    let clean_requester = {
        let r = requester_id.trim();
        if r.is_empty() {
            SYSTEM_AUTHOR_ID.to_string()
        } else {
            r.to_string()
        }
    };
    let requester_role = (clean_requester == SYSTEM_AUTHOR_ID).then_some(AgentRole::Admin);

    let safe_title = sanitize_single_line_text(&candidate.title);
    let safe_slug = sanitize_single_line_text(&candidate.slug);
    let title = truncate_chars(
        &format!(
            "Pinned memory budget overflow (+~{} tokens): {}",
            check.overflow_tokens, safe_title
        ),
        MAX_DECISION_TITLE_CHARS,
    );

    let has_eviction = !check.recommended_eviction_ids.is_empty();
    let single_exceeds_budget = check.proposed_chars > check.budget_chars;

    let mut options = Vec::with_capacity(4);
    if has_eviction {
        let evict_desc = build_evict_description(&safe_slug, check);
        options.push(decision_option(PINNED_BUDGET_OPT_EVICT, &evict_desc, true));
    }
    let compact_desc = format!(
        "Compact existing pinned memories to fit within the ~{} token budget while preserving core rules.",
        check.budget_tokens
    );
    options.push(decision_option(
        PINNED_BUDGET_OPT_COMPACT,
        &compact_desc,
        !has_eviction && !single_exceeds_budget,
    ));
    let keep_desc = format!(
        "Save '{safe_slug}' as an Ambient memory instead so it recalls on demand without using pinned budget."
    );
    options.push(decision_option(
        PINNED_BUDGET_OPT_KEEP_AMBIENT,
        &keep_desc,
        !has_eviction && single_exceeds_budget,
    ));
    let discard_desc = format!(
        "Discard the proposed memory '{safe_slug}' and leave existing pinned memories unchanged."
    );
    options.push(decision_option(
        PINNED_BUDGET_OPT_DISCARD,
        &discard_desc,
        false,
    ));

    CreateApproval {
        project_slug: clean_project.clone(),
        channel: DECISION_CHANNEL.to_string(),
        requester_id: clean_requester,
        requester_role,
        kind: ApprovalKind::Decision,
        action_kind: PINNED_BUDGET_DECISION_ACTION_KIND.to_string(),
        title,
        target: build_pinned_budget_decision_target(&clean_project, &candidate.id),
        multi_select: false,
        min_selections: None,
        max_selections: None,
        allow_other: false,
        details: build_budget_details_markdown(candidate, check),
        options,
        ttl_secs: None,
        post_message: true,
        source: MessageSource::System,
        session_run_id: None,
    }
}
