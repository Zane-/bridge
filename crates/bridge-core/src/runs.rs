//! Run events: one per-turn event schema shared by live streaming (SSE `run_event`) and
//! replay (`GET /api/runs/{id}`), plus the bounded, secret-redacting sanitizer every event
//! passes through before it is stored.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::skill::{MAX_SKILL_NAME_CHARS, MAX_SKILLS_PER_PROJECT, SkillMode};
use crate::turn_reason::TurnReasonStats;
use crate::types::DispatchRunState;

/// Hard cap on stored events per run. Past this a single `events_truncated` marker is kept.
pub const MAX_RUN_EVENTS: i64 = 2000;
/// Maximum events accepted in one dispatcher ingest batch.
pub const MAX_RUN_EVENT_BATCH: usize = 200;
/// Maximum characters kept from one assistant `text` event.
pub const MAX_RUN_TEXT_CHARS: usize = 4000;
/// Maximum characters kept from a tool `summary`.
pub const MAX_RUN_SUMMARY_CHARS: usize = 300;
/// Maximum characters kept from an `error` message (first line only).
pub const MAX_RUN_ERROR_CHARS: usize = 500;
/// Maximum characters accepted in a steer note.
pub const MAX_STEER_CHARS: usize = 4000;
/// Maximum file paths kept per `tool_call`.
pub const MAX_RUN_EVENT_FILES: usize = 20;
/// Reason attached to the single marker event written when a run hits [`MAX_RUN_EVENTS`].
pub const EVENTS_TRUNCATED_REASON: &str = "events_truncated";

const MAX_ID_CHARS: usize = 128;
const MAX_TOOL_CHARS: usize = 64;
const MAX_FILE_CHARS: usize = 300;
const REDACTED: &str = "***";

/// US-dollar amount stored as integer micro-dollars so run records stay `Eq`; serialized as a
/// plain JSON number of dollars (e.g. `0.0421`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsdCost(pub i64);

impl UsdCost {
    /// Converts a dollar amount, rounding to the nearest micro-dollar. Negative or non-finite
    /// inputs become zero.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // clamped to a sane range before the cast
    pub fn from_usd(usd: f64) -> Self {
        if !usd.is_finite() || usd <= 0.0 {
            return Self(0);
        }
        Self((usd.min(1.0e9) * 1_000_000.0).round() as i64)
    }

    /// Dollar value.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // micro-dollar totals stay far below 2^52
    pub fn as_usd(self) -> f64 {
        self.0 as f64 / 1_000_000.0
    }
}

impl Serialize for UsdCost {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.as_usd())
    }
}

impl<'de> Deserialize<'de> for UsdCost {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        f64::deserialize(deserializer).map(Self::from_usd)
    }
}

/// Running cost total of a CLI session, for CLIs that report the session's spend rather than the
/// turn's. The hub turns it into a per-turn figure by subtracting the previous turn's total.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCost {
    /// CLI session the total belongs to.
    pub session_id: String,
    /// Everything the session has cost so far, this turn included.
    pub total_usd: UsdCost,
}

/// Token/cost usage of one run. `None` means the figure is not known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunUsage {
    /// Input (prompt) tokens.
    #[serde(default)]
    pub input_tokens: Option<i64>,
    /// Output (completion) tokens.
    #[serde(default)]
    pub output_tokens: Option<i64>,
    /// Prompt-cache read tokens.
    #[serde(default)]
    pub cache_read_tokens: Option<i64>,
    /// This run's own cost in US dollars (an API-equivalent estimate, not a bill).
    #[serde(default)]
    pub cost_usd: Option<UsdCost>,
    /// Set by drivers that made sure `cost_usd` covers this run only. The hub ignores a Claude
    /// cost without it, because older dispatchers send the session's total there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost_is_per_turn: bool,
    /// Session running total, when that is what the CLI reports. Never stored on events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cost: Option<SessionCost>,
}

/// How a steer note is delivered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    /// Delivered at the start of the next turn on the same route.
    #[default]
    Queue,
    /// Cancels the running turn, then resumes the same session with the note.
    Interrupt,
}

