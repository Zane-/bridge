//! Turns Claude `--output-format stream-json --verbose` lines into [`RunEventData`].
//!
//! Only short summaries leave this module: a tool call becomes `"Bash: cargo test -p x"` or
//! `"Edit src/lib.rs"`, never the raw arguments (file contents, patches, prompts). The hub
//! sanitizes again (length caps + secret masking) before storing anything.

use std::path::Path;

use bridge_core::{RunEventData, RunUsage};
use serde_json::Value;

use crate::driver::usage_from_result;

const SUMMARY_CHARS: usize = 300;

/// Parses one stream-json line. Unknown or malformed lines yield no events.
#[must_use]
pub fn claude_stream_events(line: &str, cwd: Option<&Path>) -> Vec<RunEventData> {
    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
        return Vec::new();
    };
    match val.get("type").and_then(Value::as_str) {
        Some("assistant") => content_blocks(&val)
            .filter_map(|block| assistant_block(block, cwd))
            .collect(),
        Some("user") => content_blocks(&val).filter_map(tool_result_block).collect(),
        Some("result") => {
            let mut out = Vec::new();
            if let Some(usage) = usage_from_result(&val) {
                out.push(RunEventData::Usage(usage));
            }
            if val.get("is_error").and_then(Value::as_bool) == Some(true) {
                let message = val
                    .get("result")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("subtype").and_then(Value::as_str))
                    .unwrap_or("turn ended with an error")
                    .to_string();
                out.push(RunEventData::Error { message });
            }
            out
        }
        _ => Vec::new(),
    }
}

fn content_blocks(val: &Value) -> impl Iterator<Item = &Value> {
    val.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn assistant_block(block: &Value, cwd: Option<&Path>) -> Option<RunEventData> {
    match block.get("type").and_then(Value::as_str)? {
        "text" => {
            let text = block.get("text").and_then(Value::as_str)?.trim();
            (!text.is_empty()).then(|| RunEventData::Text {
                text: text.to_string(),
            })
        }
        "tool_use" => {
            let call_id = block.get("id").and_then(Value::as_str)?.to_string();
            let tool = block.get("name").and_then(Value::as_str)?.to_string();
            let input = block.get("input").unwrap_or(&Value::Null);
            let (summary, files) = summarize_tool(&tool, input, cwd);
            Some(RunEventData::ToolCall {
                call_id,
                tool,
                summary,
                files,
            })
        }
        _ => None,
    }
}

fn tool_result_block(block: &Value) -> Option<RunEventData> {
    if block.get("type").and_then(Value::as_str)? != "tool_result" {
        return None;
    }
    let call_id = block
        .get("tool_use_id")
        .and_then(Value::as_str)?
        .to_string();
    let ok = block.get("is_error").and_then(Value::as_bool) != Some(true);
    let text = match block.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => parts
            .iter()
            .find_map(|p| p.get("text").and_then(Value::as_str))
            .map(ToString::to_string),
        _ => None,
    };
    let summary = text
        .as_deref()
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(|l| clip(l, SUMMARY_CHARS));
    Some(RunEventData::ToolResult {
        call_id,
        ok,
        exit_code: None,
        summary,
    })
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn rel_path(path: &str, cwd: Option<&Path>) -> String {
    cwd.and_then(|c| Path::new(path).strip_prefix(c).ok())
        .map_or_else(|| path.to_string(), |p| p.to_string_lossy().into_owned())
}

fn str_field<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// One-line summary + touched files for a tool call. Raw payloads (file contents, edits,
/// message bodies) are deliberately not included.
fn summarize_tool(tool: &str, input: &Value, cwd: Option<&Path>) -> (String, Vec<String>) {
    let file = str_field(input, "file_path")
        .or_else(|| str_field(input, "notebook_path"))
        .map(|p| rel_path(p, cwd));
    let files: Vec<String> = file.iter().cloned().collect();
    let summary = match tool {
        "Bash" => str_field(input, "command").map(|c| clip(c.lines().next().unwrap_or(c), 240)),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            file.as_ref().map(|f| format!("{tool} {f}"))
        }
        "Grep" | "Glob" => str_field(input, "pattern").map(|p| {
            let scope = str_field(input, "path").map(|d| rel_path(d, cwd));
            scope.map_or_else(|| format!("{tool} {p}"), |d| format!("{tool} {p} in {d}"))
        }),
        "Agent" | "Task" => {
            let kind = str_field(input, "subagent_type");
            let desc = str_field(input, "description");
            Some(match (kind, desc) {
                (Some(k), Some(d)) => format!("Agent ({k}): {d}"),
                (None, Some(d)) => format!("Agent: {d}"),
                (Some(k), None) => format!("Agent ({k})"),
                (None, None) => "Agent".to_string(),
            })
        }
        "SendMessage" => {
            let to = str_field(input, "to");
            let label = str_field(input, "summary");
            Some(match (to, label) {
                (Some(t), Some(l)) => format!("SendMessage → {t}: {l}"),
                (Some(t), None) => format!("SendMessage → {t}"),
                (None, Some(l)) => format!("SendMessage: {l}"),
                (None, None) => "SendMessage".to_string(),
            })
        }
        "TaskStop" => Some(
            str_field(input, "task_id")
                .map_or_else(|| "TaskStop".to_string(), |id| format!("TaskStop {id}")),
        ),
        _ if tool.starts_with("mcp__") => {
            let short = tool.rsplit("__").next().unwrap_or(tool);
            let target = [
                "channel",
                "item_id",
                "thread_id",
                "approval_id",
                "pr_number",
            ]
            .iter()
            .find_map(|k| match input.get(*k) {
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            });
            Some(target.map_or_else(|| short.to_string(), |t| format!("{short} → {t}")))
        }
        _ => None,
    };
    (
        clip(&summary.unwrap_or_else(|| tool.to_string()), SUMMARY_CHARS),
        files,
    )
}

