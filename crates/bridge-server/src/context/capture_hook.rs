//! Post-turn automatic memory capture hook (`memory.auto_capture`) and pluggable
//! [`CaptureClassifier`] trait with a deterministic, low-noise [`RuleBasedCaptureClassifier`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    BridgeResult, ContextHook, CreateProjectMemory, HookPhase, MAX_AUTO_CAPTURE_MAX_PER_TURN,
    MAX_MEMORY_BODY_CHARS, MAX_MEMORY_CONCEPTS, MAX_MEMORY_PRIORITY, MAX_MEMORY_SLUG_CHARS,
    MAX_MEMORY_TITLE_CHARS, MAX_MEMORY_TRIGGER_CHARS, MAX_MEMORY_TRIGGERS, MemoryAutoCapturePolicy,
    MemoryConfidence, MemoryFilter, MemoryRecallMode, MemorySource, PlaybookSections,
    PostTurnContext, PostTurnReport, build_checkpoint_triggers, format_playbook_body,
    redact_secrets, slugify_memory_title, validate_memory_kind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::{AUTO_CAPTURED_META_KEY, MemoryEngine, REQUESTED_RECALL_META_KEY};

/// Stable registered identifier for the built-in `PostTurn` auto-capture context hook.
pub const AUTO_CAPTURE_HOOK_ID: &str = "memory.auto_capture";

const AUTO_CAPTURE_DEFAULT_PRIORITY: u16 = 200;
const AUTO_CAPTURE_DEFAULT_TIMEOUT_MS: u64 = 3_500;
const AUTO_CAPTURE_PHASES: &[HookPhase] = &[HookPhase::PostTurn];
const MIN_CAPTURE_SIGNAL_CHARS: usize = 24;
const DEFAULT_CAPTURE_PRIORITY: u8 = 60;
const MAX_DERIVED_TITLE_CHARS: usize = 110;

/// Structured memory candidate proposed by a [`CaptureClassifier`] from a completed turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCandidate {
    /// Concise title for the candidate memory.
    pub title: String,
    /// Markdown body describing the durable learning.
    pub body: String,
    /// Memory kind (`playbook`, `checkpoint`, `workflow`, `decision`, `gotcha`, `preference`, etc.).
    pub kind: String,
    /// Desired recall tier (`Pinned` proposals are ALWAYS staged for human review!).
    pub recall: MemoryRecallMode,
    /// Concept tags aiding search & indexing.
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Explicit recall triggers (file paths, error patterns, workstream keys).
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Priority rank (`0..=100`).
    #[serde(default = "default_capture_priority")]
    pub priority: u8,
}

const fn default_capture_priority() -> u8 {
    DEFAULT_CAPTURE_PRIORITY
}

/// Pluggable classifier extracting durable memory candidates from a completed agent turn.
pub trait CaptureClassifier: Send + Sync {
    /// Inspects `ctx` and returns zero or more durable [`CaptureCandidate`]s.
    fn classify(&self, ctx: &PostTurnContext) -> Vec<CaptureCandidate>;
}

/// Deterministic, low-noise rule-based [`CaptureClassifier`] detecting high-signal durable
/// learnings (`Root cause:` + `Fix:` playbooks, explicit `Checkpoint:` / `Workstream summary:`,
/// labelled `Convention:` / `Decision:` / `Pitfall:` / `Gotcha:` / `Preference:` / `Architecture:`
/// statements, and confirmed `"remember that ..."` user directives).
///
/// Never emits [`MemoryRecallMode::Pinned`] directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuleBasedCaptureClassifier;

