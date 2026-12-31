//! Per-project toolchain presets, repo auto-detection, and safe custom command validation.
//!
//! Dispatched `worktree_edit` sessions always allow a small core command set (`git`, `gh`, search
//! and file tools) and layer language toolchains + validated project-level commands on top.
//! Dangerous binaries and shell escapes remain permanently hard-denied regardless of preset or
//! approval choice.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{BridgeError, BridgeResult};

/// Maximum number of custom allowed command prefixes stored per project.
pub const MAX_PROJECT_ALLOWED_COMMANDS: usize = 32;
/// Maximum character length of a single allowed command prefix.
pub const MAX_ALLOWED_COMMAND_CHARS: usize = 128;
/// Maximum whitespace-separated tokens permitted in a single allowed command prefix.
pub const MAX_ALLOWED_COMMAND_TOKENS: usize = 4;

/// Canonical `ApprovalRequest::action_kind` for tool-call permission cards.
pub const TOOL_COMMAND_APPROVAL_ACTION_KIND: &str = "tool_command";
/// Prefix used by the "Allow always" option label on tool-call approval cards.
pub const TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX: &str = "Allow always";
/// Exact option label for a one-turn command approval.
pub const TOOL_APPROVAL_ALLOW_ONCE: &str = "Allow once";
/// Exact option label for declining a command approval.
pub const TOOL_APPROVAL_DENY: &str = "Deny";

/// Extracted command scopes for a blocked CLI command, ordered from narrowest to broadest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovableCommandScopes {
    /// Narrowest safe command prefix (e.g. `"python3 scripts/check-filenames.py"`, `"npm run lint"`, `"swiftc"`).
    pub granular: String,
    /// Base binary (or safe `xcrun <subcommand>`) prefix (e.g. `"python3"`, `"npm"`, `"xcrun simctl"`).
    pub base: String,
    /// Matching built-in toolchain preset for `base`, if any.
    pub preset: Option<ToolchainPreset>,
}

/// Resolved effect of an approved `tool_command` approval card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCommandApprovalEffect {
    /// Permanently enable a built-in toolchain preset for the project.
    EnableToolchain(ToolchainPreset),
    /// Permanently add a validated command prefix to the project's `allowed_commands`.
    AllowCommandAlways(String),
    /// Temporarily allow a validated command prefix for the next resumed turn only.
    AllowCommandOnce(String),
}

/// Built-in, vetted per-project toolchain presets selectable in Settings → Projects or
/// `dispatch.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainPreset {
    /// Rust toolchain (`cargo`, `rustfmt`, `rustc`).
    Rust,
    /// Node / TypeScript toolchain (`node`, `npm`, `npx`, `pnpm`, `yarn`, `tsc`).
    Node,
    /// Python toolchain (`python3`, `pytest`, `uv`).
    Python,
    /// Swift & Apple / iOS toolchain (`swift`, `swiftc`, `xcodebuild`, safe `xcrun` subcommands, etc.).
    SwiftIos,
    /// Go toolchain (`go`, `gofmt`).
    Go,
}

/// Safe, read-only shell utilities allowed by default across both `ReadReviewReply` and
/// `WorktreeEdit` profiles in every CLI driver (`ClaudeDriver` and `AgyDriver`).
///
/// None of these commands perform arbitrary file writes, shell execution, or network access;
/// file-dumping tools (`cat`/`less`/`more`/`base64`/`xxd`) remain hard-denied so secret-file
/// guards on `Read`/`Grep` cannot be bypassed.
pub const CORE_READ_ONLY_COMMANDS: &[&str] = &[
    // Directory, path, and metadata inspection
    "ls",
    "pwd",
    "stat",
    "file",
    "tree",
    "du",
    "df",
    "realpath",
    "readlink",
    "dirname",
    "basename",
    "which",
    // Search and read-only text/JSON inspection
    "rg",
    "grep",
    "egrep",
    "fgrep",
    "wc",
    "head",
    "tail",
    "sort",
    "uniq",
    "cut",
    "tr",
    "nl",
    "comm",
    "paste",
    "fold",
    "column",
    "diff",
    "cmp",
    "jq",
    "echo",
    "printf",
    "true",
    "false",
    "test",
    // Checksums and read-only host/OS info
    "shasum",
    "sha256sum",
    "md5",
    "cksum",
    "date",
    "uname",
    "sw_vers",
    "arch",
    "whoami",
    "id",
    "hostname",
];

