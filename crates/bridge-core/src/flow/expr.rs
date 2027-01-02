//! Safe, deterministic Magic Variable expression parser, evaluator, secret-reference scanner,
//! and static workflow validator (`{{trigger.*}}`, `{{steps.<id>.output.*}}`, `{{vars.*}}`,
//! `{{item}}`, `{{index}}`, `{{flow.*}}`, `{{secrets.*}}`, `{{error.*}}`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Number, Value};

use super::types::{
    DiagnosticSeverity, FlowBlockDefinition, FlowSpec, FlowStepNode, FlowValidationDiagnostic,
    FlowValidationReport, SideEffects,
};
use crate::{BridgeError, BridgeResult};

/// Runtime evaluation environment passed to [`eval_expression`] and [`resolve_template_value`].
#[derive(Debug, Clone, Default)]
pub struct FlowEvalEnv {
    /// Typed trigger output object (`{{trigger.*}}`).
    pub trigger: Value,
    /// Completed step outputs (`step_id -> output value`, exposed at `{{steps.<id>.output.*}}`).
    pub step_outputs: BTreeMap<String, Value>,
    /// Completed step metadata (`step_id -> { state, duration_ms, attempt, cost_usd }`).
    pub step_meta: BTreeMap<String, Value>,
    /// Flow-scoped mutable variables (`{{vars.*}}`).
    pub vars: BTreeMap<String, Value>,
    /// Flow run metadata (`id`, `version`, `run_id`, `project_slug`, `dry_run`).
    pub flow: BTreeMap<String, Value>,
    /// Resolved secrets map (only used inside sandboxed executors; masked in all logs/events).
    pub secrets: BTreeMap<String, String>,
    /// Current `logic.for_each` element (`{{item}}`).
    pub item: Option<Value>,
    /// Current `logic.for_each` 0-based index (`{{index}}`).
    pub index: Option<usize>,
    /// Active `logic.try_catch` error object (`{{error.code}}`, `{{error.message}}`, `{{error.step_id}}`).
    pub error: Option<Value>,
    /// Active block input map (`{{inputs.*}}`) when rendering block dry-run summaries or prompts.
    pub inputs: BTreeMap<String, Value>,
    /// Active block output map (`{{outputs.*}}`) when rendering block summaries.
    pub outputs: BTreeMap<String, Value>,
}

/// Parsed reference to an upstream step output (`steps.<step_id>.output...` or `steps.<step_id>.meta...`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TemplateStepRef {
    /// Referenced step ID.
    pub step_id: String,
    /// Remaining dotted path inside the step (e.g. `"output.pr.head_sha"`).
    pub path: String,
}

/// Extracts all raw `{{ ... }}` inner expression strings from `text`.
#[must_use]
pub fn extract_template_expressions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let inner = after[..end].trim();
        if !inner.is_empty() {
            out.push(inner.to_string());
        }
        rest = &after[end + 2..];
    }
    out
}

/// Extracts all `steps.<id>.*` references appearing anywhere inside `text` (either inside
/// `{{...}}` templates or bare expression strings like `condition:`).
#[must_use]
pub fn extract_step_refs(text: &str, bare_expression: bool) -> Vec<TemplateStepRef> {
    let exprs = if text.contains("{{") {
        extract_template_expressions(text)
    } else if bare_expression {
        vec![text.trim().to_string()]
    } else {
        Vec::new()
    };

    let mut refs = BTreeSet::new();
    for expr in exprs {
        scan_prefixed_idents(&expr, "steps.", &mut |tail| {
            let mut parts = tail.splitn(2, '.');
            if let Some(step_id) = parts.next()
                && !step_id.is_empty()
            {
                let path = parts.next().unwrap_or("").to_string();
                refs.insert(TemplateStepRef {
                    step_id: step_id.to_string(),
                    path,
                });
            }
        });
    }
    refs.into_iter().collect()
}

/// Extracts all `secrets.<KEY>` names referenced anywhere inside `value`.
#[must_use]
pub fn extract_secret_refs_from_value(value: &Value) -> Vec<String> {
    let mut keys = BTreeSet::new();
    collect_secret_refs(value, &mut keys);
    keys.into_iter().collect()
}

fn collect_secret_refs(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            for expr in extract_template_expressions(s) {
                scan_prefixed_idents(&expr, "secrets.", &mut |tail| {
                    if let Some(key) = tail.split('.').next()
                        && !key.is_empty()
                    {
                        keys.insert(key.to_string());
                    }
                });
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_secret_refs(item, keys);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_secret_refs(v, keys);
            }
        }
        _ => {}
    }
}

