//! Pinned external Git skill registry loader (`PinnedGitSkillRegistryLoader`).
//!
//! Security invariants:
//! - Every registry is pinned to an explicit 40-character lowercase commit SHA (never a mutable
//!   branch or tag).
//! - Local `file://` URLs are rejected unless explicitly opted in via `allow_local_file_urls`
//!   (`false` by default in production `serve.rs`, `true` for hermetic local-git tests).
//! - Fetches run into an isolated bare mirror at `<data_dir>/skill-registries/<registry_id>.git`
//!   with `git --no-replace-objects`, `GIT_TERMINAL_PROMPT=0`, bounded timeouts (`20s`), and
//!   strict byte caps (`512 KiB` `ls-tree`, `32 KiB` per `SKILL.md`, `MAX_SKILLS_PER_REGISTRY = 40`).
//! - Files are read strictly via `git ls-tree -r -z --full-tree <pinned_commit_sha>` +
//!   `git cat-file blob <oid>`, never checking out a working tree and strictly rejecting symlinks
//!   (`120000`), gitlinks/submodules (`160000`), `..` traversal, and non-`SKILL.md` entries.
//! - Live `PreTurn` turns read strictly from the backing `PersistentTtlCache<Vec<ProjectSkill>>`
//!   (`skills.external_registries`) without ever stalling on network git fetches; explicit syncs
//!   (`force_refresh = true`) refresh from git and update the cache.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    BridgeError, BridgeResult, CachePersistenceStore, Clock, ExternalSkillRegistry,
    HUB_GLOBAL_SKILL_SCOPE, MAX_CACHE_ENTRY_BYTES, MAX_SKILLS_PER_REGISTRY, ProjectSkill,
    SkillRegistrySource, SkillSource, is_full_commit_sha, is_local_file_repo_url,
    parse_skill_markdown, validate_registry_commit_sha, validate_registry_repo_url,
    validate_registry_subdir,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tracing::{debug, warn};

use crate::cache::{PersistentTtlCache, TtlCacheConfig};

/// Persistent TTL cache namespace for synced external skill registries.
pub const EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE: &str = "skills.external_registries";
/// Active schema version for [`EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE`].
pub const EXTERNAL_SKILL_REGISTRY_CACHE_SCHEMA_VERSION: u32 = 1;
/// Default TTL (`24h`) for cached external registry skill sets.
pub const EXTERNAL_SKILL_REGISTRY_CACHE_DEFAULT_TTL: Duration = Duration::from_hours(24);
/// Maximum cached external registry entries per project partition (and Hub-global partition).
pub const EXTERNAL_SKILL_REGISTRY_CACHE_MAX_PER_PROJECT: usize = 64;
/// Maximum total cached external registry entries across all partitions.
pub const EXTERNAL_SKILL_REGISTRY_CACHE_MAX_TOTAL: usize = 256;

const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LS_TREE_BYTES: usize = 512 * 1024;
const MAX_SKILL_FILE_BYTES: usize = 32 * 1024;
const MAX_REGISTRY_ID_CHARS: usize = 128;

/// Returns the default [`TtlCacheConfig`] for the external skill registry TTL cache.
#[must_use]
pub fn default_external_registry_cache_config() -> TtlCacheConfig {
    TtlCacheConfig {
        namespace: EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE.to_string(),
        schema_version: EXTERNAL_SKILL_REGISTRY_CACHE_SCHEMA_VERSION,
        default_ttl: EXTERNAL_SKILL_REGISTRY_CACHE_DEFAULT_TTL,
        max_entries_per_project: EXTERNAL_SKILL_REGISTRY_CACHE_MAX_PER_PROJECT,
        max_total_entries: EXTERNAL_SKILL_REGISTRY_CACHE_MAX_TOTAL,
        max_entry_bytes: MAX_CACHE_ENTRY_BYTES,
    }
}

