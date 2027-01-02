//! Strict output schema validator and structured-output auto-repair prompt formatter
//! for `agentic` and `hybrid` Flow actions (`schema_violation` detection + automatic retry).

use std::fmt::Write as _;

use serde_json::Value;

use super::types::FlowBlockDefinition;

/// Validates a step's `output` JSON value against the block's declared `outputs` port contract.
///
/// Checks required (non-nullable) output keys and validates primitives, containers (`T[]`,
/// `array<T>`, `map<string, T>`, `T?`, `enum<...>`), and Bridge domain object shapes.
///
/// # Errors
/// Returns a non-empty list of human-readable violation strings when `output` does not satisfy
/// `block.outputs`.
pub fn validate_block_output(
    block: &FlowBlockDefinition,
    output: &Value,
) -> Result<(), Vec<String>> {
    if block.outputs.is_empty() {
        return Ok(());
    }
    let Some(obj) = output.as_object() else {
        return Err(vec![format!(
            "output must be a JSON object matching declared ports [{}], got {}",
            block.outputs.keys().cloned().collect::<Vec<_>>().join(", "),
            json_kind_name(output)
        )]);
    };

    let mut violations = Vec::new();
    for (field, port) in &block.outputs {
        let type_str = port.port_type.trim();
        let nullable = is_nullable_type(type_str);
        match obj.get(field) {
            None => {
                if !nullable {
                    violations.push(format!(
                        "missing required output field '{field}' (expected {type_str})"
                    ));
                }
            }
            Some(Value::Null) => {
                if !nullable {
                    violations.push(format!(
                        "output field '{field}' must not be null (expected {type_str})"
                    ));
                }
            }
            Some(val) => {
                validate_value_against_type(field, type_str, val, &mut violations);
            }
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Formats a concise, secret-redacted auto-repair prompt instructing an agentic/hybrid step
/// to fix exact `schema_violation` diagnostics and return strictly valid JSON matching
/// `block.outputs`.
#[must_use]
pub fn format_schema_repair_prompt(
    block: &FlowBlockDefinition,
    invalid_output: &Value,
    violations: &[String],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Your previous JSON output for Flow block `{}` (`{}`) failed strict output schema validation (`schema_violation`).",
        block.name, block.id
    );
    let _ = writeln!(
        out,
        "Return ONLY a single valid JSON object fixing every violation listed below."
    );
    let _ = writeln!(out, "\n## Validation Violations");
    for (idx, violation) in violations.iter().enumerate() {
        let _ = writeln!(out, "{}. {violation}", idx + 1);
    }
    let _ = writeln!(out, "\n## Required Output Schema");
    for (field, port) in &block.outputs {
        let req_label = if is_nullable_type(&port.port_type) {
            "nullable"
        } else {
            "required"
        };
        if port.description.trim().is_empty() {
            let _ = writeln!(out, "- `{field}` (`{}`, {req_label})", port.port_type);
        } else {
            let _ = writeln!(
                out,
                "- `{field}` (`{}`, {req_label}): {}",
                port.port_type,
                port.description.trim()
            );
        }
    }
    let prev =
        serde_json::to_string_pretty(invalid_output).unwrap_or_else(|_| invalid_output.to_string());
    let truncated: String = prev.chars().take(2_400).collect();
    let _ = writeln!(out, "\n## Previous Invalid Output");
    let _ = writeln!(out, "```json\n{truncated}\n```");
    crate::redact_secrets(&out)
}

fn is_nullable_type(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.ends_with('?')
        || (trimmed.starts_with("nullable<") && trimmed.ends_with('>'))
        || trimmed.eq_ignore_ascii_case("json")
        || trimmed.eq_ignore_ascii_case("any")
}

fn strip_nullable(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_suffix('?') {
        return inner.trim();
    }
    if let Some(inner) = trimmed
        .strip_prefix("nullable<")
        .and_then(|s| s.strip_suffix('>'))
    {
        return inner.trim();
    }
    trimmed
}

fn validate_value_against_type(
    path: &str,
    raw_type: &str,
    value: &Value,
    violations: &mut Vec<String>,
) {
    let trimmed = raw_type.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("json")
        || trimmed.eq_ignore_ascii_case("any")
    {
        return;
    }
    if value.is_null() {
        if !is_nullable_type(trimmed) {
            violations.push(format!(
                "field '{path}' must not be null (expected {trimmed})"
            ));
        }
        return;
    }
    let inner = strip_nullable(trimmed);

    // Array shorthand `T[]` or `array<T>`
    if let Some(elem_type) = inner.strip_suffix("[]").or_else(|| {
        inner
            .strip_prefix("array<")
            .and_then(|s| s.strip_suffix('>'))
    }) {
        let Some(items) = value.as_array() else {
            violations.push(format!(
                "field '{path}' must be an array ({inner}), got {}",
                json_kind_name(value)
            ));
            return;
        };
        for (idx, item) in items.iter().enumerate() {
            validate_value_against_type(&format!("{path}[{idx}]"), elem_type, item, violations);
        }
        return;
    }

    // Map `map<string, T>`
    if let Some(map_inner) = inner.strip_prefix("map<").and_then(|s| s.strip_suffix('>')) {
        let Some(obj) = value.as_object() else {
            violations.push(format!(
                "field '{path}' must be an object ({inner}), got {}",
                json_kind_name(value)
            ));
            return;
        };
        if let Some((_, val_type)) = map_inner.split_once(',') {
            for (k, v) in obj {
                validate_value_against_type(&format!("{path}.{k}"), val_type.trim(), v, violations);
            }
        }
        return;
    }

    // Enum `enum<a|b|c>`
    if let Some(enum_inner) = inner
        .strip_prefix("enum<")
        .and_then(|s| s.strip_suffix('>'))
    {
        let allowed: Vec<&str> = enum_inner
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let Some(s) = value.as_str() else {
            violations.push(format!(
                "field '{path}' must be a string in [{}], got {}",
                allowed.join(", "),
                json_kind_name(value)
            ));
            return;
        };
        if !allowed.is_empty() && !allowed.contains(&s) {
            violations.push(format!(
                "field '{path}' has invalid enum value '{s}' (expected one of: {})",
                allowed.join(", ")
            ));
        }
        return;
    }

    // Primitives & Bridge domain types
    validate_primitive_or_domain_type(path, inner, value, violations);
}

fn validate_primitive_or_domain_type(
    path: &str,
    inner: &str,
    value: &Value,
    violations: &mut Vec<String>,
) {
    match inner.to_ascii_lowercase().as_str() {
        "string" | "markdown" | "filepath" | "datetime" | "duration" | "secret" => {
            if !value.is_string() {
                violations.push(format!(
                    "field '{path}' must be a string ({inner}), got {}",
                    json_kind_name(value)
                ));
            }
        }
        "url" => match value.as_str() {
            Some(s) if s.starts_with("http://") || s.starts_with("https://") => {}
            Some(s) => violations.push(format!("field '{path}' must be an http(s) URL, got '{s}'")),
            None => violations.push(format!(
                "field '{path}' must be a URL string, got {}",
                json_kind_name(value)
            )),
        },
        "sha" => match value.as_str() {
            Some(s) if (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()) => {}
            Some(s) => violations.push(format!(
                "field '{path}' must be a git commit SHA hex string, got '{s}'"
            )),
            None => violations.push(format!(
                "field '{path}' must be a commit SHA string, got {}",
                json_kind_name(value)
            )),
        },
        "boolean" | "bool" => {
            if !value.is_boolean() {
                violations.push(format!(
                    "field '{path}' must be a boolean, got {}",
                    json_kind_name(value)
                ));
            }
        }
        "integer" | "int" => {
            let valid_int = value.as_i64().is_some() || value.as_u64().is_some();
            if !valid_int {
                violations.push(format!(
                    "field '{path}' must be an integer, got {}",
                    json_kind_name(value)
                ));
            }
        }
        "number" | "float" => {
            if !value.is_number() {
                violations.push(format!(
                    "field '{path}' must be a number, got {}",
                    json_kind_name(value)
                ));
            }
        }
        "object" | "pullrequest" | "workitem" | "verificationrun" | "checkrun"
        | "approvalresult" | "threadmessage" | "agentrunresult" | "diffsummary" | "artifactref" => {
            if !value.is_object() {
                violations.push(format!(
                    "field '{path}' must be a JSON object ({inner}), got {}",
                    json_kind_name(value)
                ));
            }
        }
        "reviewfinding" => {
            let Some(obj) = value.as_object() else {
                violations.push(format!(
                    "field '{path}' must be a ReviewFinding object, got {}",
                    json_kind_name(value)
                ));
                return;
            };
            if let Some(sev) = obj.get("severity").and_then(Value::as_str) {
                if !matches!(sev, "critical" | "high" | "medium" | "low" | "info") {
                    violations.push(format!(
                        "field '{path}.severity' has invalid value '{sev}' (expected critical|high|medium|low|info)"
                    ));
                }
            } else {
                violations.push(format!(
                    "field '{path}' (ReviewFinding) is missing required string 'severity'"
                ));
            }
            if obj.get("summary").and_then(Value::as_str).is_none()
                && obj.get("title").and_then(Value::as_str).is_none()
            {
                violations.push(format!(
                    "field '{path}' (ReviewFinding) is missing required string 'summary'"
                ));
            }
        }
        _ => {}
    }
}

const fn json_kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
