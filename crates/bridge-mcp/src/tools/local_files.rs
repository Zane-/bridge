//! Safe, bounded local-file ingestion for owner and `worktree_edit` MCP uploads (attachments,
//! project icons, and agent avatars).
//!
//! Security invariants:
//! - Member, voice-call, and held-to sessions are unconditionally forbidden from reading host paths.
//! - Dispatched sessions must run under [`PermissionProfile::WorktreeEdit`] and are pinned to their
//!   active worktree (`route.cwd`) plus, for `agy` sessions with a persisted conversation ID, their
//!   own `<agy_brain_dir>/<session_id>` directory (excluding `.system_generated`).
//! - Interactive hub-local owner sessions are limited to registered project `codepaths`, the local
//!   attachment staging cache (`~/.cache/bridge/attachments`), and Agy brain directories (excluding
//!   `.system_generated`).
//! - Symlinks escaping an allowed root, sensitive directory components (`.git`, `.ssh`, `.gnupg`,
//!   `.aws`, `.system_generated`), secret/config filenames (`.env*`, `*.token`, `*.local.toml`,
//!   `*.pem`, `*.key`, `*.db*`, etc.), non-regular files, and oversized files are always rejected
//!   without exposing whether files outside allowed roots exist.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use bridge_core::{BridgeError, BridgeResult, PermissionProfile};

use crate::state::{McpCaller, McpState};
use crate::tools::attachments::resolve_active_worktree_run;

const BLOCKED_COMPONENTS: &[&str] = &[".git", ".ssh", ".gnupg", ".aws", ".system_generated"];

const BLOCKED_EXACT_NAMES: &[&str] = &[
    ".env",
    "hub.toml",
    "dispatch.toml",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "credentials",
    "credentials.json",
    ".netrc",
    ".npmrc",
    ".pypirc",
];

const BLOCKED_SUFFIXES: &[&str] = &[
    ".token",
    ".local.toml",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".db",
    ".db-wal",
    ".db-shm",
    ".db-journal",
    ".sqlite",
    ".sqlite-wal",
    ".sqlite-shm",
    ".sqlite-journal",
    ".sqlite3",
    ".sqlite3-wal",
    ".sqlite3-shm",
    ".sqlite3-journal",
];

fn expand_home_prefix(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty())
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn is_safe_single_segment(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains(['/', '\\', '\0'])
    {
        return false;
    }
    matches!(
        Path::new(trimmed)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    )
}

fn agy_cli_brain_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AGY_BRAIN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".gemini/antigravity-cli/brain"))
}

fn is_overly_broad_root(canon: &Path, canon_home: Option<&Path>) -> bool {
    if canon.parent().is_none() {
        return true;
    }
    canon_home.is_some_and(|home| canon == home)
}

fn interactive_allowed_roots(project_codepaths: &[String]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for entry in project_codepaths {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            continue;
        }
        let path = expand_home_prefix(trimmed);
        // Never resolve relative `codepaths` (e.g. `.`, `crates`) against the hub process CWD.
        if path.is_absolute() && path.is_dir() {
            roots.push(path);
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_dir = PathBuf::from(home);
        for rel in [
            ".cache/bridge/attachments",
            ".gemini/antigravity/brain",
            ".gemini/antigravity-cli/brain",
        ] {
            let candidate = home_dir.join(rel);
            if candidate.is_dir() {
                roots.push(candidate);
            }
        }
    }
    if let Ok(explicit) = std::env::var("AGY_BRAIN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let dir = PathBuf::from(trimmed);
            if dir.is_absolute() && dir.is_dir() {
                roots.push(dir);
            }
        }
    }
    roots
}