/// Returns `true` when `command_prefix` is one of [`CORE_READ_ONLY_COMMANDS`].
#[must_use]
pub fn is_core_read_only_command(command_prefix: &str) -> bool {
    let trimmed = command_prefix.trim();
    CORE_READ_ONLY_COMMANDS
        .iter()
        .any(|cmd| cmd.eq_ignore_ascii_case(trimmed))
}

/// Fallback toolchains used when a project specifies no override and no local markers are detected.
pub const DEFAULT_FALLBACK_TOOLCHAINS: &[ToolchainPreset] = &[
    ToolchainPreset::Rust,
    ToolchainPreset::Node,
    ToolchainPreset::Python,
];

impl ToolchainPreset {
    /// All supported presets in canonical display/serialization order.
    pub const ALL: &'static [Self] = &[
        Self::Rust,
        Self::Node,
        Self::Python,
        Self::SwiftIos,
        Self::Go,
    ];

    /// Stable `snake_case` identifier matching serde serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Node => "node",
            Self::Python => "python",
            Self::SwiftIos => "swift_ios",
            Self::Go => "go",
        }
    }

    /// Human-readable label shown in Bridge UI and approval cards.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Node => "Node / TS",
            Self::Python => "Python",
            Self::SwiftIos => "Swift / iOS",
            Self::Go => "Go",
        }
    }

    /// Safe command prefixes granted in `worktree_edit` mode when this preset is active.
    #[must_use]
    pub const fn commands(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &["cargo", "rustfmt", "rustc"],
            Self::Node => &["node", "npm", "npx", "pnpm", "yarn", "tsc"],
            Self::Python => &["python3", "pytest", "uv"],
            Self::SwiftIos => &[
                "swift",
                "swiftc",
                "swift-format",
                "xcodebuild",
                "xcrun simctl",
                "xcrun swift",
                "xcrun swiftc",
                "xcrun xcodebuild",
                "xcrun xctrace",
                "xcodegen",
                "plutil",
                "pod",
            ],
            Self::Go => &["go", "gofmt"],
        }
    }

    /// Returns the preset that owns `command_prefix` (exact or word-boundary prefix match), if any.
    #[must_use]
    pub fn for_command(command_prefix: &str) -> Option<Self> {
        let trimmed = command_prefix.trim();
        Self::ALL.iter().copied().find(|preset| {
            preset
                .commands()
                .iter()
                .any(|cmd| command_matches_prefix(trimmed, cmd))
        })
    }
}

impl fmt::Display for ToolchainPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deduplicates and sorts toolchain presets into canonical order.
#[must_use]
pub fn normalize_toolchains(
    presets: impl IntoIterator<Item = ToolchainPreset>,
) -> Vec<ToolchainPreset> {
    let set: BTreeSet<ToolchainPreset> = presets.into_iter().collect();
    ToolchainPreset::ALL
        .iter()
        .copied()
        .filter(|p| set.contains(p))
        .collect()
}

/// Safe `xcrun` subcommands permitted via preset or explicit project allow-list.
/// Blanket `xcrun` is rejected because `xcrun bash` / `xcrun sh` would bypass shell denies.
const ALLOWED_XCRUN_SUBCOMMANDS: &[&str] = &[
    "simctl",
    "swift",
    "swiftc",
    "xcodebuild",
    "xctrace",
    "instruments",
];

