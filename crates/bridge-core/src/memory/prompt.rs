//! Prompt section rendering and deterministic revision hashing for project memories.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use super::{
    MAX_AMBIENT_CHAR_BUDGET, MAX_MEMORY_INDEX_PROMPT_CHARS, MAX_PINNED_CHAR_BUDGET,
    MemoryRecallHit, ProjectMemory,
};

/// Input to [`format_memory_prompt_section`].
#[derive(Debug, Clone)]
pub struct MemoryPromptInput<'a> {
    /// Pinned memories matching the caller's scope (sorted by priority descending inside formatter).
    pub pinned: &'a [ProjectMemory],
    /// Ranked ambient recall hits matching the caller's scope & query (rank order preserved).
    pub ambient: &'a [MemoryRecallHit],
    /// Distinct concepts available in indexed/ambient memories for `[MEMORY INDEX]`.
    pub indexed_concepts: &'a [String],
    /// Total number of non-pinned, non-hidden memories available on demand.
    pub indexed_count: usize,
    /// Character budget for `[PINNED MEMORIES]` (clamped to [`MAX_PINNED_CHAR_BUDGET`]).
    pub pinned_char_budget: usize,
    /// Character budget for `[RECALLED MEMORIES]` (clamped to [`MAX_AMBIENT_CHAR_BUDGET`]).
    pub ambient_char_budget: usize,
    /// When `Some(prev)` matches the computed `pinned_revision`, `[PINNED MEMORIES]` is omitted
    /// from `prompt_section` so resumed sessions skip re-injecting unchanged pinned rules.
    pub skip_pinned_if_revision: Option<&'a str>,
}

/// Budgeted prompt formatting result produced by [`format_memory_prompt_section`].
#[derive(Debug, Clone, PartialEq)]
pub struct FormattedMemoryPrompt {
    /// Pinned memories fitting within `pinned_char_budget`, in injection order.
    pub included_pinned: Vec<ProjectMemory>,
    /// Characters emitted for `[PINNED MEMORIES]` (`0` when skipped on resume or empty).
    pub pinned_chars: usize,
    /// Number of matching pinned memories dropped due to budget exhaustion.
    pub pinned_dropped: usize,
    /// Deterministic SHA-256 hex digest of the budgeted pinned set.
    pub pinned_revision: String,
    /// `true` when `skip_pinned_if_revision` matched `pinned_revision` and pinned rules were omitted.
    pub pinned_skipped: bool,
    /// Ambient recall hits fitting within `ambient_char_budget`, in rank order.
    pub included_ambient: Vec<MemoryRecallHit>,
    /// Characters emitted for `[RECALLED MEMORIES]`.
    pub ambient_chars: usize,
    /// Number of ambient hits dropped due to budget exhaustion.
    pub ambient_dropped: usize,
    /// Concepts rendered in the compact `[MEMORY INDEX]` directory.
    pub included_concepts: Vec<String>,
    /// Combined prompt section ready to inject into a dispatched turn (empty if nothing fits).
    pub prompt_section: String,
}

fn truncate_to_char_budget(text: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "\n...[memory truncated to fit budget]";
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let suffix_len = SUFFIX.chars().count();
    if max_chars <= suffix_len {
        return text.chars().take(max_chars).collect();
    }
    let prefix: String = text.chars().take(max_chars - suffix_len).collect();
    format!("{prefix}{SUFFIX}")
}

fn render_pinned_item(memory: &ProjectMemory) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "### {} [{} · slug:{}]",
        memory.title.trim(),
        memory.kind.trim(),
        memory.slug.trim()
    );
    out.push_str(memory.body.trim());
    out.push('\n');
    out
}

fn render_ambient_item(hit: &MemoryRecallHit) -> String {
    let mut out = String::new();
    let reason = hit.reason.trim();
    if reason.is_empty() {
        let _ = writeln!(
            out,
            "### {} [{} · slug:{} · score:{:.2}]",
            hit.memory.title.trim(),
            hit.memory.kind.trim(),
            hit.memory.slug.trim(),
            hit.score
        );
    } else {
        let _ = writeln!(
            out,
            "### {} [{} · slug:{} · score:{:.2} · {}]",
            hit.memory.title.trim(),
            hit.memory.kind.trim(),
            hit.memory.slug.trim(),
            hit.score,
            reason
        );
    }
    out.push_str(hit.memory.body.trim());
    out.push('\n');
    out
}

