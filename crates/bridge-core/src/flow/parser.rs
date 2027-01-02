//! Zero-dependency YAML + Markdown frontmatter parser and serializer for
//! `bridge-flow/v1`, `bridge-flow-trigger/v1`, and `bridge-flow-action/v1`.
//!
//! Supports:
//! - 2-space (or arbitrary consistent) indented block maps preserving exact key case
//! - Block sequences (`- item`, `- key: value` nested maps, nested sequences)
//! - Inline flow lists (`[a, "b, c", { k: v }]`) and inline flow maps (`{ label: "Ok", approves: true }`)
//! - Literal (`|`, `|-`, `|+`) and folded (`>`, `>-`, `>+`) block scalars
//! - Typed scalars (`null`/`~`, `true`/`false`, integer `i64`, float `f64`, quoted strings always stay strings)
//! - YAML frontmatter (`--- ... ---`) splitting + Markdown `## Section` extraction.

use std::fmt::Write as _;

use serde_json::{Map, Number, Value};

use super::types::{
    BlockKind, BlockMarkdownSections, FLOW_ACTION_SCHEMA_V1, FLOW_SCHEMA_V1,
    FLOW_TRIGGER_SCHEMA_V1, FlowBlockDefinition, FlowSpec,
};
use crate::{BridgeError, BridgeResult};

/// Splits a YAML-frontmatter Markdown document (`---\n...\n---\nbody`) into `(frontmatter, body)`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if opening/closing `---` delimiters are missing.
pub fn split_frontmatter(raw: &str) -> BridgeResult<(&str, &str)> {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = trimmed.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Err(BridgeError::InvalidInput(
            "empty YAML+Markdown document".to_string(),
        ));
    };
    if first_line.trim() != "---" {
        return Err(BridgeError::InvalidInput(
            "expected opening '---' YAML frontmatter delimiter".to_string(),
        ));
    }
    let start_offset = first_line.len();
    let mut offset = start_offset;
    for line in lines {
        if line.trim() == "---" {
            let fm = &trimmed[start_offset..offset];
            let body = &trimmed[offset + line.len()..];
            return Ok((fm, body));
        }
        offset += line.len();
    }
    Err(BridgeError::InvalidInput(
        "missing closing '---' YAML frontmatter delimiter".to_string(),
    ))
}