/// Returns the cache partition slug for `registry` (`__hub__` for Hub-global registries,
/// otherwise the normalized owning `project_slug`).
#[must_use]
pub fn external_registry_cache_scope(registry: &ExternalSkillRegistry) -> String {
    if registry.is_global {
        return HUB_GLOBAL_SKILL_SCOPE.to_string();
    }
    registry
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || HUB_GLOBAL_SKILL_SCOPE.to_string(),
            str::to_ascii_lowercase,
        )
}

/// Returns the deterministic cache key (`<registry_id>:<pinned_commit_sha>`) for `registry`.
#[must_use]
pub fn external_registry_cache_key(registry: &ExternalSkillRegistry) -> String {
    format!(
        "{}:{}",
        registry.id.trim(),
        registry.pinned_commit_sha.trim().to_ascii_lowercase()
    )
}

/// Validates a registry ID before using it as a bare mirror filename component.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is empty, oversized, or contains path
/// separators or unsafe characters.
pub fn validate_registry_id_for_mirror(raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "registry id must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_REGISTRY_ID_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "registry id must be at most {MAX_REGISTRY_ID_CHARS} characters"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(BridgeError::InvalidInput(
            "registry id may contain only ASCII letters, digits, '-', and '_'".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Read-only, commit-SHA-pinned external Git skill registry loader backed by
/// [`PersistentTtlCache`].
pub struct PinnedGitSkillRegistryLoader {
    mirrors_dir: PathBuf,
    cache: Arc<PersistentTtlCache<Vec<ProjectSkill>>>,
    allow_local_file_urls: bool,
    mirror_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl std::fmt::Debug for PinnedGitSkillRegistryLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedGitSkillRegistryLoader")
            .field("mirrors_dir", &self.mirrors_dir)
            .field("allow_local_file_urls", &self.allow_local_file_urls)
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

impl PinnedGitSkillRegistryLoader {
    /// Creates a new [`PinnedGitSkillRegistryLoader`] storing bare mirrors under
    /// `<data_dir>/skill-registries/` and caching parsed skills in a dedicated
    /// [`PersistentTtlCache`] (`skills.external_registries`).
    ///
    /// Local `file://` URLs are rejected by default (`allow_local_file_urls = false`).
    #[must_use]
    pub fn new(
        data_dir: impl Into<PathBuf>,
        clock: Arc<dyn Clock>,
        persistence: Arc<dyn CachePersistenceStore>,
    ) -> Self {
        Self {
            mirrors_dir: data_dir.into().join("skill-registries"),
            cache: Arc::new(PersistentTtlCache::new(
                default_external_registry_cache_config(),
                clock,
                persistence,
            )),
            allow_local_file_urls: false,
            mirror_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Configures whether local `file://` repository URLs are permitted (`false` in production,
    /// `true` in hermetic local-git tests).
    #[must_use]
    pub const fn with_allow_local_file_urls(mut self, allow: bool) -> Self {
        self.allow_local_file_urls = allow;
        self
    }

    /// Replaces the backing [`PersistentTtlCache`].
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<PersistentTtlCache<Vec<ProjectSkill>>>) -> Self {
        self.cache = cache;
        self
    }

    /// Returns whether local `file://` repository URLs are permitted by this loader.
    #[must_use]
    pub const fn allow_local_file_urls(&self) -> bool {
        self.allow_local_file_urls
    }

    /// Returns the backing persistent TTL cache (for `CacheLifecycleRegistry` registration).
    #[must_use]
    pub fn cache(&self) -> Arc<PersistentTtlCache<Vec<ProjectSkill>>> {
        Arc::clone(&self.cache)
    }

    /// Returns the validated bare mirror directory path for `registry_id`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `registry_id` fails path-safety validation.
    pub fn mirror_path(&self, registry_id: &str) -> BridgeResult<PathBuf> {
        let clean_id = validate_registry_id_for_mirror(registry_id)?;
        Ok(self.mirrors_dir.join(format!("{clean_id}.git")))
    }

    /// Invalidates cached skills for `registry` in RAM and persisted storage without disturbing
    /// sibling registries in the same scope (e.g. other Hub-global or same-project registries).
    pub async fn invalidate_registry(&self, registry: &ExternalSkillRegistry) {
        let scope = external_registry_cache_scope(registry);
        let key = external_registry_cache_key(registry);
        let _ = self.cache.remove(&scope, &key);
        let clean_id = registry.id.trim();
        if !clean_id.is_empty() {
            let prefix = format!("{clean_id}:");
            let _ = self.cache.remove_by_prefix(&scope, &prefix);
        }
        if let Err(err) = self.cache.flush_to_store().await {
            debug!(
                scope = %scope,
                registry_id = %registry.id,
                error = %err,
                "failed to persist external skill registry cache invalidation"
            );
        }
    }

    /// Removes the local bare mirror directory for `registry_id`, if present.
    pub async fn remove_mirror(&self, registry_id: &str) {
        let Ok(clean_id) = validate_registry_id_for_mirror(registry_id) else {
            return;
        };
        let lock = self.mirror_lock(&clean_id);
        let _guard = lock.lock().await;
        let path = self.mirrors_dir.join(format!("{clean_id}.git"));
        if path.exists()
            && let Err(err) = tokio::fs::remove_dir_all(&path).await
        {
            warn!(
                registry_id = %clean_id,
                path = %path.display(),
                error = %err,
                "failed to remove external skill registry bare mirror"
            );
        }
    }

    fn mirror_lock(&self, registry_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .mirror_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            guard
                .entry(registry_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn validate_policy(
        &self,
        registry: &ExternalSkillRegistry,
    ) -> BridgeResult<(String, String, String, Option<String>)> {
        let clean_id = validate_registry_id_for_mirror(&registry.id)?;
        let repo_url = validate_registry_repo_url(&registry.repo_url)?;
        if !self.allow_local_file_urls && is_local_file_repo_url(&repo_url) {
            return Err(BridgeError::InvalidInput(
                "local file:// external skill registry URLs are disabled by Hub security policy"
                    .to_string(),
            ));
        }
        let pinned_sha = validate_registry_commit_sha(&registry.pinned_commit_sha)?;
        let subdir = validate_registry_subdir(registry.subdir.as_deref())?;
        Ok((clean_id, repo_url, pinned_sha, subdir))
    }

    async fn fetch_and_parse(
        &self,
        registry: &ExternalSkillRegistry,
        clean_id: &str,
        repo_url: &str,
        pinned_sha: &str,
        subdir: Option<&str>,
    ) -> BridgeResult<(Vec<ProjectSkill>, Vec<String>)> {
        tokio::fs::create_dir_all(&self.mirrors_dir)
            .await
            .map_err(|err| {
                BridgeError::Storage(format!(
                    "failed to create skill-registries directory '{}': {err}",
                    self.mirrors_dir.display()
                ))
            })?;

        let lock = self.mirror_lock(clean_id);
        let _guard = lock.lock().await;
        let mirror = self.mirrors_dir.join(format!("{clean_id}.git"));

        ensure_bare_mirror(&mirror).await?;
        fetch_pinned_commit(&mirror, repo_url, pinned_sha).await?;

        let tree_args: Vec<&str> = match subdir {
            Some(sub) => vec!["ls-tree", "-r", "-z", "--full-tree", pinned_sha, "--", sub],
            None => vec!["ls-tree", "-r", "-z", "--full-tree", pinned_sha],
        };
        let tree_bytes = run_git_bounded(&mirror, &tree_args, MAX_LS_TREE_BYTES)
            .await
            .map_err(BridgeError::Connector)?;

        let (entries, mut warnings) = parse_registry_ls_tree(&tree_bytes, subdir);
        let mut skills = Vec::with_capacity(entries.len());
        let mut seen_names: BTreeMap<String, String> = BTreeMap::new();
        let cache_scope = external_registry_cache_scope(registry);

        for entry in entries {
            let entry_path = entry.path.clone();
            match load_single_registry_skill(
                &mirror,
                clean_id,
                &cache_scope,
                registry.created_by.as_deref(),
                entry,
            )
            .await
            {
                Ok(skill) => {
                    let key = skill.name.trim().to_ascii_lowercase();
                    if let Some(prev_path) = seen_names.insert(key, entry_path.clone()) {
                        warnings.push(format!(
                            "{entry_path}: duplicate registry skill name '{}' (also in {prev_path})",
                            skill.name
                        ));
                    }
                    skills.push(skill);
                }
                Err(reason) => {
                    warnings.push(format!("{entry_path}: {reason}"));
                }
            }
        }

        Ok((skills, warnings))
    }
}

fn rebind_project_slug(
    mut skills: Vec<ProjectSkill>,
    target_project_slug: &str,
) -> Vec<ProjectSkill> {
    let target = target_project_slug.trim().to_ascii_lowercase();
    if !target.is_empty() {
        for skill in &mut skills {
            skill.project_slug.clone_from(&target);
        }
    }
    skills
}

#[async_trait]
impl SkillRegistrySource for PinnedGitSkillRegistryLoader {
    async fn load_registry_skills(
        &self,
        registry: &ExternalSkillRegistry,
        target_project_slug: &str,
        force_refresh: bool,
    ) -> BridgeResult<(Vec<ProjectSkill>, Vec<String>, bool)> {
        let (clean_id, repo_url, pinned_sha, subdir) = self.validate_policy(registry)?;
        let cache_scope = external_registry_cache_scope(registry);
        let cache_key = format!("{clean_id}:{pinned_sha}");

        if !force_refresh {
            if let Some(cached) = self.cache.get(&cache_scope, &cache_key) {
                return Ok((
                    rebind_project_slug(cached, target_project_slug),
                    Vec::new(),
                    true,
                ));
            }
            // Hot PreTurn path must never block on a remote git fetch.
            return Ok((Vec::new(), Vec::new(), false));
        }

        let epoch = self.cache.begin_load(&cache_scope);
        let (skills, warnings) = self
            .fetch_and_parse(
                registry,
                &clean_id,
                &repo_url,
                &pinned_sha,
                subdir.as_deref(),
            )
            .await?;
        let _ = self
            .cache
            .commit_loaded(&epoch, &cache_scope, cache_key, skills.clone(), None);

        Ok((
            rebind_project_slug(skills, target_project_slug),
            warnings,
            false,
        ))
    }
}

fn git_cmd_in(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-replace-objects")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn run_git_process(
    mut cmd: Command,
    label: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn git ({label}): {err}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git stdout missing".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git stderr missing".to_string())?;

    let read_fut = async {
        let stderr_task = tokio::spawn(async move {
            let mut err_buf = Vec::new();
            let mut limited_err = (&mut stderr).take(64 * 1024);
            let _ = limited_err.read_to_end(&mut err_buf).await;
            err_buf
        });

        let mut out_buf = Vec::new();
        let mut limited = (&mut stdout).take((max_bytes + 1) as u64);
        if let Err(err) = limited.read_to_end(&mut out_buf).await {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(format!("read git stdout ({label}): {err}"));
        }
        if out_buf.len() > max_bytes {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            return Err(format!(
                "git output ({label}) exceeded {max_bytes} byte limit"
            ));
        }
        let status = child
            .wait()
            .await
            .map_err(|err| format!("wait for git ({label}): {err}"))?;
        let err_buf = stderr_task.await.unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "git {label} failed: {}",
                String::from_utf8_lossy(&err_buf).trim()
            ));
        }
        Ok(out_buf)
    };

    tokio::time::timeout(GIT_TIMEOUT, read_fut)
        .await
        .map_err(|_| format!("git {label} timed out after {}s", GIT_TIMEOUT.as_secs()))?
}

async fn run_git_bounded(repo: &Path, args: &[&str], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut cmd = git_cmd_in(repo);
    cmd.args(args);
    let label = args.first().copied().unwrap_or("command");
    run_git_process(cmd, label, max_bytes).await
}

async fn ensure_bare_mirror(mirror: &Path) -> BridgeResult<()> {
    if mirror.join("HEAD").is_file() {
        return Ok(());
    }
    tokio::fs::create_dir_all(mirror).await.map_err(|err| {
        BridgeError::Storage(format!(
            "failed to create bare mirror '{}': {err}",
            mirror.display()
        ))
    })?;
    let mut cmd = Command::new("git");
    cmd.arg("--no-replace-objects")
        .args(["init", "--bare", "--quiet"])
        .arg(mirror)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    run_git_process(cmd, "init --bare", 16 * 1024)
        .await
        .map_err(BridgeError::Connector)?;
    Ok(())
}

async fn verify_commit_object(mirror: &Path, pinned_sha: &str) -> bool {
    run_git_bounded(mirror, &["cat-file", "-t", pinned_sha], 64)
        .await
        .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).trim() == "commit")
}