fn scan_prefixed_idents(expr: &str, prefix: &str, on_match: &mut impl FnMut(&str)) {
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if expr[i..].starts_with(prefix) {
            let prev_is_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'.');
            if !prev_is_ident {
                let start = i + prefix.len();
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'-'
                        || bytes[end] == b'.')
                {
                    end += 1;
                }
                if end > start {
                    on_match(&expr[start..end]);
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

/// Resolves every `{{ ... }}` expression inside a JSON value recursively.
///
/// When a string is a single exact template (`"{{steps.review.output.findings}}"`), the exact
/// typed [`Value`] (array, object, bool, integer, etc.) is preserved. When embedded inside
/// surrounding text (`"PR #{{trigger.pr.number}}"`), each expression formats into a string.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on malformed expressions.
pub fn resolve_template_value(raw: &Value, env: &FlowEvalEnv) -> BridgeResult<Value> {
    match raw {
        Value::String(s) => resolve_template_string(s, env),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_template_value(item, env)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_template_value(v, env)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

/// Resolves a single string template against `env`, preserving exact JSON type when the entire
/// string is one `{{ expr }}` expression.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if an embedded expression fails to parse.
pub fn resolve_template_string(raw: &str, env: &FlowEvalEnv) -> BridgeResult<Value> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
        && !inner.contains("{{")
        && !inner.contains("}}")
    {
        return eval_expression(inner.trim(), env);
    }
    if !raw.contains("{{") {
        return Ok(Value::String(raw.to_string()));
    }

    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str("{{");
            out.push_str(after);
            rest = "";
            break;
        };
        let expr = after[..end].trim();
        let val = eval_expression(expr, env)?;
        out.push_str(&format_value_inline(&val));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(Value::String(out))
}

/// Evaluates a condition or expression string (with optional surrounding `{{ ... }}` delimiters)
/// and coerces the result to a boolean using deterministic truthiness semantics.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the expression cannot be parsed.
pub fn eval_condition(raw: &str, env: &FlowEvalEnv) -> BridgeResult<bool> {
    let trimmed = raw.trim();
    let expr = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
        .map_or(trimmed, str::trim);
    if expr.is_empty() {
        return Ok(false);
    }
    let value = eval_expression(expr, env)?;
    Ok(is_truthy(&value))
}

/// Evaluates a pure deterministic Flow expression against `env`.
///
/// Supported syntax:
/// - Path lookups: `trigger.pr.number`, `steps.review.output.findings`, `vars.x`, `item.file`,
///   `index`, `flow.project_slug`, `secrets.KEY`, `error.code`, `inputs.x`, `outputs.y`
/// - Literals: `null`, `true`, `false`, integers, floats, `'single'` / `"double"` strings, `[a, b]`
/// - Operators: `||`, `&&`, `!`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `contains`, `matches`
/// - Parenthesized grouping `( ... )`
/// - Pure functions: `len(x)`, `coalesce(a, b, ...)`, `starts_with(s, prefix)`, `join(arr, sep)`,
///   `glob_match(paths, pattern)`, `any(arr, x => pred)`, `all(arr, x => pred)`, `count(arr, x => pred)`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for invalid syntax or unknown functions.
pub fn eval_expression(expr: &str, env: &FlowEvalEnv) -> BridgeResult<Value> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = ExprParser {
        tokens,
        pos: 0,
        env,
        local_bindings: BTreeMap::new(),
    };
    let val = parser.parse_or()?;
    Ok(val)
}

/// Returns standard deterministic truthiness for a [`Value`].
#[must_use]
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn format_value_inline(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Tokenizer + Recursive-Descent Expression Evaluator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    StringLit(String),
    IntLit(i64),
    FloatLit(f64),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Bang,
    AndAnd,
    OrOr,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    FatArrow,
}

#[allow(clippy::too_many_lines)]
fn tokenize(input: &str) -> BridgeResult<Vec<Token>> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                tokens.push(Token::AndAnd);
                i += 2;
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                tokens.push(Token::OrOr);
                i += 2;
            }
            b'=' if bytes.get(i + 1) == Some(&b'=') => {
                tokens.push(Token::EqEq);
                i += 2;
            }
            b'=' if bytes.get(i + 1) == Some(&b'>') => {
                tokens.push(Token::FatArrow);
                i += 2;
            }
            b'!' if bytes.get(i + 1) == Some(&b'=') => {
                tokens.push(Token::NotEq);
                i += 2;
            }
            b'!' => {
                tokens.push(Token::Bang);
                i += 1;
            }
            b'<' if bytes.get(i + 1) == Some(&b'=') => {
                tokens.push(Token::Le);
                i += 2;
            }
            b'<' => {
                tokens.push(Token::Lt);
                i += 1;
            }
            b'>' if bytes.get(i + 1) == Some(&b'=') => {
                tokens.push(Token::Ge);
                i += 2;
            }
            b'>' => {
                tokens.push(Token::Gt);
                i += 1;
            }
            b'"' | b'\'' => {
                let quote = b;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = input[i..].chars().next().unwrap_or('\0');
                    let ch_len = ch.len_utf8();
                    if ch as u32 == u32::from(quote) {
                        i += ch_len;
                        closed = true;
                        break;
                    }
                    if ch == '\\' && quote == b'"' && i + 1 < bytes.len() {
                        i += 1;
                        let esc = input[i..].chars().next().unwrap_or('\0');
                        match esc {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            'r' => s.push('\r'),
                            other => s.push(other),
                        }
                        i += esc.len_utf8();
                    } else {
                        s.push(ch);
                        i += ch_len;
                    }
                }
                if !closed {
                    return Err(BridgeError::InvalidInput(format!(
                        "unterminated string literal in expression '{input}'"
                    )));
                }
                tokens.push(Token::StringLit(s));
            }
            b'0'..=b'9' | b'-'
                if b.is_ascii_digit() || bytes.get(i + 1).is_some_and(u8::is_ascii_digit) =>
            {
                let start = i;
                if b == b'-' {
                    i += 1;
                }
                let mut is_float = false;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    if bytes[i] == b'.' {
                        is_float = true;
                    }
                    i += 1;
                }
                let num_str = &input[start..i];
                if is_float {
                    let f = num_str.parse::<f64>().map_err(|_| {
                        BridgeError::InvalidInput(format!("invalid number '{num_str}'"))
                    })?;
                    tokens.push(Token::FloatLit(f));
                } else {
                    let n = num_str.parse::<i64>().map_err(|_| {
                        BridgeError::InvalidInput(format!("invalid integer '{num_str}'"))
                    })?;
                    tokens.push(Token::IntLit(n));
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'-'
                        || bytes[i] == b'.')
                {
                    i += 1;
                }
                tokens.push(Token::Ident(input[start..i].to_string()));
            }
            _ => {
                return Err(BridgeError::InvalidInput(format!(
                    "unexpected character '{}' in expression '{input}'",
                    input[i..].chars().next().unwrap_or('?')
                )));
            }
        }
    }
    Ok(tokens)
}

