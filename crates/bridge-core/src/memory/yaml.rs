//! Dependency-free Open-Knowledge Markdown + YAML frontmatter parser and serializer
//! (`schema: bridge-memory/v1`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::str::FromStr;

use serde_json::Value;

use super::{
    CreateProjectMemory, DEFAULT_MEMORY_KIND, DEFAULT_MEMORY_PRIORITY, MEMORY_SCHEMA_V1,
    MemoryConfidence, MemoryLink, MemoryLinkRel, MemoryRecallMode, MemoryScope, MemorySource,
    ProjectMemory, slugify_memory_title, validate_memory_spec,
};
use crate::error::{BridgeError, BridgeResult};
use crate::skill::SkillMode;

/// Validated Open-Knowledge Markdown memory document produced by [`parse_memory_markdown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMemoryDocument {
    /// Validated lowercase slug.
    pub slug: String,
    /// Secret-scrubbed title.
    pub title: String,
    /// Secret-scrubbed Markdown body.
    pub body: String,
    /// Recall tier (`pinned`, `ambient`, `indexed`, `hidden`).
    pub recall: MemoryRecallMode,
    /// Validated kind (built-in or `custom:<slug>`).
    pub kind: String,
    /// Normalized lowercase concepts.
    pub concepts: Vec<String>,
    /// Normalized triggers.
    pub triggers: Vec<String>,
    /// Normalized targeting scope.
    pub scope: MemoryScope,
    /// Priority (`0..=100`).
    pub priority: u8,
    /// Confidence level.
    pub confidence: MemoryConfidence,
    /// Optional source declared in frontmatter.
    pub source: Option<MemorySource>,
    /// Optional author handle declared in frontmatter.
    pub author_id: Option<String>,
    /// Validated links.
    pub links: Vec<MemoryLink>,
    /// Secret-scrubbed free-form metadata.
    pub meta: BTreeMap<String, Value>,
    /// Deterministic SHA-256 content hash over `(title, kind, concepts, triggers, body)`.
    pub content_hash: String,
}

impl ParsedMemoryDocument {
    /// Converts this parsed document into a [`CreateProjectMemory`] input for persistence.
    #[must_use]
    pub fn into_create_input(
        self,
        project_slug: impl Into<String>,
        default_source: MemorySource,
        default_author_id: impl Into<String>,
        repo_path: Option<String>,
    ) -> CreateProjectMemory {
        CreateProjectMemory {
            project_slug: project_slug.into(),
            slug: Some(self.slug),
            title: self.title,
            body: self.body,
            recall: self.recall,
            kind: self.kind,
            concepts: self.concepts,
            triggers: self.triggers,
            scope: self.scope,
            priority: self.priority,
            source: self.source.unwrap_or(default_source),
            repo_path,
            author_id: self
                .author_id
                .filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| default_author_id.into()),
            confidence: self.confidence,
            links: self.links,
            meta: self.meta,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Root,
    Concepts,
    Triggers,
    Scope,
    ScopeAgents,
    ScopeModes,
    Links,
    Meta,
}

#[derive(Default)]
struct PendingLink {
    rel: Option<MemoryLinkRel>,
    target: Option<String>,
}

fn leading_spaces(line: &str) -> usize {
    line.bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count()
}

/// Strips a YAML inline comment (`# ...`) outside single or double quotes.
fn strip_yaml_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                    return raw[..i].trim_end();
                }
                _ => {}
            }
        }
        i += 1;
    }
    raw.trim_end()
}

/// Unquotes a YAML single- or double-quoted scalar, or returns the trimmed bare string.
fn parse_yaml_scalar(raw: &str) -> String {
    let cleaned = strip_yaml_comment(raw).trim();
    if cleaned.len() >= 2 && cleaned.starts_with('"') && cleaned.ends_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(cleaned) {
            return decoded;
        }
        let inner = &cleaned[1..cleaned.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') | None => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    if cleaned.len() >= 2 && cleaned.starts_with('\'') && cleaned.ends_with('\'') {
        let inner = &cleaned[1..cleaned.len() - 1];
        return inner.replace("''", "'");
    }
    cleaned.to_string()
}