/// Typed payload of one [`RunEvent`]. Serialized adjacently as `{ "kind": ..., "data": ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum RunEventData {
    /// Lifecycle change.
    State {
        /// New run state.
        state: DispatchRunState,
        /// Optional short reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Assistant text.
    Text {
        /// Bounded, redacted text.
        text: String,
    },
    /// The agent invoked a tool.
    ToolCall {
        /// Driver-assigned call id, used to pair the result.
        call_id: String,
        /// Tool name (e.g. `Bash`, `Edit`, `mcp__bridge__bridge_post`).
        tool: String,
        /// Short human summary; raw arguments are never stored.
        summary: String,
        /// Files the call touches.
        #[serde(default)]
        files: Vec<String>,
    },
    /// A tool call finished.
    ToolResult {
        /// Matching [`RunEventData::ToolCall`] id.
        call_id: String,
        /// `true` when the tool reported success.
        ok: bool,
        /// Process exit code, when the tool is a command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i64>,
        /// Short summary of the output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Running usage total.
    Usage(RunUsage),
    /// An operator steered the run.
    Steer {
        /// Steering author handle.
        author_id: String,
        /// Bounded steer note.
        text: String,
        /// Delivery mode.
        mode: SteerMode,
    },
    /// A driver or run error (first line only).
    Error {
        /// Bounded, redacted message.
        message: String,
    },
    /// Project skills injected into this turn's prompt.
    Skills {
        /// Turn mode used to filter matching skills.
        mode: SkillMode,
        /// Active skill names injected into the turn prompt, in priority order.
        #[serde(default)]
        skills: Vec<String>,
        /// Active skill names whose bodies were truncated to fit the character budget.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        truncated: Vec<String>,
        /// Number of matching skills omitted due to the prompt character budget.
        #[serde(default)]
        dropped: usize,
    },
}

impl RunEventData {
    /// Canonical `kind` string.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::State { .. } => "state",
            Self::Text { .. } => "text",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::Usage(_) => "usage",
            Self::Steer { .. } => "steer",
            Self::Error { .. } => "error",
            Self::Skills { .. } => "skills",
        }
    }

    /// Returns a copy with every string bounded and secret-looking values masked, and with
    /// secret-file paths dropped from `files`. Returns `None` for events that are empty after
    /// sanitizing (e.g. whitespace-only text).
    #[must_use]
    pub fn sanitized(self) -> Option<Self> {
        let out = match self {
            Self::State { state, reason } => Self::State {
                state,
                reason: reason
                    .map(|r| bound(&redact_secrets(&r), MAX_RUN_SUMMARY_CHARS))
                    .filter(|r| !r.is_empty()),
            },
            Self::Text { text } => {
                let text = bound(&redact_secrets(&text), MAX_RUN_TEXT_CHARS);
                if text.is_empty() {
                    return None;
                }
                Self::Text { text }
            }
            Self::ToolCall {
                call_id,
                tool,
                summary,
                files,
            } => Self::ToolCall {
                call_id: bound(&call_id, MAX_ID_CHARS),
                tool: bound(&tool, MAX_TOOL_CHARS),
                summary: bound(&redact_secrets(&summary), MAX_RUN_SUMMARY_CHARS),
                files: sanitize_files(files),
            },
            Self::ToolResult {
                call_id,
                ok,
                exit_code,
                summary,
            } => Self::ToolResult {
                call_id: bound(&call_id, MAX_ID_CHARS),
                ok,
                exit_code,
                summary: summary
                    .map(|s| bound(&redact_secrets(&s), MAX_RUN_SUMMARY_CHARS))
                    .filter(|s| !s.is_empty()),
            },
            Self::Usage(usage) => Self::Usage(RunUsage {
                input_tokens: usage.input_tokens.map(|n| n.max(0)),
                output_tokens: usage.output_tokens.map(|n| n.max(0)),
                cache_read_tokens: usage.cache_read_tokens.map(|n| n.max(0)),
                cost_usd: usage.cost_usd.map(|c| UsdCost(c.0.max(0))),
                cost_is_per_turn: usage.cost_is_per_turn,
                session_cost: usage.session_cost.map(|s| SessionCost {
                    session_id: bound(&s.session_id, MAX_ID_CHARS),
                    total_usd: UsdCost(s.total_usd.0.max(0)),
                }),
            }),
            Self::Steer {
                author_id,
                text,
                mode,
            } => Self::Steer {
                author_id: bound(&author_id, MAX_ID_CHARS),
                text: bound(&redact_secrets(&text), MAX_STEER_CHARS),
                mode,
            },
            Self::Error { message } => {
                let first = message.lines().next().unwrap_or_default();
                Self::Error {
                    message: bound(&redact_secrets(first), MAX_RUN_ERROR_CHARS),
                }
            }
            Self::Skills {
                mode,
                skills,
                truncated,
                dropped,
            } => {
                let clean: Vec<String> = skills
                    .into_iter()
                    .map(|s| bound(&redact_secrets(&s), MAX_SKILL_NAME_CHARS))
                    .filter(|s| !s.is_empty())
                    .take(MAX_SKILLS_PER_PROJECT)
                    .collect();
                let clean_truncated: Vec<String> = truncated
                    .into_iter()
                    .map(|s| bound(&redact_secrets(&s), MAX_SKILL_NAME_CHARS))
                    .filter(|s| !s.is_empty())
                    .take(MAX_SKILLS_PER_PROJECT)
                    .collect();
                if clean.is_empty() && dropped == 0 {
                    return None;
                }
                Self::Skills {
                    mode,
                    skills: clean,
                    truncated: clean_truncated,
                    dropped,
                }
            }
        };
        Some(out)
    }
}

