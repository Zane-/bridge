//! Live transcript tailing and structured event parsing for [`crate::driver::AgyDriver`].
//!
//! Antigravity CLI (`agy --output-format json`) prints its final JSON response only at process
//! exit, while continuously appending structured JSONL steps to
//! `<brain_dir>/<conversation_id>/.system_generated/logs/transcript.jsonl`.
//!
//! This module tails that transcript during an in-flight turn (supporting both resumed turns with
//! a known session ID and cold-start turns discovered via prompt fingerprint), emitting sanitized
//! [`RunEventData`] summaries (`ToolCall`, `ToolResult`, `Text`) and accumulating cumulative
//! [`RunUsage`] token totals — never leaking raw file contents, patches, or secrets.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bridge_core::{RunEventData, RunUsage};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::debug;

const SUMMARY_CHARS: usize = 300;
const TAIL_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_LINE_BYTES: usize = 512 * 1024;
const MAX_POLL_READ_BYTES: u64 = 1024 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const COLD_START_MTIME_SLACK: Duration = Duration::from_secs(1);

/// Returns the default Antigravity CLI brain directory (`$AGY_BRAIN_DIR` or
/// `$HOME/.gemini/antigravity-cli/brain`).
#[must_use]
pub fn default_agy_brain_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AGY_BRAIN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
    })
}

/// Resolves the compact transcript JSONL path for a given conversation/session ID.
#[must_use]
pub fn transcript_path_for_session(brain_dir: &Path, session_id: &str) -> PathBuf {
    brain_dir
        .join(session_id.trim())
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Cumulative token usage observed across `PLANNER_RESPONSE` steps during one Agy turn.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AgyUsageAccumulator {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    saw_any: bool,
}

impl AgyUsageAccumulator {
    fn record_step(&mut self, val: &Value) {
        let input = val
            .get("input_tokens")
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        let output = val
            .get("output_tokens")
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        let cache_read = val
            .get("cache_read_tokens")
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        if input.is_some() || output.is_some() || cache_read.is_some() {
            self.saw_any = true;
            self.input_tokens = self.input_tokens.saturating_add(input.unwrap_or(0));
            self.output_tokens = self.output_tokens.saturating_add(output.unwrap_or(0));
            self.cache_read_tokens = self
                .cache_read_tokens
                .saturating_add(cache_read.unwrap_or(0));
        }
    }

    fn into_run_usage(self) -> Option<RunUsage> {
        if !self.saw_any {
            return None;
        }
        Some(RunUsage {
            input_tokens: Some(self.input_tokens),
            output_tokens: Some(self.output_tokens),
            cache_read_tokens: (self.cache_read_tokens > 0).then_some(self.cache_read_tokens),
            cost_usd: None,
            cost_is_per_turn: false,
            session_cost: None,
        })
    }
}

/// Stateful parser turning sequential `transcript.jsonl` lines into [`RunEventData`] values
/// while pairing tool calls with their following result steps and accumulating token usage.
#[derive(Debug, Default)]
pub struct AgyTranscriptParser {
    cwd: Option<PathBuf>,
    pending_calls: VecDeque<(String, bool)>,
    skip_results_until_next_planner: bool,
    usage: AgyUsageAccumulator,
    synthetic_step: u64,
    denied_commands: Vec<String>,
}

impl AgyTranscriptParser {
    /// Creates a new parser with an optional repository working directory for relative paths.
    #[must_use]
    pub fn new(cwd: Option<PathBuf>) -> Self {
        Self {
            cwd,
            pending_calls: VecDeque::new(),
            skip_results_until_next_planner: false,
            usage: AgyUsageAccumulator::default(),
            synthetic_step: 0,
            denied_commands: Vec::new(),
        }
    }

    /// Notes that a transcript line exceeded [`MAX_LINE_BYTES`] and was truncated before parsing.
    /// Clears pending FIFO pairings and skips orphaned tool results until the next clean
    /// `PLANNER_RESPONSE` arrives so subsequent results never mis-pair.
    pub fn note_truncated_line(&mut self, prefix: &str) {
        if prefix.contains("\"PLANNER_RESPONSE\"") || !self.pending_calls.is_empty() {
            self.pending_calls.clear();
            self.skip_results_until_next_planner = true;
        }
    }

    /// Parses one JSONL line from `transcript.jsonl`. Malformed or non-event lines yield `[]`.
    pub fn parse_line(&mut self, line: &str) -> Vec<RunEventData> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };

        let step_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let source = val.get("source").and_then(Value::as_str).unwrap_or("");
        let step_index = val
            .get("step_index")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                self.synthetic_step = self.synthetic_step.saturating_add(1);
                self.synthetic_step
            });

        match step_type {
            "PLANNER_RESPONSE" => self.parse_planner_response(&val, step_index),
            "GENERIC" if source.eq_ignore_ascii_case("MODEL") => self.parse_tool_result(&val),
            _ => Vec::new(),
        }
    }

    /// Consumes accumulated token totals observed across this turn, if any.
    #[must_use]
    pub fn usage(&self) -> Option<RunUsage> {
        self.usage.clone().into_run_usage()
    }

    /// Raw command lines whose execution was denied by the CLI permission policy during this turn.
    #[must_use]
    pub fn denied_commands(&self) -> Vec<String> {
        self.denied_commands.clone()
    }

    fn parse_planner_response(&mut self, val: &Value, step_index: u64) -> Vec<RunEventData> {
        self.skip_results_until_next_planner = false;
        self.pending_calls.clear();
        self.usage.record_step(val);
        let mut out = Vec::new();
        if let Some(calls) = val.get("tool_calls").and_then(Value::as_array) {
            for (idx, tc) in calls.iter().enumerate() {
                let Some(tool_name) = tc.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let args = tc.get("args").unwrap_or(&Value::Null);
                let (display_tool, summary, files) =
                    summarize_agy_tool(tool_name, args, self.cwd.as_deref());
                let call_id = format!("agy-s{step_index}-t{idx}");
                self.pending_calls
                    .push_back((call_id.clone(), tool_name == "run_command"));
                out.push(RunEventData::ToolCall {
                    call_id,
                    tool: display_tool,
                    summary,
                    files,
                });
            }
        }
        if out.is_empty()
            && let Some(text) = val
                .get("content")
                .or_else(|| val.get("response"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            out.push(RunEventData::Text {
                text: clip(text, SUMMARY_CHARS),
            });
        }
        out
    }

    fn parse_tool_result(&mut self, val: &Value) -> Vec<RunEventData> {
        if self.skip_results_until_next_planner {
            return Vec::new();
        }
        let Some((call_id, is_run_command)) = self.pending_calls.pop_front() else {
            return Vec::new();
        };
        let status = val.get("status").and_then(Value::as_str).unwrap_or("");
        let exit_code = val.get("exit_code").and_then(Value::as_i64);
        let error_line = val
            .get("error")
            .and_then(Value::as_str)
            .and_then(first_meaningful_line);
        let is_error_step =
            status.eq_ignore_ascii_case("ERROR") || status.eq_ignore_ascii_case("FAILED");
        // Only record permission-denied shell commands for actual `run_command` steps that were
        // blocked before execution (`exit_code.is_none()`), preventing non-command tools or
        // command stdout/stderr from spoofing `denied_commands`.
        if is_run_command && exit_code.is_none() {
            let err_sources = [
                val.get("error").and_then(Value::as_str),
                is_error_step
                    .then(|| val.get("content").and_then(Value::as_str))
                    .flatten(),
            ];
            for raw_err in err_sources.into_iter().flatten() {
                if let Some(cmd) = extract_agy_denied_command(raw_err)
                    && !self.denied_commands.contains(&cmd)
                {
                    self.denied_commands.push(cmd);
                }
            }
        }
        let ok = status.eq_ignore_ascii_case("DONE")
            && error_line.is_none()
            && exit_code.is_none_or(|c| c == 0);
        let summary = error_line
            .or_else(|| {
                val.get("content")
                    .and_then(Value::as_str)
                    .and_then(first_meaningful_line)
            })
            .map(|line| clip(line, SUMMARY_CHARS));
        vec![RunEventData::ToolResult {
            call_id,
            ok,
            exit_code,
            summary,
        }]
    }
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

/// Unwraps one layer of JSON string encoding used by Agy `transcript.jsonl` tool `args` maps.
fn unwrap_agy_arg_value(raw: &Value) -> Value {
    match raw {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| raw.clone()),
        other => other.clone(),
    }
}