async fn fetch_pinned_commit(mirror: &Path, repo_url: &str, pinned_sha: &str) -> BridgeResult<()> {
    let shallow_res = run_git_bounded(
        mirror,
        &["fetch", "--no-tags", "--depth", "1", repo_url, pinned_sha],
        64 * 1024,
    )
    .await;

    if shallow_res.is_ok() && verify_commit_object(mirror, pinned_sha).await {
        return Ok(());
    }

    // Fallback for servers or local bare repos that disallow fetching arbitrary SHAs directly.
    let fallback_res = run_git_bounded(
        mirror,
        &[
            "fetch",
            "--no-tags",
            repo_url,
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        64 * 1024,
    )
    .await;
    if fallback_res.is_err() {
        let _ = run_git_bounded(mirror, &["fetch", "--no-tags", repo_url], 64 * 1024).await;
    }

    if verify_commit_object(mirror, pinned_sha).await {
        return Ok(());
    }

    let detail = fallback_res
        .err()
        .or_else(|| shallow_res.err())
        .unwrap_or_else(|| format!("object '{pinned_sha}' is not a commit"));
    Err(BridgeError::Connector(format!(
        "failed to fetch pinned commit '{pinned_sha}': {detail}"
    )))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RegistryTreeEntry {
    oid: String,
    path: String,
}

fn is_safe_tree_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return false;
    }
    path.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn path_in_subdir(path: &str, subdir: Option<&str>) -> bool {
    match subdir {
        None => true,
        Some(sub) => path
            .strip_prefix(sub)
            .is_some_and(|rest| rest.starts_with('/')),
    }
}

fn is_skill_markdown_filename(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
}

fn parse_registry_ls_tree(
    raw: &[u8],
    subdir: Option<&str>,
) -> (Vec<RegistryTreeEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    for record in raw.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(record) else {
            warnings.push("skipped non-UTF-8 git tree entry".to_string());
            continue;
        };
        let Some((meta, path)) = text.split_once('\t') else {
            continue;
        };
        let mut meta_parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(oid)) =
            (meta_parts.next(), meta_parts.next(), meta_parts.next())
        else {
            continue;
        };

        if !is_safe_tree_path(path) {
            if is_skill_markdown_filename(path) {
                warnings.push(format!("{path}: skipped unsafe path"));
            }
            continue;
        }
        if !path_in_subdir(path, subdir) {
            continue;
        }

        // Report skipped gitlinks/symlinks that look like SKILL.md (or any gitlink under the scope).
        if mode == "120000" {
            if is_skill_markdown_filename(path) {
                warnings.push(format!("{path}: skipped symlink (mode 120000)"));
            }
            continue;
        }
        if mode == "160000" {
            warnings.push(format!("{path}: skipped gitlink/submodule (mode 160000)"));
            continue;
        }

        if !is_skill_markdown_filename(path) {
            continue;
        }
        if kind != "blob" || (mode != "100644" && mode != "100755") {
            warnings.push(format!(
                "{path}: skipped non-regular file (mode {mode}, kind {kind})"
            ));
            continue;
        }
        if !is_full_commit_sha(oid) {
            warnings.push(format!("{path}: skipped invalid git blob oid"));
            continue;
        }
        entries.push(RegistryTreeEntry {
            oid: oid.to_ascii_lowercase(),
            path: path.to_string(),
        });
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path));
    if entries.len() > MAX_SKILLS_PER_REGISTRY {
        warnings.push(format!(
            "registry contains {} SKILL.md files; truncated to {MAX_SKILLS_PER_REGISTRY}",
            entries.len()
        ));
        entries.truncate(MAX_SKILLS_PER_REGISTRY);
    }

    (entries, warnings)
}

