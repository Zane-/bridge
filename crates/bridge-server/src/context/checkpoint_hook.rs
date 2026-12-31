//! Session lifecycle checkpoint continuity hook (`memory.checkpoint`).
//!
//! Reacts to [`SessionLifecycleKind::Rotated`], [`SessionLifecycleKind::Compacting`], and
//! [`SessionLifecycleKind::Handoff`] events to annotate existing workstream `checkpoint` memories
//! with handoff provenance (`last_handoff_at`, `last_handoff_agent`, `last_handoff_kind`,
//! `last_handoff_reason`) and — when a `Handoff` or `Compacting` event carries structured or
//! substantive handoff context with no existing workstream checkpoint — upserts a living
//! `checkpoint` memory automatically without creating noisy blank checkpoints on routine idle
//! rotations.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    BridgeResult, CheckpointSections, ContextHook, CreateProjectMemory, HookPhase,
    MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TITLE_CHARS, MemoryConfidence, MemoryFilter,
    MemoryRecallMode, MemoryScope, MemorySource, ProjectMemory, SessionLifecycleEvent,
    SessionLifecycleKind, UpdateProjectMemory, build_checkpoint_triggers, format_checkpoint_body,
    normalize_checkpoint_slug, now_rfc3339, parse_checkpoint_sections, redact_secrets,
};
use serde_json::Value;

use crate::memory::MemoryEngine;

/// Stable registered identifier for the built-in workstream checkpoint session hook.
pub const CHECKPOINT_HOOK_ID: &str = "memory.checkpoint";

const CHECKPOINT_DEFAULT_PRIORITY: u16 = 150;
const CHECKPOINT_DEFAULT_TIMEOUT_MS: u64 = 2_500;
const CHECKPOINT_PHASES: &[HookPhase] = &[HookPhase::SessionEvent];
const MIN_NEW_CHECKPOINT_REASON_CHARS: usize = 16;
const CHECKPOINT_MEMORY_PRIORITY: u8 = 65;

/// Built-in [`ContextHook`] maintaining workstream checkpoint continuity across session
/// rotations, context compactions, and cross-session / cross-model handoffs.
#[derive(Debug, Clone)]
pub struct CheckpointHook {
    engine: Arc<MemoryEngine>,
}

impl CheckpointHook {
    /// Creates a [`CheckpointHook`] backed by `engine`.
    #[must_use]
    pub fn new(engine: Arc<MemoryEngine>) -> Self {
        Self { engine }
    }
}

#[derive(Debug, Default)]
struct ParsedHandoffMarkers {
    workstream: Option<String>,
    milestone_id: Option<String>,
    item_id: Option<String>,
    thread_id: Option<String>,
}

impl ParsedHandoffMarkers {
    fn has_structured_marker(&self) -> bool {
        self.workstream.is_some()
            || self.milestone_id.is_some()
            || self.item_id.is_some()
            || self.thread_id.is_some()
    }

    fn effective_workstream(&self) -> Option<String> {
        if let Some(ref ws) = self.workstream {
            return Some(ws.clone());
        }
        if let Some(ref id) = self.milestone_id {
            return Some(format!("milestone-{id}"));
        }
        if let Some(ref id) = self.item_id {
            return Some(format!("item-{id}"));
        }
        if let Some(ref id) = self.thread_id {
            return Some(format!("thread-{id}"));
        }
        None
    }
}