/// Hard-denied base binaries that may never be added to `allowed_commands` or turned into a
/// tool-command approval card.
const HARD_DENIED_BINARIES: &[&str] = &[
    // Shells & command launchers
    "bash",
    "sh",
    "zsh",
    "fish",
    "csh",
    "tcsh",
    "dash",
    "ksh",
    "env",
    "sudo",
    "su",
    "doas",
    "eval",
    "exec",
    "xargs",
    "nohup",
    "screen",
    "tmux",
    "osascript",
    "open",
    "launchctl",
    "at",
    "cron",
    "crontab",
    // Destructive, secret-reading, or arbitrary network binaries
    "rm",
    "rmdir",
    "dd",
    "mkfs",
    "diskutil",
    "chmod",
    "chown",
    "kill",
    "pkill",
    "killall",
    "cat",
    "less",
    "more",
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "ftp",
    "telnet",
    "security",
    "defaults",
    "pbcopy",
    "pbpaste",
    "printenv",
    "set",
    "export",
    "base64",
    "xxd",
    "hexdump",
    "od",
    "strings",
    "sqlite3",
    "psql",
    "mysql",
    "redis-cli",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "terraform",
    "aws",
    "gcloud",
    "az",
    // Managed by dedicated fine-grained allow/deny rules in core
    "git",
    "gh",
    "rtk",
];

fn has_shell_metachar(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c,
            '|' | '&'
                | ';'
                | '$'
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
                | '{'
                | '}'
                | '\n'
                | '\r'
                | '\0'
                | '\''
                | '"'
                | '\\'
                | '*'
                | '?'
                | '~'
                | '!'
        )
    })
}

fn command_matches_prefix(command: &str, prefix: &str) -> bool {
    let cmd = command.trim();
    let pre = prefix.trim();
    if cmd.is_empty() || pre.is_empty() {
        return false;
    }
    if cmd.eq_ignore_ascii_case(pre) {
        return true;
    }
    cmd.len() > pre.len()
        && cmd.is_char_boundary(pre.len())
        && cmd[..pre.len()].eq_ignore_ascii_case(pre)
        && cmd[pre.len()..].starts_with(char::is_whitespace)
}

fn strip_prefix_ascii_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len()
        && value.is_char_boundary(prefix.len())
        && value[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

fn is_valid_path_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_command_program(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') || token.starts_with('/') {
        return false;
    }
    if token.contains('/') {
        let normalized = token.strip_prefix("./").unwrap_or(token);
        let Some(rest) = normalized.strip_prefix("scripts/") else {
            return false;
        };
        return !rest.is_empty() && rest.split('/').all(is_valid_path_segment);
    }
    token
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

fn is_valid_subcommand_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('-')
        && !token.starts_with('.')
        && !token.contains('/')
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

fn is_valid_relative_path_token(token: &str) -> bool {
    if !token.contains('/') || token.starts_with('/') || token.starts_with('-') {
        return false;
    }
    let normalized = token.strip_prefix("./").unwrap_or(token);
    if normalized.is_empty() || normalized.starts_with('/') || normalized.ends_with('/') {
        return false;
    }
    normalized.split('/').all(is_valid_path_segment)
}

fn validate_arg_tokens(tokens: &[&str]) -> BridgeResult<()> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok == "-m" {
            let Some(module) = tokens.get(i + 1) else {
                return Err(BridgeError::InvalidInput(
                    "allowed command '-m' flag requires a module name".to_string(),
                ));
            };
            if !is_valid_subcommand_token(module) {
                return Err(BridgeError::InvalidInput(format!(
                    "allowed command module {module:?} is invalid"
                )));
            }
            i += 2;
            continue;
        }
        if !is_valid_subcommand_token(tok) && !is_valid_relative_path_token(tok) {
            return Err(BridgeError::InvalidInput(format!(
                "allowed command argument {tok:?} is invalid"
            )));
        }
        i += 1;
    }
    Ok(())
}