/// One stored run event: `{ run_id, seq, ts, kind, data }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    /// Owning run id.
    pub run_id: String,
    /// Per-run monotonic sequence starting at 1.
    pub seq: i64,
    /// RFC 3339 UTC timestamp.
    pub ts: String,
    /// Kind + payload.
    #[serde(flatten)]
    pub data: RunEventData,
}

/// One event in a dispatcher ingest batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEventInput {
    /// Optional driver timestamp (RFC 3339); the hub's clock is used when absent or invalid.
    #[serde(default)]
    pub ts: Option<String>,
    /// Kind + payload.
    #[serde(flatten)]
    pub data: RunEventData,
}

/// One agent's runs in a project over a time window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivity {
    /// Agent handle.
    pub agent_id: String,
    /// Turns started.
    pub turns: u64,
    /// Turns that failed or timed out.
    pub failed: u64,
    /// Total reported cost.
    pub cost_usd: UsdCost,
    /// How many turns `cost_usd` covers; the others did not report a cost.
    #[serde(default)]
    pub cost_reported_turns: u64,
    /// Error of the latest failed turn that recorded one.
    pub last_error: Option<String>,
}

/// Seven-day (or custom window) per-agent run aggregate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRunStats {
    /// Agent handle.
    pub agent_id: String,
    /// Window length in days.
    pub days: u32,
    /// Runs started in the window (excluding retired).
    pub runs: i64,
    /// Succeeded runs.
    pub succeeded: i64,
    /// Failed runs.
    pub failed: i64,
    /// Timed-out runs.
    pub timed_out: i64,
    /// Cancelled runs.
    pub cancelled: i64,
    /// Runs still queued, claimed or running.
    pub active: i64,
    /// `succeeded / (succeeded + failed + timed_out)`, or `None` with no finished runs.
    /// Cancelled runs are excluded because an operator, not the agent, stopped them.
    pub success_rate: Option<SuccessRate>,
    /// Summed cost of runs that reported one.
    pub cost_usd: UsdCost,
    /// How many runs `cost_usd` covers; the others did not report a cost.
    #[serde(default)]
    pub cost_reported_runs: i64,
    /// Summed input tokens.
    pub input_tokens: i64,
    /// Summed output tokens.
    pub output_tokens: i64,
    /// Median duration of finished runs in milliseconds.
    pub p50_duration_ms: Option<i64>,
    /// `runs` and their cost split by what started them, most turns first. A turn that answers
    /// several messages counts once, under the newest.
    #[serde(default)]
    pub by_reason: Vec<TurnReasonStats>,
}

/// Ratio in `0.0..=1.0`, stored as parts-per-million so the stats struct stays `Eq`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SuccessRate(pub i64);

impl SuccessRate {
    /// Builds the ratio `num / den` (`den > 0`).
    #[must_use]
    pub fn from_counts(num: i64, den: i64) -> Option<Self> {
        (den > 0).then(|| Self(num.clamp(0, den).saturating_mul(1_000_000) / den))
    }
}

impl Serialize for SuccessRate {
    #[allow(clippy::cast_precision_loss)]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.0 as f64 / 1_000_000.0)
    }
}

impl<'de> Deserialize<'de> for SuccessRate {
    #[allow(clippy::cast_possible_truncation)]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = f64::deserialize(deserializer)?;
        let v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Ok(Self((v * 1_000_000.0).round() as i64))
    }
}

/// Trims and bounds `s` to `max` characters, appending `…` when cut.
#[must_use]
pub fn bound(s: &str, max: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `true` for paths that must never appear in run events (`.env*`, `*.token`, `*.local.toml`).
#[must_use]
#[allow(clippy::case_sensitive_file_extension_comparisons)] // `name` is lowercased first
pub fn is_secret_path(path: &str) -> bool {
    let name = path
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".token")
        || name.ends_with(".local.toml")
}