/// Final usage parsed from a stream's `result` line, if any (used when the driver output has
/// no separate usage figure).
#[must_use]
pub fn final_usage(events: &[RunEventData]) -> Option<RunUsage> {
    events.iter().rev().find_map(|e| match e {
        RunEventData::Usage(u) => Some(u.clone()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::assert_is_empty)]

    use super::*;

    #[test]
    fn parses_text_tool_calls_results_and_usage_without_raw_payloads() {
        let cwd = Path::new("/wt/bridge");
        let assistant = r#"{"type":"assistant","message":{"content":[
            {"type":"text","text":"Running tests."},
            {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test -p bridge-store\necho done"}},
            {"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"/wt/bridge/src/lib.rs","old_string":"SECRET OLD","new_string":"SECRET NEW"}},
            {"type":"tool_use","id":"t3","name":"mcp__bridge__bridge_post","input":{"channel":"general","body":"long reply body"}}
        ]}}"#
            .replace('\n', "");
        let ev = claude_stream_events(&assistant, Some(cwd));
        assert_eq!(ev.len(), 4);
        assert_eq!(
            ev[0],
            RunEventData::Text {
                text: "Running tests.".into()
            }
        );
        let RunEventData::ToolCall { summary, files, .. } = &ev[1] else {
            panic!("expected tool call");
        };
        assert_eq!(summary, "cargo test -p bridge-store");
        assert!(files.is_empty());
        let RunEventData::ToolCall { summary, files, .. } = &ev[2] else {
            panic!("expected tool call");
        };
        assert_eq!(summary, "Edit src/lib.rs");
        assert_eq!(files, &vec!["src/lib.rs".to_string()]);
        let RunEventData::ToolCall { summary, .. } = &ev[3] else {
            panic!("expected tool call");
        };
        assert_eq!(summary, "bridge_post → general");
        let all = format!("{ev:?}");
        assert!(!all.contains("SECRET") && !all.contains("long reply body"));

        let result = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":[{"type":"text","text":"\nerror[E0308]: mismatched types\nmore"}]}]}}"#;
        assert_eq!(
            claude_stream_events(result, None),
            vec![RunEventData::ToolResult {
                call_id: "t1".into(),
                ok: false,
                exit_code: None,
                summary: Some("error[E0308]: mismatched types".into()),
            }]
        );

        let done = r#"{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":2},"total_cost_usd":0.5}"#;
        let ev = claude_stream_events(done, None);
        let usage = final_usage(&ev).unwrap();
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(2));
        assert_eq!(usage.cost_usd.map(|c| c.0), Some(500_000));

        assert!(claude_stream_events("not json", None).is_empty());
        assert!(claude_stream_events(r#"{"type":"system","subtype":"init"}"#, None).is_empty());

        let subagent = r#"{"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"t4","name":"Agent","input":{"subagent_type":"Explore","description":"Audit dispatch routing","prompt":"SECRET SUBAGENT PROMPT"}},
            {"type":"tool_use","id":"t5","name":"SendMessage","input":{"to":"agent-1","summary":"Follow-up check","message":"SECRET MESSAGE BODY"}},
            {"type":"tool_use","id":"t6","name":"TaskStop","input":{"task_id":"bg-42"}}
        ]}}"#
            .replace('\n', "");
        let sub_ev = claude_stream_events(&subagent, None);
        assert_eq!(sub_ev.len(), 3);
        let RunEventData::ToolCall { summary, .. } = &sub_ev[0] else {
            panic!("expected Agent tool call");
        };
        assert_eq!(summary, "Agent (Explore): Audit dispatch routing");
        let RunEventData::ToolCall { summary, .. } = &sub_ev[1] else {
            panic!("expected SendMessage tool call");
        };
        assert_eq!(summary, "SendMessage → agent-1: Follow-up check");
        let RunEventData::ToolCall { summary, .. } = &sub_ev[2] else {
            panic!("expected TaskStop tool call");
        };
        assert_eq!(summary, "TaskStop bg-42");
        let sub_dbg = format!("{sub_ev:?}");
        assert!(!sub_dbg.contains("SECRET"));
    }
}