/// Splits comma-separated items inside a YAML flow sequence `[...]` or flow mapping `{...}`,
/// respecting nested brackets/braces and quoted strings.
fn split_yaml_flow_items(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = inner.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0_usize;
    let mut start = 0_usize;
    let mut i = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    parts.push(inner[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_string_list_inline(raw: &str, out: &mut Vec<String>) {
    let cleaned = strip_yaml_comment(raw).trim();
    let Some(inner) = cleaned.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        let single = parse_yaml_scalar(cleaned);
        if !single.trim().is_empty() {
            out.push(single);
        }
        return;
    };
    for part in split_yaml_flow_items(inner) {
        if part.is_empty() {
            continue;
        }
        let val = parse_yaml_scalar(part);
        if !val.trim().is_empty() {
            out.push(val);
        }
    }
}

fn parse_mode_tokens_inline(raw: &str, out: &mut Vec<SkillMode>) -> BridgeResult<()> {
    let cleaned = strip_yaml_comment(raw).trim();
    let inner = cleaned
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(cleaned);
    for part in split_yaml_flow_items(inner) {
        let token = parse_yaml_scalar(part);
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if token.eq_ignore_ascii_case("all") || token == "*" {
            out.extend_from_slice(&SkillMode::ALL);
            continue;
        }
        let mode = SkillMode::parse_token(token).ok_or_else(|| {
            BridgeError::InvalidInput(format!(
                "unknown memory scope mode '{token}' (expected build, review, plan, health_check, or all)"
            ))
        })?;
        out.push(mode);
    }
    Ok(())
}

fn parse_inline_scope(raw: &str, scope: &mut MemoryScope) -> BridgeResult<()> {
    let cleaned = strip_yaml_comment(raw).trim();
    let Some(inner) = cleaned.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(BridgeError::InvalidInput(format!(
            "invalid inline scope value '{cleaned}'"
        )));
    };
    for entry in split_yaml_flow_items(inner) {
        let Some((k, v)) = entry.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "agents" | "agent" => parse_string_list_inline(v, &mut scope.agents),
            "modes" | "mode" => parse_mode_tokens_inline(v, &mut scope.modes)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_inline_link(raw: &str) -> BridgeResult<MemoryLink> {
    let cleaned = strip_yaml_comment(raw).trim();
    let Some(inner) = cleaned.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(BridgeError::InvalidInput(format!(
            "invalid inline memory link '{cleaned}' (expected '{{ rel: ..., target: ... }}')"
        )));
    };
    let mut rel: Option<MemoryLinkRel> = None;
    let mut target: Option<String> = None;
    for entry in split_yaml_flow_items(inner) {
        let Some((k, v)) = entry.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "rel" => {
                let s = parse_yaml_scalar(v);
                rel = Some(MemoryLinkRel::from_str(&s)?);
            }
            "target" => {
                target = Some(parse_yaml_scalar(v));
            }
            _ => {}
        }
    }
    let rel = rel.ok_or_else(|| {
        BridgeError::InvalidInput("memory link is missing required 'rel' field".to_string())
    })?;
    let target = target.ok_or_else(|| {
        BridgeError::InvalidInput("memory link is missing required 'target' field".to_string())
    })?;
    Ok(MemoryLink { rel, target })
}

fn flush_pending_link(
    pending: &mut Option<PendingLink>,
    links: &mut Vec<MemoryLink>,
) -> BridgeResult<()> {
    if let Some(item) = pending.take() {
        let rel = item.rel.ok_or_else(|| {
            BridgeError::InvalidInput("memory link is missing required 'rel' field".to_string())
        })?;
        let target = item.target.ok_or_else(|| {
            BridgeError::InvalidInput("memory link is missing required 'target' field".to_string())
        })?;
        links.push(MemoryLink { rel, target });
    }
    Ok(())
}

fn parse_meta_value(raw: &str) -> Value {
    let cleaned = strip_yaml_comment(raw).trim();
    if cleaned.is_empty() {
        return Value::String(String::new());
    }
    if let Ok(json_val) = serde_json::from_str::<Value>(cleaned) {
        return json_val;
    }
    if cleaned.eq_ignore_ascii_case("yes") {
        return Value::Bool(true);
    }
    if cleaned.eq_ignore_ascii_case("no") {
        return Value::Bool(false);
    }
    if cleaned == "~" {
        return Value::Null;
    }
    Value::String(parse_yaml_scalar(cleaned))
}

fn parse_inline_meta(raw: &str, meta: &mut BTreeMap<String, Value>) -> BridgeResult<()> {
    let cleaned = strip_yaml_comment(raw).trim();
    if cleaned == "{}" {
        return Ok(());
    }
    if let Ok(map) = serde_json::from_str::<BTreeMap<String, Value>>(cleaned) {
        meta.extend(map);
        return Ok(());
    }
    let Some(inner) = cleaned.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(BridgeError::InvalidInput(format!(
            "invalid inline meta mapping '{cleaned}'"
        )));
    };
    for entry in split_yaml_flow_items(inner) {
        let Some((k, v)) = entry.split_once(':') else {
            continue;
        };
        let key = parse_yaml_scalar(k);
        let key = key.trim();
        if !key.is_empty() {
            meta.insert(key.to_string(), parse_meta_value(v));
        }
    }
    Ok(())
}