fn sanitize_files(files: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in files {
        let f = bound(&f, MAX_FILE_CHARS);
        if f.is_empty() || is_secret_path(&f) || out.contains(&f) {
            continue;
        }
        out.push(f);
        if out.len() >= MAX_RUN_EVENT_FILES {
            break;
        }
    }
    out
}

const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "rk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "brg_",
    "akia",
    "aiza",
];

const SECRET_KEYS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "access_key",
    "authorization",
];

const fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '+' | '=' | '?' | '&')
}

/// Masks values that look like credentials: well-known token prefixes (`ghp_`, `sk-`,
/// `brg_`, …), `key=value` pairs whose key names a secret, the word after `Bearer`, and long
/// high-entropy segments. Lowercase hex (commit SHAs) is left alone.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut word = String::new();
    let mut after_bearer = false;
    let flush = |word: &mut String, out: &mut String, after_bearer: &mut bool| {
        if word.is_empty() {
            return;
        }
        let masked = if *after_bearer && word.len() >= 8 {
            REDACTED.to_string()
        } else {
            redact_word(word)
        };
        *after_bearer = word.eq_ignore_ascii_case("bearer");
        out.push_str(&masked);
        word.clear();
    };
    for c in input.chars() {
        if is_word_char(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out, &mut after_bearer);
            if !c.is_whitespace() {
                after_bearer = false;
            }
            out.push(c);
        }
    }
    flush(&mut word, &mut out, &mut after_bearer);
    out
}

fn redact_word(word: &str) -> String {
    // key=value / key:value pairs (also inside query strings).
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while !rest.is_empty() {
        let cut = rest.find(['&', '?']).map_or(rest.len(), |i| i + 1);
        let (part, tail) = rest.split_at(cut);
        out.push_str(&redact_pair(part));
        rest = tail;
    }
    out
}

fn redact_pair(part: &str) -> String {
    if let Some(eq) = part.find('=') {
        let (key, value) = part.split_at(eq);
        let key_l = key.to_ascii_lowercase();
        let value = &value[1..];
        let trailing = value.ends_with(['&', '?']);
        let core = value.trim_end_matches(['&', '?']);
        if !core.is_empty() && SECRET_KEYS.iter().any(|k| key_l.ends_with(k)) {
            return format!(
                "{key}={REDACTED}{}",
                if trailing { &value[core.len()..] } else { "" }
            );
        }
        return format!("{}={}", redact_segments(key), redact_segments(value));
    }
    redact_segments(part)
}

fn redact_segments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut seg = String::new();
    for c in s.chars() {
        if matches!(c, '/' | ':' | '.' | '&' | '?' | '=') {
            out.push_str(&redact_segment(&seg));
            seg.clear();
            out.push(c);
        } else {
            seg.push(c);
        }
    }
    out.push_str(&redact_segment(&seg));
    out
}