async fn load_single_registry_skill(
    mirror: &Path,
    registry_id: &str,
    project_slug: &str,
    created_by: Option<&str>,
    entry: RegistryTreeEntry,
) -> Result<ProjectSkill, String> {
    let size_bytes = run_git_bounded(mirror, &["cat-file", "-s", &entry.oid], 64)
        .await
        .map_err(|err| format!("unreadable blob size ({err})"))?;
    let blob_size = String::from_utf8_lossy(&size_bytes)
        .trim()
        .parse::<usize>()
        .map_err(|_| "invalid blob size".to_string())?;
    if blob_size > MAX_SKILL_FILE_BYTES {
        return Err(format!(
            "exceeds {MAX_SKILL_FILE_BYTES}-byte limit ({blob_size} bytes)"
        ));
    }

    let blob_bytes = run_git_bounded(
        mirror,
        &["cat-file", "blob", &entry.oid],
        MAX_SKILL_FILE_BYTES,
    )
    .await
    .map_err(|err| format!("unreadable blob ({err})"))?;
    let raw_text = String::from_utf8(blob_bytes).map_err(|_| "not valid UTF-8".to_string())?;

    let spec = parse_skill_markdown(&raw_text, Some(&entry.path))
        .map_err(|err| format!("invalid SKILL.md ({err})"))?;

    Ok(ProjectSkill {
        id: format!("ext:{registry_id}:{}", entry.path),
        project_slug: project_slug.to_string(),
        name: spec.name,
        description: spec.description,
        modes: spec.modes,
        body: spec.body,
        enabled: spec.enabled,
        source: SkillSource::ExternalRegistry,
        path: Some(entry.path),
        created_by: created_by.map(ToString::to_string),
        created_at: None,
        updated_at: None,
        activation: spec.activation,
        triggers: spec.triggers,
        evals: spec.evals,
        intent_hash: spec.intent_hash,
        overridden_disabled: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_mirror_registry_ids() {
        assert_eq!(
            validate_registry_id_for_mirror("reg-01_abc").expect("valid"),
            "reg-01_abc"
        );
        for bad in ["", "../escape", "a/b", "a\\b", "reg.git", "bad id", "a\0b"] {
            assert!(
                validate_registry_id_for_mirror(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn ls_tree_parser_rejects_symlinks_gitlinks_traversal_and_non_skills() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let raw = format!(
            "100644 blob {oid}\tpacks/rust/SKILL.md\0\
             120000 blob {oid}\tpacks/evil/SKILL.md\0\
             160000 commit {oid}\tpacks/submod\0\
             100644 blob {oid}\tpacks/../escape/SKILL.md\0\
             100644 blob {oid}\tpacks/rust/README.md\0\
             100755 blob {oid}\tother/SKILL.md\0"
        );
        let (entries, warnings) = parse_registry_ls_tree(raw.as_bytes(), Some("packs"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "packs/rust/SKILL.md");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("symlink") && w.contains("packs/evil/SKILL.md"))
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("gitlink") && w.contains("packs/submod"))
        );
        assert!(warnings.iter().any(|w| w.contains("unsafe path")));
    }
}