/// Validates and normalizes one custom command prefix allowed for a project's `worktree_edit`
/// sessions (e.g. `"just"`, `"cmake"`, `"xcrun simctl"`, `"scripts/check.py"`,
/// `"python3 scripts/check-filenames.py"`, `"npm run lint"`, `"python3 -m pytest"`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the command is empty, uses shell metacharacters,
/// exceeds length/token limits, uses unsafe flags/paths, or names a hard-denied binary.
pub fn validate_allowed_command(raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "allowed command must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_ALLOWED_COMMAND_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "allowed command must be at most {MAX_ALLOWED_COMMAND_CHARS} characters"
        )));
    }
    if has_shell_metachar(trimmed) {
        return Err(BridgeError::InvalidInput(format!(
            "allowed command {trimmed:?} must not contain shell metacharacters"
        )));
    }

    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("rtk"))
    {
        tokens.remove(0);
    }
    if tokens.is_empty() || tokens.len() > MAX_ALLOWED_COMMAND_TOKENS {
        return Err(BridgeError::InvalidInput(format!(
            "allowed command {trimmed:?} must contain 1 to {MAX_ALLOWED_COMMAND_TOKENS} safe tokens"
        )));
    }

    let program = tokens[0];
    if !is_valid_command_program(program) {
        return Err(BridgeError::InvalidInput(format!(
            "allowed command program {program:?} is not a valid command name or scripts/<file>"
        )));
    }
    let base_lower = program
        .rsplit('/')
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    if HARD_DENIED_BINARIES.contains(&base_lower.as_str()) {
        return Err(BridgeError::InvalidInput(format!(
            "command {program:?} is permanently blocked by sandbox policy"
        )));
    }

    if base_lower == "xcrun" {
        let Some(sub) = tokens.get(1) else {
            return Err(BridgeError::InvalidInput(
                "blanket 'xcrun' is not permitted; specify a safe subcommand like 'xcrun simctl'"
                    .to_string(),
            ));
        };
        let sub_lower = sub.to_ascii_lowercase();
        if !ALLOWED_XCRUN_SUBCOMMANDS.contains(&sub_lower.as_str()) {
            return Err(BridgeError::InvalidInput(format!(
                "'xcrun {sub}' is not in the safe xcrun subcommand allow-list"
            )));
        }
        if tokens.len() > 2 {
            validate_arg_tokens(&tokens[2..])?;
            return Ok(format!("xcrun {sub_lower} {}", tokens[2..].join(" ")));
        }
        return Ok(format!("xcrun {sub_lower}"));
    }

    if tokens.len() > 1 {
        validate_arg_tokens(&tokens[1..])?;
        return Ok(tokens.join(" "));
    }

    Ok(program.to_string())
}

/// Validates, deduplicates, and sorts a project's custom `allowed_commands` list.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any entry fails [`validate_allowed_command`] or the
/// list exceeds [`MAX_PROJECT_ALLOWED_COMMANDS`].
pub fn normalize_allowed_commands(raw: Vec<String>) -> BridgeResult<Vec<String>> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let valid = validate_allowed_command(trimmed)?;
        set.insert(valid);
    }
    if set.len() > MAX_PROJECT_ALLOWED_COMMANDS {
        return Err(BridgeError::InvalidInput(format!(
            "allowed_commands may define at most {MAX_PROJECT_ALLOWED_COMMANDS} entries"
        )));
    }
    Ok(set.into_iter().collect())
}

fn looks_like_script_file(token: &str) -> bool {
    const SCRIPT_EXTS: &[&str] = &[
        "py", "js", "mjs", "cjs", "ts", "mts", "cts", "rb", "pl", "sh", "swift", "go",
    ];
    Path::new(token)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| SCRIPT_EXTS.iter().any(|s| ext.eq_ignore_ascii_case(s)))
}

fn is_runner_subcommand(token: &str) -> bool {
    matches!(token.to_ascii_lowercase().as_str(), "run" | "exec" | "x")
}

fn is_script_interpreter(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "python" | "python3" | "node" | "deno" | "bun" | "tsx" | "ruby" | "perl"
    )
}