fn is_sensitive_path(path: &Path) -> bool {
    for component in path.components() {
        let Component::Normal(os_name) = component else {
            continue;
        };
        let lower = os_name.to_string_lossy().to_ascii_lowercase();
        if BLOCKED_COMPONENTS.contains(&lower.as_str()) {
            return true;
        }
    }
    let Some(file_name) = path.file_name() else {
        return true;
    };
    let lower = file_name.to_string_lossy().to_ascii_lowercase();
    BLOCKED_EXACT_NAMES.contains(&lower.as_str())
        || lower.starts_with(".env")
        || lower.starts_with("id_rsa.")
        || lower.starts_with("id_ed25519.")
        || lower.starts_with("id_ecdsa.")
        || lower.starts_with("id_dsa.")
        || lower.starts_with("credentials.")
        || BLOCKED_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

fn canonical_existing_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let canon_home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .and_then(|h| fs::canonicalize(PathBuf::from(h)).ok());
    let mut out = Vec::new();
    for root in roots {
        if let Ok(canon) = fs::canonicalize(root)
            && canon.is_dir()
            && !is_overly_broad_root(&canon, canon_home.as_deref())
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    out
}

fn open_regular_file_no_follow(path: &Path) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK prevents indefinite hangs on FIFOs/named pipes; O_NOFOLLOW blocks
        // leaf symlink swaps between canonicalization and open().
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn open_and_read_bounded_regular_file(
    canon_path: &Path,
    max_bytes: usize,
) -> BridgeResult<Vec<u8>> {
    let lmeta = fs::symlink_metadata(canon_path)
        .map_err(|err| BridgeError::InvalidInput(format!("cannot stat file_path: {err}")))?;
    if !lmeta.file_type().is_file() {
        return Err(BridgeError::InvalidInput(
            "file_path must point to a regular file".to_string(),
        ));
    }
    let file = open_regular_file_no_follow(canon_path)
        .map_err(|err| BridgeError::InvalidInput(format!("cannot open file_path: {err}")))?;
    let meta = file
        .metadata()
        .map_err(|err| BridgeError::InvalidInput(format!("cannot stat file_path: {err}")))?;
    if !meta.is_file() {
        return Err(BridgeError::InvalidInput(
            "file_path must point to a regular file".to_string(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.dev() != lmeta.dev() || meta.ino() != lmeta.ino() {
            return Err(BridgeError::InvalidInput(
                "file_path changed concurrently during open; retry".to_string(),
            ));
        }
    }
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if meta.len() > max_u64 {
        return Err(BridgeError::InvalidInput(format!(
            "file exceeds maximum size of {max_bytes} bytes"
        )));
    }

    let mut data = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).min(max_bytes));
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|err| BridgeError::Storage(format!("read file_path: {err}")))?;
    if data.len() > max_bytes {
        return Err(BridgeError::InvalidInput(format!(
            "file exceeds maximum size of {max_bytes} bytes"
        )));
    }
    if data.is_empty() {
        return Err(BridgeError::InvalidInput(
            "file at file_path must not be empty".to_string(),
        ));
    }
    Ok(data)
}

fn read_file_under_allowed_roots(
    raw_path: &str,
    relative_base: Option<&Path>,
    allowed_roots: &[PathBuf],
    max_bytes: usize,
    outside_msg: &str,
) -> BridgeResult<(Vec<u8>, Option<String>)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(BridgeError::InvalidInput(
            "file_path must be a non-empty valid file path".to_string(),
        ));
    }
    let expanded = expand_home_prefix(trimmed);
    let candidate = if expanded.is_absolute() {
        expanded
    } else if let Some(base) = relative_base {
        base.join(&expanded)
    } else {
        return Err(BridgeError::InvalidInput(
            "file_path must be an absolute path for interactive sessions".to_string(),
        ));
    };

    let canon_roots = canonical_existing_roots(allowed_roots);
    if canon_roots.is_empty() {
        return Err(BridgeError::InvalidInput(outside_msg.to_string()));
    }

    let canon_path = match fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // A dangling leaf symlink inside an allowed root must return the same error as an
            // out-of-root symlink target so callers cannot probe host filesystem existence.
            if fs::symlink_metadata(&candidate).is_ok() {
                return Err(BridgeError::InvalidInput(outside_msg.to_string()));
            }
            // Only report NotFound when the parent directory itself lives inside an allowed root,
            // avoiding host filesystem existence probing outside allowed roots.
            let parent_in_bounds = candidate
                .parent()
                .and_then(|p| fs::canonicalize(p).ok())
                .is_some_and(|p| canon_roots.iter().any(|root| p.starts_with(root)));
            if parent_in_bounds {
                return Err(BridgeError::NotFound(format!(
                    "file not found: {}",
                    candidate
                        .file_name()
                        .map_or_else(|| trimmed.to_string(), |n| n.to_string_lossy().into_owned())
                )));
            }
            return Err(BridgeError::InvalidInput(outside_msg.to_string()));
        }
        Err(_) => return Err(BridgeError::InvalidInput(outside_msg.to_string())),
    };

    let Some(matched_root) = canon_roots.iter().find(|root| canon_path.starts_with(root)) else {
        return Err(BridgeError::InvalidInput(outside_msg.to_string()));
    };
    let rel_inside_root = canon_path.strip_prefix(matched_root).unwrap_or(&canon_path);
    if is_sensitive_path(rel_inside_root) {
        return Err(BridgeError::InvalidInput(
            "file_path points to a protected or secret file and cannot be uploaded".to_string(),
        ));
    }

    let data = open_and_read_bounded_regular_file(&canon_path, max_bytes)?;
    let inferred_name = canon_path
        .file_name()
        .map(|n| n.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty());
    Ok((data, inferred_name))
}