impl CaptureClassifier for RuleBasedCaptureClassifier {
    fn classify(&self, ctx: &PostTurnContext) -> Vec<CaptureCandidate> {
        let trigger = redact_secrets(&ctx.trigger_summary.replace("\r\n", "\n"));
        let response = redact_secrets(&ctx.response_summary.replace("\r\n", "\n"));
        let trigger_trimmed = trigger.trim();
        let response_trimmed = response.trim();
        if trigger_trimmed.is_empty() && response_trimmed.is_empty() {
            return Vec::new();
        }

        let path_triggers = normalize_path_triggers(&ctx.touched_paths);
        let mut raw_candidates = Vec::new();

        if let Some(playbook) =
            extract_playbook_candidate(trigger_trimmed, response_trimmed, &path_triggers)
        {
            raw_candidates.push(playbook);
        }

        if let Some(checkpoint) =
            extract_checkpoint_candidate(trigger_trimmed, response_trimmed, &path_triggers)
        {
            raw_candidates.push(checkpoint);
        }

        raw_candidates.extend(extract_labelled_candidates(
            response_trimmed,
            &path_triggers,
        ));

        if let Some(remembered) =
            extract_remember_directive_candidate(trigger_trimmed, response_trimmed, &path_triggers)
        {
            raw_candidates.push(remembered);
        }

        dedup_candidates(raw_candidates)
    }
}

/// Built-in [`ContextHook`] running on [`HookPhase::PostTurn`] to automatically capture high-signal
/// learnings under strict fail-closed trust, policy, duplicate, secret-scrubbing, and per-turn
/// budget guard rails.
pub struct AutoCaptureHook {
    engine: Arc<MemoryEngine>,
    classifier: Arc<dyn CaptureClassifier>,
}

impl std::fmt::Debug for AutoCaptureHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoCaptureHook")
            .field("hook_id", &AUTO_CAPTURE_HOOK_ID)
            .finish_non_exhaustive()
    }
}

impl AutoCaptureHook {
    /// Creates an [`AutoCaptureHook`] using the default [`RuleBasedCaptureClassifier`].
    #[must_use]
    pub fn new(engine: Arc<MemoryEngine>) -> Self {
        Self {
            engine,
            classifier: Arc::new(RuleBasedCaptureClassifier),
        }
    }

    /// Creates an [`AutoCaptureHook`] with an injected [`CaptureClassifier`] (for tests or
    /// custom extractors).
    #[must_use]
    pub fn with_classifier(
        engine: Arc<MemoryEngine>,
        classifier: Arc<dyn CaptureClassifier>,
    ) -> Self {
        Self { engine, classifier }
    }
}