/// Parses Markdown `## Heading` sections from a block definition body.
#[must_use]
pub fn parse_markdown_sections(body: &str) -> BlockMarkdownSections {
    let mut sections = BlockMarkdownSections {
        raw_body: body.trim().to_string(),
        ..BlockMarkdownSections::default()
    };
    let mut current_key: Option<String> = None;
    let mut buf = String::new();
    let mut in_fence = false;

    let flush = |sections: &mut BlockMarkdownSections, key: &Option<String>, text: &str| {
        let Some(k) = key.as_deref() else {
            return;
        };
        let cleaned = text.trim().to_string();
        match k {
            "purpose" => sections.purpose = cleaned,
            "deterministic binding" => sections.deterministic_binding = cleaned,
            "execution prompt" => sections.execution_prompt = cleaned,
            "dry-run behavior" | "dry run behavior" => sections.dry_run_behavior = cleaned,
            "error handling" => sections.error_handling = cleaned,
            "examples" | "example" => sections.examples = cleaned,
            _ => {}
        }
    };

    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence
            && let Some(heading) = trimmed.strip_prefix("## ")
            && !heading.starts_with('#')
        {
            flush(&mut sections, &current_key, &buf);
            buf.clear();
            current_key = Some(heading.trim().to_ascii_lowercase());
            continue;
        }
        if current_key.is_some() {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    flush(&mut sections, &current_key, &buf);
    sections
}

/// Parses a YAML string into a typed [`serde_json::Value`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on malformed syntax.
pub fn parse_yaml_to_json(yaml: &str) -> BridgeResult<Value> {
    let cleaned = yaml.strip_prefix('\u{feff}').unwrap_or(yaml);
    let mut parser = YamlParser {
        lines: cleaned.lines().map(Line::new).collect(),
        pos: 0,
    };
    let Some(first_indent) = parser.peek_indent() else {
        return Ok(Value::Object(Map::new()));
    };
    Ok(parser.parse_node(first_indent))
}

/// Parses a Trigger or Action `.md` document (`bridge-flow-trigger/v1` or `bridge-flow-action/v1`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when frontmatter, schema, required fields, or kind fail validation.
pub fn parse_block_markdown(raw: &str) -> BridgeResult<FlowBlockDefinition> {
    let (frontmatter, body) = split_frontmatter(raw)?;
    let value = parse_yaml_to_json(frontmatter)?;
    let mut def: FlowBlockDefinition = serde_json::from_value(value).map_err(|err| {
        BridgeError::InvalidInput(format!("invalid flow block frontmatter: {err}"))
    })?;

    match def.schema.trim() {
        FLOW_TRIGGER_SCHEMA_V1 => {
            if def.kind != BlockKind::Trigger {
                return Err(BridgeError::InvalidInput(format!(
                    "block '{}' has schema '{FLOW_TRIGGER_SCHEMA_V1}' but kind '{}'",
                    def.id, def.kind
                )));
            }
        }
        FLOW_ACTION_SCHEMA_V1 => {
            if def.kind != BlockKind::Action {
                return Err(BridgeError::InvalidInput(format!(
                    "block '{}' has schema '{FLOW_ACTION_SCHEMA_V1}' but kind '{}'",
                    def.id, def.kind
                )));
            }
        }
        other => {
            return Err(BridgeError::InvalidInput(format!(
                "unsupported flow block schema '{other}' (expected '{FLOW_TRIGGER_SCHEMA_V1}' or '{FLOW_ACTION_SCHEMA_V1}')"
            )));
        }
    }

    validate_block_id(&def.id)?;
    if def.name.trim().is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "block '{}' must have a non-empty name",
            def.id
        )));
    }
    if def.icon.trim().is_empty() {
        def.icon = def.category.default_icon().to_string();
    }
    if def.color.trim().is_empty() {
        def.color = def.category.default_color().to_string();
    }
    def.sections = parse_markdown_sections(body);
    def.markdown = raw.to_string();
    Ok(def)
}

/// Parses a `.flow.yaml` or `.flow.md` workflow specification (`bridge-flow/v1`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on syntax or schema errors.
pub fn parse_flow_yaml(raw: &str) -> BridgeResult<FlowSpec> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    let yaml_text = if trimmed.starts_with("---") {
        let (fm, _) = split_frontmatter(trimmed)?;
        fm
    } else {
        trimmed
    };

    let value = parse_yaml_to_json(yaml_text)?;
    let mut spec: FlowSpec = serde_json::from_value(value)
        .map_err(|err| BridgeError::InvalidInput(format!("invalid flow definition: {err}")))?;

    if spec.schema.trim() != FLOW_SCHEMA_V1 {
        return Err(BridgeError::InvalidInput(format!(
            "unsupported flow schema '{}' (expected '{FLOW_SCHEMA_V1}')",
            spec.schema
        )));
    }
    if spec.id.trim().is_empty() {
        return Err(BridgeError::InvalidInput(
            "flow 'id' must not be empty".to_string(),
        ));
    }
    if spec.name.trim().is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "flow '{}' must have a non-empty 'name'",
            spec.id
        )));
    }
    if spec.trigger.use_block.trim().is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "flow '{}' must declare a non-empty trigger 'use' block ID",
            spec.id
        )));
    }
    if spec.source == super::types::FlowSource::Builtin && spec.builtin_id.is_none() {
        spec.builtin_id = Some(spec.id.clone());
    }
    Ok(spec)
}

/// Serializes a [`FlowSpec`] into canonical 2-space indented `bridge-flow/v1` YAML.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if JSON conversion fails.
pub fn render_flow_yaml(spec: &FlowSpec) -> BridgeResult<String> {
    let value = serde_json::to_value(spec)
        .map_err(|err| BridgeError::InvalidInput(format!("serialize flow spec: {err}")))?;
    let mut out = String::new();
    write_yaml_value(&mut out, &value, 0, true);
    Ok(out)
}