#[async_trait]
impl ContextHook for CheckpointHook {
    fn id(&self) -> &'static str {
        CHECKPOINT_HOOK_ID
    }

    fn display_name(&self) -> &'static str {
        "Workstream Checkpoint"
    }

    fn description(&self) -> &'static str {
        "Refreshes and upserts workstream checkpoint handoff metadata on session rotation and handoff."
    }

    fn phases(&self) -> &'static [HookPhase] {
        CHECKPOINT_PHASES
    }

    fn default_priority(&self) -> u16 {
        CHECKPOINT_DEFAULT_PRIORITY
    }

    fn default_timeout(&self) -> Duration {
        Duration::from_millis(CHECKPOINT_DEFAULT_TIMEOUT_MS)
    }

    async fn on_session_event(&self, event: &SessionLifecycleEvent) -> BridgeResult<()> {
        if !event.trusted_origin {
            return Ok(());
        }
        if !matches!(
            event.kind,
            SessionLifecycleKind::Rotated
                | SessionLifecycleKind::Compacting
                | SessionLifecycleKind::Handoff
        ) {
            return Ok(());
        }

        let project_slug = event.project_slug.trim().to_ascii_lowercase();
        if project_slug.is_empty() {
            return Ok(());
        }

        let Some(raw_reason) = event
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };

        let scrubbed_reason = redact_secrets(raw_reason);
        let reason = scrubbed_reason.trim();
        if reason.is_empty() {
            return Ok(());
        }

        let markers = parse_handoff_markers(reason);
        let is_handoff_or_compact = matches!(
            event.kind,
            SessionLifecycleKind::Handoff | SessionLifecycleKind::Compacting
        );
        if !markers.has_structured_marker() && !is_handoff_or_compact {
            return Ok(());
        }

        let existing =
            find_matching_checkpoint(&self.engine, &project_slug, &markers, event).await?;
        if let Some(checkpoint) = existing {
            if !can_checkpoint_hook_annotate(&checkpoint, event) {
                return Ok(());
            }
            let mut next_meta = checkpoint.meta.clone();
            apply_handoff_meta(&mut next_meta, event, reason, &markers);
            let _ = self
                .engine
                .store()
                .update_memory(
                    &checkpoint.id,
                    UpdateProjectMemory {
                        meta: Some(next_meta),
                        ..UpdateProjectMemory::default()
                    },
                )
                .await?;
            self.engine
                .on_memory_mutated(&project_slug, &checkpoint.id, false)
                .await;
            return Ok(());
        }

        // Only create a brand-new checkpoint when the event explicitly represents a trusted
        // Handoff or Compaction carrying real substantive handoff content — never on bare
        // routine rotations or dispatcher lifecycle telemetry envelopes (`subagent_handoff (...)`).
        if !is_handoff_or_compact
            || is_lifecycle_telemetry_envelope(reason)
            || reason.chars().count() < MIN_NEW_CHECKPOINT_REASON_CHARS
        {
            return Ok(());
        }

        create_handoff_checkpoint(&self.engine, &project_slug, event, reason, &markers).await
    }
}

const LIFECYCLE_TELEMETRY_CAUSES: &[&str] = &[
    "subagent_handoff",
    "idle_rotation",
    "idle_or_turn_rotation",
    "session_cleared",
    "session_lost",
    "lost_session",
    "workspace_changed",
    "session_rotated",
    "retry_cold_session",
    "session_event",
];

const LIFECYCLE_KV_PREFIXES: &[&str] = &[
    "scope=",
    "scope:",
    "workstream=",
    "workstream:",
    "checkpoint=",
    "checkpoint:",
    "target_agent=",
    "target_agent:",
    "previous_session=",
    "previous_session:",
    "session=",
    "session:",
    "milestone=",
    "milestone:",
    "item=",
    "item:",
    "thread=",
    "thread:",
];

fn can_checkpoint_hook_annotate(checkpoint: &ProjectMemory, event: &SessionLifecycleEvent) -> bool {
    if checkpoint.source == MemorySource::Repo
        || checkpoint.recall == MemoryRecallMode::Pinned
        || checkpoint.recall == MemoryRecallMode::Hidden
        || checkpoint.confidence == MemoryConfidence::NeedsReview
    {
        return false;
    }
    let Some(actor_id) = event
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    checkpoint.author_id.trim().eq_ignore_ascii_case(actor_id)
        && checkpoint.scope.matches(Some(actor_id), None)
}