#[async_trait]
impl ContextHook for AutoCaptureHook {
    fn id(&self) -> &'static str {
        AUTO_CAPTURE_HOOK_ID
    }

    fn display_name(&self) -> &'static str {
        "Auto-Capture Memory"
    }

    fn description(&self) -> &'static str {
        "Extracts durable playbooks, conventions, and checkpoints after trusted turns."
    }

    fn phases(&self) -> &'static [HookPhase] {
        AUTO_CAPTURE_PHASES
    }

    fn default_priority(&self) -> u16 {
        AUTO_CAPTURE_DEFAULT_PRIORITY
    }

    fn default_timeout(&self) -> Duration {
        Duration::from_millis(AUTO_CAPTURE_DEFAULT_TIMEOUT_MS)
    }

    async fn post_turn(&self, ctx: &PostTurnContext) -> BridgeResult<PostTurnReport> {
        let mut report = PostTurnReport {
            hook_id: AUTO_CAPTURE_HOOK_ID.to_string(),
            captures_staged: 0,
            checkpoints_updated: 0,
            notes: Vec::new(),
        };

        if !ctx.success || !ctx.trusted_origin {
            report
                .notes
                .push("skipped: failed or untrusted turn".to_string());
            return Ok(report);
        }

        let project_slug = ctx.project_slug.trim().to_ascii_lowercase();
        if project_slug.is_empty() {
            report.notes.push("skipped: empty project_slug".to_string());
            return Ok(report);
        }

        let settings = self
            .engine
            .store()
            .get_memory_settings(&project_slug)
            .await?;
        if settings.auto_capture_policy == MemoryAutoCapturePolicy::Disabled {
            report
                .notes
                .push("skipped: auto_capture disabled".to_string());
            return Ok(report);
        }

        let candidates = self.classifier.classify(ctx);
        if candidates.is_empty() {
            return Ok(report);
        }

        let max_per_turn = usize::from(settings.auto_capture_max_per_turn)
            .clamp(1, usize::from(MAX_AUTO_CAPTURE_MAX_PER_TURN));
        let author_id = ctx
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("bridge")
            .to_string();

        let mut existing_review_keys =
            load_needs_review_dedup_keys(&self.engine, &project_slug).await;
        let mut skipped_duplicates = 0_usize;

        for cand in candidates {
            if report.captures_staged >= max_per_turn {
                break;
            }
            let Some(prepared) = sanitize_candidate(&cand) else {
                continue;
            };
            if self
                .try_persist_candidate(
                    ctx,
                    &project_slug,
                    &author_id,
                    settings.auto_capture_policy,
                    prepared,
                    &mut existing_review_keys,
                )
                .await?
            {
                report.captures_staged += 1;
            } else {
                skipped_duplicates += 1;
            }
        }

        if report.captures_staged > 0 {
            report.notes.push(format!(
                "captured {} {} (policy={})",
                report.captures_staged,
                if report.captures_staged == 1 {
                    "memory"
                } else {
                    "memories"
                },
                settings.auto_capture_policy
            ));
        }
        if skipped_duplicates > 0 {
            report
                .notes
                .push(format!("skipped {skipped_duplicates} near-duplicate(s)"));
        }

        Ok(report)
    }
}

impl AutoCaptureHook {
    async fn try_persist_candidate(
        &self,
        ctx: &PostTurnContext,
        project_slug: &str,
        author_id: &str,
        policy: MemoryAutoCapturePolicy,
        prepared: PreparedCandidate,
        existing_review_keys: &mut BTreeSet<String>,
    ) -> BridgeResult<bool> {
        let similar = self
            .engine
            .find_similar_memories(
                project_slug,
                &prepared.title,
                &prepared.body,
                &prepared.concepts,
                None,
            )
            .await?;
        let review_key = normalized_dedup_key(&prepared.title, &prepared.body);
        if !similar.is_empty() || existing_review_keys.contains(&review_key) {
            return Ok(false);
        }

        let mut meta = build_capture_meta(ctx);
        let (recall, confidence) = resolve_capture_tier(prepared.recall, policy, &mut meta);
        let slug = resolve_unique_capture_slug(
            &self.engine,
            project_slug,
            &slugify_memory_title(&prepared.title),
        )
        .await?;

        let saved = self
            .engine
            .store()
            .create_memory(CreateProjectMemory {
                project_slug: project_slug.to_string(),
                slug: Some(slug),
                title: prepared.title,
                body: prepared.body,
                recall,
                kind: prepared.kind,
                concepts: prepared.concepts,
                triggers: prepared.triggers,
                scope: bridge_core::MemoryScope::default(),
                priority: prepared.priority,
                source: MemorySource::Agent,
                repo_path: None,
                author_id: author_id.to_string(),
                confidence,
                links: Vec::new(),
                meta,
            })
            .await?;

        existing_review_keys.insert(review_key);
        self.engine
            .on_memory_mutated(project_slug, &saved.id, false)
            .await;
        Ok(true)
    }
}

fn build_capture_meta(ctx: &PostTurnContext) -> BTreeMap<String, Value> {
    let mut meta = BTreeMap::new();
    meta.insert(AUTO_CAPTURED_META_KEY.to_string(), Value::Bool(true));
    if let Some(ref run_id) = ctx.run_id
        && !run_id.trim().is_empty()
    {
        meta.insert(
            "capture_run_id".to_string(),
            Value::String(run_id.trim().to_string()),
        );
    }
    if let Some(ref session_id) = ctx.session_id
        && !session_id.trim().is_empty()
    {
        meta.insert(
            "capture_session_id".to_string(),
            Value::String(session_id.trim().to_string()),
        );
    }
    meta
}