async fn resolve_upload_roots(
    state: &McpState,
    caller: &McpCaller,
    project_slug: Option<&str>,
    branch_hint: Option<&str>,
) -> BridgeResult<(Option<PathBuf>, Vec<PathBuf>, &'static str)> {
    if caller.member.is_some() || caller.call.is_some() || caller.held_to.is_some() {
        return Err(BridgeError::Forbidden);
    }
    if caller.dispatched {
        if caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
            return Err(BridgeError::InvalidInput(
                "file_path requires a worktree_edit dispatched session (read_review_reply sessions cannot read host files via file_path); use base64 or text_content instead"
                    .to_string(),
            ));
        }
        let run = resolve_active_worktree_run(state, caller, project_slug, branch_hint).await?;
        let route = state
            .store
            .get_session_route(&run.route_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("session route {}", run.route_id)))?;
        let cwd = route.cwd.trim();
        let cwd_path = PathBuf::from(cwd);
        if cwd.is_empty() || !cwd_path.is_dir() {
            return Err(BridgeError::InvalidInput(
                "dispatched session has no active local workspace directory".to_string(),
            ));
        }
        let mut roots = vec![cwd_path.clone()];
        if route.runtime.eq_ignore_ascii_case("agy")
            && is_safe_single_segment(&route.session_id)
            && let Some(brain) = agy_cli_brain_dir()
        {
            let session_dir = brain.join(route.session_id.trim());
            if session_dir.is_dir() {
                roots.push(session_dir);
            }
        }
        return Ok((
            Some(cwd_path),
            roots,
            "file_path must stay inside the active worktree (or your session scratch directory once persisted); copy the file into your worktree and retry",
        ));
    }

    let codepaths: Vec<String> = if let Some(slug) = project_slug {
        state
            .store
            .get_project(slug)
            .await?
            .map_or_default(|p| p.codepaths)
    } else {
        state
            .store
            .list_projects()
            .await?
            .into_iter()
            .flat_map(|p| p.codepaths)
            .collect()
    };
    Ok((
        None,
        interactive_allowed_roots(&codepaths),
        "file_path must stay inside a registered project checkout, ~/.cache/bridge/attachments, or local agent scratch directory",
    ))
}