fn derive_slug_from_fallback(fallback: &str) -> Option<String> {
    let normalized = fallback.trim().replace('\\', "/");
    let leaf = normalized
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let stem = leaf
        .strip_suffix(".md")
        .or_else(|| leaf.strip_suffix(".MD"))
        .unwrap_or(leaf)
        .trim();
    if stem.is_empty() {
        None
    } else {
        Some(slugify_memory_title(stem))
    }
}

fn extract_heading_title(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("# ") {
            let clean = heading.trim().trim_end_matches('#').trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
        break;
    }
    None
}

#[derive(Default)]
struct FrontmatterAccumulator {
    slug: Option<String>,
    title: Option<String>,
    recall: MemoryRecallMode,
    kind: Option<String>,
    priority: Option<u8>,
    confidence: MemoryConfidence,
    source: Option<MemorySource>,
    author_id: Option<String>,
    concepts: Vec<String>,
    triggers: Vec<String>,
    scope: MemoryScope,
    links: Vec<MemoryLink>,
    meta: BTreeMap<String, Value>,
    pending_link: Option<PendingLink>,
    section: Section,
}

impl FrontmatterAccumulator {
    fn handle_list_item(item: &str, out: &mut Vec<String>) {
        let scalar = parse_yaml_scalar(item);
        if !scalar.trim().is_empty() {
            out.push(scalar);
        }
    }