/// Serializes a [`FlowBlockDefinition`] back into canonical YAML+Markdown `.md` format.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if JSON conversion fails.
pub fn render_block_markdown(def: &FlowBlockDefinition) -> BridgeResult<String> {
    let mut value = serde_json::to_value(def)
        .map_err(|err| BridgeError::InvalidInput(format!("serialize block def: {err}")))?;
    if let Some(obj) = value.as_object_mut() {
        obj.remove("sections");
        obj.remove("source");
        obj.remove("markdown");
    }
    let mut out = String::from("---\n");
    write_yaml_value(&mut out, &value, 0, true);
    out.push_str("---\n\n");
    if def.sections.raw_body.trim().is_empty() {
        if !def.sections.purpose.is_empty() {
            let _ = writeln!(out, "## Purpose\n{}\n", def.sections.purpose.trim());
        }
        if !def.sections.deterministic_binding.is_empty() {
            let _ = writeln!(
                out,
                "## Deterministic Binding\n{}\n",
                def.sections.deterministic_binding.trim()
            );
        }
        if !def.sections.execution_prompt.is_empty() {
            let _ = writeln!(
                out,
                "## Execution Prompt\n{}\n",
                def.sections.execution_prompt.trim()
            );
        }
        if !def.sections.dry_run_behavior.is_empty() {
            let _ = writeln!(
                out,
                "## Dry-Run Behavior\n{}\n",
                def.sections.dry_run_behavior.trim()
            );
        }
        if !def.sections.error_handling.is_empty() {
            let _ = writeln!(
                out,
                "## Error Handling\n{}\n",
                def.sections.error_handling.trim()
            );
        }
        if !def.sections.examples.is_empty() {
            let _ = writeln!(out, "## Examples\n{}\n", def.sections.examples.trim());
        }
    } else {
        out.push_str(def.sections.raw_body.trim());
        out.push('\n');
    }
    Ok(out)
}

