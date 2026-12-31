//! Transparent POSIX `/bin/sh` build-tool shims (`xcodebuild`, `swift`, `cargo`) that route heavy
//! compilation and test commands from dispatched `WorktreeEdit` turns through `bridge lease run`
//! while passing fast metadata invocations straight through to the real binary.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// Build tools wrapped by [`ensure_lease_shims`].
pub const LEASE_SHIM_TOOLS: &[&str] = &["xcodebuild", "swift", "cargo"];

/// Default build pool units requested by transparent toolchain shims.
pub const LEASE_SHIM_UNITS: usize = 4;

/// Per-turn environment injected into `WorktreeEdit` CLI turns so build-tool shims transparently
/// coordinate with the Hub build-lease queue using a narrowly scoped `blt_...` token.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnLeaseEnv {
    /// Directory containing executable `xcodebuild`, `swift`, and `cargo` shim scripts.
    pub shim_dir: PathBuf,
    /// Bridge Hub base URL (`BRIDGE_LEASE_URL`).
    pub hub_url: String,
    /// Ephemeral turn-scoped lease token (`blt_...`, strictly scoped to `/api/leases/*`).
    pub lease_token: String,
    /// Owning project slug (`BRIDGE_LEASE_PROJECT`).
    pub project_slug: String,
    /// Dispatched agent handle (`BRIDGE_LEASE_AGENT`).
    pub agent_id: String,
    /// Absolute path to the `bridge` binary (`BRIDGE_LEASE_BIN`).
    pub bridge_bin: PathBuf,
    /// Optional local Unix-domain socket path for the Hub build-lease listener
    /// (`BRIDGE_LEASE_SOCK`, enabling sandboxed turns without TCP networking).
    pub lease_sock: Option<PathBuf>,
}

impl fmt::Debug for TurnLeaseEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnLeaseEnv")
            .field("shim_dir", &self.shim_dir)
            .field("hub_url", &self.hub_url)
            .field("lease_token", &"[redacted]")
            .field("project_slug", &self.project_slug)
            .field("agent_id", &self.agent_id)
            .field("bridge_bin", &self.bridge_bin)
            .field("lease_sock", &self.lease_sock)
            .finish()
    }
}

impl TurnLeaseEnv {
    /// Prepends `shim_dir` onto `PATH` and injects `BRIDGE_LEASE_*` env variables into
    /// `env_overrides`. Never injects `BRIDGE_TOKEN`.
    pub fn apply_to_env(&self, env_overrides: &mut BTreeMap<String, String>) {
        let base_path = env_overrides
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        let prepended_path = prepend_path_dir(&self.shim_dir, &base_path);
        env_overrides.insert("PATH".to_string(), prepended_path);
        env_overrides.insert("BRIDGE_LEASE_URL".to_string(), self.hub_url.clone());
        env_overrides.insert("BRIDGE_LEASE_TOKEN".to_string(), self.lease_token.clone());
        env_overrides.insert(
            "BRIDGE_LEASE_PROJECT".to_string(),
            self.project_slug.clone(),
        );
        env_overrides.insert("BRIDGE_LEASE_AGENT".to_string(), self.agent_id.clone());
        env_overrides.insert("BRIDGE_LEASE_SKIP_NICE".to_string(), "1".to_string());
        env_overrides.insert(
            "BRIDGE_LEASE_BIN".to_string(),
            self.bridge_bin.to_string_lossy().to_string(),
        );
        if let Some(ref lease_sock) = self.lease_sock {
            env_overrides.insert(
                "BRIDGE_LEASE_SOCK".to_string(),
                lease_sock.to_string_lossy().to_string(),
            );
        }
    }
}

/// Prepends `dir` onto a colon-separated `PATH` string, removing any empty entries or existing
/// duplicates of `dir`.
#[must_use]
pub fn prepend_path_dir(dir: &Path, existing_path: &str) -> String {
    let dir_str = dir.to_string_lossy();
    let clean_dir = dir_str.trim_end_matches('/');
    let mut parts = vec![dir_str.as_ref()];
    for entry in existing_path.split(':') {
        if entry.is_empty() || entry.trim_end_matches('/') == clean_dir {
            continue;
        }
        parts.push(entry);
    }
    parts.join(":")
}

