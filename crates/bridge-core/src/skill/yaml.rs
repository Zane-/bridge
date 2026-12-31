//! Minimal, dependency-free YAML subset parser for `SKILL.md` frontmatter.
//!
//! Supports exactly what `bridge-skill/v1` and `bridge-skill/v2` frontmatter needs:
//! - block maps (`key: value`, nested by indentation),
//! - block lists (`- item`, `- key: value` map items with continuation lines),
//! - inline flow lists (`[a, "b, c", 'd']`),
//! - plain, `"double-quoted"` (with `\\`, `\"`, `\n`, `\t` escapes), and `'single-quoted'`
//!   scalars, with ` #` trailing comments stripped from plain scalars,
//! - literal (`|`) and folded (`>`) block scalars.
//!
//! Parsing is deliberately lenient: unparseable lines are skipped rather than rejected so
//! unknown future keys never break older Bridge releases. Keys are matched case-insensitively.

use std::fmt::Write as _;

/// A parsed YAML value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum YamlNode {
    /// A scalar (string) value, already unquoted and unescaped.
    Scalar(String),
    /// A block or flow sequence.
    List(Vec<YamlNode>),
    /// A block mapping with lowercase keys, in document order.
    Map(Vec<(String, YamlNode)>),
}

impl YamlNode {
    /// Returns the scalar text, if this node is a scalar.
    pub(super) fn as_scalar(&self) -> Option<&str> {
        match self {
            Self::Scalar(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the map entries, if this node is a map.
    pub(super) fn as_map(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Map(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Flattens a scalar or list of scalars into strings (empty scalars are dropped).
    pub(super) fn string_list(&self) -> Vec<String> {
        match self {
            Self::Scalar(s) if s.trim().is_empty() => Vec::new(),
            Self::Scalar(s) => vec![s.clone()],
            Self::List(items) => items
                .iter()
                .filter_map(Self::as_scalar)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .collect(),
            Self::Map(_) => Vec::new(),
        }
    }
}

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

struct Parser {
    lines: Vec<Line>,
    pos: usize,
}

/// Parses a frontmatter document into a top-level [`YamlNode::Map`].
pub(super) fn parse_document(frontmatter: &str) -> YamlNode {
    let mut parser = Parser {
        lines: frontmatter.lines().map(Line::new).collect(),
        pos: 0,
    };
    let mut entries = Vec::new();
    while let Some(indent) = parser.peek_indent() {
        if let YamlNode::Map(mut more) = parser.parse_map(indent) {
            entries.append(&mut more);
        }
        // A top-level list or stray line that the map parser refused: skip it leniently.
        if parser.peek_indent().is_some_and(|next| next <= indent)
            && parser.peek().is_some_and(|line| {
                is_list_item(&line.text) || split_key_value(&line.text).is_none()
            })
        {
            parser.pos += 1;
        }
    }
    YamlNode::Map(entries)
}

fn is_list_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

fn is_block_scalar_indicator(value: &str) -> bool {
    matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

/// Splits `key: value` (or `key:`) on the first `:` followed by whitespace or end of line.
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

impl Parser {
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

    fn parse_node(&mut self, indent: usize) -> YamlNode {
        if self.peek().is_some_and(|line| is_list_item(&line.text)) {
            self.parse_list(indent)
        } else {
            self.parse_map(indent)
        }
    }

    fn parse_map(&mut self, indent: usize) -> YamlNode {
        let mut entries = Vec::new();
        while let Some(line) = self.peek() {
            if line.indent < indent || (line.indent == indent && is_list_item(&line.text)) {
                break;
            }
            let line_indent = line.indent;
            let text = line.text.clone();
            self.pos += 1;
            if line_indent > indent {
                // Stray over-indented line outside any open block: ignore leniently.
                continue;
            }
            let Some((key, value)) = split_key_value(&text) else {
                continue;
            };
            let node = self.parse_value(indent, value);
            entries.push((key.to_ascii_lowercase(), node));
        }
        YamlNode::Map(entries)
    }

    fn parse_value(&mut self, indent: usize, value: &str) -> YamlNode {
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
                _ => YamlNode::Scalar(String::new()),
            };
        }
        if is_block_scalar_indicator(v) {
            return self.parse_block_scalar(indent, v.starts_with('>'));
        }
        parse_inline_value(v)
    }

    fn parse_list(&mut self, indent: usize) -> YamlNode {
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
                    _ => YamlNode::Scalar(String::new()),
                };
                items.push(item);
            } else if !rest.starts_with(['"', '\'', '[', '{']) && split_key_value(rest).is_some() {
                // `- key: value` starts a map item; re-anchor this line at the virtual indent so
                // continuation lines (`  other: value`) join the same map.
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
        YamlNode::List(items)
    }

    fn parse_block_scalar(&mut self, parent_indent: usize, folded: bool) -> YamlNode {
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
        if !folded {
            return YamlNode::Scalar(stripped.join("\n"));
        }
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
        YamlNode::Scalar(out)
    }
}

fn parse_inline_value(value: &str) -> YamlNode {
    if value.starts_with('[')
        && let Some(items) = parse_flow_list(value)
    {
        return YamlNode::List(items.into_iter().map(YamlNode::Scalar).collect());
    }
    YamlNode::Scalar(parse_scalar(value))
}

/// Reads a double-quoted scalar body (after the opening quote); returns the value and the rest.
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

/// Reads a single-quoted scalar body (after the opening quote); `''` escapes a quote.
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

/// Parses a plain or quoted scalar. Unterminated quotes are kept literally (lenient).
pub(super) fn parse_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"') {
        if let Some((value, _)) = read_double_quoted(inner) {
            return value;
        }
        return trimmed.to_string();
    }
    if let Some(inner) = trimmed.strip_prefix('\'') {
        if let Some((value, _)) = read_single_quoted(inner) {
            return value;
        }
        return trimmed.to_string();
    }
    strip_inline_comment(trimmed).trim().to_string()
}

/// Parses `[a, "b", 'c']`; returns `None` when the closing bracket is missing.
fn parse_flow_list(value: &str) -> Option<Vec<String>> {
    let inner = value.strip_prefix('[')?;
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if let Some(q) = quote {
            current.push(ch);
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
            '"' | '\'' if current.trim().is_empty() => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                push_flow_item(&mut items, &current);
                current.clear();
            }
            ']' => {
                push_flow_item(&mut items, &current);
                return Some(items);
            }
            other => current.push(other),
        }
    }
    None
}