/// Extracts granular and base approvable command scopes from a raw CLI command line that was
/// blocked by the sandbox (e.g. `"python3 scripts/check-filenames.py --fix"` → granular
/// `"python3 scripts/check-filenames.py"`, base `"python3"`, preset `Some(ToolchainPreset::Python)`).
///
/// Returns `None` for chained shell commands (`&&`, `|`, `;`, `$()`, redirects) or any hard-denied
/// binary so dangerous commands never produce a tool-approval card.
#[must_use]
pub fn extract_approvable_command_scopes(raw_command: &str) -> Option<ApprovableCommandScopes> {
    let trimmed = raw_command.trim();
    if trimmed.is_empty() || has_shell_metachar(trimmed) {
        return None;
    }
    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("rtk"))
    {
        tokens.remove(0);
    }
    let first = *tokens.first()?;
    let (base, next_idx) = if first.eq_ignore_ascii_case("xcrun") {
        let sub = *tokens.get(1)?;
        let base = validate_allowed_command(&format!("xcrun {sub}")).ok()?;
        (base, 2usize)
    } else {
        let base = validate_allowed_command(first).ok()?;
        (base, 1usize)
    };

    let granular = if first.contains('/') || looks_like_script_file(first) {
        base.clone()
    } else {
        let candidate = match tokens.get(next_idx).copied() {
            Some("-m") => tokens
                .get(next_idx + 1)
                .copied()
                .filter(|m| is_valid_subcommand_token(m))
                .map(|m| format!("{base} -m {m}")),
            Some(tok) if is_valid_relative_path_token(tok) || looks_like_script_file(tok) => {
                Some(format!("{base} {tok}"))
            }
            Some(tok) if is_valid_subcommand_token(tok) => {
                let mut parts: Vec<&str> = vec![base.as_str(), tok];
                if is_runner_subcommand(tok)
                    && let Some(target_tok) = tokens.get(next_idx + 1).copied()
                {
                    if is_valid_relative_path_token(target_tok)
                        || looks_like_script_file(target_tok)
                    {
                        parts.push(target_tok);
                    } else if is_valid_subcommand_token(target_tok) {
                        parts.push(target_tok);
                        if is_script_interpreter(target_tok)
                            && let Some(script_tok) = tokens.get(next_idx + 2).copied()
                            && (is_valid_relative_path_token(script_tok)
                                || looks_like_script_file(script_tok))
                        {
                            parts.push(script_tok);
                        }
                    }
                }
                Some(parts.join(" "))
            }
            _ => None,
        };
        candidate
            .and_then(|c| validate_allowed_command(&c).ok())
            .unwrap_or_else(|| base.clone())
    };

    let preset = ToolchainPreset::for_command(&base);
    Some(ApprovableCommandScopes {
        granular,
        base,
        preset,
    })
}

/// Extracts the narrowest safe, approvable command prefix from a raw CLI command line that was
/// blocked by the sandbox (e.g. `"python3 scripts/check-filenames.py --fix"` →
/// `Some("python3 scripts/check-filenames.py")`, `"swiftc -version"` → `Some("swiftc")`,
/// `"xcrun simctl list devices"` → `Some("xcrun simctl list")`).
///
/// Returns `None` for chained shell commands (`&&`, `|`, `;`, `$()`, redirects) or any hard-denied
/// binary so dangerous commands never produce a tool-approval card.
#[must_use]
pub fn extract_approvable_command(raw_command: &str) -> Option<String> {
    extract_approvable_command_scopes(raw_command).map(|scopes| scopes.granular)
}

/// Resolves the canonical effect of a decided `tool_command` approval card from its `target` and
/// recorded `decision` label.
///
/// Supports granular permanent grants (`"Allow always: <cmd>"`), toolchain preset grants
/// (`"Allow always (<Toolchain>)"`), legacy plain `"Allow always"`, and one-time grants
/// (`"Allow once"` or `"Allow once: <cmd>"`). Returns `Ok(None)` for denials or unrecognized
/// labels.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the resolved command prefix fails
/// [`validate_allowed_command`].
pub fn resolve_tool_command_approval_effect(
    target: &str,
    decision: &str,
) -> BridgeResult<Option<ToolCommandApprovalEffect>> {
    let trimmed = decision.trim();
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX) {
        let rest_trimmed = rest.trim();
        if let Some(cmd_raw) = rest_trimmed.strip_prefix(':') {
            let cmd = validate_allowed_command(cmd_raw)?;
            return Ok(Some(ToolCommandApprovalEffect::AllowCommandAlways(cmd)));
        }
        let target_cmd = validate_allowed_command(target)?;
        if let Some(preset) = ToolchainPreset::for_command(&target_cmd)
            && trimmed.eq_ignore_ascii_case(&format!(
                "{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX} ({})",
                preset.label()
            ))
        {
            return Ok(Some(ToolCommandApprovalEffect::EnableToolchain(preset)));
        }
        if rest_trimmed.is_empty() {
            return Ok(Some(ToolCommandApprovalEffect::AllowCommandAlways(
                target_cmd,
            )));
        }
        return Ok(None);
    }

    if let Some(rest) = strip_prefix_ascii_ci(trimmed, TOOL_APPROVAL_ALLOW_ONCE) {
        let rest_trimmed = rest.trim();
        if rest_trimmed.is_empty() {
            let cmd = validate_allowed_command(target)?;
            return Ok(Some(ToolCommandApprovalEffect::AllowCommandOnce(cmd)));
        }
        if let Some(cmd_raw) = rest_trimmed.strip_prefix(':') {
            let cmd = validate_allowed_command(cmd_raw)?;
            return Ok(Some(ToolCommandApprovalEffect::AllowCommandOnce(cmd)));
        }
    }

    Ok(None)
}