struct ExprParser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    env: &'a FlowEvalEnv,
    local_bindings: BTreeMap<String, Value>,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_or(&mut self) -> BridgeResult<Value> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(&Token::OrOr) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = Value::Bool(is_truthy(&left) || is_truthy(&right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> BridgeResult<Value> {
        let mut left = self.parse_comparison()?;
        while self.peek() == Some(&Token::AndAnd) {
            self.pos += 1;
            let right = self.parse_comparison()?;
            left = Value::Bool(is_truthy(&left) && is_truthy(&right));
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> BridgeResult<Value> {
        let left = self.parse_unary()?;
        let op = match self.peek() {
            Some(Token::EqEq) => "==",
            Some(Token::NotEq) => "!=",
            Some(Token::Lt) => "<",
            Some(Token::Le) => "<=",
            Some(Token::Gt) => ">",
            Some(Token::Ge) => ">=",
            Some(Token::Ident(kw)) if matches!(kw.as_str(), "in" | "contains" | "matches") => {
                kw.as_str()
            }
            _ => return Ok(left),
        }
        .to_string();
        self.pos += 1;
        let right = self.parse_unary()?;
        Ok(Value::Bool(eval_binary_cmp(&op, &left, &right)))
    }

    fn parse_unary(&mut self) -> BridgeResult<Value> {
        if self.peek() == Some(&Token::Bang) {
            self.pos += 1;
            let inner = self.parse_unary()?;
            return Ok(Value::Bool(!is_truthy(&inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> BridgeResult<Value> {
        match self.next() {
            Some(Token::StringLit(s)) => Ok(Value::String(s)),
            Some(Token::IntLit(n)) => Ok(Value::Number(Number::from(n))),
            Some(Token::FloatLit(f)) => Ok(Number::from_f64(f).map_or(Value::Null, Value::Number)),
            Some(Token::LParen) => {
                let inner = self.parse_or()?;
                if self.peek() == Some(&Token::RParen) {
                    self.pos += 1;
                }
                Ok(inner)
            }
            Some(Token::LBracket) => {
                let mut items = Vec::new();
                while self.peek().is_some() && self.peek() != Some(&Token::RBracket) {
                    items.push(self.parse_or()?);
                    if self.peek() == Some(&Token::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.peek() == Some(&Token::RBracket) {
                    self.pos += 1;
                }
                Ok(Value::Array(items))
            }
            Some(Token::Ident(name)) => {
                if self.peek() == Some(&Token::LParen) {
                    return self.parse_function_call(&name);
                }
                match name.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "null" => Ok(Value::Null),
                    _ => Ok(self.resolve_path(&name)),
                }
            }
            other => Err(BridgeError::InvalidInput(format!(
                "unexpected token in expression: {other:?}"
            ))),
        }
    }

    fn parse_function_call(&mut self, name: &str) -> BridgeResult<Value> {
        self.pos += 1; // consume '('
        if matches!(name, "any" | "all" | "count") {
            return self.parse_higher_order_call(name);
        }
        let mut args = Vec::new();
        while self.peek().is_some() && self.peek() != Some(&Token::RParen) {
            args.push(self.parse_or()?);
            if self.peek() == Some(&Token::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.peek() == Some(&Token::RParen) {
            self.pos += 1;
        }
        eval_builtin_function(name, &args)
    }

    fn parse_higher_order_call(&mut self, name: &str) -> BridgeResult<Value> {
        let collection = self.parse_or()?;
        if self.peek() != Some(&Token::Comma) {
            return Err(BridgeError::InvalidInput(format!(
                "function '{name}' expects (array, var => predicate)"
            )));
        }
        self.pos += 1;
        let Some(Token::Ident(param)) = self.next() else {
            return Err(BridgeError::InvalidInput(format!(
                "function '{name}' expects lambda parameter identifier"
            )));
        };
        if self.next() != Some(Token::FatArrow) {
            return Err(BridgeError::InvalidInput(format!(
                "function '{name}' expects '=>' after '{param}'"
            )));
        }
        let body_start = self.pos;
        let mut depth = 0usize;
        while let Some(tok) = self.peek() {
            match tok {
                Token::LParen => {
                    depth += 1;
                    self.pos += 1;
                }
                Token::RParen if depth == 0 => break,
                Token::RParen => {
                    depth -= 1;
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
        }
        let body_tokens = self.tokens[body_start..self.pos].to_vec();
        if self.peek() == Some(&Token::RParen) {
            self.pos += 1;
        }
        let Value::Array(items) = collection else {
            return Ok(match name {
                "count" => Value::Number(Number::from(0)),
                "all" => Value::Bool(true),
                _ => Value::Bool(false),
            });
        };

        let mut matched = 0usize;
        for item in &items {
            let mut sub = ExprParser {
                tokens: body_tokens.clone(),
                pos: 0,
                env: self.env,
                local_bindings: self.local_bindings.clone(),
            };
            sub.local_bindings.insert(param.clone(), item.clone());
            let res = sub.parse_or()?;
            if is_truthy(&res) {
                matched += 1;
                if name == "any" {
                    return Ok(Value::Bool(true));
                }
            } else if name == "all" {
                return Ok(Value::Bool(false));
            }
        }

        Ok(match name {
            "any" => Value::Bool(false),
            "all" => Value::Bool(true),
            "count" => Value::Number(Number::from(matched)),
            _ => Value::Null,
        })
    }

    fn resolve_path(&self, path: &str) -> Value {
        let mut segments = path.split('.');
        let Some(root) = segments.next() else {
            return Value::Null;
        };
        if let Some(bound) = self.local_bindings.get(root) {
            return traverse_json(bound, segments);
        }
        match root {
            "trigger" => traverse_json(&self.env.trigger, segments),
            "steps" => {
                let Some(step_id) = segments.next() else {
                    return Value::Null;
                };
                match segments.next() {
                    Some("output") => self
                        .env
                        .step_outputs
                        .get(step_id)
                        .map_or(Value::Null, |v| traverse_json(v, segments)),
                    Some("meta") => self
                        .env
                        .step_meta
                        .get(step_id)
                        .map_or(Value::Null, |v| traverse_json(v, segments)),
                    _ => Value::Null,
                }
            }
            "vars" => {
                let Some(key) = segments.next() else {
                    return Value::Null;
                };
                self.env
                    .vars
                    .get(key)
                    .map_or(Value::Null, |v| traverse_json(v, segments))
            }
            "flow" => {
                let Some(key) = segments.next() else {
                    return Value::Null;
                };
                self.env
                    .flow
                    .get(key)
                    .map_or(Value::Null, |v| traverse_json(v, segments))
            }
            "inputs" => {
                let Some(key) = segments.next() else {
                    return Value::Null;
                };
                self.env
                    .inputs
                    .get(key)
                    .map_or(Value::Null, |v| traverse_json(v, segments))
            }
            "outputs" => {
                let Some(key) = segments.next() else {
                    return Value::Null;
                };
                self.env
                    .outputs
                    .get(key)
                    .map_or(Value::Null, |v| traverse_json(v, segments))
            }
            "secrets" => {
                let Some(key) = segments.next() else {
                    return Value::Null;
                };
                self.env
                    .secrets
                    .get(key)
                    .map_or(Value::Null, |s| Value::String(s.clone()))
            }
            "item" => self
                .env
                .item
                .as_ref()
                .map_or(Value::Null, |v| traverse_json(v, segments)),
            "index" => self
                .env
                .index
                .map_or(Value::Null, |idx| Value::Number(Number::from(idx))),
            "error" => self
                .env
                .error
                .as_ref()
                .map_or(Value::Null, |v| traverse_json(v, segments)),
            _ => Value::Null,
        }
    }
}

fn traverse_json<'a>(root: &Value, segments: impl Iterator<Item = &'a str>) -> Value {
    let mut cur = root;
    for seg in segments {
        match cur {
            Value::Object(map) => {
                if let Some(next) = map.get(seg) {
                    cur = next;
                } else {
                    return Value::Null;
                }
            }
            Value::Array(arr) => {
                if let Ok(idx) = seg.parse::<usize>()
                    && let Some(next) = arr.get(idx)
                {
                    cur = next;
                } else {
                    return Value::Null;
                }
            }
            _ => return Value::Null,
        }
    }
    cur.clone()
}

fn eval_binary_cmp(op: &str, left: &Value, right: &Value) -> bool {
    match op {
        "==" => values_equal(left, right),
        "!=" => !values_equal(left, right),
        "<" | "<=" | ">" | ">=" => compare_ordered(op, left, right),
        "in" => match right {
            Value::Array(arr) => arr.iter().any(|item| values_equal(left, item)),
            Value::String(haystack) => left
                .as_str()
                .is_some_and(|needle| haystack.contains(needle)),
            _ => false,
        },
        "contains" => match left {
            Value::Array(arr) => arr.iter().any(|item| values_equal(item, right)),
            Value::String(haystack) => right
                .as_str()
                .is_some_and(|needle| haystack.contains(needle)),
            _ => false,
        },
        "matches" => left
            .as_str()
            .zip(right.as_str())
            .is_some_and(|(text, pat)| simple_glob_match(pat, text)),
        _ => false,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        return (fa - fb).abs() < f64::EPSILON;
    }
    a == b
}

fn compare_ordered(op: &str, a: &Value, b: &Value) -> bool {
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        return match op {
            "<" => fa < fb,
            "<=" => fa <= fb,
            ">" => fa > fb,
            ">=" => fa >= fb,
            _ => false,
        };
    }
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) {
        return match op {
            "<" => sa < sb,
            "<=" => sa <= sb,
            ">" => sa > sb,
            ">=" => sa >= sb,
            _ => false,
        };
    }
    false
}

fn eval_builtin_function(name: &str, args: &[Value]) -> BridgeResult<Value> {
    match name {
        "len" => {
            let n = match args.first() {
                Some(Value::Array(a)) => a.len(),
                Some(Value::String(s)) => s.chars().count(),
                Some(Value::Object(m)) => m.len(),
                _ => 0,
            };
            Ok(Value::Number(Number::from(n)))
        }
        "coalesce" => {
            for arg in args {
                if !arg.is_null() {
                    return Ok(arg.clone());
                }
            }
            Ok(Value::Null)
        }
        "starts_with" => {
            let matched = args
                .first()
                .and_then(Value::as_str)
                .zip(args.get(1).and_then(Value::as_str))
                .is_some_and(|(s, p)| s.starts_with(p));
            Ok(Value::Bool(matched))
        }
        "join" => {
            let sep = args.get(1).and_then(Value::as_str).unwrap_or(", ");
            let joined = match args.first() {
                Some(Value::Array(arr)) => arr
                    .iter()
                    .map(format_value_inline)
                    .collect::<Vec<_>>()
                    .join(sep),
                Some(other) => format_value_inline(other),
                None => String::new(),
            };
            Ok(Value::String(joined))
        }
        "glob_match" => {
            let Some(pattern) = args.get(1).and_then(Value::as_str) else {
                return Ok(Value::Bool(false));
            };
            let matched = match args.first() {
                Some(Value::String(s)) => simple_glob_match(pattern, s),
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|path| simple_glob_match(pattern, path)),
                _ => false,
            };
            Ok(Value::Bool(matched))
        }
        other => Err(BridgeError::InvalidInput(format!(
            "unknown flow expression function '{other}'"
        ))),
    }
}

/// Lightweight deterministic glob matcher supporting `*`, `**`, and `?`.
#[must_use]
pub fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    match (p.first(), t.first()) {
        (None, None) => true,
        (Some('*'), _) if p.get(1) == Some(&'*') => {
            let rest_p = if p.get(2) == Some(&'/') {
                &p[3..]
            } else {
                &p[2..]
            };
            glob_match_slice(rest_p, t) || (!t.is_empty() && glob_match_slice(p, &t[1..]))
        }
        (Some('*'), _) => {
            glob_match_slice(&p[1..], t)
                || (t.first().is_some_and(|&c| c != '/') && glob_match_slice(p, &t[1..]))
        }
        (Some('?'), Some(&c)) if c != '/' => glob_match_slice(&p[1..], &t[1..]),
        (Some(&pc), Some(&tc)) if pc == tc => glob_match_slice(&p[1..], &t[1..]),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Static Compile-Time & Live Flow Validator
// ---------------------------------------------------------------------------

/// Runs compile-time & live validation across a [`FlowSpec`], checking:
/// - Known trigger & action block IDs against `blocks` (when non-empty)
/// - Duplicate step IDs
/// - Upstream step dominance for all `{{steps.<id>.*}}` Magic Variables
/// - Missing required inputs (without defaults)
/// - Secret taint leaks (`{{secrets.*}}` flowing into non-secret inputs)
/// - Ungated `external_write` after an `agentic` step (`W_HIGH_SIDE_EFFECT_UNGATED`).
#[must_use]
pub fn validate_flow_spec(
    spec: &FlowSpec,
    blocks: &BTreeMap<String, FlowBlockDefinition>,
) -> FlowValidationReport {
    let mut diagnostics = Vec::new();

    if spec.id.trim().is_empty() {
        diagnostics.push(FlowValidationDiagnostic {
            code: "E_INVALID_FLOW_ID".to_string(),
            severity: DiagnosticSeverity::Error,
            step_id: None,
            field: Some("id".to_string()),
            message: "Flow id must not be empty.".to_string(),
        });
    }
    if spec.name.trim().is_empty() {
        diagnostics.push(FlowValidationDiagnostic {
            code: "E_INVALID_FLOW_NAME".to_string(),
            severity: DiagnosticSeverity::Error,
            step_id: None,
            field: Some("name".to_string()),
            message: "Flow name must not be empty.".to_string(),
        });
    }

    if !blocks.is_empty() {
        if let Some(trig) = blocks.get(&spec.trigger.use_block) {
            check_required_inputs(None, &spec.trigger.with, trig, &mut diagnostics);
        } else {
            diagnostics.push(FlowValidationDiagnostic {
                code: "E_UNKNOWN_BLOCK".to_string(),
                severity: DiagnosticSeverity::Error,
                step_id: None,
                field: Some("trigger.use".to_string()),
                message: format!("Unknown trigger block '{}'.", spec.trigger.use_block),
            });
        }
    }

    let mut seen_ids = BTreeSet::new();
    let mut dominating_ids = BTreeSet::new();
    let mut saw_agentic = false;
    let mut saw_approval_gate = false;
    validate_step_list(
        &spec.steps,
        blocks,
        &mut seen_ids,
        &mut dominating_ids,
        &mut saw_agentic,
        &mut saw_approval_gate,
        &mut diagnostics,
    );

    let valid = !diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    FlowValidationReport { valid, diagnostics }
}

#[allow(clippy::too_many_lines)]
fn validate_step_list(
    steps: &[FlowStepNode],
    blocks: &BTreeMap<String, FlowBlockDefinition>,
    seen_ids: &mut BTreeSet<String>,
    dominating: &mut BTreeSet<String>,
    saw_agentic: &mut bool,
    saw_approval_gate: &mut bool,
    diagnostics: &mut Vec<FlowValidationDiagnostic>,
) {
    for step in steps {
        if step.id.trim().is_empty() {
            diagnostics.push(FlowValidationDiagnostic {
                code: "E_INVALID_STEP_ID".to_string(),
                severity: DiagnosticSeverity::Error,
                step_id: None,
                field: Some("id".to_string()),
                message: "Every step must declare a non-empty id.".to_string(),
            });
        } else if !seen_ids.insert(step.id.clone()) {
            diagnostics.push(FlowValidationDiagnostic {
                code: "E_DUPLICATE_STEP_ID".to_string(),
                severity: DiagnosticSeverity::Error,
                step_id: Some(step.id.clone()),
                field: Some("id".to_string()),
                message: format!("Duplicate step id '{}'.", step.id),
            });
        }

        let block_opt = blocks.get(&step.use_block);
        if !blocks.is_empty() && block_opt.is_none() {
            diagnostics.push(FlowValidationDiagnostic {
                code: "E_UNKNOWN_BLOCK".to_string(),
                severity: DiagnosticSeverity::Error,
                step_id: Some(step.id.clone()),
                field: Some("use".to_string()),
                message: format!("Unknown action block '{}'.", step.use_block),
            });
        }

        if let Some(block) = block_opt {
            check_required_inputs(Some(&step.id), &step.with, block, diagnostics);
            if matches!(
                block.runtime,
                super::types::BlockRuntime::Agentic | super::types::BlockRuntime::Hybrid
            ) {
                *saw_agentic = true;
            }
            if step.use_block == "logic.approval_gate" {
                *saw_approval_gate = true;
            }
            if block.side_effects == SideEffects::ExternalWrite
                && *saw_agentic
                && !*saw_approval_gate
            {
                diagnostics.push(FlowValidationDiagnostic {
                    code: "W_HIGH_SIDE_EFFECT_UNGATED".to_string(),
                    severity: DiagnosticSeverity::Warning,
                    step_id: Some(step.id.clone()),
                    field: None,
                    message: format!(
                        "Step '{}' performs external_write after an agentic step without an upstream logic.approval_gate.",
                        step.id
                    ),
                });
            }
        }

        // Check upstream dominance & secret taint across all inputs + `when`.
        for (field, val) in &step.with {
            let bare_expr = matches!(field.as_str(), "condition" | "expression");
            check_value_refs(&step.id, field, val, bare_expr, dominating, diagnostics);

            let secret_refs = extract_secret_refs_from_value(val);
            if !secret_refs.is_empty() {
                let port_allows_secret = block_opt
                    .and_then(|b| b.inputs.get(field))
                    .is_some_and(super::types::FlowPortSpec::is_secret);
                if block_opt.is_some() && !port_allows_secret {
                    diagnostics.push(FlowValidationDiagnostic {
                        code: "E_SECRET_LEAK".to_string(),
                        severity: DiagnosticSeverity::Error,
                        step_id: Some(step.id.clone()),
                        field: Some(field.clone()),
                        message: format!(
                            "Secret reference(s) [{}] cannot be passed into non-secret input '{field}'.",
                            secret_refs.join(", ")
                        ),
                    });
                }
            }
        }
        if let Some(ref when_expr) = step.when {
            check_string_refs(&step.id, "when", when_expr, true, dominating, diagnostics);
        }

        // Step itself dominates its nested child lanes.
        dominating.insert(step.id.clone());

        // Validate nested control-flow lanes; outputs inside a branch/case dominate within that
        // branch, while parallel branches expose their step IDs after the parallel join barrier.
        let is_parallel = step.use_block == "logic.parallel";
        for branch_steps in step.branches.values() {
            let mut branch_dom = dominating.clone();
            let mut branch_ag = *saw_agentic;
            let mut branch_gate = *saw_approval_gate;
            validate_step_list(
                branch_steps,
                blocks,
                seen_ids,
                &mut branch_dom,
                &mut branch_ag,
                &mut branch_gate,
                diagnostics,
            );
            if is_parallel {
                for id in branch_dom {
                    dominating.insert(id);
                }
            }
        }
        for case_steps in step.cases.values() {
            let mut case_dom = dominating.clone();
            let mut case_ag = *saw_agentic;
            let mut case_gate = *saw_approval_gate;
            validate_step_list(
                case_steps,
                blocks,
                seen_ids,
                &mut case_dom,
                &mut case_ag,
                &mut case_gate,
                diagnostics,
            );
        }
        if !step.default_branch.is_empty() {
            let mut def_dom = dominating.clone();
            let mut def_ag = *saw_agentic;
            let mut def_gate = *saw_approval_gate;
            validate_step_list(
                &step.default_branch,
                blocks,
                seen_ids,
                &mut def_dom,
                &mut def_ag,
                &mut def_gate,
                diagnostics,
            );
        }
        if !step.body.is_empty() {
            let mut body_dom = dominating.clone();
            let mut body_ag = *saw_agentic;
            let mut body_gate = *saw_approval_gate;
            validate_step_list(
                &step.body,
                blocks,
                seen_ids,
                &mut body_dom,
                &mut body_ag,
                &mut body_gate,
                diagnostics,
            );
        }
        if !step.try_steps.is_empty() {
            let mut try_dom = dominating.clone();
            let mut try_ag = *saw_agentic;
            let mut try_gate = *saw_approval_gate;
            validate_step_list(
                &step.try_steps,
                blocks,
                seen_ids,
                &mut try_dom,
                &mut try_ag,
                &mut try_gate,
                diagnostics,
            );
        }
        if !step.catch_steps.is_empty() {
            let mut catch_dom = dominating.clone();
            let mut catch_ag = *saw_agentic;
            let mut catch_gate = *saw_approval_gate;
            validate_step_list(
                &step.catch_steps,
                blocks,
                seen_ids,
                &mut catch_dom,
                &mut catch_ag,
                &mut catch_gate,
                diagnostics,
            );
        }
        if !step.finally_steps.is_empty() {
            let mut fin_dom = dominating.clone();
            let mut fin_ag = *saw_agentic;
            let mut fin_gate = *saw_approval_gate;
            validate_step_list(
                &step.finally_steps,
                blocks,
                seen_ids,
                &mut fin_dom,
                &mut fin_ag,
                &mut fin_gate,
                diagnostics,
            );
        }
    }
}

fn check_required_inputs(
    step_id: Option<&str>,
    supplied: &BTreeMap<String, Value>,
    block: &FlowBlockDefinition,
    diagnostics: &mut Vec<FlowValidationDiagnostic>,
) {
    for (input_key, port) in &block.inputs {
        if port.required && port.default.is_none() {
            let missing = match supplied.get(input_key) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.trim().is_empty(),
                _ => false,
            };
            if missing {
                diagnostics.push(FlowValidationDiagnostic {
                    code: "E_MISSING_REQUIRED_INPUT".to_string(),
                    severity: DiagnosticSeverity::Error,
                    step_id: step_id.map(ToString::to_string),
                    field: Some(input_key.clone()),
                    message: format!(
                        "Block '{}' requires input '{input_key}' ({}).",
                        block.id, port.port_type
                    ),
                });
            }
        }
    }
}

fn check_value_refs(
    step_id: &str,
    field: &str,
    value: &Value,
    bare_expr: bool,
    dominating: &BTreeSet<String>,
    diagnostics: &mut Vec<FlowValidationDiagnostic>,
) {
    match value {
        Value::String(s) => {
            check_string_refs(step_id, field, s, bare_expr, dominating, diagnostics);
        }
        Value::Array(arr) => {
            for item in arr {
                check_value_refs(step_id, field, item, false, dominating, diagnostics);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                check_value_refs(step_id, field, v, false, dominating, diagnostics);
            }
        }
        _ => {}
    }
}

fn check_string_refs(
    step_id: &str,
    field: &str,
    text: &str,
    bare_expr: bool,
    dominating: &BTreeSet<String>,
    diagnostics: &mut Vec<FlowValidationDiagnostic>,
) {
    for step_ref in extract_step_refs(text, bare_expr) {
        if !dominating.contains(&step_ref.step_id) {
            diagnostics.push(FlowValidationDiagnostic {
                code: "E_UNRESOLVED_UPSTREAM_REF".to_string(),
                severity: DiagnosticSeverity::Error,
                step_id: Some(step_id.to_string()),
                field: Some(field.to_string()),
                message: format!(
                    "Step '{step_id}' references upstream step '{}' which does not dominate it.",
                    step_ref.step_id
                ),
            });
        }
    }
}