/// Derives the build-lease shim directory sibling to `worktree_root`
/// (e.g. `~/.local/share/bridge/worktrees` -> `~/.local/share/bridge/lease-shims`).
#[must_use]
pub fn lease_shim_dir_for_worktree_root(worktree_root: &Path) -> PathBuf {
    match worktree_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("lease-shims"),
        _ => worktree_root.join("lease-shims"),
    }
}

/// Derives the local Hub build-lease Unix-domain socket path sibling to `worktree_root`
/// (e.g. `~/.local/share/bridge/worktrees` -> `~/.local/share/bridge/lease.sock`).
#[must_use]
pub fn lease_socket_path_for_worktree_root(worktree_root: &Path) -> PathBuf {
    match worktree_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("lease.sock"),
        _ => worktree_root.join("lease.sock"),
    }
}

/// Resolves the absolute path to the `bridge` CLI binary, preferring `std::env::current_exe()`
/// when its basename is `bridge` and otherwise searching `PATH`.
#[must_use]
pub fn resolve_bridge_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && exe.file_name().and_then(|n| n.to_str()) == Some("bridge")
        && is_executable_file(&exe)
    {
        return Some(exe);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join("bridge");
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Idempotently creates `shim_dir` and writes executable (`0755`) POSIX `/bin/sh` wrapper scripts
/// for `xcodebuild`, `swift`, and `cargo`.
///
/// Updates use a temporary file plus atomic rename so concurrent turns never observe a truncated
/// script or hit `ETXTBSY`.
///
/// # Errors
/// Returns an I/O error if `shim_dir` cannot be created or a shim script cannot be written.
pub fn ensure_lease_shims(shim_dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(shim_dir)?;
    for tool in LEASE_SHIM_TOOLS {
        let script = build_shim_script(tool);
        write_executable_if_changed(&shim_dir.join(tool), &script)?;
    }
    Ok(shim_dir.to_path_buf())
}

fn build_shim_script(tool: &str) -> String {
    let match_block = match tool {
        "xcodebuild" => XCODEBUILD_MATCH_BLOCK,
        "swift" => SWIFT_MATCH_BLOCK,
        "cargo" => CARGO_MATCH_BLOCK,
        _ => "SHOULD_LEASE=0\nLEASE_SUB=\"${1:-}\"",
    };
    format!(
        r#"#!/bin/sh
# Bridge transparent build-lease shim for {tool}.
set -eu

RAW_SHIM_DIR=$(dirname -- "$0")
if [ "$RAW_SHIM_DIR" != "/" ]; then
    RAW_SHIM_DIR="${{RAW_SHIM_DIR%/}}"
fi
SHIM_DIR=$(CDPATH='' cd -- "$RAW_SHIM_DIR" 2>/dev/null && pwd || printf '%s' "$RAW_SHIM_DIR")
PHYS_SHIM_DIR=$(CDPATH='' cd -- "$RAW_SHIM_DIR" 2>/dev/null && pwd -P || printf '%s' "$SHIM_DIR")

NEW_PATH=""
OLD_PATH="${{PATH:-}}:"
while [ -n "$OLD_PATH" ]; do
    ENTRY="${{OLD_PATH%%:*}}"
    OLD_PATH="${{OLD_PATH#*:}}"
    if [ -z "$ENTRY" ]; then
        continue
    fi
    CLEAN_ENTRY="${{ENTRY%/}}"
    if [ "$CLEAN_ENTRY" = "$RAW_SHIM_DIR" ] \
        || [ "$CLEAN_ENTRY" = "$SHIM_DIR" ] \
        || [ "$CLEAN_ENTRY" = "$PHYS_SHIM_DIR" ]; then
        continue
    fi
    if [ -d "$ENTRY" ]; then
        ENTRY_PHYS=$(CDPATH='' cd -- "$ENTRY" 2>/dev/null && pwd -P || true)
        if [ -n "$ENTRY_PHYS" ] && [ "$ENTRY_PHYS" = "$PHYS_SHIM_DIR" ]; then
            continue
        fi
    fi
    if [ -z "$NEW_PATH" ]; then
        NEW_PATH="$ENTRY"
    else
        NEW_PATH="$NEW_PATH:$ENTRY"
    fi
done

if [ -z "$NEW_PATH" ]; then
    printf '%s: command not found\n' '{tool}' >&2
    exit 127
fi
PATH="$NEW_PATH"
export PATH

REAL_BIN=$(command -v '{tool}' 2>/dev/null || true)
if [ -z "$REAL_BIN" ] || [ ! -f "$REAL_BIN" ] || [ ! -x "$REAL_BIN" ]; then
    printf '%s: command not found\n' '{tool}' >&2
    exit 127
fi

{match_block}

if [ "$SHOULD_LEASE" -eq 1 ] \
    && [ -n "${{BRIDGE_LEASE_BIN:-}}" ] \
    && [ -f "${{BRIDGE_LEASE_BIN}}" ] \
    && [ -x "${{BRIDGE_LEASE_BIN}}" ] \
    && [ -n "${{BRIDGE_LEASE_TOKEN:-}}" ] \
    && {{ [ -n "${{BRIDGE_LEASE_URL:-}}" ] || [ -n "${{BRIDGE_LEASE_SOCK:-}}" ]; }}; then
    exec "$BRIDGE_LEASE_BIN" lease run --units {LEASE_SHIM_UNITS} --label "{tool} $LEASE_SUB" -- "$REAL_BIN" ${{1+"$@"}}
fi

exec "$REAL_BIN" ${{1+"$@"}}
"#
    )
}

const XCODEBUILD_MATCH_BLOCK: &str = r#"SHOULD_LEASE=1
LEASE_SUB="${1:-}"
if [ "$#" -eq 0 ]; then
    SHOULD_LEASE=0
else
    case "$1" in
        -version|-showsdks|-list|-usage|-help|--help|-checkFirstLaunchStatus)
            SHOULD_LEASE=0
            ;;
    esac