fn agy_arg_str(args: &Value, key: &str) -> Option<String> {
    let raw = args.get(key)?;
    match unwrap_agy_arg_value(raw) {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn first_meaningful_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| {
        !line.is_empty()
            && !line.starts_with("Created At:")
            && !line.starts_with("Completed At:")
            && !line.starts_with("Command output:")
    })
}

/// Extracts the raw command string from Agy's permission-denial error format:
/// `permission check failed for command "<cmd>": user denied permission to run command...`
///
/// Handles Go `%q`-style escaped quotes and backslashes inside `<cmd>` (for example,
/// `python3 -c \"import base64; ...\"`) and ignores non-command denials such as
/// `permission check failed for unsandboxed "..."`.
fn extract_agy_denied_command(error_text: &str) -> Option<String> {
    const MARKER: &str = "permission check failed for command \"";
    let start = error_text.find(MARKER)? + MARKER.len();
    let rest = &error_text[start..];
    let mut out = String::new();
    let mut escaped = false;
    let mut closed = false;
    for ch in rest.chars() {
        if escaped {
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            closed = true;
            break;
        } else {
            out.push(ch);
        }
    }
    if !closed {
        return None;
    }
    let cmd = out.trim();
    (!cmd.is_empty()).then(|| cmd.to_string())
}

fn summarize_agy_subagent_tool(tool_name: &str, args: &Value) -> Option<(String, String)> {
    match tool_name {
        "invoke_subagent" => {
            let kind = agy_arg_str(args, "TypeName");
            let role = agy_arg_str(args, "Role");
            let summary = match (kind, role) {
                (Some(k), Some(r)) => format!("Agent ({k}): {r}"),
                (None, Some(r)) => format!("Agent: {r}"),
                (Some(k), None) => format!("Agent ({k})"),
                (None, None) => "Agent".to_string(),
            };
            Some(("Agent".to_string(), summary))
        }
        "define_subagent" => {
            let summary = agy_arg_str(args, "Name").map_or_else(
                || "Define subagent".to_string(),
                |n| format!("Define subagent {n}"),
            );
            Some(("Agent".to_string(), summary))
        }
        "send_message" => {
            let summary = agy_arg_str(args, "Recipient").map_or_else(
                || "SendMessage".to_string(),
                |r| {
                    let short: String = r.chars().take(8).collect();
                    format!("SendMessage → {short}")
                },
            );
            Some(("SendMessage".to_string(), summary))
        }
        "manage_subagents" => {
            let summary = agy_arg_str(args, "Action")
                .map_or_else(|| "Subagents".to_string(), |a| format!("Subagents: {a}"));
            Some(("Agent".to_string(), summary))
        }
        _ => None,
    }
}