/// Scans a local repository directory (top-level plus select immediate subdirectories) and returns
/// the detected [`ToolchainPreset`]s in canonical order.
#[must_use]
pub fn detect_toolchains_in_dir(dir: &Path) -> Vec<ToolchainPreset> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut found = BTreeSet::new();
    scan_dir_markers(dir, 0, &mut found);
    normalize_toolchains(found)
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".build",
    ".next",
    ".expo",
    "Pods",
    "DerivedData",
    "vendor",
    "__pycache__",
    ".venv",
    "venv",
];

fn scan_dir_markers(dir: &Path, depth: usize, found: &mut BTreeSet<ToolchainPreset>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || SKIP_DIRS.contains(&name) {
            continue;
        }
        let path = entry.path();
        let has_ext = |ext: &str| {
            Path::new(name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        };
        if name == "Cargo.toml" {
            found.insert(ToolchainPreset::Rust);
        } else if name == "package.json" {
            found.insert(ToolchainPreset::Node);
        } else if matches!(name, "pyproject.toml" | "requirements.txt" | "setup.py")
            || (depth >= 1 && has_ext("py"))
        {
            found.insert(ToolchainPreset::Python);
        } else if name == "Package.swift" || has_ext("xcodeproj") || has_ext("xcworkspace") {
            found.insert(ToolchainPreset::SwiftIos);
        } else if name == "go.mod" {
            found.insert(ToolchainPreset::Go);
        } else if depth == 0 && path.is_dir() {
            scan_dir_markers(&path, 1, found);
        } else if depth == 1
            && path.is_dir()
            && matches!(name, "ios" | "macos" | "repertoire" | "scripts")
        {
            scan_dir_markers(&path, 2, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_lookup_and_normalization_use_canonical_order() {
        assert_eq!(
            ToolchainPreset::for_command("swiftc"),
            Some(ToolchainPreset::SwiftIos)
        );
        assert_eq!(
            ToolchainPreset::for_command("xcrun simctl"),
            Some(ToolchainPreset::SwiftIos)
        );
        assert_eq!(
            ToolchainPreset::for_command("xcrun simctl list"),
            Some(ToolchainPreset::SwiftIos)
        );
        assert_eq!(
            ToolchainPreset::for_command("python3 scripts/check-filenames.py"),
            Some(ToolchainPreset::Python)
        );
        assert_eq!(ToolchainPreset::for_command("python30"), None);
        assert_eq!(
            ToolchainPreset::for_command("cargo"),
            Some(ToolchainPreset::Rust)
        );
        assert_eq!(ToolchainPreset::for_command("just"), None);

        assert_eq!(
            normalize_toolchains([
                ToolchainPreset::Go,
                ToolchainPreset::SwiftIos,
                ToolchainPreset::Rust,
                ToolchainPreset::SwiftIos,
            ]),
            vec![
                ToolchainPreset::Rust,
                ToolchainPreset::SwiftIos,
                ToolchainPreset::Go
            ]
        );
    }

    #[test]
    fn validate_allowed_command_accepts_safe_tools_and_blocks_escapes() {
        assert_eq!(validate_allowed_command("swiftc").unwrap(), "swiftc");
        assert_eq!(validate_allowed_command("  just  ").unwrap(), "just");
        assert_eq!(validate_allowed_command("rtk swift").unwrap(), "swift");
        assert_eq!(
            validate_allowed_command("xcrun simctl").unwrap(),
            "xcrun simctl"
        );
        assert_eq!(
            validate_allowed_command("xcrun simctl list").unwrap(),
            "xcrun simctl list"
        );
        assert_eq!(
            validate_allowed_command("scripts/check.py").unwrap(),
            "scripts/check.py"
        );
        assert_eq!(
            validate_allowed_command("./scripts/check.py").unwrap(),
            "./scripts/check.py"
        );
        assert_eq!(
            validate_allowed_command("python3 scripts/check-filenames.py").unwrap(),
            "python3 scripts/check-filenames.py"
        );
        assert_eq!(
            validate_allowed_command("python3 ./scripts/check-filenames.py").unwrap(),
            "python3 ./scripts/check-filenames.py"
        );
        assert_eq!(
            validate_allowed_command("python3 -m pytest").unwrap(),
            "python3 -m pytest"
        );
        assert_eq!(
            validate_allowed_command("npm run test:unit").unwrap(),
            "npm run test:unit"
        );
        assert_eq!(
            validate_allowed_command("uv run scripts/check.py").unwrap(),
            "uv run scripts/check.py"
        );

        for blocked in [
            "",
            "bash",
            "bash scripts/check.sh",
            "sh",
            "zsh",
            "cat",
            "rm",
            "curl",
            "wget",
            "sudo",
            "env",
            "launchctl",
            "git",
            "gh",
            "rtk",
            "xcrun",
            "xcrun bash",
            "xcrun sh",
            "xcrun devicectl",
            "swiftc && rm -rf /",
            "swiftc; whoami",
            "swiftc | cat",
            "../evil",
            "/usr/bin/swiftc",
            "scripts/../evil.sh",
            "python3 ../evil.py",
            "python3 /tmp/evil.py",
            "python3 .env",
            "python3 scripts/.hidden.py",
            "python3 -c",
            "python3 -m",
            "node -e",
            "a b c d e",
        ] {
            assert!(
                validate_allowed_command(blocked).is_err(),
                "expected {blocked:?} to be rejected"
            );
        }
    }

    #[test]
    fn extract_approvable_command_extracts_granular_prefix_and_rejects_chains() {
        assert_eq!(
            extract_approvable_command("swiftc -version").as_deref(),
            Some("swiftc")
        );
        assert_eq!(
            extract_approvable_command("xcodebuild -project App.xcodeproj -scheme App build")
                .as_deref(),
            Some("xcodebuild")
        );
        assert_eq!(
            extract_approvable_command("xcrun simctl list devices").as_deref(),
            Some("xcrun simctl list")
        );
        assert_eq!(
            extract_approvable_command_scopes("python3 scripts/check-filenames.py --fix"),
            Some(ApprovableCommandScopes {
                granular: "python3 scripts/check-filenames.py".to_string(),
                base: "python3".to_string(),
                preset: Some(ToolchainPreset::Python),
            })
        );
        assert_eq!(
            extract_approvable_command_scopes("python3 -m pytest tests/test_a.py"),
            Some(ApprovableCommandScopes {
                granular: "python3 -m pytest".to_string(),
                base: "python3".to_string(),
                preset: Some(ToolchainPreset::Python),
            })
        );
        assert_eq!(
            extract_approvable_command_scopes("uv run scripts/check-filenames.py --strict"),
            Some(ApprovableCommandScopes {
                granular: "uv run scripts/check-filenames.py".to_string(),
                base: "uv".to_string(),
                preset: Some(ToolchainPreset::Python),
            })
        );
        assert_eq!(
            extract_approvable_command_scopes("uv run python3 scripts/check-filenames.py"),
            Some(ApprovableCommandScopes {
                granular: "uv run python3 scripts/check-filenames.py".to_string(),
                base: "uv".to_string(),
                preset: Some(ToolchainPreset::Python),
            })
        );
        assert_eq!(
            extract_approvable_command_scopes("npm run lint:check -- --fix"),
            Some(ApprovableCommandScopes {
                granular: "npm run lint:check".to_string(),
                base: "npm".to_string(),
                preset: Some(ToolchainPreset::Node),
            })
        );
        assert_eq!(
            extract_approvable_command_scopes("just check-filenames"),
            Some(ApprovableCommandScopes {
                granular: "just check-filenames".to_string(),
                base: "just".to_string(),
                preset: None,
            })
        );
        assert_eq!(extract_approvable_command("xcrun bash -c id"), None);
        assert_eq!(
            extract_approvable_command("bash -c 'swiftc -version'"),
            None
        );
        assert_eq!(extract_approvable_command("swiftc -version && ls"), None);
        assert_eq!(extract_approvable_command("cat .env"), None);
    }

    #[test]
    fn resolve_tool_command_approval_effect_handles_granular_toolchain_and_once() {
        assert_eq!(
            resolve_tool_command_approval_effect(
                "python3 scripts/check-filenames.py",
                "Allow always: python3 scripts/check-filenames.py"
            )
            .unwrap(),
            Some(ToolCommandApprovalEffect::AllowCommandAlways(
                "python3 scripts/check-filenames.py".to_string()
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect(
                "python3",
                "Allow always: python3 scripts/check-filenames.py"
            )
            .unwrap(),
            Some(ToolCommandApprovalEffect::AllowCommandAlways(
                "python3 scripts/check-filenames.py".to_string()
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect(
                "python3 scripts/check-filenames.py",
                "Allow always (Python)"
            )
            .unwrap(),
            Some(ToolCommandApprovalEffect::EnableToolchain(
                ToolchainPreset::Python
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect("just", "Allow always").unwrap(),
            Some(ToolCommandApprovalEffect::AllowCommandAlways(
                "just".to_string()
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect(
                "python3 scripts/check-filenames.py",
                "Allow once"
            )
            .unwrap(),
            Some(ToolCommandApprovalEffect::AllowCommandOnce(
                "python3 scripts/check-filenames.py".to_string()
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect(
                "python3",
                "Allow once: python3 scripts/check-filenames.py"
            )
            .unwrap(),
            Some(ToolCommandApprovalEffect::AllowCommandOnce(
                "python3 scripts/check-filenames.py".to_string()
            ))
        );
        assert_eq!(
            resolve_tool_command_approval_effect("python3", "Deny").unwrap(),
            None
        );
        assert!(resolve_tool_command_approval_effect("python3", "Allow always: bash").is_err());
    }

    #[test]
    fn detect_toolchains_in_dir_identifies_swift_and_python_markers() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("bridge-tc-detect-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("App.xcodeproj")).unwrap();
        std::fs::create_dir_all(dir.join("CoreKit")).unwrap();
        std::fs::write(
            dir.join("CoreKit/Package.swift"),
            "// swift-tools-version: 5.9\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/build.py"), "print('ok')\n").unwrap();

        let detected = detect_toolchains_in_dir(&dir);
        assert_eq!(
            detected,
            vec![ToolchainPreset::Python, ToolchainPreset::SwiftIos]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_read_only_commands_are_unique_valid_and_never_hard_denied() {
        let mut seen = BTreeSet::new();
        for cmd in CORE_READ_ONLY_COMMANDS {
            assert!(
                seen.insert(*cmd),
                "duplicate command {cmd} in CORE_READ_ONLY_COMMANDS"
            );
            assert!(
                validate_allowed_command(cmd).is_ok(),
                "CORE_READ_ONLY_COMMANDS entry {cmd:?} must pass validate_allowed_command"
            );
            assert!(is_core_read_only_command(cmd));
        }
        assert!(is_core_read_only_command("ls"));
        assert!(is_core_read_only_command("jq"));
        assert!(!is_core_read_only_command("bash"));
        assert!(!is_core_read_only_command("cat"));
    }
}