fi"#;

const SWIFT_MATCH_BLOCK: &str = r#"SHOULD_LEASE=0
LEASE_SUB="${1:-}"
case "$LEASE_SUB" in
    build|test)
        SHOULD_LEASE=1
        ;;
esac"#;

const CARGO_MATCH_BLOCK: &str = r#"SHOULD_LEASE=0
LEASE_SUB="${1:-}"
case "$LEASE_SUB" in
    +*)
        LEASE_SUB="${2:-}"
        ;;
esac
case "$LEASE_SUB" in
    build|test|check|clippy|nextest|run|bench|doc)
        SHOULD_LEASE=1
        ;;
esac"#;

fn write_executable_if_changed(dest: &Path, contents: &str) -> std::io::Result<()> {
    if is_up_to_date_executable(dest, contents) {
        return Ok(());
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".{}.{}.tmp",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("shim"),
        Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o755);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(contents.as_bytes())?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp_path, dest)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

fn is_up_to_date_executable(path: &Path, expected: &str) -> bool {
    let Ok(existing) = std::fs::read_to_string(path) else {
        return false;
    };
    if existing != expected {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o777) == 0o755)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("bridge-lease-shim-{tag}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn setup_fixture(tag: &str) -> (TestDir, PathBuf, PathBuf, PathBuf) {
        let tmp = TestDir::new(tag);
        let shim_dir = ensure_lease_shims(&tmp.path().join("shims")).unwrap();
        let real_bin_dir = tmp.path().join("real-bin");
        std::fs::create_dir_all(&real_bin_dir).unwrap();

        for tool in LEASE_SHIM_TOOLS {
            write_exec(
                &real_bin_dir.join(tool),
                &format!("#!/bin/sh\nprintf 'REAL:{tool}:%s\\n' \"$*\"\n"),
            );
        }

        let fake_bridge = tmp.path().join("fake-bridge");
        write_exec(
            &fake_bridge,
            "#!/bin/sh\n\
             printf 'LEASE_ARGC:%d\\n' \"$#\"\n\
             printf 'LEASE_BIN:%s\\n' \"$*\"\n\
             printf 'CHILD_PATH:%s\\n' \"$PATH\"\n\
             printf 'LEASE_URL:%s\\n' \"${BRIDGE_LEASE_URL:-}\"\n\
             printf 'LEASE_TOKEN:%s\\n' \"${BRIDGE_LEASE_TOKEN:-}\"\n\
             printf 'LEASE_SKIP_NICE:%s\\n' \"${BRIDGE_LEASE_SKIP_NICE:-}\"\n",
        );

        (tmp, shim_dir, real_bin_dir, fake_bridge)
    }

    fn run_shim(
        shim_dir: &Path,
        real_bin_dir: &Path,
        fake_bridge: Option<&Path>,
        token: Option<&str>,
        tool: &str,
        args: &[&str],
    ) -> std::process::Output {
        let path_val = format!(
            "{}:{}:/usr/bin:/bin",
            shim_dir.display(),
            real_bin_dir.display()
        );
        let mut cmd = Command::new(shim_dir.join(tool));
        cmd.env_clear().env("PATH", path_val).args(args);
        if let Some(bin) = fake_bridge {
            cmd.env("BRIDGE_LEASE_BIN", bin);
        }
        cmd.env("BRIDGE_LEASE_URL", "http://127.0.0.1:7777");
        if let Some(tok) = token {
            cmd.env("BRIDGE_LEASE_TOKEN", tok);
        }
        cmd.env("BRIDGE_LEASE_PROJECT", "demo");
        cmd.env("BRIDGE_LEASE_AGENT", "agent-1");
        cmd.env("BRIDGE_LEASE_SKIP_NICE", "1");
        output_when_ready(&mut cmd)
    }

    /// Runs `cmd`, trying again while Linux says a script is busy. A child another test has just
    /// forked can still hold the descriptor that wrote it, until that child execs. The busy script
    /// may be `cmd` itself or one the shim runs.
    fn output_when_ready(cmd: &mut Command) -> std::process::Output {
        for _ in 0..200 {
            match cmd.output() {
                Ok(out) if !String::from_utf8_lossy(&out.stderr).contains("Text file busy") => {
                    return out;
                }
                // Any other failure to start is real: the run below reports it.
                Err(err) if err.kind() != std::io::ErrorKind::ExecutableFileBusy => break,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        cmd.output().expect("spawn shim")
    }

    #[test]
    fn ensure_lease_shims_is_idempotent_and_sets_executable_mode() {
        let tmp = TestDir::new("idempotent");
        let dir = tmp.path().join("lease-shims");
        let first = ensure_lease_shims(&dir).unwrap();
        let second = ensure_lease_shims(&dir).unwrap();
        assert_eq!(first, second);
        for tool in LEASE_SHIM_TOOLS {
            let meta = std::fs::metadata(dir.join(tool)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o755);
        }
    }

    #[test]
    fn fast_metadata_invocations_pass_straight_through_without_lease() {
        let (_tmp, shim_dir, real_bin_dir, fake_bridge) = setup_fixture("passthrough");

        let cases: &[(&str, &[&str])] = &[
            ("cargo", &["--version"]),
            ("cargo", &["-V"]),
            ("cargo", &["fmt", "--check"]),
            ("cargo", &["metadata", "--no-deps"]),
            ("cargo", &["tree"]),
            ("cargo", &["deny", "check"]),
            ("cargo", &["locate-project"]),
            ("cargo", &["pkgid"]),
            ("cargo", &["verify-project"]),
            ("swift", &["--version"]),
            ("swift", &["-version"]),
            ("swift", &["package", "dump-package"]),
            ("swift", &["repl"]),
            ("swift", &["run", "demo"]),
            ("xcodebuild", &[]),
            ("xcodebuild", &["-version"]),
            ("xcodebuild", &["-showsdks"]),
            ("xcodebuild", &["-list"]),
            ("xcodebuild", &["-usage"]),
            ("xcodebuild", &["-help"]),
            ("xcodebuild", &["--help"]),
            ("xcodebuild", &["-checkFirstLaunchStatus"]),
        ];

        for (tool, args) in cases {
            let out = run_shim(
                &shim_dir,
                &real_bin_dir,
                Some(&fake_bridge),
                Some("blt_test_123"),
                tool,
                args,
            );
            assert!(
                out.status.success(),
                "{tool} {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.starts_with(&format!("REAL:{tool}:")),
                "expected direct pass-through for {tool} {args:?}, got: {stdout}"
            );
            assert!(
                !stdout.contains("LEASE_BIN:"),
                "unexpected lease wrapper for {tool} {args:?}: {stdout}"
            );
        }
    }

    #[test]
    fn heavy_build_invocations_route_through_lease_bin_and_strip_shim_dir_from_path() {
        let (_tmp, shim_dir, real_bin_dir, fake_bridge) = setup_fixture("intercept");
        let canon_shim = std::fs::canonicalize(&shim_dir).unwrap();

        let cases: &[(&str, &[&str], &str)] = &[
            ("cargo", &["test", "-p", "demo"], "cargo test"),
            ("cargo", &["build", "--release"], "cargo build"),
            ("cargo", &["check", "--all-targets"], "cargo check"),
            ("cargo", &["clippy", "--workspace"], "cargo clippy"),
            ("cargo", &["nextest", "run"], "cargo nextest"),
            ("cargo", &["run", "--bin", "demo"], "cargo run"),
            ("cargo", &["bench"], "cargo bench"),
            ("cargo", &["doc", "--no-deps"], "cargo doc"),
            ("swift", &["build", "-c", "release"], "swift build"),
            ("swift", &["test"], "swift test"),
            (
                "xcodebuild",
                &["build", "-scheme", "Demo"],
                "xcodebuild build",
            ),
            (
                "xcodebuild",
                &["-scheme", "Demo", "test"],
                "xcodebuild -scheme",
            ),
        ];

        for (tool, args, expected_label) in cases {
            let out = run_shim(
                &shim_dir,
                &real_bin_dir,
                Some(&fake_bridge),
                Some("blt_test_456"),
                tool,
                args,
            );
            assert!(
                out.status.success(),
                "{tool} {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            let real_bin = real_bin_dir.join(tool);
            let expected_prefix = format!(
                "LEASE_BIN:lease run --units {LEASE_SHIM_UNITS} --label {expected_label} -- {} {}",
                real_bin.display(),
                args.join(" ")
            );
            assert!(
                stdout.lines().any(|line| line == expected_prefix),
                "expected `{expected_prefix}` in:\n{stdout}"
            );
            let child_path = stdout
                .lines()
                .find_map(|line| line.strip_prefix("CHILD_PATH:"))
                .expect("CHILD_PATH line");
            assert!(
                !child_path.split(':').any(|entry| {
                    entry == shim_dir.to_string_lossy() || entry == canon_shim.to_string_lossy()
                }),
                "shim_dir leaked into child PATH (recursion risk): {child_path}"
            );
            assert!(stdout.contains("LEASE_URL:http://127.0.0.1:7777"));
            assert!(stdout.contains("LEASE_TOKEN:blt_test_456"));
            assert!(stdout.contains("LEASE_SKIP_NICE:1"));
        }

        // Verify arguments containing spaces remain single argv entries (no word splitting).
        let spaced = run_shim(
            &shim_dir,
            &real_bin_dir,
            Some(&fake_bridge),
            Some("blt_test_456"),
            "xcodebuild",
            &["-scheme", "Demo App", "build"],
        );
        assert!(spaced.status.success());
        let spaced_out = String::from_utf8_lossy(&spaced.stdout);
        // lease, run, --units, 4, --label, "xcodebuild -scheme", --, <real_bin>, -scheme, "Demo App", build = 11 args
        assert!(
            spaced_out.lines().any(|line| line == "LEASE_ARGC:11"),
            "expected exact 11 argv entries preserving spaces, got:\n{spaced_out}"
        );

        // Verify socket-only env (BRIDGE_LEASE_SOCK without BRIDGE_LEASE_URL) also intercepts.
        let path_val = format!(
            "{}:{}:/usr/bin:/bin",
            shim_dir.display(),
            real_bin_dir.display()
        );
        let sock_out = output_when_ready(
            Command::new(shim_dir.join("cargo"))
                .env_clear()
                .env("PATH", path_val)
                .env("BRIDGE_LEASE_BIN", &fake_bridge)
                .env("BRIDGE_LEASE_SOCK", "/tmp/bridge/lease.sock")
                .env("BRIDGE_LEASE_TOKEN", "blt_sock_only")
                .args(["build"]),
        );
        assert!(sock_out.status.success());
        let sock_stdout = String::from_utf8_lossy(&sock_out.stdout);
        assert!(sock_stdout.contains("LEASE_BIN:lease run --units 4 --label cargo build -- "));
        assert!(sock_stdout.contains("LEASE_TOKEN:blt_sock_only"));
    }

    #[test]
    fn missing_token_or_bridge_bin_fails_open_to_real_binary() {
        let (_tmp, shim_dir, real_bin_dir, fake_bridge) = setup_fixture("failopen");

        let no_token = run_shim(
            &shim_dir,
            &real_bin_dir,
            Some(&fake_bridge),
            None,
            "cargo",
            &["test"],
        );
        assert!(no_token.status.success());
        assert_eq!(
            String::from_utf8_lossy(&no_token.stdout).trim(),
            "REAL:cargo:test"
        );

        let no_bin = run_shim(
            &shim_dir,
            &real_bin_dir,
            None,
            Some("blt_test_789"),
            "swift",
            &["build"],
        );
        assert!(no_bin.status.success());
        assert_eq!(
            String::from_utf8_lossy(&no_bin.stdout).trim(),
            "REAL:swift:build"
        );
    }

    #[test]
    fn missing_real_binary_exits_127_without_recursion() {
        let tmp = TestDir::new("missing-real");
        let shim_dir = ensure_lease_shims(&tmp.path().join("shims")).unwrap();
        let out = output_when_ready(
            Command::new(shim_dir.join("cargo"))
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", shim_dir.display()))
                .arg("--version"),
        );
        // Only if `/usr/bin/cargo` and `/bin/cargo` do not exist (standard on macOS/Linux).
        if !Path::new("/usr/bin/cargo").exists() && !Path::new("/bin/cargo").exists() {
            assert_eq!(out.status.code(), Some(127));
        }

        // With ONLY shim_dir in PATH, must always exit 127 cleanly (zero recursion).
        let out_only_shim = output_when_ready(
            Command::new(shim_dir.join("cargo"))
                .env_clear()
                .env("PATH", shim_dir.as_os_str())
                .arg("test"),
        );
        assert_eq!(out_only_shim.status.code(), Some(127));
    }

    #[test]
    fn turn_lease_env_debug_redacts_token_and_prepends_path_once() {
        let env = TurnLeaseEnv {
            shim_dir: PathBuf::from("/tmp/lease-shims"),
            hub_url: "http://127.0.0.1:7777".to_string(),
            lease_token: "blt_super_secret_token".to_string(),
            project_slug: "demo".to_string(),
            agent_id: "agent-1".to_string(),
            bridge_bin: PathBuf::from("/usr/local/bin/bridge"),
            lease_sock: Some(PathBuf::from("/tmp/bridge/lease.sock")),
        };
        let debug_str = format!("{env:?}");
        assert!(!debug_str.contains("blt_super_secret_token"));
        assert!(debug_str.contains("[redacted]"));
        assert_eq!(
            lease_socket_path_for_worktree_root(Path::new("/tmp/bridge/worktrees")),
            PathBuf::from("/tmp/bridge/lease.sock")
        );

        let mut map = BTreeMap::from([(
            "PATH".to_string(),
            "/usr/bin:/tmp/lease-shims/:/bin".to_string(),
        )]);
        env.apply_to_env(&mut map);
        assert_eq!(
            map.get("PATH").map(String::as_str),
            Some("/tmp/lease-shims:/usr/bin:/bin")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_URL").map(String::as_str),
            Some("http://127.0.0.1:7777")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_TOKEN").map(String::as_str),
            Some("blt_super_secret_token")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_PROJECT").map(String::as_str),
            Some("demo")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_AGENT").map(String::as_str),
            Some("agent-1")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_SKIP_NICE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_BIN").map(String::as_str),
            Some("/usr/local/bin/bridge")
        );
        assert_eq!(
            map.get("BRIDGE_LEASE_SOCK").map(String::as_str),
            Some("/tmp/bridge/lease.sock")
        );
        assert!(!map.contains_key("BRIDGE_TOKEN"));
    }
}