fn summarize_agy_tool(
    tool_name: &str,
    args: &Value,
    cwd: Option<&Path>,
) -> (String, String, Vec<String>) {
    if let Some((label, summary)) = summarize_agy_subagent_tool(tool_name, args) {
        return (label, clip(&summary, SUMMARY_CHARS), Vec::new());
    }
    match tool_name {
        "read_file" | "edit_file" | "write_file" => {
            let label = match tool_name {
                "read_file" => "Read",
                "edit_file" => "Edit",
                _ => "Write",
            };
            let file = agy_arg_str(args, "Path").map(|p| rel_path(&p, cwd));
            let files: Vec<String> = file.iter().cloned().collect();
            let summary = file.map_or_else(|| label.to_string(), |f| format!("{label} {f}"));
            (label.to_string(), clip(&summary, SUMMARY_CHARS), files)
        }
        "run_command" => {
            let summary = agy_arg_str(args, "toolSummary")
                .or_else(|| {
                    agy_arg_str(args, "CommandLine")
                        .map(|cmd| cmd.lines().next().unwrap_or(&cmd).to_string())
                })
                .unwrap_or_else(|| "run_command".to_string());
            ("Bash".to_string(), clip(&summary, 240), Vec::new())
        }
        "call_mcp_tool" => {
            let mcp_tool = agy_arg_str(args, "ToolName").unwrap_or_else(|| "mcp_tool".to_string());
            let mcp_args = args
                .get("Arguments")
                .map_or(Value::Null, unwrap_agy_arg_value);
            let target = [
                "channel",
                "item_id",
                "thread_id",
                "approval_id",
                "pr_number",
                "branch",
            ]
            .iter()
            .find_map(|k| match mcp_args.get(*k) {
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            });
            let summary = target.map_or_else(|| mcp_tool.clone(), |t| format!("{mcp_tool} → {t}"));
            (mcp_tool, clip(&summary, SUMMARY_CHARS), Vec::new())
        }
        "search_web" => {
            let summary = agy_arg_str(args, "query")
                .map_or_else(|| "search_web".to_string(), |q| format!("search_web {q}"));
            (
                "WebSearch".to_string(),
                clip(&summary, SUMMARY_CHARS),
                Vec::new(),
            )
        }
        other => (other.to_string(), clip(other, SUMMARY_CHARS), Vec::new()),
    }
}

/// Incremental file reader for a single `transcript.jsonl` file.
struct TranscriptReader {
    path: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    partial_truncated: bool,
    known_dirs: BTreeSet<String>,
    prompt_fingerprint: String,
    started_at: SystemTime,
    brain_dir: PathBuf,
    parser: AgyTranscriptParser,
    tx: Option<mpsc::UnboundedSender<RunEventData>>,
}

impl TranscriptReader {
    fn new(
        brain_dir: PathBuf,
        known_session_id: Option<&str>,
        prompt_fingerprint: String,
        cwd: PathBuf,
        tx: Option<mpsc::UnboundedSender<RunEventData>>,
    ) -> Self {
        let (path, offset, known_dirs) =
            match known_session_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(sid) => {
                    let p = transcript_path_for_session(&brain_dir, sid);
                    let initial_len = fs::metadata(&p).map_or(0, |m| m.len());
                    (Some(p), initial_len, BTreeSet::new())
                }
                None => (None, 0, list_dir_names(&brain_dir)),
            };

        Self {
            path,
            offset,
            partial: Vec::new(),
            partial_truncated: false,
            known_dirs,
            prompt_fingerprint,
            started_at: SystemTime::now(),
            brain_dir,
            parser: AgyTranscriptParser::new(Some(cwd)),
            tx,
        }
    }

    fn bind_session_if_unset(&mut self, session_id: Option<&str>) {
        if self.path.is_some() {
            return;
        }
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.path = Some(transcript_path_for_session(&self.brain_dir, sid));
            self.offset = 0;
            self.partial.clear();
            self.partial_truncated = false;
        }
    }

    /// Reads up to `max_bytes` (or until EOF when `None`) from the bound transcript.
    /// Returns `true` when additional unread bytes may remain in the file.
    fn poll_once(&mut self, max_bytes: Option<u64>) -> bool {
        if self.path.is_none() {
            self.discover_cold_start_transcript();
        }
        let Some(ref path) = self.path else {
            return false;
        };
        let Ok(mut file) = File::open(path) else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if meta.len() < self.offset {
            // File was truncated/rotated; reset cleanly.
            self.offset = 0;
            self.partial.clear();
            self.partial_truncated = false;
        }
        if meta.len() == self.offset {
            return false;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut buf = Vec::new();
        let read_res = match max_bytes {
            Some(limit) => file.take(limit).read_to_end(&mut buf),
            None => file.read_to_end(&mut buf),
        };
        let Ok(read_bytes) = read_res else {
            return false;
        };
        if read_bytes == 0 {
            return false;
        }
        self.offset = self.offset.saturating_add(read_bytes as u64);

        for &b in &buf {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.partial).into_owned();
                let was_truncated = self.partial_truncated;
                self.partial.clear();
                self.partial_truncated = false;
                if was_truncated {
                    self.parser.note_truncated_line(&line);
                } else {
                    self.emit_line(&line);
                }
            } else if self.partial.len() < MAX_LINE_BYTES {
                self.partial.push(b);
            } else {
                self.partial_truncated = true;
            }
        }
        self.offset < meta.len()
    }

    fn drain_all(&mut self) {
        let _ = self.poll_once(None);
        self.flush_partial();
    }

    fn flush_partial(&mut self) {
        if !self.partial.is_empty() {
            let line = String::from_utf8_lossy(&self.partial).into_owned();
            let was_truncated = self.partial_truncated;
            self.partial.clear();
            self.partial_truncated = false;
            if was_truncated {
                self.parser.note_truncated_line(&line);
            } else {
                self.emit_line(&line);
            }
        }
    }

    fn emit_line(&mut self, line: &str) {
        let events = self.parser.parse_line(line);
        if let Some(ref tx) = self.tx {
            for ev in events {
                let _ = tx.send(ev);
            }
        }
    }

    fn discover_cold_start_transcript(&mut self) {
        // Without a non-empty prompt fingerprint, wait for `confirmed_sid` at turn completion
        // rather than guessing and attaching to an unrelated interactive Agy session.
        if self.prompt_fingerprint.is_empty() {
            return;
        }
        let min_mtime = self
            .started_at
            .checked_sub(COLD_START_MTIME_SLACK)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let Ok(entries) = fs::read_dir(&self.brain_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.known_dirs.contains(&name) {
                continue;
            }
            let candidate = transcript_path_for_session(&self.brain_dir, &name);
            let Ok(mut file) = File::open(&candidate) else {
                continue;
            };
            if let Ok(meta) = file.metadata()
                && let Ok(modified) = meta.modified()
                && modified < min_mtime
            {
                continue;
            }
            let mut head = vec![0_u8; 4096];
            let Ok(n) = file.read(&mut head) else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let snippet = String::from_utf8_lossy(&head[..n]);
            if snippet.contains(&self.prompt_fingerprint) {
                debug!(
                    transcript = %candidate.display(),
                    "locked onto cold-start Agy transcript"
                );
                self.path = Some(candidate);
                self.offset = 0;
                return;
            }
        }
    }
}