fn redact_segment(seg: &str) -> String {
    if seg.is_empty() {
        return String::new();
    }
    let lower = seg.to_ascii_lowercase();
    if let Some(prefix) = SECRET_PREFIXES
        .iter()
        .find(|p| lower.starts_with(**p) && seg.len() >= p.len() + 8)
    {
        return format!("{}{REDACTED}", &seg[..prefix.len()]);
    }
    let is_lower_hex = seg
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
    if seg.len() >= 32 && !is_lower_hex {
        let has_digit = seg.chars().any(|c| c.is_ascii_digit());
        let has_alpha = seg.chars().any(|c| c.is_ascii_alphabetic());
        let token_chars = seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'));
        // Long identifiers made of words (snake/kebab case) are not secrets.
        let separators = seg.chars().filter(|c| matches!(c, '_' | '-')).count();
        if has_digit && has_alpha && token_chars && separators <= 2 {
            return REDACTED.to_string();
        }
    }
    seg.to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn redacts_known_prefixes_bearer_and_secret_pairs_but_keeps_shas_and_paths() {
        let s = redact_secrets(
            "push with ghp_abcdefghijklmnop1234 and Bearer abcDEF123456789 then \
             curl https://x.test/api?token=hunter2hunter2&page=2 brg_0123456789abcdef \
             commit e30bf3dee584d768cddd6ee061242dce91e6537d in crates/bridge-core/src/runs.rs \
             API_KEY=supersecretvalue key aB3dE5gH7jK9mN1pQ3sT5vX7zA9cE1gH",
        );
        assert!(!s.contains("abcdefghijklmnop1234"), "{s}");
        assert!(s.contains("ghp_***"), "{s}");
        assert!(!s.contains("abcDEF123456789"), "{s}");
        assert!(!s.contains("hunter2"), "{s}");
        assert!(s.contains("page=2"), "{s}");
        assert!(s.contains("brg_***"), "{s}");
        assert!(
            s.contains("e30bf3dee584d768cddd6ee061242dce91e6537d"),
            "{s}"
        );
        assert!(s.contains("crates/bridge-core/src/runs.rs"), "{s}");
        assert!(!s.contains("supersecretvalue"), "{s}");
        assert!(!s.contains("aB3dE5gH7jK9mN1pQ3sT5vX7zA9cE1gH"), "{s}");
    }

    #[test]
    fn sanitize_bounds_text_drops_secret_files_and_keeps_first_error_line() {
        let long = "x".repeat(MAX_RUN_TEXT_CHARS + 50);
        let RunEventData::Text { text } = (RunEventData::Text { text: long }).sanitized().unwrap()
        else {
            panic!("kind changed");
        };
        assert_eq!(text.chars().count(), MAX_RUN_TEXT_CHARS);
        assert!(text.ends_with('…'));
        assert!(
            RunEventData::Text { text: "  ".into() }
                .sanitized()
                .is_none()
        );

        let call = RunEventData::ToolCall {
            call_id: "c1".into(),
            tool: "Read".into(),
            summary: "Read .env".into(),
            files: vec![
                "/repo/.env".into(),
                "/repo/.env.local".into(),
                "/x/hub.token".into(),
                "dispatch.local.toml".into(),
                "src/main.rs".into(),
                "src/main.rs".into(),
            ],
        }
        .sanitized()
        .unwrap();
        let RunEventData::ToolCall { files, .. } = call else {
            panic!("kind changed");
        };
        assert_eq!(files, vec!["src/main.rs".to_string()]);

        let RunEventData::Error { message } = (RunEventData::Error {
            message: "boom token=abcdefgh\nstack line".into(),
        })
        .sanitized()
        .unwrap() else {
            panic!("kind changed");
        };
        assert_eq!(message, "boom token=***");
    }

    #[test]
    fn run_event_wire_shape_is_kind_plus_data() {
        let ev = RunEvent {
            run_id: "drun-1".into(),
            seq: 3,
            ts: "2026-12-27T00:00:00Z".into(),
            data: RunEventData::Usage(RunUsage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cache_read_tokens: None,
                cost_usd: Some(UsdCost::from_usd(0.0421)),
                cost_is_per_turn: true,
                session_cost: None,
            }),
        };
        let v: serde_json::Value = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["kind"], "usage");
        assert_eq!(v["data"]["input_tokens"], 10);
        assert!((v["data"]["cost_usd"].as_f64().unwrap() - 0.0421).abs() < 1e-9);
        let back: RunEvent = serde_json::from_value(v).unwrap();
        assert_eq!(back, ev);

        let input: RunEventInput =
            serde_json::from_str(r#"{"kind":"state","data":{"state":"running"}}"#).unwrap();
        assert_eq!(
            input.data,
            RunEventData::State {
                state: DispatchRunState::Running,
                reason: None
            }
        );
        assert_eq!(SuccessRate::from_counts(2, 3).map(|r| r.0), Some(666_666));

        let skills_ev = RunEvent {
            run_id: "drun-1".into(),
            seq: 4,
            ts: "2026-12-27T00:00:01Z".into(),
            data: RunEventData::Skills {
                mode: SkillMode::Review,
                skills: vec!["rust-review".into(), "security".into()],
                truncated: vec!["rust-review".into()],
                dropped: 1,
            },
        };
        let sv: serde_json::Value = serde_json::to_value(&skills_ev).unwrap();
        assert_eq!(sv["kind"], "skills");
        assert_eq!(sv["data"]["mode"], "review");
        assert_eq!(sv["data"]["truncated"], serde_json::json!(["rust-review"]));
        assert_eq!(sv["data"]["dropped"], 1);
        let back_skills: RunEvent = serde_json::from_value(sv).unwrap();
        assert_eq!(back_skills, skills_ev);

        assert!(
            RunEventData::Skills {
                mode: SkillMode::Build,
                skills: vec![],
                truncated: vec![],
                dropped: 0,
            }
            .sanitized()
            .is_none()
        );
    }
}