/// Validates a canonical block identifier (`<namespace>.<snake_name>`, max 64 chars).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `id` violates the identifier format.
pub fn validate_block_id(id: &str) -> BridgeResult<()> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(BridgeError::InvalidInput(format!(
            "invalid block id '{trimmed}': must be 1..=64 characters"
        )));
    }
    let Some((ns, name)) = trimmed.split_once('.') else {
        return Err(BridgeError::InvalidInput(format!(
            "invalid block id '{trimmed}': expected '<namespace>.<name>'"
        )));
    };
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    if !valid_part(ns) || !valid_part(name) {
        return Err(BridgeError::InvalidInput(format!(
            "invalid block id '{trimmed}': namespace and name must match [a-z][a-z0-9_]*"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Internal zero-dependency YAML -> serde_json::Value parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Line {
    indent: usize,
    text: String,
    raw: String,
}

impl Line {
    fn new(raw: &str) -> Self {
        let raw = raw.trim_end_matches(['\r', '\n']);
        let content = raw.trim_start_matches([' ', '\t']);
        Self {
            indent: raw.len() - content.len(),
            text: content.trim_end().to_string(),
            raw: raw.to_string(),
        }
    }

    fn ignorable(&self) -> bool {
        self.text.is_empty() || self.text.starts_with('#')
    }
}

struct YamlParser {
    lines: Vec<Line>,
    pos: usize,
}

impl YamlParser {
    fn skip_ignorable(&mut self) {
        while self.lines.get(self.pos).is_some_and(Line::ignorable) {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<&Line> {
        self.skip_ignorable();
        self.lines.get(self.pos)
    }

    fn peek_indent(&mut self) -> Option<usize> {
        self.peek().map(|line| line.indent)
    }

    fn parse_node(&mut self, indent: usize) -> Value {
        if self.peek().is_some_and(|line| is_list_item(&line.text)) {
            self.parse_list(indent)
        } else {
            self.parse_map(indent)
        }
    }

    fn parse_map(&mut self, indent: usize) -> Value {
        let mut map = Map::new();
        while let Some(line) = self.peek() {
            if line.indent < indent || (line.indent == indent && is_list_item(&line.text)) {
                break;
            }
            let line_indent = line.indent;
            let text = line.text.clone();
            self.pos += 1;
            if line_indent > indent {
                continue;
            }
            let Some((key, value)) = split_key_value(&text) else {
                continue;
            };
            let node = self.parse_value(indent, value);
            map.insert(key, node);
        }
        Value::Object(map)
    }

    fn parse_value(&mut self, indent: usize, value: &str) -> Value {
        let v = value.trim();
        if v.is_empty() || v.starts_with('#') {
            return match self.peek() {
                Some(next) if next.indent > indent => {
                    let child_indent = next.indent;
                    self.parse_node(child_indent)
                }
                Some(next) if next.indent == indent && is_list_item(&next.text) => {
                    self.parse_list(indent)
                }
                _ => Value::Null,
            };
        }
        if let Some(folded) = block_scalar_mode(v) {
            return self.parse_block_scalar(indent, folded, v.ends_with('-'));
        }
        parse_inline_value(v)
    }

    fn parse_list(&mut self, indent: usize) -> Value {
        let mut items = Vec::new();
        while let Some(line) = self.peek() {
            if line.indent != indent || !is_list_item(&line.text) {
                break;
            }
            let text = line.text.clone();
            let raw = line.raw.clone();
            let after_dash = &text[1..];
            let rest = after_dash.trim();
            let lead = after_dash.len() - after_dash.trim_start().len();
            if rest.is_empty() {
                self.pos += 1;
                let item = match self.peek() {
                    Some(next) if next.indent > indent => {
                        let child_indent = next.indent;
                        self.parse_node(child_indent)
                    }
                    _ => Value::Null,
                };
                items.push(item);
            } else if !rest.starts_with(['"', '\'', '[', '{']) && split_key_value(rest).is_some() {
                let virtual_indent = indent + 1 + lead;
                self.lines[self.pos] = Line {
                    indent: virtual_indent,
                    text: rest.to_string(),
                    raw,
                };
                items.push(self.parse_map(virtual_indent));
            } else {
                self.pos += 1;
                items.push(parse_inline_value(rest));
            }
        }
        Value::Array(items)
    }

    fn parse_block_scalar(
        &mut self,
        parent_indent: usize,
        folded: bool,
        strip_tail: bool,
    ) -> Value {
        let mut collected: Vec<(usize, String)> = Vec::new();
        while let Some(line) = self.lines.get(self.pos) {
            if !line.text.is_empty() && line.indent <= parent_indent {
                break;
            }
            collected.push((line.indent, line.raw.clone()));
            self.pos += 1;
        }
        while collected
            .last()
            .is_some_and(|(_, raw)| raw.trim().is_empty())
        {
            collected.pop();
        }
        let content_indent = collected
            .iter()
            .filter(|(_, raw)| !raw.trim().is_empty())
            .map(|(indent, _)| *indent)
            .min()
            .unwrap_or(0);
        let stripped: Vec<String> = collected
            .iter()
            .map(|(_, raw)| raw.get(content_indent..).unwrap_or("").to_string())
            .collect();
        let text = if folded {
            let mut out = String::new();
            let mut prev_blank = true;
            for line in stripped {
                if line.trim().is_empty() {
                    out.push('\n');
                    prev_blank = true;
                } else {
                    if !prev_blank {
                        out.push(' ');
                    }
                    out.push_str(line.trim());
                    prev_blank = false;
                }
            }
            out
        } else {
            stripped.join("\n")
        };
        if strip_tail {
            Value::String(text.trim_end_matches('\n').to_string())
        } else {
            Value::String(text)
        }
    }
}

fn is_list_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

fn block_scalar_mode(value: &str) -> Option<bool> {
    let token = strip_inline_comment(value).trim();
    match token {
        "|" | "|-" | "|+" => Some(false),
        ">" | ">-" | ">+" => Some(true),
        _ => None,
    }
}

fn split_key_value(text: &str) -> Option<(String, &str)> {
    let (key, rest) = if let Some(inner) = text.strip_prefix('"') {
        let (key, after) = read_double_quoted(inner)?;
        (key, after.trim_start().strip_prefix(':')?)
    } else if let Some(inner) = text.strip_prefix('\'') {
        let (key, after) = read_single_quoted(inner)?;
        (key, after.trim_start().strip_prefix(':')?)
    } else {
        let bytes = text.as_bytes();
        let idx = (0..bytes.len()).find(|&i| {
            bytes[i] == b':'
                && bytes
                    .get(i + 1)
                    .is_none_or(|next| *next == b' ' || *next == b'\t')
        })?;
        (text[..idx].trim().to_string(), &text[idx + 1..])
    };
    if key.is_empty() || key.starts_with('#') {
        return None;
    }
    if rest.is_empty() || rest.starts_with([' ', '\t']) {
        Some((key, rest))
    } else {
        None
    }
}

fn parse_inline_value(value: &str) -> Value {
    let trimmed = value.trim();
    if trimmed.starts_with('[')
        && let Some(arr) = parse_flow_list(trimmed)
    {
        return Value::Array(arr);
    }
    if trimmed.starts_with('{')
        && let Some(obj) = parse_flow_map(trimmed)
    {
        return Value::Object(obj);
    }
    parse_typed_scalar(trimmed)
}

fn parse_typed_scalar(raw: &str) -> Value {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"') {
        if let Some((s, _)) = read_double_quoted(inner) {
            return Value::String(s);
        }
        return Value::String(trimmed.to_string());
    }
    if let Some(inner) = trimmed.strip_prefix('\'') {
        if let Some((s, _)) = read_single_quoted(inner) {
            return Value::String(s);
        }
        return Value::String(trimmed.to_string());
    }
    let unquoted = strip_inline_comment(trimmed).trim();
    match unquoted {
        "" | "null" | "Null" | "NULL" | "~" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        other => {
            if let Ok(int_val) = other.parse::<i64>() {
                return Value::Number(Number::from(int_val));
            }
            if other.contains('.')
                && let Ok(float_val) = other.parse::<f64>()
                && let Some(num) = Number::from_f64(float_val)
            {
                return Value::Number(num);
            }
            Value::String(other.to_string())
        }
    }
}

fn split_flow_items(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth_sq = 0usize;
    let mut depth_curly = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if let Some(q) = quote {
            if q == '"' && ch == '\\' && !escaped {
                escaped = true;
                continue;
            }
            if ch == q && !escaped {
                quote = None;
            }
            escaped = false;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' => depth_sq += 1,
            ']' => depth_sq = depth_sq.saturating_sub(1),
            '{' => depth_curly += 1,
            '}' => depth_curly = depth_curly.saturating_sub(1),
            ',' if depth_sq == 0 && depth_curly == 0 => {
                parts.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= inner.len() {
        parts.push(&inner[start..]);
    }
    parts
}

fn strip_enclosing_flow(value: &str, open: char, close: char) -> Option<&str> {
    let after_open = value.strip_prefix(open)?;
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in after_open.char_indices() {
        if let Some(q) = quote {
            if q == '"' && ch == '\\' && !escaped {
                escaped = true;
                continue;
            }
            if ch == q && !escaped {
                quote = None;
            }
            escaped = false;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(&after_open[..idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_flow_list(value: &str) -> Option<Vec<Value>> {
    let inner = strip_enclosing_flow(value, '[', ']')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    let mut items = Vec::new();
    for part in split_flow_items(inner) {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            items.push(parse_inline_value(trimmed));
        }
    }
    Some(items)
}

fn parse_flow_map(value: &str) -> Option<Map<String, Value>> {
    let inner = strip_enclosing_flow(value, '{', '}')?;
    let mut map = Map::new();
    if inner.trim().is_empty() {
        return Some(map);
    }
    for part in split_flow_items(inner) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = split_key_value(trimmed) {
            map.insert(k, parse_inline_value(v));
        }
    }
    Some(map)
}

fn read_double_quoted(inner: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = inner.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, &inner[idx + 1..])),
            '\\' => match chars.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) | None => out.push('\\'),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, '/')) => out.push('/'),
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
            },
            other => out.push(other),
        }
    }
    None
}

fn read_single_quoted(inner: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = inner.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\'' {
            if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
                out.push('\'');
            } else {
                return Some((out, &inner[idx + 1..]));
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn strip_inline_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') {
            return &text[..i];
        }
    }
    text
}

// ---------------------------------------------------------------------------
// Clean YAML Serializer
// ---------------------------------------------------------------------------

fn write_yaml_value(out: &mut String, value: &Value, indent: usize, top_level: bool) {
    let pad = " ".repeat(indent);
    match value {
        Value::Null => {
            let _ = writeln!(out, "null");
        }
        Value::Bool(b) => {
            let _ = writeln!(out, "{b}");
        }
        Value::Number(n) => {
            let _ = writeln!(out, "{n}");
        }
        Value::String(s) => {
            if s.contains('\n') {
                let _ = writeln!(out, "|");
                let child_pad = " ".repeat(indent + 2);
                for line in s.lines() {
                    if line.is_empty() {
                        out.push('\n');
                    } else {
                        let _ = writeln!(out, "{child_pad}{line}");
                    }
                }
            } else {
                let _ = writeln!(out, "{}", format_yaml_scalar(s));
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                let _ = writeln!(out, "[]");
                return;
            }
            for item in items {
                match item {
                    Value::Object(map) if !map.is_empty() => {
                        let mut iter = map.iter();
                        if let Some((first_k, first_v)) = iter.next() {
                            let _ = write!(out, "{pad}- {}:", format_yaml_key(first_k));
                            write_map_entry_value(out, first_v, indent + 2);
                            for (k, v) in iter {
                                let _ = write!(out, "{pad}  {}:", format_yaml_key(k));
                                write_map_entry_value(out, v, indent + 2);
                            }
                        }
                    }
                    Value::Array(_) => {
                        let _ = writeln!(out, "{pad}-");
                        write_yaml_value(out, item, indent + 2, false);
                    }
                    scalar => {
                        let _ = write!(out, "{pad}- ");
                        write_yaml_value(out, scalar, indent + 2, false);
                    }
                }
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                if !top_level {
                    let _ = writeln!(out, "{{}}");
                }
                return;
            }
            for (k, v) in map {
                let _ = write!(out, "{pad}{}:", format_yaml_key(k));
                write_map_entry_value(out, v, indent);
            }
        }
    }
}

fn write_map_entry_value(out: &mut String, value: &Value, parent_indent: usize) {
    match value {
        Value::Object(map) if map.is_empty() => {
            let _ = writeln!(out, " {{}}");
        }
        Value::Array(arr) if arr.is_empty() => {
            let _ = writeln!(out, " []");
        }
        Value::Object(_) | Value::Array(_) => {
            out.push('\n');
            write_yaml_value(out, value, parent_indent + 2, false);
        }
        Value::String(s) if s.contains('\n') => {
            out.push(' ');
            write_yaml_value(out, value, parent_indent, false);
        }
        scalar => {
            out.push(' ');
            write_yaml_value(out, scalar, parent_indent, false);
        }
    }
}

fn format_yaml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        key.to_string()
    } else {
        quote_yaml_string(key)
    }
}

fn format_yaml_scalar(s: &str) -> String {
    if s.is_empty()
        || matches!(
            s,
            "null" | "Null" | "NULL" | "~" | "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
        )
        || s.parse::<i64>().is_ok()
        || (s.contains('.') && s.parse::<f64>().is_ok())
        || s.starts_with([
            ' ', '\t', '-', '?', ':', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"',
            '%', '@', '`',
        ])
        || s.ends_with([' ', '\t'])
        || s.contains(": ")
        || s.contains(" #")
        || s.contains("{{")
        || s.contains('\t')
        || s.contains('\r')
    {
        quote_yaml_string(s)
    } else {
        s.to_string()
    }
}

fn quote_yaml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