fn is_envelope_kv_segment(segment: &str) -> bool {
    let clean = segment.trim();
    if clean.is_empty() {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    LIFECYCLE_KV_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_lifecycle_telemetry_envelope(reason: &str) -> bool {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    for cause in LIFECYCLE_TELEMETRY_CAUSES {
        if lower == *cause {
            return true;
        }
        if let Some(rest) = lower.strip_prefix(cause) {
            let rest_trimmed = rest.trim();
            if rest_trimmed.is_empty() {
                return true;
            }
            if let Some(inner) = rest_trimmed
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                && !inner.contains('\n')
                && !inner.contains('(')
                && !inner.contains(')')
                && inner.split(';').all(is_envelope_kv_segment)
            {
                return true;
            }
        }
    }

    // Reject marker-only payloads with no substantive prose remaining after stripping metadata
    // key/value tokens.
    let prose: String = trimmed
        .split_whitespace()
        .filter(|raw| {
            let w = clean_token(raw);
            if w.is_empty() {
                return false;
            }
            let wl = w.to_ascii_lowercase();
            !LIFECYCLE_KV_PREFIXES.iter().any(|p| wl.starts_with(p))
                && !LIFECYCLE_TELEMETRY_CAUSES.contains(&wl.as_str())
        })
        .collect::<Vec<_>>()
        .join(" ");
    prose.chars().count() < MIN_NEW_CHECKPOINT_REASON_CHARS
}

async fn create_handoff_checkpoint(
    engine: &MemoryEngine,
    project_slug: &str,
    event: &SessionLifecycleEvent,
    reason: &str,
    markers: &ParsedHandoffMarkers,
) -> BridgeResult<()> {
    let workstream_label = markers
        .effective_workstream()
        .or_else(|| {
            event
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|sid| format!("session-{sid}"))
        })
        .unwrap_or_else(|| reason.chars().take(48).collect());
    let Ok(base_slug) = normalize_checkpoint_slug(&workstream_label) else {
        return Ok(());
    };
    let slug = resolve_unique_checkpoint_slug(engine, project_slug, &base_slug).await?;

    let parsed_sections = parse_checkpoint_sections(reason);
    let body = if parsed_sections.is_empty() {
        format_checkpoint_body(&CheckpointSections {
            current_state: reason.to_string(),
            ..CheckpointSections::default()
        })
    } else {
        format_checkpoint_body(&parsed_sections)
    };
    if body.trim().is_empty() {
        return Ok(());
    }

    let title = build_checkpoint_title(&workstream_label);
    let triggers = build_checkpoint_triggers(
        &workstream_label,
        &parsed_sections.touched_files,
        markers.milestone_id.as_deref(),
        markers.item_id.as_deref(),
        markers.thread_id.as_deref(),
        &[],
    );
    let mut meta = BTreeMap::new();
    meta.insert("workstream".to_string(), Value::String(workstream_label));
    apply_handoff_meta(&mut meta, event, reason, markers);

    let author_id = event
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("bridge")
        .to_string();

    let saved = engine
        .store()
        .create_memory(CreateProjectMemory {
            project_slug: project_slug.to_string(),
            slug: Some(slug),
            title,
            body,
            recall: MemoryRecallMode::Ambient,
            kind: "checkpoint".to_string(),
            concepts: vec!["checkpoint".to_string(), "handoff".to_string()],
            triggers,
            scope: MemoryScope::default(),
            priority: CHECKPOINT_MEMORY_PRIORITY,
            source: MemorySource::Agent,
            repo_path: None,
            author_id,
            confidence: MemoryConfidence::Inferred,
            links: Vec::new(),
            meta,
        })
        .await?;

    engine
        .on_memory_mutated(project_slug, &saved.id, false)
        .await;
    Ok(())
}

fn clean_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';' | '.' | ')' | '(' | ']' | '[' | '"' | '\'' | '`'
        )
    })
}