fn list_dir_names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// Extracts a stable substring from `prompt` (e.g. `Scope: <scope_key>`) for cold-start
/// transcript disambiguation when multiple Agy turns launch concurrently.
#[must_use]
pub fn prompt_fingerprint(prompt: &str, scope_key: &str) -> String {
    let scope = scope_key.trim();
    if !scope.is_empty() && prompt.contains(scope) {
        return scope.to_string();
    }
    prompt
        .lines()
        .map(str::trim)
        .find(|l| l.len() >= 12)
        .map_or_default(|l| l.chars().take(48).collect())
}

/// Final telemetry drained when an [`AgyTranscriptTailer`] finishes.
#[derive(Debug, Default)]
pub(crate) struct AgyTailerOutcome {
    pub(crate) usage: Option<RunUsage>,
    pub(crate) denied_commands: Vec<String>,
}

/// Background task tailing an in-flight Agy turn's `transcript.jsonl`.
pub(crate) struct AgyTranscriptTailer {
    stop_tx: Option<oneshot::Sender<Option<String>>>,
    task: JoinHandle<Option<AgyTailerOutcome>>,
}

impl AgyTranscriptTailer {
    /// Starts tailing `brain_dir` before `agy` is spawned.
    pub(crate) fn start(
        brain_dir: PathBuf,
        known_session_id: Option<&str>,
        prompt_fingerprint: String,
        cwd: PathBuf,
        tx: Option<mpsc::UnboundedSender<RunEventData>>,
    ) -> Self {
        let reader =
            TranscriptReader::new(brain_dir, known_session_id, prompt_fingerprint, cwd, tx);
        let (stop_tx, mut stop_rx) = oneshot::channel::<Option<String>>();
        let task = tokio::spawn(async move {
            let mut reader_opt = Some(reader);
            let mut tick = tokio::time::interval(TAIL_POLL_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let confirmed_sid = loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let Some(mut r) = reader_opt.take() else {
                            break None;
                        };
                        match tokio::task::spawn_blocking(move || {
                            let _ = r.poll_once(Some(MAX_POLL_READ_BYTES));
                            r
                        }).await {
                            Ok(r) => reader_opt = Some(r),
                            Err(_) => break None,
                        }
                    }
                    sid = &mut stop_rx => {
                        break sid.ok().flatten();
                    }
                }
            };
            let mut r = reader_opt?;
            tokio::task::spawn_blocking(move || {
                r.bind_session_if_unset(confirmed_sid.as_deref());
                r.drain_all();
                AgyTailerOutcome {
                    usage: r.parser.usage(),
                    denied_commands: r.parser.denied_commands(),
                }
            })
            .await
            .ok()
        });
        Self {
            stop_tx: Some(stop_tx),
            task,
        }
    }

    /// Stops the tailer, drains any remaining transcript lines (using `confirmed_session_id`
    /// if a fast cold-start turn exited before discovery), and returns accumulated token usage
    /// plus any permission-denied commands observed in the transcript.
    pub(crate) async fn finish(mut self, confirmed_session_id: Option<&str>) -> AgyTailerOutcome {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(confirmed_session_id.map(ToString::to_string));
        }
        tokio::time::timeout(DRAIN_TIMEOUT, self.task)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::io::Write as _;

    use super::*;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "bridge-agy-stream-{label}-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_agy_planner_tool_calls_results_and_usage_without_raw_payloads() {
        let cwd = PathBuf::from("/wt/bridge");
        let mut parser = AgyTranscriptParser::new(Some(cwd));

        let planner = r#"{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","input_tokens":3916,"cache_read_tokens":31704,"output_tokens":431,"tool_calls":[{"name":"edit_file","args":{"Path":"\"/wt/bridge/src/lib.rs\"","Replacement":"\"SECRET_CODE\""}},{"name":"run_command","args":{"CommandLine":"\"cargo test -p bridge-dispatch\"","toolSummary":"\"Run dispatch tests\""}},{"name":"call_mcp_tool","args":{"ServerName":"\"bridge-dispatched-edit\"","ToolName":"\"bridge_post\"","Arguments":"{\"channel\":\"thread:1448\",\"body\":\"SECRET_BODY\"}"}}]}"#;
        let events = parser.parse_line(planner);
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0],
            RunEventData::ToolCall {
                call_id: "agy-s7-t0".into(),
                tool: "Edit".into(),
                summary: "Edit src/lib.rs".into(),
                files: vec!["src/lib.rs".into()],
            }
        );
        assert_eq!(
            events[1],
            RunEventData::ToolCall {
                call_id: "agy-s7-t1".into(),
                tool: "Bash".into(),
                summary: "Run dispatch tests".into(),
                files: vec![],
            }
        );
        assert_eq!(
            events[2],
            RunEventData::ToolCall {
                call_id: "agy-s7-t2".into(),
                tool: "bridge_post".into(),
                summary: "bridge_post → thread:1448".into(),
                files: vec![],
            }
        );
        let debug_all = format!("{events:?}");
        assert!(!debug_all.contains("SECRET_CODE"));
        assert!(!debug_all.contains("SECRET_BODY"));

        let res0 = r#"{"step_index":8,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Created At: 2026\nCompleted At: 2026\nMade 1 replacement in src/lib.rs"}"#;
        let res1 = r#"{"step_index":9,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":0,"content":"Created At: 2026\nCommand exited with code 0."}"#;
        let res2 = r#"{"step_index":10,"source":"MODEL","type":"GENERIC","status":"ERROR","error":"permission denied"}"#;
        assert_eq!(
            parser.parse_line(res0),
            vec![RunEventData::ToolResult {
                call_id: "agy-s7-t0".into(),
                ok: true,
                exit_code: None,
                summary: Some("Made 1 replacement in src/lib.rs".into()),
            }]
        );
        assert_eq!(
            parser.parse_line(res1),
            vec![RunEventData::ToolResult {
                call_id: "agy-s7-t1".into(),
                ok: true,
                exit_code: Some(0),
                summary: Some("Command exited with code 0.".into()),
            }]
        );
        assert_eq!(
            parser.parse_line(res2),
            vec![RunEventData::ToolResult {
                call_id: "agy-s7-t2".into(),
                ok: false,
                exit_code: None,
                summary: Some("permission denied".into()),
            }]
        );

        let usage = parser.usage().expect("accumulated usage");
        assert_eq!(usage.input_tokens, Some(3916));
        assert_eq!(usage.output_tokens, Some(431));
        assert_eq!(usage.cache_read_tokens, Some(31704));
    }

    #[tokio::test]
    async fn resumed_tailer_skips_prior_turn_history_and_streams_new_steps() {
        let tmp = TempDirGuard::new("resume");
        let brain = tmp.path().to_path_buf();
        let sid = "conv-resume-1";
        let path = transcript_path_for_session(&brain, sid);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Prior turn already in the transcript before this turn starts.
        fs::write(
            &path,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":999,\"output_tokens\":99,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"\\\"/wt/old.rs\\\"\"}}]}\n",
        )
        .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let tailer = AgyTranscriptTailer::start(
            brain,
            Some(sid),
            String::new(),
            PathBuf::from("/wt"),
            Some(tx),
        );

        // Append a new step during the live turn.
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            f,
            "{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":100,\"output_tokens\":25,\"tool_calls\":[{{\"name\":\"write_file\",\"args\":{{\"Path\":\"\\\"/wt/new.rs\\\"\"}}}}]}}"
        )
        .unwrap();
        f.flush().unwrap();

        let usage = tailer
            .finish(Some(sid))
            .await
            .usage
            .expect("new turn usage");
        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(25));

        let mut received = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            received.push(ev);
        }
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0],
            RunEventData::ToolCall {
                call_id: "agy-s2-t0".into(),
                tool: "Write".into(),
                summary: "Write new.rs".into(),
                files: vec!["new.rs".into()],
            }
        );
    }

    #[tokio::test]
    async fn cold_start_tailer_discovers_matching_conversation_without_crosstalk() {
        let tmp = TempDirGuard::new("cold");
        let brain = tmp.path().to_path_buf();
        // Pre-existing unrelated conversation
        let existing = transcript_path_for_session(&brain, "old-conv");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(
            &existing,
            "{\"step_index\":0,\"content\":\"Scope: thread:other\"}\n",
        )
        .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let tailer = AgyTranscriptTailer::start(
            brain.clone(),
            None,
            "thread:target-99".to_string(),
            PathBuf::from("/wt"),
            Some(tx),
        );

        // Another concurrent cold-start turn for a different scope (must be ignored).
        let other = transcript_path_for_session(&brain, "conv-other");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(
            &other,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Scope: thread:someone-else\"}\n{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":500,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"\\\"/wt/wrong.rs\\\"\"}}]}\n",
        )
        .unwrap();

        // Our cold-start conversation appears.
        let mine = transcript_path_for_session(&brain, "conv-mine");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::write(
            &mine,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Scope: thread:target-99\"}\n{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":250,\"output_tokens\":40,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"\\\"/wt/right.rs\\\"\"}}]}\n",
        )
        .unwrap();

        let usage = tailer.finish(Some("conv-mine")).await.usage.expect("usage");
        assert_eq!(usage.input_tokens, Some(250));
        assert_eq!(usage.output_tokens, Some(40));

        let mut received = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            received.push(ev);
        }
        assert_eq!(received.len(), 1);
        let RunEventData::ToolCall { files, .. } = &received[0] else {
            panic!("expected tool call");
        };
        assert_eq!(files, &vec!["right.rs".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_driver_run_turn_streams_live_transcript_events_and_usage() {
        use std::os::unix::fs::PermissionsExt as _;

        use bridge_core::PermissionProfile;

        use crate::driver::{AgentDriver as _, AgyDriver, DriverTurnRequest, TurnHooks};

        let tmp = TempDirGuard::new("driver-e2e");
        let brain = tmp.path().join("brain");
        let workdir = tmp.path().join("repo");
        fs::create_dir_all(&brain).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let fake_agy = tmp.path().join("fake-agy.sh");
        let transcript = transcript_path_for_session(&brain, "sid-live-1");
        let script = format!(
            "#!/bin/sh\n\
             mkdir -p \"{}\"\n\
             printf '%s\\n' '{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Scope: thread:live-test\"}}' > \"{}\"\n\
             printf '%s\\n' '{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":420,\"output_tokens\":85,\"cache_read_tokens\":1000,\"tool_calls\":[{{\"name\":\"edit_file\",\"args\":{{\"Path\":\"\\\"{}/src/main.rs\\\"\"}}}}]}}' >> \"{}\"\n\
             printf '%s\\n' '{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"DONE\",\"content\":\"Created At: now\\nApplied edit\"}}' >> \"{}\"\n\
             printf '%s\\n' '{{\"session_id\":\"sid-live-1\",\"response\":\"All set\"}}'\n",
            transcript.parent().unwrap().display(),
            transcript.display(),
            workdir.display(),
            transcript.display(),
            transcript.display(),
        );
        fs::write(&fake_agy, script).unwrap();
        fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

        let driver = AgyDriver::new(Some(fake_agy)).with_brain_dir(brain);
        let caps = driver.capabilities();
        assert!(caps.streams_events);
        assert!(caps.reports_usage);

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let req = DriverTurnRequest {
            agent_id: "neon-mac".to_string(),
            run_id: "drun-test".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "thread:live-test".to_string(),
            reply_channel: "thread:live-test".to_string(),
            cwd: workdir,
            permission_profile: PermissionProfile::WorktreeEdit,
            allow_approval_gated_merge: false,
            hub_url: "http://127.0.0.1:7777".to_string(),
            bridge_token: "test-token".to_string(),
            session_id: String::new(),
            resume_existing: false,
            prompt: "Scope: thread:live-test\nPlease inspect main.rs".to_string(),
            timeout_secs: 15,
            model: None,
            effort: None,
            allowed_tools: Vec::new(),
            toolchains: Vec::new(),
            extra_allowed_commands: Vec::new(),
            extra_args: Vec::new(),
            cargo_target_dir: None,
            nice_level: None,
            lease_env: None,
            hooks: TurnHooks {
                cancel: None,
                stdout_lines: None,
                run_events: Some(ev_tx),
                worktree_lock: None,
            },
        };

        let out = driver.run_turn(req).await.expect("fake agy run succeeds");
        assert_eq!(out.session_id.as_deref(), Some("sid-live-1"));
        assert_eq!(out.summary.as_deref(), Some("All set"));
        let usage = out.usage.expect("usage aggregated from transcript");
        assert_eq!(usage.input_tokens, Some(420));
        assert_eq!(usage.output_tokens, Some(85));
        assert_eq!(usage.cache_read_tokens, Some(1000));

        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            RunEventData::ToolCall {
                call_id: "agy-s1-t0".into(),
                tool: "Edit".into(),
                summary: "Edit src/main.rs".into(),
                files: vec!["src/main.rs".into()],
            }
        );
        assert_eq!(
            events[1],
            RunEventData::ToolResult {
                call_id: "agy-s1-t0".into(),
                ok: true,
                exit_code: None,
                summary: Some("Applied edit".into()),
            }
        );
    }

    #[tokio::test]
    async fn oversized_planner_line_skips_orphaned_result_without_mispairing_later_steps() {
        let tmp = TempDirGuard::new("oversized");
        let brain = tmp.path().to_path_buf();
        let sid = "conv-big";
        let path = transcript_path_for_session(&brain, sid);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let tailer = AgyTranscriptTailer::start(
            brain,
            Some(sid),
            String::new(),
            PathBuf::from("/wt"),
            Some(tx),
        );

        let huge_payload = "x".repeat(MAX_LINE_BYTES + 2048);
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        // Step 1: oversized PLANNER_RESPONSE (>512 KiB) followed by its GENERIC result
        writeln!(
            f,
            "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{{\"name\":\"write_file\",\"args\":{{\"Path\":\"\\\"/wt/huge.txt\\\"\",\"Content\":\"\\\"{huge_payload}\\\"\"}}}}]}}"
        )
        .unwrap();
        writeln!(
            f,
            "{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"DONE\",\"content\":\"Wrote huge.txt\"}}"
        )
        .unwrap();
        // Step 3 + 4: subsequent normal PLANNER_RESPONSE + GENERIC result must pair accurately
        writeln!(
            f,
            "{{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":77,\"output_tokens\":12,\"tool_calls\":[{{\"name\":\"read_file\",\"args\":{{\"Path\":\"\\\"/wt/ok.rs\\\"\"}}}}]}}"
        )
        .unwrap();
        writeln!(
            f,
            "{{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"DONE\",\"content\":\"Read ok.rs\"}}"
        )
        .unwrap();
        f.flush().unwrap();

        let usage = tailer
            .finish(Some(sid))
            .await
            .usage
            .expect("usage from step 3");
        assert_eq!(usage.input_tokens, Some(77));
        assert_eq!(usage.output_tokens, Some(12));

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            RunEventData::ToolCall {
                call_id: "agy-s3-t0".into(),
                tool: "Read".into(),
                summary: "Read ok.rs".into(),
                files: vec!["ok.rs".into()],
            }
        );
        assert_eq!(
            events[1],
            RunEventData::ToolResult {
                call_id: "agy-s3-t0".into(),
                ok: true,
                exit_code: None,
                summary: Some("Read ok.rs".into()),
            }
        );
    }

    #[tokio::test]
    async fn empty_fingerprint_does_not_guess_unrelated_cold_start_session() {
        let tmp = TempDirGuard::new("empty-fp");
        let brain = tmp.path().to_path_buf();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let tailer = AgyTranscriptTailer::start(
            brain.clone(),
            None,
            String::new(),
            PathBuf::from("/wt"),
            Some(tx),
        );

        // An unrelated interactive session starts while our turn is running.
        let interactive = transcript_path_for_session(&brain, "conv-interactive");
        fs::create_dir_all(interactive.parent().unwrap()).unwrap();
        fs::write(
            &interactive,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":999,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"\\\"/wt/private.rs\\\"\"}}]}\n",
        )
        .unwrap();

        // Give the 200ms poll tick a chance to run and verify it did NOT attach.
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert!(rx.try_recv().is_err());

        // Now write the confirmed session and finish.
        let confirmed = transcript_path_for_session(&brain, "conv-confirmed");
        fs::create_dir_all(confirmed.parent().unwrap()).unwrap();
        fs::write(
            &confirmed,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":55,\"output_tokens\":9,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"\\\"/wt/mine.rs\\\"\"}}]}\n",
        )
        .unwrap();

        let usage = tailer
            .finish(Some("conv-confirmed"))
            .await
            .usage
            .expect("confirmed usage");
        assert_eq!(usage.input_tokens, Some(55));
        assert_eq!(usage.output_tokens, Some(9));

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            RunEventData::ToolCall {
                call_id: "agy-s1-t0".into(),
                tool: "Read".into(),
                summary: "Read mine.rs".into(),
                files: vec!["mine.rs".into()],
            }
        );
    }

    #[test]
    fn summarizes_agy_subagent_calls_without_leaking_prompts() {
        let mut parser = AgyTranscriptParser::new(None);
        let line = r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
            {"name":"invoke_subagent","args":{"TypeName":"\"research\"","Role":"\"Architecture Researcher\"","Prompt":"\"SECRET SUBAGENT PROMPT\""}},
            {"name":"send_message","args":{"Recipient":"\"a3bf3e9f-d1c6-4530\"","Message":"\"SECRET MESSAGE\""}}
        ]}"#
            .replace('\n', "");
        let events = parser.parse_line(&line);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            RunEventData::ToolCall {
                call_id: "agy-s2-t0".into(),
                tool: "Agent".into(),
                summary: "Agent (research): Architecture Researcher".into(),
                files: vec![],
            }
        );
        assert_eq!(
            events[1],
            RunEventData::ToolCall {
                call_id: "agy-s2-t1".into(),
                tool: "SendMessage".into(),
                summary: "SendMessage → a3bf3e9f".into(),
                files: vec![],
            }
        );
        assert!(!format!("{events:?}").contains("SECRET"));
    }

    #[test]
    fn extracts_escaped_denied_command_from_error_content_and_ignores_done_and_unsandboxed() {
        let mut parser = AgyTranscriptParser::new(None);
        // 1. Real Agy `status: ERROR` puts the permission error in `content` with escaped quotes.
        let p1 = r#"{"step_index":50,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"python3 -c \\\"import base64; print(1)\\\"\""}}]}"#;
        let r1 = r#"{"step_index":51,"source":"MODEL","type":"GENERIC","status":"ERROR","content":"Created At: now\nCompleted At: now\nEncountered error in step execution: permission check failed for command \"python3 -c \\\"import base64; print(1)\\\"\": user denied permission to run command:\npython3 -c \"import base64; print(1)\""}"#;
        let _ = parser.parse_line(p1);
        let evs1 = parser.parse_line(r1);
        assert_eq!(evs1.len(), 1);
        assert!(matches!(
            evs1[0],
            RunEventData::ToolResult { ok: false, .. }
        ));
        assert_eq!(
            parser.denied_commands(),
            vec![r#"python3 -c "import base64; print(1)""#.to_string()]
        );

        // 2. Non-command `unsandboxed` denials (e.g. run_workflow) are NOT added as shell commands.
        let p2 = r#"{"step_index":52,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_workflow","args":{}}]}"#;
        let r2 = r#"{"step_index":53,"source":"MODEL","type":"GENERIC","status":"ERROR","content":"permission check failed for unsandboxed \"print(1)\": user denied permission"}"#;
        let _ = parser.parse_line(p2);
        let _ = parser.parse_line(r2);
        assert_eq!(parser.denied_commands().len(), 1);

        // 3. A `DONE` step whose `content` mentions the marker (e.g. reading test source) must NOT spoof denied_commands.
        let p3 = r#"{"step_index":54,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"read_file","args":{"Path":"\"/wt/test.rs\""}}]}"#;
        let r3 = r#"{"step_index":55,"source":"MODEL","type":"GENERIC","status":"DONE","content":"permission check failed for command \"sips -z 512 512 a.png\": user denied"}"#;
        let _ = parser.parse_line(p3);
        let _ = parser.parse_line(r3);
        assert_eq!(parser.denied_commands().len(), 1);

        // 4. A failing non-command tool (e.g. `edit_file`) or a `run_command` that actually ran
        // (`exit_code: 1`) must NOT spoof `denied_commands` via echoed error text.
        let p4 = r#"{"step_index":56,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"edit_file","args":{"Path":"\"/wt/a.rs\""}},{"name":"run_command","args":{"CommandLine":"\"cargo test\""}}]}"#;
        let r4a = r#"{"step_index":57,"source":"MODEL","type":"GENERIC","status":"ERROR","content":"permission check failed for command \"sips -z 512 512 spoof.png\": user denied"}"#;
        let r4b = r#"{"step_index":58,"source":"MODEL","type":"GENERIC","status":"ERROR","exit_code":1,"content":"permission check failed for command \"sips -z 512 512 exit1.png\": user denied"}"#;
        let _ = parser.parse_line(p4);
        let _ = parser.parse_line(r4a);
        let _ = parser.parse_line(r4b);
        assert_eq!(parser.denied_commands().len(), 1);
    }

    #[cfg(unix)]
    fn recovery_test_req(
        workdir: PathBuf,
        run_id: &str,
        prompt: &str,
        ev_tx: mpsc::UnboundedSender<RunEventData>,
    ) -> crate::driver::DriverTurnRequest {
        use bridge_core::PermissionProfile;

        use crate::driver::{DriverTurnRequest, TurnHooks};

        DriverTurnRequest {
            agent_id: "neon-mac".to_string(),
            run_id: run_id.to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            cwd: workdir,
            permission_profile: PermissionProfile::WorktreeEdit,
            allow_approval_gated_merge: false,
            hub_url: "http://127.0.0.1:7777".to_string(),
            bridge_token: "test-token".to_string(),
            session_id: String::new(),
            resume_existing: false,
            prompt: prompt.to_string(),
            timeout_secs: 15,
            model: None,
            effort: None,
            allowed_tools: Vec::new(),
            toolchains: Vec::new(),
            extra_allowed_commands: Vec::new(),
            extra_args: Vec::new(),
            cargo_target_dir: None,
            nice_level: None,
            lease_env: None,
            hooks: TurnHooks {
                cancel: None,
                stdout_lines: None,
                run_events: Some(ev_tx),
                worktree_lock: None,
            },
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_recovery_turn_tails_live_events_and_pauses_on_approvable_command() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::driver::{AgentDriver as _, AgyDriver};

        let tmp = TempDirGuard::new("recovery-pause");
        let brain = tmp.path().join("brain");
        let workdir = tmp.path().join("repo");
        fs::create_dir_all(&brain).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let fake_agy = tmp.path().join("fake-agy.sh");
        let counter = tmp.path().join("calls.txt");
        let transcript = transcript_path_for_session(&brain, "sid-rec-1");
        let script = format!(
            "#!/bin/sh\n\
             mkdir -p \"{}\"\n\
             if [ ! -f \"{}\" ]; then\n\
               echo 1 > \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Scope: channel:general\"}}' > \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":100,\"output_tokens\":20,\"tool_calls\":[{{\"name\":\"run_workflow\",\"args\":{{}}}}]}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"ERROR\",\"content\":\"permission check failed for unsandboxed \\\"print(1)\\\": user denied\"}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"session_id\":\"sid-rec-1\",\"response\":\"\",\"denied_actions\":[{{\"action\":\"command\",\"display_name\":\"RunWorkflow\"}}]}}'\n\
             else\n\
               printf '%s\\n' '{{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"input_tokens\":250,\"output_tokens\":45,\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"\\\"sips -z 512 512 icon.png\\\"\",\"toolSummary\":\"\\\"Resize icon\\\"\"}}}}]}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"ERROR\",\"content\":\"Created At: now\\nEncountered error in step execution: permission check failed for command \\\"sips -z 512 512 icon.png\\\": user denied permission to run command:\"}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"session_id\":\"sid-rec-1\",\"response\":\"\",\"denied_actions\":[{{\"action\":\"command\",\"display_name\":\"Bash\"}}]}}'\n\
             fi\n",
            transcript.parent().unwrap().display(),
            counter.display(),
            counter.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
        );
        fs::write(&fake_agy, script).unwrap();
        fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

        let driver = AgyDriver::new(Some(fake_agy)).with_brain_dir(brain);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let req = recovery_test_req(
            workdir,
            "drun-rec",
            "Scope: channel:general\nSet icon",
            ev_tx,
        );

        let out = driver
            .run_turn(req)
            .await
            .expect("recovery hitting approvable sips should pause cleanly for approval");
        assert_eq!(out.session_id.as_deref(), Some("sid-rec-1"));
        assert_eq!(
            out.summary.as_deref(),
            Some("Waiting for approval to run: sips")
        );
        assert_eq!(out.denied_commands, vec!["sips -z 512 512 icon.png"]);
        let usage = out.usage.expect("combined usage from primary + recovery");
        assert_eq!(usage.input_tokens, Some(350));
        assert_eq!(usage.output_tokens, Some(65));

        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 4, "events={events:?}");
        assert!(matches!(
            &events[2],
            RunEventData::ToolCall { call_id, tool, summary, .. }
                if call_id == "agy-s3-t0" && tool == "Bash" && summary == "Resize icon"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_recovery_turn_reports_actual_denied_command_when_non_approvable() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::driver::{AgentDriver as _, AgyDriver, DriverError};

        let tmp = TempDirGuard::new("recovery-err");
        let brain = tmp.path().join("brain");
        let workdir = tmp.path().join("repo");
        fs::create_dir_all(&brain).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let fake_agy = tmp.path().join("fake-agy.sh");
        let counter = tmp.path().join("calls.txt");
        let transcript = transcript_path_for_session(&brain, "sid-rec-2");
        let script = format!(
            "#!/bin/sh\n\
             mkdir -p \"{}\"\n\
             if [ ! -f \"{}\" ]; then\n\
               echo 1 > \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Scope: channel:general\"}}' > \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{{\"name\":\"run_workflow\",\"args\":{{}}}}]}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"ERROR\",\"content\":\"permission check failed for unsandboxed \\\"print(1)\\\": user denied\"}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"session_id\":\"sid-rec-2\",\"response\":\"\",\"denied_actions\":[{{\"action\":\"command\",\"display_name\":\"RunWorkflow\"}}]}}'\n\
             else\n\
               printf '%s\\n' '{{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"\\\"python3 -c \\\\\\\"import base64; print(1)\\\\\\\"\\\"\",\"toolSummary\":\"\\\"Encode icon\\\"\"}}}}]}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"ERROR\",\"content\":\"Created At: now\\nEncountered error in step execution: permission check failed for command \\\"python3 -c \\\\\\\"import base64; print(1)\\\\\\\"\\\": user denied permission to run command:\"}}' >> \"{}\"\n\
               printf '%s\\n' '{{\"session_id\":\"sid-rec-2\",\"response\":\"\",\"denied_actions\":[{{\"action\":\"command\",\"display_name\":\"Bash\"}}]}}'\n\
             fi\n",
            transcript.parent().unwrap().display(),
            counter.display(),
            counter.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
            transcript.display(),
        );
        fs::write(&fake_agy, script).unwrap();
        fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

        let driver = AgyDriver::new(Some(fake_agy)).with_brain_dir(brain);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let req = recovery_test_req(
            workdir,
            "drun-rec2",
            "Scope: channel:general\nEncode icon",
            ev_tx,
        );

        let err = driver
            .run_turn(req)
            .await
            .expect_err("chained python3 -c cannot be auto-approved and should fail descriptively");
        let DriverError::NonZeroExit { stderr, .. } = err else {
            panic!("expected NonZeroExit, got {err:?}");
        };
        assert!(
            stderr.contains(r#"Bash: python3 -c "import base64; print(1)""#),
            "expected actual blocked command instead of bare 'Bash: command': {stderr}"
        );
        assert!(
            !stderr.ends_with("Bash: command"),
            "generic placeholder must be replaced: {stderr}"
        );

        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 4, "recovery events must stream: {events:?}");
    }
}