/// Computes a deterministic SHA-256 hex digest identifying a set of pinned memories.
///
/// Order-independent with respect to caller slice order (sorts canonically by `priority DESC`,
/// `updated_at DESC`, `slug ASC`, `id ASC`) and sensitive to `(id, slug, content_hash, priority)`.
#[must_use]
pub fn compute_pinned_revision(pinned: &[ProjectMemory]) -> String {
    let mut ordered: Vec<&ProjectMemory> = pinned.iter().collect();
    sort_pinned(&mut ordered);

    let mut hasher = Sha256::new();
    hasher.update(b"bridge-memory-pinned/v1\n");
    let count = u64::try_from(ordered.len()).unwrap_or(u64::MAX);
    hasher.update(count.to_le_bytes());
    for m in ordered {
        for field in [m.id.as_str(), m.slug.as_str(), m.content_hash.as_str()] {
            let len = u64::try_from(field.len()).unwrap_or(u64::MAX);
            hasher.update(len.to_le_bytes());
            hasher.update(field.as_bytes());
        }
        hasher.update([m.priority]);
    }
    hex::encode(hasher.finalize())
}

fn sort_pinned(items: &mut [&ProjectMemory]) {
    items.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.slug.cmp(&b.slug))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn format_pinned_section(
    pinned: &[ProjectMemory],
    budget: usize,
) -> (Vec<ProjectMemory>, usize, String) {
    const HEADER: &str = "[PINNED MEMORIES]\nAlways follow these project rules:\n\n";

    let mut sorted: Vec<&ProjectMemory> = pinned.iter().collect();
    sort_pinned(&mut sorted);

    let budget = budget.min(MAX_PINNED_CHAR_BUDGET);
    if sorted.is_empty() || budget == 0 {
        return (Vec::new(), sorted.len(), String::new());
    }

    let header_chars = HEADER.chars().count();
    if header_chars >= budget {
        return (Vec::new(), sorted.len(), String::new());
    }

    let mut out = String::from(HEADER);
    let mut used = header_chars;
    let mut included = Vec::new();
    let mut dropped = 0_usize;

    for memory in sorted {
        let block = render_pinned_item(memory);
        let sep = if included.is_empty() { "" } else { "\n" };
        let needed = sep.chars().count() + block.chars().count();
        if used + needed <= budget {
            out.push_str(sep);
            out.push_str(&block);
            used += needed;
            included.push(memory.clone());
        } else if included.is_empty() {
            let remaining = budget.saturating_sub(used);
            if remaining >= 64 {
                let clipped = truncate_to_char_budget(&block, remaining);
                used += clipped.chars().count();
                out.push_str(&clipped);
                included.push(memory.clone());
            } else {
                dropped += 1;
            }
        } else {
            dropped += 1;
        }
    }

    let section = if included.is_empty() {
        String::new()
    } else {
        out
    };
    (included, dropped, section)
}

fn format_ambient_section(
    ambient: &[MemoryRecallHit],
    already_pinned_ids: &BTreeSet<String>,
    budget: usize,
) -> (Vec<MemoryRecallHit>, usize, String) {
    const HEADER: &str = "[RECALLED MEMORIES]\nRelevant project knowledge for this turn:\n\n";

    let candidates: Vec<&MemoryRecallHit> = ambient
        .iter()
        .filter(|h| !already_pinned_ids.contains(&h.memory.id))
        .collect();

    let budget = budget.min(MAX_AMBIENT_CHAR_BUDGET);
    if candidates.is_empty() || budget == 0 {
        return (Vec::new(), candidates.len(), String::new());
    }

    let header_chars = HEADER.chars().count();
    if header_chars >= budget {
        return (Vec::new(), candidates.len(), String::new());
    }

    let mut out = String::from(HEADER);
    let mut used = header_chars;
    let mut included = Vec::new();
    let mut dropped = 0_usize;

    for hit in candidates {
        let block = render_ambient_item(hit);
        let sep = if included.is_empty() { "" } else { "\n" };
        let needed = sep.chars().count() + block.chars().count();
        if used + needed <= budget {
            out.push_str(sep);
            out.push_str(&block);
            used += needed;
            included.push(hit.clone());
        } else if included.is_empty() {
            let remaining = budget.saturating_sub(used);
            if remaining >= 64 {
                let clipped = truncate_to_char_budget(&block, remaining);
                used += clipped.chars().count();
                out.push_str(&clipped);
                included.push(hit.clone());
            } else {
                dropped += 1;
            }
        } else {
            dropped += 1;
        }
    }

    let section = if included.is_empty() {
        String::new()
    } else {
        out
    };
    (included, dropped, section)
}