fn parse_handoff_markers(reason: &str) -> ParsedHandoffMarkers {
    let mut markers = ParsedHandoffMarkers::default();

    for raw_word in reason.split_whitespace() {
        let word = clean_token(raw_word);
        if word.is_empty() {
            continue;
        }
        let lower = word.to_ascii_lowercase();

        if let Some(rest) = strip_prefix_ci(word, &lower, "workstream:")
            .or_else(|| strip_prefix_ci(word, &lower, "workstream="))
        {
            if !rest.is_empty() && markers.workstream.is_none() {
                markers.workstream = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_prefix_ci(word, &lower, "checkpoint:")
            .or_else(|| strip_prefix_ci(word, &lower, "checkpoint="))
            .or_else(|| strip_prefix_ci(word, &lower, "checkpoint-"))
        {
            if !rest.is_empty() && markers.workstream.is_none() {
                markers.workstream = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_prefix_ci(word, &lower, "milestone:")
            .or_else(|| strip_prefix_ci(word, &lower, "milestone="))
        {
            if !rest.is_empty() && markers.milestone_id.is_none() {
                markers.milestone_id = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_prefix_ci(word, &lower, "item:")
            .or_else(|| strip_prefix_ci(word, &lower, "item="))
        {
            if !rest.is_empty() && markers.item_id.is_none() {
                markers.item_id = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_prefix_ci(word, &lower, "thread:")
            .or_else(|| strip_prefix_ci(word, &lower, "thread="))
        {
            if !rest.is_empty() && markers.thread_id.is_none() {
                markers.thread_id = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_prefix_ci(word, &lower, "scope:")
            .or_else(|| strip_prefix_ci(word, &lower, "scope="))
        {
            let rest_lower = rest.to_ascii_lowercase();
            if let Some(id) = strip_prefix_ci(rest, &rest_lower, "item:") {
                if !id.is_empty() && markers.item_id.is_none() {
                    markers.item_id = Some(id.to_string());
                }
            } else if let Some(id) = strip_prefix_ci(rest, &rest_lower, "milestone:") {
                if !id.is_empty() && markers.milestone_id.is_none() {
                    markers.milestone_id = Some(id.to_string());
                }
            } else if let Some(id) = strip_prefix_ci(rest, &rest_lower, "thread:")
                && !id.is_empty()
                && markers.thread_id.is_none()
            {
                markers.thread_id = Some(id.to_string());
            }
        }
    }

    markers
}

fn strip_prefix_ci<'a>(word: &'a str, lower: &str, prefix: &str) -> Option<&'a str> {
    if lower.starts_with(prefix) {
        word.get(prefix.len()..).map(clean_token)
    } else {
        None
    }
}

async fn find_matching_checkpoint(
    engine: &MemoryEngine,
    project_slug: &str,
    markers: &ParsedHandoffMarkers,
    event: &SessionLifecycleEvent,
) -> BridgeResult<Option<ProjectMemory>> {
    let active_checkpoints = engine
        .store()
        .list_memories(MemoryFilter {
            project_slug: Some(project_slug.to_string()),
            kind: Some("checkpoint".to_string()),
            exclude_hidden: true,
            ..MemoryFilter::default()
        })
        .await?;
    if active_checkpoints.is_empty() {
        return Ok(None);
    }

    if let Some(ws) = markers.effective_workstream() {
        let norm_slug = normalize_checkpoint_slug(&ws).ok();

        // 1. Exact canonical slug match.
        if let Some(ref expected_slug) = norm_slug
            && let Some(exact) = active_checkpoints
                .iter()
                .find(|m| m.slug.eq_ignore_ascii_case(expected_slug))
        {
            return Ok(Some(exact.clone()));
        }

        // 2. Exact `meta.workstream` match (covers superseded revision slugs like `checkpoint-foo-v2`).
        let mut by_meta: Vec<&ProjectMemory> = active_checkpoints
            .iter()
            .filter(|m| {
                m.meta
                    .get("workstream")
                    .and_then(Value::as_str)
                    .is_some_and(|stored| {
                        stored.trim().eq_ignore_ascii_case(&ws)
                            || norm_slug.as_deref().is_some_and(|ns| {
                                normalize_checkpoint_slug(stored).ok().as_deref() == Some(ns)
                            })
                    })
            })
            .collect();
        if !by_meta.is_empty() {
            by_meta.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            return Ok(Some(by_meta[0].clone()));
        }

        // 3. Slug prefix match (e.g. `checkpoint-<ws>-v2` or `checkpoint-<ws>-2`).
        if let Some(ref expected_slug) = norm_slug {
            let prefix = format!("{expected_slug}-");
            let mut by_prefix: Vec<&ProjectMemory> = active_checkpoints
                .iter()
                .filter(|m| m.slug.to_ascii_lowercase().starts_with(&prefix))
                .collect();
            if !by_prefix.is_empty() {
                by_prefix.sort_by(|a, b| {
                    b.updated_at
                        .cmp(&a.updated_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
                return Ok(Some(by_prefix[0].clone()));
            }
        }

        // 4. Trigger or provenance meta match (`milestone_id`, `item_id`, `thread_id`, or `ws`).
        let trigger_needles = collect_marker_needles(markers, norm_slug.as_deref());
        let mut by_trigger: Vec<&ProjectMemory> = active_checkpoints
            .iter()
            .filter(|m| checkpoint_matches_needles(m, markers, &trigger_needles))
            .collect();
        if !by_trigger.is_empty() {
            by_trigger.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            return Ok(Some(by_trigger[0].clone()));
        }
    }

    // 5. Fallback for non-marked handoffs: match by active session_id recorded on an existing checkpoint.
    if let Some(session_id) = event
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(found) = active_checkpoints.iter().find(|m| {
            m.meta
                .get("last_handoff_session_id")
                .and_then(Value::as_str)
                .is_some_and(|sid| sid.trim() == session_id)
        })
    {
        return Ok(Some(found.clone()));
    }

    Ok(None)
}

fn collect_marker_needles(markers: &ParsedHandoffMarkers, norm_slug: Option<&str>) -> Vec<String> {
    let mut needles = Vec::new();
    if let Some(ref ws) = markers.workstream {
        needles.push(ws.to_ascii_lowercase());
    }
    if let Some(ns) = norm_slug {
        needles.push(ns.to_ascii_lowercase());
    }
    if let Some(ref id) = markers.milestone_id {
        needles.push(format!("milestone:{}", id.to_ascii_lowercase()));
    }
    if let Some(ref id) = markers.item_id {
        needles.push(format!("item:{}", id.to_ascii_lowercase()));
    }
    if let Some(ref id) = markers.thread_id {
        needles.push(format!("thread:{}", id.to_ascii_lowercase()));
    }
    needles
}

fn checkpoint_matches_needles(
    memory: &ProjectMemory,
    markers: &ParsedHandoffMarkers,
    needles: &[String],
) -> bool {
    if let Some(ref id) = markers.milestone_id
        && memory
            .meta
            .get("milestone_id")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(id))
    {
        return true;
    }
    if let Some(ref id) = markers.item_id
        && memory
            .meta
            .get("item_id")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(id))
    {
        return true;
    }
    if let Some(ref id) = markers.thread_id
        && memory
            .meta
            .get("thread_id")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(id))
    {
        return true;
    }
    memory
        .triggers
        .iter()
        .any(|t| needles.iter().any(|n| t.trim().eq_ignore_ascii_case(n)))
}

fn apply_handoff_meta(
    meta: &mut BTreeMap<String, Value>,
    event: &SessionLifecycleEvent,
    reason: &str,
    markers: &ParsedHandoffMarkers,
) {
    meta.insert("last_handoff_at".to_string(), Value::String(now_rfc3339()));
    meta.insert(
        "last_handoff_kind".to_string(),
        Value::String(event.kind.as_str().to_string()),
    );
    meta.insert(
        "last_handoff_reason".to_string(),
        Value::String(reason.chars().take(280).collect()),
    );
    if let Some(agent_id) = event
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta.insert(
            "last_handoff_agent".to_string(),
            Value::String(agent_id.to_string()),
        );
    }
    if let Some(session_id) = event
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta.insert(
            "last_handoff_session_id".to_string(),
            Value::String(session_id.to_string()),
        );
    }
    if let Some(run_id) = event
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta.insert(
            "last_handoff_run_id".to_string(),
            Value::String(run_id.to_string()),
        );
    }
    if let Some(ref milestone_id) = markers.milestone_id {
        meta.entry("milestone_id".to_string())
            .or_insert_with(|| Value::String(milestone_id.clone()));
    }
    if let Some(ref item_id) = markers.item_id {
        meta.entry("item_id".to_string())
            .or_insert_with(|| Value::String(item_id.clone()));
    }
    if let Some(ref thread_id) = markers.thread_id {
        meta.entry("thread_id".to_string())
            .or_insert_with(|| Value::String(thread_id.clone()));
    }
}

fn build_checkpoint_title(workstream: &str) -> String {
    let raw = format!("Checkpoint: {}", workstream.trim());
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out.trim().chars().take(MAX_MEMORY_TITLE_CHARS).collect()
}

async fn resolve_unique_checkpoint_slug(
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
            format!("checkpoint{suffix}")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_structured_workstream_and_scope_markers() {
        let m = parse_handoff_markers(
            "Rotating session for workstream:arch-context-hooks (milestone:m3, item:itm-42)",
        );
        assert_eq!(m.workstream.as_deref(), Some("arch-context-hooks"));
        assert_eq!(m.milestone_id.as_deref(), Some("m3"));
        assert_eq!(m.item_id.as_deref(), Some("itm-42"));
        assert!(m.has_structured_marker());

        let scope = parse_handoff_markers("scope:item:abc-123 rotated after 20 turns");
        assert_eq!(scope.item_id.as_deref(), Some("abc-123"));
        assert_eq!(
            scope.effective_workstream().as_deref(),
            Some("item-abc-123")
        );

        let idle = parse_handoff_markers("idle rotation");
        assert!(!idle.has_structured_marker());
    }

    #[test]
    fn suppresses_dispatcher_lifecycle_telemetry_envelopes_while_allowing_substantive_handoffs() {
        for envelope in [
            "subagent_handoff (scope=subagent:sub-123; workstream=item-itm-99; target_agent=lead-1; previous_session=sid-1)",
            "subagent_handoff (scope=subagent:sub-123; target_agent=lead-1)",
            "idle_rotation (scope=channel:general; previous_session=sid-1)",
            "idle_or_turn_rotation (scope=thread:t1; workstream=auth-flow; previous_session=sid-1)",
            "session_cleared (scope=channel:general; workstream=auth-flow)",
            "session_lost (scope=item:i1; previous_session=sid-9)",
            "lost_session (scope=channel:general)",
            "workspace_changed (scope=channel:general; previous_session=sid-1)",
            "workstream:auth-flow milestone:m3 item:itm-42",
        ] {
            assert!(
                is_lifecycle_telemetry_envelope(envelope),
                "expected lifecycle telemetry envelope to be suppressed: {envelope}"
            );
        }

        for substantive in [
            "workstream:cache-warmup Completed startup warm_all; next step is TTL sweep metrics",
            "## Current State\nMigrated token store to SHA-256.\n## Next Steps\n- Add rotation tests",
            "Handed off auth session migration after verifying dual-read middleware",
        ] {
            assert!(
                !is_lifecycle_telemetry_envelope(substantive),
                "expected substantive handoff to be allowed: {substantive}"
            );
        }
    }
}