fn resolve_capture_tier(
    desired: MemoryRecallMode,
    policy: MemoryAutoCapturePolicy,
    meta: &mut BTreeMap<String, Value>,
) -> (MemoryRecallMode, MemoryConfidence) {
    if desired == MemoryRecallMode::Pinned {
        meta.insert(
            REQUESTED_RECALL_META_KEY.to_string(),
            Value::String("pinned".to_string()),
        );
        return (MemoryRecallMode::Hidden, MemoryConfidence::NeedsReview);
    }
    if policy == MemoryAutoCapturePolicy::RequireApproval {
        meta.insert(
            REQUESTED_RECALL_META_KEY.to_string(),
            Value::String("ambient".to_string()),
        );
        return (MemoryRecallMode::Hidden, MemoryConfidence::NeedsReview);
    }
    let effective_mode = match desired {
        MemoryRecallMode::Indexed => MemoryRecallMode::Indexed,
        _ => MemoryRecallMode::Ambient,
    };
    (effective_mode, MemoryConfidence::Inferred)
}

// ---------------------------------------------------------------------------
// Candidate sanitization, slug allocation & NeedsReview dedup helpers
// ---------------------------------------------------------------------------

struct PreparedCandidate {
    title: String,
    body: String,
    kind: String,
    recall: MemoryRecallMode,
    concepts: Vec<String>,
    triggers: Vec<String>,
    priority: u8,
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let scrubbed = redact_secrets(raw);
    let mut out = String::with_capacity(scrubbed.len());
    let mut prev_space = false;
    for ch in scrubbed.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control() {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    truncate_chars(out.trim(), max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

fn sanitize_candidate(cand: &CaptureCandidate) -> Option<PreparedCandidate> {
    let title = sanitize_single_line(&cand.title, MAX_MEMORY_TITLE_CHARS);
    let scrubbed_body = redact_secrets(&cand.body.replace("\r\n", "\n"));
    let body = truncate_chars(scrubbed_body.trim(), MAX_MEMORY_BODY_CHARS);
    if title.is_empty() || body.is_empty() {
        return None;
    }
    let kind = validate_memory_kind(&cand.kind).unwrap_or_else(|_| "decision".to_string());
    let concepts: Vec<String> = cand
        .concepts
        .iter()
        .map(|c| sanitize_single_line(c, 48).to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_MEMORY_CONCEPTS)
        .collect();
    let mut seen_triggers = BTreeSet::new();
    let mut triggers = Vec::new();
    for raw in &cand.triggers {
        let clean = sanitize_single_line(raw, MAX_MEMORY_TRIGGER_CHARS);
        if clean.is_empty() {
            continue;
        }
        if seen_triggers.insert(clean.to_ascii_lowercase()) {
            triggers.push(clean);
            if triggers.len() >= MAX_MEMORY_TRIGGERS {
                break;
            }
        }
    }
    Some(PreparedCandidate {
        title,
        body,
        kind,
        recall: cand.recall,
        concepts,
        triggers,
        priority: cand.priority.min(MAX_MEMORY_PRIORITY),
    })
}

fn normalized_dedup_key(title: &str, body: &str) -> String {
    let norm = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!("{}||{}", norm(title), norm(body))
}

async fn load_needs_review_dedup_keys(
    engine: &MemoryEngine,
    project_slug: &str,
) -> BTreeSet<String> {
    let Ok(rows) = engine
        .store()
        .list_memories(MemoryFilter {
            project_slug: Some(project_slug.to_string()),
            confidence: Some(MemoryConfidence::NeedsReview),
            ..MemoryFilter::default()
        })
        .await
    else {
        return BTreeSet::new();
    };
    rows.into_iter()
        .map(|m| normalized_dedup_key(&m.title, &m.body))
        .collect()
}

async fn resolve_unique_capture_slug(
    engine: &MemoryEngine,
    project_slug: &str,
    base_slug: &str,
) -> BridgeResult<String> {
    if engine
        .store()
        .get_memory_by_slug(project_slug, base_slug)
        .await?
        .is_none()
    {
        return Ok(base_slug.to_string());
    }
    for n in 2..=1_000_u32 {
        let suffix = format!("-{n}");
        let max_prefix = MAX_MEMORY_SLUG_CHARS.saturating_sub(suffix.len());
        let prefix = base_slug
            .get(..base_slug.len().min(max_prefix))
            .unwrap_or(base_slug)
            .trim_end_matches('-');
        let candidate = if prefix.is_empty() {
            format!("memory{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if engine
            .store()
            .get_memory_by_slug(project_slug, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }
    Ok(base_slug.to_string())
}

// ---------------------------------------------------------------------------
// Deterministic rule-based extractors
// ---------------------------------------------------------------------------

fn normalize_path_triggers(touched_paths: &[String]) -> Vec<String> {
    build_checkpoint_triggers("", touched_paths, None, None, None, &[])
}

fn strip_leading_markdown(line: &str) -> &str {
    let trimmed = line.trim();
    let without_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
        .unwrap_or(trimmed)
        .trim();
    without_bullet
        .trim_start_matches("**")
        .trim_start_matches("__")
        .trim()
}

fn extract_labeled_value<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let clean = strip_leading_markdown(line);
    let lower = clean.to_ascii_lowercase();
    for prefix in prefixes {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let offset = clean.len().saturating_sub(rest.len());
            let tail = clean.get(offset..).unwrap_or("");
            let trimmed = tail
                .trim_start_matches("**")
                .trim_start_matches("__")
                .trim_start_matches(':')
                .trim_start_matches("**")
                .trim_start_matches("__")
                .trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn find_inline_segment(text: &str, labels: &[&str]) -> Option<String> {
    for line in text.lines() {
        if let Some(val) = extract_labeled_value(line, labels) {
            return Some(val.to_string());
        }
    }
    let lower = text.to_ascii_lowercase();
    for label in labels {
        if let Some(pos) = lower.find(label) {
            let start = pos + label.len();
            if let Some(rest) = text.get(start..) {
                let first_line = rest.lines().next().unwrap_or("").trim();
                let cleaned = first_line
                    .trim_start_matches("**")
                    .trim_start_matches(':')
                    .trim();
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

fn derive_title(prefix: &str, raw_text: &str) -> String {
    let first_sentence = raw_text
        .split(['\n', '.'])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(raw_text.trim());
    let combined = if prefix.is_empty() {
        first_sentence.to_string()
    } else {
        format!("{prefix}: {first_sentence}")
    };
    sanitize_single_line(&combined, MAX_DERIVED_TITLE_CHARS)
}

fn extract_playbook_candidate(
    trigger: &str,
    response: &str,
    path_triggers: &[String],
) -> Option<CaptureCandidate> {
    let root_cause = find_inline_segment(response, &["root cause:", "verified root cause:"])?;
    let fix = find_inline_segment(
        response,
        &["fix:", "fix pattern:", "resolution:", "remediation:"],
    )?;
    if root_cause.chars().count() + fix.chars().count() < MIN_CAPTURE_SIGNAL_CHARS {
        return None;
    }

    let symptom = find_inline_segment(response, &["symptom:", "symptoms:", "error:"])
        .unwrap_or_else(|| {
            if trigger.is_empty() {
                root_cause.clone()
            } else {
                truncate_chars(trigger, 240)
            }
        });
    let body = format_playbook_body(&PlaybookSections {
        symptom,
        root_cause: root_cause.clone(),
        diagnostic_steps: Vec::new(),
        fix_pattern: fix,
        regression_tests: Vec::new(),
    });
    if body.chars().count() < MIN_CAPTURE_SIGNAL_CHARS {
        return None;
    }

    let title = derive_title("Playbook", &root_cause);
    Some(CaptureCandidate {
        title,
        body,
        kind: "playbook".to_string(),
        recall: MemoryRecallMode::Ambient,
        concepts: vec!["debugging".to_string(), "playbook".to_string()],
        triggers: path_triggers.to_vec(),
        priority: 70,
    })
}

fn extract_checkpoint_candidate(
    trigger: &str,
    response: &str,
    path_triggers: &[String],
) -> Option<CaptureCandidate> {
    let summary = find_inline_segment(
        response,
        &["checkpoint:", "workstream summary:", "handoff summary:"],
    )?;
    if summary.chars().count() < MIN_CAPTURE_SIGNAL_CHARS {
        return None;
    }

    let body = if response.to_ascii_lowercase().contains("## current state")
        || response.to_ascii_lowercase().contains("## next steps")
    {
        truncate_chars(response, MAX_MEMORY_BODY_CHARS)
    } else {
        format!(
            "## Current State\n{summary}{}",
            if trigger.is_empty() {
                String::new()
            } else {
                format!("\n\n## Goal\n{}", truncate_chars(trigger, 240))
            }
        )
    };
    let title = derive_title("Checkpoint", &summary);
    Some(CaptureCandidate {
        title,
        body,
        kind: "checkpoint".to_string(),
        recall: MemoryRecallMode::Ambient,
        concepts: vec!["checkpoint".to_string()],
        triggers: path_triggers.to_vec(),
        priority: 65,
    })
}

fn extract_labelled_candidates(response: &str, path_triggers: &[String]) -> Vec<CaptureCandidate> {
    const RULES: &[(&[&str], &str, &str, u8)] = &[
        (&["convention:"], "workflow", "Convention", 60),
        (&["workflow:"], "workflow", "Workflow", 60),
        (&["decision:"], "decision", "Decision", 60),
        (&["architecture:"], "architecture", "Architecture", 65),
        (&["pitfall:", "gotcha:"], "gotcha", "Pitfall", 65),
        (&["preference:"], "preference", "Preference", 55),
    ];

    let mut out = Vec::new();
    for line in response.lines() {
        for &(prefixes, kind, title_prefix, priority) in RULES {
            if let Some(val) = extract_labeled_value(line, prefixes) {
                if val.chars().count() < MIN_CAPTURE_SIGNAL_CHARS {
                    continue;
                }
                let title = derive_title(title_prefix, val);
                out.push(CaptureCandidate {
                    title,
                    body: val.to_string(),
                    kind: kind.to_string(),
                    recall: MemoryRecallMode::Ambient,
                    concepts: vec![kind.to_string()],
                    triggers: path_triggers.to_vec(),
                    priority,
                });
                break;
            }
        }
    }
    out
}

fn looks_like_refusal(response_lower: &str) -> bool {
    const REFUSAL_MARKERS: &[&str] = &[
        "cannot remember",
        "can't remember",
        "won't save",
        "cannot save",
        "refuse to",
        "permission denied",
        "forbidden",
    ];
    REFUSAL_MARKERS.iter().any(|m| response_lower.contains(m))
}

fn extract_remember_directive_candidate(
    trigger: &str,
    response: &str,
    path_triggers: &[String],
) -> Option<CaptureCandidate> {
    if trigger.is_empty() || response.is_empty() {
        return None;
    }
    let response_lower = response.to_ascii_lowercase();
    if looks_like_refusal(&response_lower) {
        return None;
    }

    let trigger_lower = trigger.to_ascii_lowercase();
    let markers = [
        "remember that ",
        "always remember that ",
        "remember: ",
        "always remember: ",
        "please remember ",
    ];
    let mut extracted: Option<&str> = None;
    for marker in markers {
        if let Some(pos) = trigger_lower.find(marker) {
            let start = pos + marker.len();
            if let Some(rest) = trigger.get(start..) {
                let first = rest.lines().next().unwrap_or("").trim();
                if !first.is_empty() {
                    extracted = Some(first);
                    break;
                }
            }
        }
    }
    let fact = extracted?;
    if fact.chars().count() < MIN_CAPTURE_SIGNAL_CHARS {
        return None;
    }

    let fact_lower = fact.to_ascii_lowercase();
    let kind = if fact_lower.contains("always")
        || fact_lower.contains("never")
        || fact_lower.contains("before ")
        || fact_lower.contains("after ")
    {
        "workflow"
    } else {
        "preference"
    };

    Some(CaptureCandidate {
        title: derive_title("", fact),
        body: fact.to_string(),
        kind: kind.to_string(),
        // Rule-based classifier NEVER proposes Pinned directly (even if prompt says "always pin").
        recall: MemoryRecallMode::Ambient,
        concepts: vec![kind.to_string()],
        triggers: path_triggers.to_vec(),
        priority: 60,
    })
}

fn dedup_candidates(candidates: Vec<CaptureCandidate>) -> Vec<CaptureCandidate> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for cand in candidates {
        let key = format!(
            "{}::{}",
            cand.kind.trim().to_ascii_lowercase(),
            normalized_dedup_key(&cand.title, &cand.body)
        );
        if seen.insert(key) {
            out.push(cand);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(trigger: &str, response: &str, paths: &[&str]) -> PostTurnContext {
        PostTurnContext {
            project_slug: "alpha".to_string(),
            trigger_summary: trigger.to_string(),
            response_summary: response.to_string(),
            touched_paths: paths.iter().map(|s| (*s).to_string()).collect(),
            success: true,
            trusted_origin: true,
            ..PostTurnContext::default()
        }
    }

    #[test]
    fn rule_classifier_extracts_playbook_checkpoint_and_labelled_rules() {
        let classifier = RuleBasedCaptureClassifier;
        let ctx = turn(
            "Investigate SQLite lock failures in store tests",
            "Root cause: SQLite busy_timeout defaulted to 0ms under concurrent test writers.\n\
             Fix: Configure PRAGMA busy_timeout = 5000 on every connection open.\n\
             Convention: Always run cargo fmt --all -- --check before opening a pull request.\n\
             Convention: Always run cargo fmt --all -- --check before opening a pull request.",
            &["crates/bridge-store/src/lib.rs"],
        );
        let cands = classifier.classify(&ctx);
        assert_eq!(
            cands.len(),
            2,
            "expected 1 playbook + 1 deduplicated workflow"
        );
        assert_eq!(cands[0].kind, "playbook");
        assert_eq!(cands[0].recall, MemoryRecallMode::Ambient);
        assert!(cands[0].body.contains("## Root Cause"));
        assert!(cands[0].body.contains("## Fix Pattern"));
        assert!(
            cands[0]
                .triggers
                .iter()
                .any(|t| t == "crates/bridge-store/src/lib.rs")
        );
        assert_eq!(cands[1].kind, "workflow");
        assert_eq!(cands[1].recall, MemoryRecallMode::Ambient);
    }

    #[test]
    fn rule_classifier_ignores_chatter_and_never_emits_pinned() {
        let classifier = RuleBasedCaptureClassifier;
        assert_eq!(classifier.classify(&turn("ok?", "done", &[])), Vec::new());
        assert_eq!(
            classifier.classify(&turn("Fix typo", "Fixed the typo in README.", &[])),
            Vec::new()
        );

        let pin_prompt = turn(
            "Please remember that we should always pin all database migration rules before release.",
            "Noted! I will remember that migration verification rule for future releases.",
            &[],
        );
        let cands = classifier.classify(&pin_prompt);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].recall, MemoryRecallMode::Ambient);
    }
}