fn format_memory_index_section(
    indexed_concepts: &[String],
    indexed_count: usize,
) -> (Vec<String>, String) {
    let concepts: Vec<String> = indexed_concepts
        .iter()
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if concepts.is_empty() && indexed_count == 0 {
        return (Vec::new(), String::new());
    }

    let header = format!(
        "[MEMORY INDEX]\n{indexed_count} indexed memories (use bridge_memory_search/get for details).\n"
    );
    if concepts.is_empty() {
        if header.chars().count() <= MAX_MEMORY_INDEX_PROMPT_CHARS {
            return (Vec::new(), header);
        }
        return (
            Vec::new(),
            header.chars().take(MAX_MEMORY_INDEX_PROMPT_CHARS).collect(),
        );
    }

    let prefix = format!("{header}Concepts: ");
    let prefix_chars = prefix.chars().count();
    if prefix_chars + 1 >= MAX_MEMORY_INDEX_PROMPT_CHARS {
        return (Vec::new(), header);
    }

    let mut included = Vec::new();
    let mut line = String::new();
    let total_concepts = concepts.len();

    for (idx, concept) in concepts.iter().enumerate() {
        let sep = if included.is_empty() { "" } else { ", " };
        let remaining_after = total_concepts.saturating_sub(idx + 1);
        let overflow_suffix = if remaining_after > 0 {
            format!(" (+{remaining_after} more)")
        } else {
            String::new()
        };
        let candidate_chars = prefix_chars
            + line.chars().count()
            + sep.chars().count()
            + concept.chars().count()
            + overflow_suffix.chars().count()
            + 1; // trailing newline

        if candidate_chars <= MAX_MEMORY_INDEX_PROMPT_CHARS {
            line.push_str(sep);
            line.push_str(concept);
            included.push(concept.clone());
        } else {
            let omitted = total_concepts.saturating_sub(included.len());
            if omitted > 0 && !included.is_empty() {
                let tail = format!(" (+{omitted} more)");
                if prefix_chars + line.chars().count() + tail.chars().count()
                    < MAX_MEMORY_INDEX_PROMPT_CHARS
                {
                    line.push_str(&tail);
                }
            }
            break;
        }
    }

    let section = if included.is_empty() {
        header
    } else {
        format!("{prefix}{line}\n")
    };
    (included, section)
}

/// Renders budgeted `[PINNED MEMORIES]`, `[RECALLED MEMORIES]`, and compact `[MEMORY INDEX]`
/// prompt sections and computes a deterministic `pinned_revision` hash.
///
/// When `input.skip_pinned_if_revision` equals the computed `pinned_revision`, the `[PINNED MEMORIES]`
/// block is omitted from `prompt_section` (`pinned_skipped == true`, `pinned_chars == 0`) so
/// resumed sessions avoid re-injecting unchanged pinned rules.
#[must_use]
pub fn format_memory_prompt_section(input: &MemoryPromptInput<'_>) -> FormattedMemoryPrompt {
    let (included_pinned, pinned_dropped, pinned_section) =
        format_pinned_section(input.pinned, input.pinned_char_budget);
    let pinned_revision = compute_pinned_revision(&included_pinned);
    let pinned_skipped = input
        .skip_pinned_if_revision
        .is_some_and(|prev| !prev.is_empty() && prev == pinned_revision);

    let pinned_ids: BTreeSet<String> = included_pinned.iter().map(|m| m.id.clone()).collect();
    let (included_ambient, ambient_dropped, ambient_section) =
        format_ambient_section(input.ambient, &pinned_ids, input.ambient_char_budget);

    let (included_concepts, index_section) =
        format_memory_index_section(input.indexed_concepts, input.indexed_count);

    let mut sections: Vec<&str> = Vec::new();
    let pinned_chars = if pinned_skipped || pinned_section.is_empty() {
        0
    } else {
        sections.push(pinned_section.trim_end());
        pinned_section.chars().count()
    };
    let ambient_chars = if ambient_section.is_empty() {
        0
    } else {
        sections.push(ambient_section.trim_end());
        ambient_section.chars().count()
    };
    if !index_section.is_empty() {
        sections.push(index_section.trim_end());
    }

    let prompt_section = if sections.is_empty() {
        String::new()
    } else {
        let mut combined = sections.join("\n\n");
        combined.push('\n');
        combined
    };

    FormattedMemoryPrompt {
        included_pinned,
        pinned_chars,
        pinned_dropped,
        pinned_revision,
        pinned_skipped,
        included_ambient,
        ambient_chars,
        ambient_dropped,
        included_concepts,
        prompt_section,
    }
}