fn push_flow_item(items: &mut Vec<String>, raw: &str) {
    let value = parse_scalar(raw);
    if !value.trim().is_empty() {
        items.push(value);
    }
}

/// Renders `value` as a safe double-quoted YAML scalar that [`parse_scalar`] round-trips.
pub(super) fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Renders a block list of quoted scalars under `key:` at `indent` spaces.
pub(super) fn write_string_list(out: &mut String, indent: usize, key: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}{key}:");
    for value in values {
        let _ = writeln!(out, "{pad}  - {}", quote(value));
    }
}

/// Renders an inline flow list of quoted scalars.
pub(super) fn flow_list(values: &[String]) -> String {
    let quoted: Vec<String> = values.iter().map(|v| quote(v)).collect();
    format!("[{}]", quoted.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(node: &'a YamlNode, key: &str) -> &'a YamlNode {
        node.as_map()
            .and_then(|entries| entries.iter().find(|(k, _)| k == key))
            .map(|(_, v)| v)
            .expect("missing key")
    }

    #[test]
    fn parses_nested_maps_lists_and_comments() {
        let doc = parse_document(
            "schema: bridge-skill/v2\n\
             activation:\n  mode: triggered   # comment\n  min_similarity: 0.62\n\
             triggers:\n  paths:\n    - \"ios/**\"\n    - '**/*.pbxproj'\n  keywords: [CodeSign, \"a, b\"]\n\
             evals:\n  should_fire:\n    - query: \"archive: failed\"\n      touched_paths: [\"ios/a\"]\n    - plain query\n",
        );
        assert_eq!(get(&doc, "schema").as_scalar(), Some("bridge-skill/v2"));
        let activation = get(&doc, "activation");
        assert_eq!(get(activation, "mode").as_scalar(), Some("triggered"));
        let triggers = get(&doc, "triggers");
        assert_eq!(
            get(triggers, "paths").string_list(),
            vec!["ios/**", "**/*.pbxproj"]
        );
        assert_eq!(
            get(triggers, "keywords").string_list(),
            vec!["CodeSign", "a, b"]
        );
        let cases = match get(get(&doc, "evals"), "should_fire") {
            YamlNode::List(cases) => cases.clone(),
            other => vec![other.clone()],
        };
        assert_eq!(cases.len(), 2);
        assert_eq!(get(&cases[0], "query").as_scalar(), Some("archive: failed"));
        assert_eq!(get(&cases[0], "touched_paths").string_list(), vec!["ios/a"]);
        assert_eq!(cases[1].as_scalar(), Some("plain query"));
    }

    #[test]
    fn block_scalars_and_quote_round_trip() {
        let doc = parse_document(
            "description: >\n  folded line one\n  line two\nbody: |\n  # kept\n  next\n",
        );
        assert_eq!(
            get(&doc, "description").as_scalar(),
            Some("folded line one line two")
        );
        assert_eq!(get(&doc, "body").as_scalar(), Some("# kept\nnext"));
        for value in [
            "a \"quoted\" \\ path",
            "error\\[E0\\d+\\]",
            "tab\tand\nnewline",
        ] {
            assert_eq!(parse_scalar(&quote(value)), value);
        }
    }
}