    fn handle_scope_line(&mut self, indent: usize, line: &str) -> BridgeResult<bool> {
        if indent == 0 {
            self.section = Section::Root;
            return Ok(false);
        }
        if self.section == Section::ScopeAgents
            && let Some(item) = line.strip_prefix('-')
        {
            Self::handle_list_item(item, &mut self.scope.agents);
            return Ok(true);
        }
        if self.section == Section::ScopeModes
            && let Some(item) = line.strip_prefix('-')
        {
            parse_mode_tokens_inline(item, &mut self.scope.modes)?;
            return Ok(true);
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = strip_yaml_comment(v).trim();
            match k.as_str() {
                "agents" | "agent" => {
                    if v.is_empty() {
                        self.section = Section::ScopeAgents;
                    } else {
                        parse_string_list_inline(v, &mut self.scope.agents);
                        self.section = Section::Scope;
                    }
                }
                "modes" | "mode" => {
                    if v.is_empty() {
                        self.section = Section::ScopeModes;
                    } else {
                        parse_mode_tokens_inline(v, &mut self.scope.modes)?;
                        self.section = Section::Scope;
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }

    fn handle_links_line(&mut self, indent: usize, line: &str) -> BridgeResult<bool> {
        if let Some(after_dash) = line.strip_prefix('-') {
            flush_pending_link(&mut self.pending_link, &mut self.links)?;
            let rest = strip_yaml_comment(after_dash).trim();
            if rest.starts_with('{') {
                self.links.push(parse_inline_link(rest)?);
            } else if let Some((k, v)) = rest.split_once(':') {
                let mut next = PendingLink::default();
                apply_link_kv(&mut next, k, v)?;
                self.pending_link = Some(next);
            } else if rest.is_empty() {
                self.pending_link = Some(PendingLink::default());
            } else {
                return Err(BridgeError::InvalidInput(format!(
                    "invalid memory link entry '{rest}'"
                )));
            }
            return Ok(true);
        }
        if indent > 0 {
            if let Some((k, v)) = line.split_once(':') {
                let target_link = self.pending_link.get_or_insert_with(PendingLink::default);
                apply_link_kv(target_link, k, v)?;
            }
            return Ok(true);
        }
        flush_pending_link(&mut self.pending_link, &mut self.links)?;
        self.section = Section::Root;
        Ok(false)
    }

    fn handle_section_line(&mut self, indent: usize, line: &str) -> BridgeResult<bool> {
        match self.section {
            Section::Concepts => {
                if let Some(item) = line.strip_prefix('-') {
                    Self::handle_list_item(item, &mut self.concepts);
                    return Ok(true);
                }
                if indent == 0 {
                    self.section = Section::Root;
                }
                Ok(false)
            }
            Section::Triggers => {
                if let Some(item) = line.strip_prefix('-') {
                    Self::handle_list_item(item, &mut self.triggers);
                    return Ok(true);
                }
                if indent == 0 {
                    self.section = Section::Root;
                }
                Ok(false)
            }
            Section::Scope | Section::ScopeAgents | Section::ScopeModes => {
                self.handle_scope_line(indent, line)
            }
            Section::Links => self.handle_links_line(indent, line),
            Section::Meta => {
                if indent > 0 {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = parse_yaml_scalar(k);
                        let key = key.trim();
                        if !key.is_empty() {
                            self.meta.insert(key.to_string(), parse_meta_value(v));
                        }
                    }
                    return Ok(true);
                }
                self.section = Section::Root;
                Ok(false)
            }
            Section::Root => Ok(false),
        }
    }

    fn handle_scalar_root_key(&mut self, key: &str, val: &str) -> BridgeResult<bool> {
        let s = parse_yaml_scalar(val);
        match key {
            "schema" => {
                if !s.is_empty() && s != MEMORY_SCHEMA_V1 {
                    return Err(BridgeError::InvalidInput(format!(
                        "unsupported memory schema '{s}' (expected '{MEMORY_SCHEMA_V1}')"
                    )));
                }
            }
            "slug" if !s.trim().is_empty() => self.slug = Some(s),
            "title" if !s.trim().is_empty() => self.title = Some(s),
            "recall" | "recall_mode" if !s.trim().is_empty() => {
                self.recall = MemoryRecallMode::from_str(&s)?;
            }
            "kind" if !s.trim().is_empty() => self.kind = Some(s),
            "priority" => {
                let parsed: u8 = s.trim().parse().map_err(|_| {
                    BridgeError::InvalidInput(format!(
                        "invalid memory priority '{s}' (expected integer 0..=100)"
                    ))
                })?;
                self.priority = Some(parsed);
            }
            "confidence" if !s.trim().is_empty() => {
                self.confidence = MemoryConfidence::from_str(&s)?;
            }
            "source" if !s.trim().is_empty() => {
                self.source = Some(MemorySource::from_str(&s)?);
            }
            "author" | "author_id" if !s.trim().is_empty() => self.author_id = Some(s),
            "slug" | "title" | "recall" | "recall_mode" | "kind" | "confidence" | "source"
            | "author" | "author_id" => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn handle_root_key(&mut self, key: &str, val: &str) -> BridgeResult<()> {
        if self.handle_scalar_root_key(key, val)? {
            return Ok(());
        }
        match key {
            "concepts" => {
                if val.is_empty() {
                    self.section = Section::Concepts;
                } else {
                    parse_string_list_inline(val, &mut self.concepts);
                }
            }
            "triggers" => {
                if val.is_empty() {
                    self.section = Section::Triggers;
                } else {
                    parse_string_list_inline(val, &mut self.triggers);
                }
            }
            "scope" => {
                if val.is_empty() {
                    self.section = Section::Scope;
                } else if val != "{}" {
                    parse_inline_scope(val, &mut self.scope)?;
                }
            }
            "links" => {
                if val.is_empty() {
                    self.section = Section::Links;
                } else if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    for item in split_yaml_flow_items(inner) {
                        if !item.is_empty() {
                            self.links.push(parse_inline_link(item)?);
                        }
                    }
                } else {
                    return Err(BridgeError::InvalidInput(format!(
                        "invalid memory links value '{val}'"
                    )));
                }
            }
            "meta" => {
                if val.is_empty() {
                    self.section = Section::Meta;
                } else {
                    parse_inline_meta(val, &mut self.meta)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn apply_link_kv(pending: &mut PendingLink, key: &str, value: &str) -> BridgeResult<()> {
    match key.trim().to_ascii_lowercase().as_str() {
        "rel" => {
            let s = parse_yaml_scalar(value);
            pending.rel = Some(MemoryLinkRel::from_str(&s)?);
        }
        "target" => {
            pending.target = Some(parse_yaml_scalar(value));
        }
        _ => {}
    }
    Ok(())
}

/// Parses an Open-Knowledge Memory Markdown + YAML frontmatter document (`schema: bridge-memory/v1`).
///
/// If frontmatter omits `slug`, derives one from `fallback_slug` (file stem if path-like) or
/// auto-slugifies from `title`. Secrets in title, body, concepts, triggers, and `meta` are
/// unconditionally scrubbed via [`crate::redact_secrets`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on unterminated frontmatter, unsupported `schema`,
/// malformed enum/integer values, or fields failing [`validate_memory_spec`].
pub fn parse_memory_markdown(
    raw: &str,
    fallback_slug: Option<&str>,
) -> BridgeResult<ParsedMemoryDocument> {
    let normalized = raw.replace("\r\n", "\n");
    let content = normalized.strip_prefix('\u{feff}').unwrap_or(&normalized);

    let mut acc = FrontmatterAccumulator::default();
    let body_slice: &str = if let Some(after_open) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("--- \n"))
    {
        let mut frontmatter_end = None;
        let mut offset = 0_usize;
        for line in after_open.split_inclusive('\n') {
            let trimmed_line = line.trim();
            if trimmed_line == "---" || trimmed_line == "..." {
                frontmatter_end = Some((offset, offset + line.len()));
                break;
            }
            offset += line.len();
        }
        let Some((fm_end, body_start)) = frontmatter_end else {
            return Err(BridgeError::InvalidInput(
                "unterminated YAML frontmatter (missing closing '---')".to_string(),
            ));
        };
        let frontmatter = &after_open[..fm_end];

        for raw_line in frontmatter.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = leading_spaces(raw_line);
            if acc.handle_section_line(indent, trimmed)? {
                continue;
            }
            let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = strip_yaml_comment(raw_val).trim();
            acc.handle_root_key(&key, val)?;
        }
        flush_pending_link(&mut acc.pending_link, &mut acc.links)?;
        &after_open[body_start..]
    } else {
        content
    };

    let resolved_title = acc
        .title
        .or_else(|| extract_heading_title(body_slice))
        .unwrap_or_default();

    let explicit_slug = acc
        .slug
        .or_else(|| fallback_slug.and_then(derive_slug_from_fallback));
    let resolved_kind = acc.kind.unwrap_or_else(|| DEFAULT_MEMORY_KIND.to_string());
    let resolved_priority = acc.priority.unwrap_or(DEFAULT_MEMORY_PRIORITY);

    let spec = validate_memory_spec(
        explicit_slug.as_deref(),
        &resolved_title,
        body_slice,
        &resolved_kind,
        &acc.concepts,
        &acc.triggers,
        &acc.scope,
        resolved_priority,
        &acc.links,
        &acc.meta,
    )?;

    Ok(ParsedMemoryDocument {
        slug: spec.slug,
        title: spec.title,
        body: spec.body,
        recall: acc.recall,
        kind: spec.kind,
        concepts: spec.concepts,
        triggers: spec.triggers,
        scope: spec.scope,
        priority: spec.priority,
        confidence: acc.confidence,
        source: acc.source,
        author_id: acc.author_id,
        links: spec.links,
        meta: spec.meta,
        content_hash: spec.content_hash,
    })
}

fn is_safe_bare_yaml_scalar(s: &str) -> bool {
    if s.is_empty() || s.trim() != s {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "null" | "~" | "on" | "off"
    ) {
        return false;
    }
    if s.parse::<f64>().is_ok() {
        return false;
    }
    let first = s.as_bytes()[0];
    if matches!(
        first,
        b'-' | b'?'
            | b':'
            | b','
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'#'
            | b'&'
            | b'*'
            | b'!'
            | b'|'
            | b'>'
            | b'\''
            | b'"'
            | b'%'
            | b'@'
            | b'`'
    ) {
        return false;
    }
    !s.chars().any(|ch| {
        ch.is_control() || matches!(ch, ':' | '#' | '"' | '\'' | '\\' | '[' | ']' | '{' | '}')
    })
}

fn format_yaml_scalar(s: &str) -> String {
    if is_safe_bare_yaml_scalar(s) {
        s.to_string()
    } else {
        serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
    }
}

/// Renders a [`ProjectMemory`] to canonical Open-Knowledge Markdown + YAML frontmatter
/// (`schema: bridge-memory/v1`) suitable for round-trip parsing, export, or `.bridge/memories/` mirroring.
#[must_use]
pub fn render_memory_markdown(memory: &ProjectMemory) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "---");
    let _ = writeln!(out, "schema: {MEMORY_SCHEMA_V1}");
    let _ = writeln!(out, "slug: {}", format_yaml_scalar(&memory.slug));
    let _ = writeln!(out, "title: {}", format_yaml_scalar(&memory.title));
    let _ = writeln!(out, "recall: {}", memory.recall.as_str());
    let _ = writeln!(out, "kind: {}", format_yaml_scalar(&memory.kind));
    let _ = writeln!(out, "priority: {}", memory.priority);
    let _ = writeln!(out, "confidence: {}", memory.confidence.as_str());
    let _ = writeln!(out, "source: {}", memory.source.as_str());
    if !memory.author_id.trim().is_empty() {
        let _ = writeln!(
            out,
            "author: {}",
            format_yaml_scalar(memory.author_id.trim())
        );
    }

    if !memory.concepts.is_empty() {
        let _ = writeln!(out, "concepts:");
        for concept in &memory.concepts {
            let _ = writeln!(out, "  - {}", format_yaml_scalar(concept));
        }
    }

    if !memory.triggers.is_empty() {
        let _ = writeln!(out, "triggers:");
        for trigger in &memory.triggers {
            let _ = writeln!(out, "  - {}", format_yaml_scalar(trigger));
        }
    }

    if !memory.scope.is_empty() {
        let _ = writeln!(out, "scope:");
        if !memory.scope.agents.is_empty() {
            let _ = writeln!(out, "  agents:");
            for agent in &memory.scope.agents {
                let _ = writeln!(out, "    - {}", format_yaml_scalar(agent));
            }
        }
        if !memory.scope.modes.is_empty() {
            let _ = writeln!(out, "  modes:");
            for mode in &memory.scope.modes {
                let _ = writeln!(out, "    - {}", mode.as_str());
            }
        }
    }

    if !memory.links.is_empty() {
        let _ = writeln!(out, "links:");
        for link in &memory.links {
            let _ = writeln!(out, "  - rel: {}", link.rel.as_str());
            let _ = writeln!(out, "    target: {}", format_yaml_scalar(&link.target));
        }
    }

    if !memory.meta.is_empty() {
        let _ = writeln!(out, "meta:");
        for (key, value) in &memory.meta {
            let encoded = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
            let _ = writeln!(out, "  {}: {encoded}", format_yaml_scalar(key));
        }
    }

    let _ = writeln!(out, "---");
    out.push('\n');
    out.push_str(memory.body.trim());
    out.push('\n');
    out
}