/// Safely reads a local file for `bridge_attachment_upload`, `bridge_project_icon_set`, or
/// `bridge_agent_avatar_set` within caller-authorized roots and strict size/secret boundaries.
pub(super) async fn read_local_upload_file(
    state: &McpState,
    caller: &McpCaller,
    project_slug: Option<&str>,
    branch_hint: Option<&str>,
    raw_path: &str,
    max_bytes: usize,
) -> BridgeResult<(Vec<u8>, Option<String>)> {
    let (relative_base, roots, outside_msg) =
        resolve_upload_roots(state, caller, project_slug, branch_hint).await?;
    let owned_path = raw_path.to_string();
    tokio::task::spawn_blocking(move || {
        read_file_under_allowed_roots(
            &owned_path,
            relative_base.as_deref(),
            &roots,
            max_bytes,
            outside_msg,
        )
    })
    .await
    .map_err(|err| BridgeError::Storage(format!("join local file reader: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempGuard(PathBuf);
    impl TempGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "bridge-local-files-{label}-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reads_relative_and_absolute_files_inside_root_and_infers_name() {
        let tmp = TempGuard::new("ok");
        let file = tmp.path().join("assets").join("icon.png");
        fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        fs::write(&file, b"\x89PNG\r\n\x1a\nhello").expect("write");

        let (bytes, name) = read_file_under_allowed_roots(
            "assets/icon.png",
            Some(tmp.path()),
            &[tmp.path().to_path_buf()],
            1024,
            "outside",
        )
        .expect("relative read");
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\nhello");
        assert_eq!(name.as_deref(), Some("icon.png"));

        let (bytes_abs, _) = read_file_under_allowed_roots(
            &file.to_string_lossy(),
            None,
            &[tmp.path().to_path_buf()],
            1024,
            "outside",
        )
        .expect("absolute read");
        assert_eq!(bytes_abs, bytes);
    }

    #[test]
    fn blocks_traversal_symlink_escape_secrets_and_oversized_files() {
        let root = TempGuard::new("root");
        let outside = TempGuard::new("outside");
        let outside_file = outside.path().join("secret.png");
        fs::write(&outside_file, b"outside-secret").expect("write outside");

        // 1. Traversal outside root is rejected with the generic outside message.
        let err = read_file_under_allowed_roots(
            &outside_file.to_string_lossy(),
            Some(root.path()),
            &[root.path().to_path_buf()],
            1024,
            "outside-only",
        )
        .expect_err("outside path must fail");
        assert!(err.to_string().contains("outside-only"));

        // 2. Symlink pointing outside root (both existing and dangling) returns the identical
        // generic outside error so callers cannot probe host filesystem existence.
        #[cfg(unix)]
        {
            let link = root.path().join("escape.png");
            std::os::unix::fs::symlink(&outside_file, &link).expect("symlink");
            let err = read_file_under_allowed_roots(
                "escape.png",
                Some(root.path()),
                &[root.path().to_path_buf()],
                1024,
                "outside-only",
            )
            .expect_err("symlink escape must fail");
            assert!(err.to_string().contains("outside-only"));

            let dangling = root.path().join("dangling-probe.png");
            std::os::unix::fs::symlink(outside.path().join("does-not-exist.png"), &dangling)
                .expect("dangling symlink");
            let dangling_err = read_file_under_allowed_roots(
                "dangling-probe.png",
                Some(root.path()),
                &[root.path().to_path_buf()],
                1024,
                "outside-only",
            )
            .expect_err("dangling symlink must not reveal host existence");
            assert!(
                matches!(dangling_err, BridgeError::InvalidInput(_))
                    && dangling_err.to_string().contains("outside-only"),
                "unexpected dangling symlink error: {dangling_err:?}"
            );
        }

        // 3. Sensitive/secret files inside root are rejected.
        for rel in [
            ".env",
            ".env.local",
            ".envrc",
            ".env_local",
            "api.token",
            "hub.local.toml",
            ".git/config",
            ".system_generated/logs/transcript.jsonl",
            "bridge.db",
            "bridge.db-journal",
            "state.sqlite-wal",
            "state.sqlite3-shm",
            "server.key",
        ] {
            let p = root.path().join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(&p, b"secret-content").expect("write secret");
            let err = read_file_under_allowed_roots(
                rel,
                Some(root.path()),
                &[root.path().to_path_buf()],
                1024,
                "outside-only",
            )
            .expect_err(rel);
            assert!(
                err.to_string().contains("protected or secret"),
                "{rel}: {err}"
            );
        }

        // 4. Oversized and empty files are rejected.
        let big = root.path().join("big.bin");
        fs::write(&big, vec![1_u8; 64]).expect("write big");
        assert!(
            read_file_under_allowed_roots(
                "big.bin",
                Some(root.path()),
                &[root.path().to_path_buf()],
                32,
                "outside-only",
            )
            .is_err()
        );
        let empty = root.path().join("empty.bin");
        fs::write(&empty, b"").expect("write empty");
        assert!(
            read_file_under_allowed_roots(
                "empty.bin",
                Some(root.path()),
                &[root.path().to_path_buf()],
                32,
                "outside-only",
            )
            .is_err()
        );
    }

    #[test]
    fn session_brain_dir_allows_scratch_and_blocks_other_sessions_and_system_logs() {
        let brain = TempGuard::new("brain");
        let my_dir = brain.path().join("sess-mine");
        let other_dir = brain.path().join("sess-other");
        fs::create_dir_all(my_dir.join("scratch")).expect("mkdir scratch");
        fs::create_dir_all(my_dir.join(".system_generated/logs")).expect("mkdir sys");
        fs::create_dir_all(other_dir.join("scratch")).expect("mkdir other");

        let my_icon = my_dir.join("scratch/icon.png");
        let my_log = my_dir.join(".system_generated/logs/transcript.jsonl");
        let other_icon = other_dir.join("scratch/icon.png");
        fs::write(&my_icon, b"\x89PNG\r\n\x1a\n").expect("write my icon");
        fs::write(&my_log, b"secret log").expect("write my log");
        fs::write(&other_icon, b"\x89PNG\r\n\x1a\n").expect("write other icon");

        assert!(is_safe_single_segment("sess-mine"));
        assert!(!is_safe_single_segment("../sess-other"));
        assert!(!is_safe_single_segment("a/b"));

        let (bytes, name) = read_file_under_allowed_roots(
            &my_icon.to_string_lossy(),
            None,
            std::slice::from_ref(&my_dir),
            1024,
            "outside",
        )
        .expect("own scratch allowed");
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");
        assert_eq!(name.as_deref(), Some("icon.png"));

        let err_log = read_file_under_allowed_roots(
            &my_log.to_string_lossy(),
            None,
            std::slice::from_ref(&my_dir),
            1024,
            "outside",
        )
        .expect_err("system_generated must be blocked");
        assert!(err_log.to_string().contains("protected or secret"));

        let err_other = read_file_under_allowed_roots(
            &other_icon.to_string_lossy(),
            None,
            std::slice::from_ref(&my_dir),
            1024,
            "outside",
        )
        .expect_err("other session brain dir must be blocked");
        assert!(err_other.to_string().contains("outside"));
    }

    #[tokio::test]
    async fn member_call_and_held_to_callers_are_forbidden_from_file_path() {
        use std::collections::BTreeSet;
        use std::sync::Arc;

        use bridge_core::AgentRole;
        use bridge_store::SqliteStore;

        use crate::member::MemberScope;
        use crate::state::CallScope;

        let store = Arc::new(SqliteStore::open_in_memory().expect("in-memory store"));
        let state = McpState::new(store);

        let member_caller = McpCaller::new("guest", AgentRole::Agent).with_member(MemberScope {
            member_id: "mem-1".to_string(),
            display_name: "Guest".to_string(),
            roles: std::collections::BTreeMap::from([(
                "bridge".to_string(),
                bridge_core::MemberRole::Contributor,
            )]),
        });
        assert!(matches!(
            read_local_upload_file(&state, &member_caller, Some("bridge"), None, "/tmp/x", 1024)
                .await,
            Err(BridgeError::Forbidden)
        ));

        let call_caller = McpCaller::call_session(
            "neon-mac",
            CallScope {
                call_id: "call-1".to_string(),
                project_slug: "bridge".to_string(),
                may_act: true,
            },
        );
        assert!(matches!(
            read_local_upload_file(&state, &call_caller, Some("bridge"), None, "/tmp/x", 1024)
                .await,
            Err(BridgeError::Forbidden)
        ));

        let mut held_caller = McpCaller::new("neon-mac", AgentRole::Agent);
        held_caller.dispatched = true;
        held_caller.dispatched_profile = Some(PermissionProfile::WorktreeEdit);
        held_caller.held_to = Some(Arc::new(BTreeSet::from(["bridge".to_string()])));
        assert!(matches!(
            read_local_upload_file(&state, &held_caller, Some("bridge"), None, "/tmp/x", 1024)
                .await,
            Err(BridgeError::Forbidden)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_fifo_named_pipe_immediately_without_blocking() {
        let root = TempGuard::new("fifo");
        let fifo = root.path().join("pipe.png");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo failed");
        let err = read_file_under_allowed_roots(
            "pipe.png",
            Some(root.path()),
            &[root.path().to_path_buf()],
            1024,
            "outside-only",
        )
        .expect_err("FIFO must be rejected without hanging");
        assert!(err.to_string().contains("regular file"), "{err}");
    }

    #[test]
    fn ignores_relative_root_and_home_codepaths() {
        let tmp = TempGuard::new("broad-roots");
        let valid_canon = fs::canonicalize(tmp.path()).expect("canon tmp");
        let roots = interactive_allowed_roots(&[
            ".".to_string(),
            "crates".to_string(),
            "/".to_string(),
            "~/".to_string(),
            tmp.path().to_string_lossy().into_owned(),
        ]);
        let canon_roots = canonical_existing_roots(&roots);
        assert!(canon_roots.contains(&valid_canon));
        assert!(!canon_roots.iter().any(|p| p.parent().is_none()));
        if let Some(home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .and_then(|h| fs::canonicalize(PathBuf::from(h)).ok())
        {
            assert!(!canon_roots.contains(&home));
        }
    }
}
