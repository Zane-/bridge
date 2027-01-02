//! Hub-side `bridge_git_push` and `bridge_pr_create` MCP tools.
//!
//! Dispatched `worktree_edit` sessions often run inside OS sandboxes without outbound SSH/HTTPS
//! access. These tools let agents push their own `bridge/<agent>/*` branch and open GitHub pull
//! requests via the Hub while enforcing strict server-side boundaries:
//! - Only `bridge/<owner>/<slug>` branches are accepted (never `main`, `master`, `refs/*`, or
//!   refspec smuggling like `bridge/a/b:main`).
//! - Non-admin callers may only push or open PRs from branches under `bridge/<caller.agent_id>/`.
//! - Pushes are always non-force, non-`--no-verify`, explicit `refs/heads/<b>:refs/heads/<b>`.
//! - `read_review_reply` dispatched sessions are blocked at the MCP permission gate.

use bridge_core::{
    AuthorModelPatch, BridgeError, BridgeResult, CreateItem, ItemKind, ItemStatus, Priority,
    UpdateItem, WorkItem,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::{CreatePullRequestSpec, CreatedPullRequest};
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

#[derive(Debug, Deserialize)]
struct GitPushArgs {
    #[serde(alias = "project_slug")]
    project: String,
    branch: String,
    #[serde(default)]
    expected_head_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitBranchArgs {
    #[serde(alias = "project_slug")]
    project: String,
    branch: String,
    #[serde(default)]
    base: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PrCreateArgs {
    #[serde(alias = "project_slug")]
    project: String,
    #[serde(alias = "branch")]
    head: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default = "default_true")]
    draft: bool,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

fn is_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validates a `bridge/<owner>/<slug>` branch name and enforces that non-admin callers only act
/// on branches under their own `bridge/<caller.agent_id>/` namespace.
pub(crate) fn validate_agent_owned_bridge_branch(
    raw_branch: &str,
    caller: &McpCaller,
) -> BridgeResult<String> {
    let branch = require_non_empty("branch", raw_branch)?;
    if branch.len() > 200
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.starts_with('.')
        || branch.ends_with('.')
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || !branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(BridgeError::InvalidInput(format!(
            "invalid branch name '{branch}'"
        )));
    }

    let parts: Vec<&str> = branch.split('/').collect();
    if parts.len() < 3
        || parts[0] != "bridge"
        || parts.iter().any(|seg| {
            seg.is_empty()
                || *seg == "."
                || *seg == ".."
                || std::path::Path::new(seg)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        })
    {
        return Err(BridgeError::InvalidInput(format!(
            "branch '{branch}' must use the format 'bridge/<agent_id>/<name>'"
        )));
    }

    if !caller.role.is_admin() && !parts[1].eq_ignore_ascii_case(caller.agent_id.trim()) {
        return Err(BridgeError::Forbidden);
    }

    Ok(branch)
}

pub(crate) async fn handle_git_push(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GitPushArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project", &args.project)?;
    let branch = validate_agent_owned_bridge_branch(&args.branch, caller)?;
    let expected_sha = match args
        .expected_head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(sha) => {
            let lower = sha.to_ascii_lowercase();
            if !is_full_sha(&lower) {
                return Err(BridgeError::InvalidInput(
                    "expected_head_sha must be a full 40-character commit SHA".to_string(),
                ));
            }
            Some(lower)
        }
        None => None,
    };

    let project = state
        .store
        .get_project(&project_slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;

    // Recorded before acting, so a push that half succeeds is still held for a human.
    state
        .store
        .note_delegated_branch(&project.slug, &branch, caller.session())
        .await?;
    let pushed = state
        .hooks
        .push_git_branch(&project.slug, &branch, expected_sha.as_deref())
        .await?;

    Ok(json!({
        "pushed": true,
        "project_slug": pushed.project_slug,
        "branch": pushed.branch,
        "head_sha": pushed.head_sha,
        "remote": pushed.remote,
    }))
}

pub(crate) async fn handle_git_branch(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GitBranchArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project", &args.project)?;
    let branch = validate_agent_owned_bridge_branch(&args.branch, caller)?;

    let project = state
        .store
        .get_project(&project_slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;

    let base = args
        .base
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let d = project.default_branch.trim();
                if d.is_empty() {
                    "main".to_string()
                } else {
                    d.to_string()
                }
            },
            ToString::to_string,
        );

    state
        .store
        .note_delegated_branch(&project.slug, &branch, caller.session())
        .await?;
    let created = state
        .hooks
        .create_git_branch(&project.slug, &branch, &base)
        .await?;

    Ok(json!({
        "created": true,
        "project_slug": created.project_slug,
        "branch": created.branch,
        "base": created.base,
        "base_sha": created.base_sha,
        "next_step": format!("git checkout {}", created.branch),
    }))
}

async fn lookup_project_item(
    state: &McpState,
    project_slug: &str,
    raw_id: Option<&str>,
    label: &str,
) -> BridgeResult<Option<WorkItem>> {
    let Some(trimmed) = raw_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let item = state
        .store
        .get_item(trimmed)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("{label} '{trimmed}'")))?;
    if item.project_slug != project_slug {
        return Err(BridgeError::InvalidInput(format!(
            "{label} '{}' belongs to project '{}', not '{project_slug}'",
            item.id, item.project_slug
        )));
    }
    Ok(Some(item))
}

pub(crate) async fn handle_pr_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: PrCreateArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project", &args.project)?;
    let head = validate_agent_owned_bridge_branch(&args.head, caller)?;
    let title = require_non_empty("title", &args.title)?;

    let project = state
        .store
        .get_project(&project_slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;

    let base = args
        .base
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let d = project.default_branch.trim();
                if d.is_empty() {
                    "main".to_string()
                } else {
                    d.to_string()
                }
            },
            ToString::to_string,
        );

    let item_to_link =
        lookup_project_item(state, &project.slug, args.item_id.as_deref(), "work item").await?;
    let parent_to_link = lookup_project_item(
        state,
        &project.slug,
        args.parent_id.as_deref(),
        "parent work item",
    )
    .await?
    .map(|item| item.id);

    state
        .store
        .note_delegated_branch(&project.slug, &head, caller.session())
        .await?;
    let pr = state
        .hooks
        .create_github_pr(
            &project.slug,
            CreatePullRequestSpec {
                head: head.clone(),
                base,
                title: title.clone(),
                body: args.body.clone(),
                draft: args.draft,
            },
        )
        .await?;

    // The item tracking the PR may not be one the caller named (multi-PR tasks get a new one),
    // so remember what the PR was opened for.
    let mut task_refs = pr.task_refs.clone();
    task_refs.extend(item_to_link.iter().map(|item| item.id.clone()));
    task_refs.extend(parent_to_link.clone());
    state
        .store
        .record_pr_task_refs(&project.slug, pr.pr_number, &task_refs)
        .await?;

    let item_updated = link_or_seed_pr_item(
        state,
        caller,
        &project.slug,
        item_to_link,
        parent_to_link,
        &pr,
        title,
        args.body,
    )
    .await?;

    let _ = state
        .hooks
        .sync_github(&project.slug, Some(vec![pr.pr_number]))
        .await;

    Ok(json!({
        "repo": pr.repo,
        "pr_number": pr.pr_number,
        "pr_url": pr.url,
        "head": pr.head,
        "base": pr.base,
        "head_sha": pr.head_sha,
        "is_draft": pr.is_draft,
        "created": pr.created,
        "item_updated": item_updated,
    }))
}

/// Resolves the caller's authoritative model for PR creation: the admin-bound token model
/// strictly wins when present; for legacy/unbound tokens, falls back to the caller's registered
/// presence model in `agents` so PR items aren't silently seeded with `author_model = None`.
async fn resolve_caller_author_model(
    state: &McpState,
    caller: &McpCaller,
) -> BridgeResult<Option<String>> {
    if let Some(bound) = caller.effective_model(&caller.agent_id, None) {
        return Ok(Some(bound));
    }
    let registered = state
        .store
        .get_agent(&caller.agent_id)
        .await?
        .map(|agent| agent.model.trim().to_string())
        .filter(|model| !model.is_empty());
    Ok(caller.effective_model(&caller.agent_id, registered))
}

/// Computes server-side `(author_id, author_model)` updates when attaching a PR to an existing
/// work item:
/// - On first PR attachment (`item.pr_number.is_none()`), attributes the PR to the verified caller
///   who owns the PR branch (`bridge/<caller.agent_id>/*`) so tasks/bugs filed by a human or
///   another agent don't misattribute the PR (which would either block cross-model review by the
///   filer or let the PR author bypass self-review checks).
/// - On idempotent retries for the same PR, keeps `author_id` immutable and only backfills a
///   missing `author_model`.
fn pr_author_patch(
    item: &WorkItem,
    caller: &McpCaller,
    resolved_author_model: Option<String>,
) -> (Option<String>, AuthorModelPatch) {
    if item.pr_number.is_none() {
        let model_patch =
            resolved_author_model.map_or(AuthorModelPatch::Clear, AuthorModelPatch::Set);
        return (Some(caller.agent_id.clone()), model_patch);
    }
    let can_backfill =
        !caller.role.is_admin() || caller.agent_id.eq_ignore_ascii_case(&item.author_id);
    let missing_model = item
        .author_model
        .as_deref()
        .is_none_or(|m| m.trim().is_empty());
    let model_patch = if can_backfill && missing_model {
        resolved_author_model.map_or(AuthorModelPatch::Unchanged, AuthorModelPatch::Set)
    } else {
        AuthorModelPatch::Unchanged
    };
    (None, model_patch)
}

#[allow(clippy::too_many_arguments)]
async fn link_or_seed_pr_item(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
    item_to_link: Option<WorkItem>,
    explicit_parent_id: Option<String>,
    pr: &CreatedPullRequest,
    title: String,
    body: String,
) -> BridgeResult<bool> {
    let mut seed_parent_id = explicit_parent_id;
    let resolved_author_model = resolve_caller_author_model(state, caller).await?;

    if let Some(item) = item_to_link {
        // If this task already tracks a DIFFERENT PR (multi-PR task), keep the original link
        // intact and create a child `ItemKind::Pr` linked under this parent instead of overwriting.
        let tracks_other_pr = item
            .pr_number
            .is_some_and(|existing_pr| existing_pr != pr.pr_number);
        if tracks_other_pr {
            seed_parent_id = item.parent_id.or(Some(item.id));
        } else {
            let next_status = if !pr.is_draft
                && matches!(
                    item.status,
                    ItemStatus::Backlog | ItemStatus::Ready | ItemStatus::InProgress
                ) {
                Some(ItemStatus::InReview)
            } else {
                None
            };
            let (author_id, author_model) = pr_author_patch(&item, caller, resolved_author_model);
            let patch = UpdateItem {
                status: next_status,
                pr_number: Some(pr.pr_number),
                pr_url: Some(pr.url.clone()),
                branch: Some(pr.head.clone()),
                head_sha: (!pr.head_sha.is_empty()).then(|| pr.head_sha.clone()),
                is_draft: Some(pr.is_draft),
                author_id,
                author_model,
                // The hub just got these fields from GitHub, so they may go on an item that
                // mirrors a task file, which can't otherwise be edited in Bridge.
                from_github_sync: item.external_readonly,
                ..Default::default()
            };
            let _ = state.store.update_item(&item.id, patch).await?;
            return Ok(true);
        }
    }

    if let Some(existing) = state
        .store
        .find_item_by_pr(project_slug, pr.pr_number)
        .await?
    {
        return sync_existing_pr_draft_state(state, &existing, pr).await;
    }

    // Pre-seed the PR work item with the verified token-bound caller identity (falling back to
    // the caller's registered agent model when unbound) so GitHub sync updates it in place
    // instead of creating a placeholder `"github"` / `"Unknown"` author or leaving `author_model`
    // unset for cross-model auto-merge checks.
    let author_id = caller.agent_id.clone();
    let initial_status = if pr.is_draft {
        ItemStatus::InProgress
    } else {
        ItemStatus::InReview
    };
    let _ = state
        .store
        .create_item(CreateItem {
            project_slug: project_slug.to_string(),
            external_id: Some(format!("GH-{}", pr.pr_number)),
            title,
            kind: ItemKind::Pr,
            status: Some(initial_status),
            priority: Priority::P2,
            description: body,
            author_id,
            author_model: resolved_author_model,
            pr_number: Some(pr.pr_number),
            pr_url: (!pr.url.is_empty()).then(|| pr.url.clone()),
            branch: Some(pr.head.clone()),
            head_sha: (!pr.head_sha.is_empty()).then(|| pr.head_sha.clone()),
            checks_status: None,
            is_draft: pr.is_draft,
            is_fork: false,
            parent_id: seed_parent_id,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    Ok(true)
}

async fn sync_existing_pr_draft_state(
    state: &McpState,
    existing: &WorkItem,
    pr: &CreatedPullRequest,
) -> BridgeResult<bool> {
    if existing.is_draft == pr.is_draft {
        return Ok(false);
    }
    let next_status = if !pr.is_draft
        && matches!(
            existing.status,
            ItemStatus::Backlog | ItemStatus::Ready | ItemStatus::InProgress
        ) {
        Some(ItemStatus::InReview)
    } else {
        None
    };
    let _ = state
        .store
        .update_item(
            &existing.id,
            UpdateItem {
                status: next_status,
                head_sha: (!pr.head_sha.is_empty()).then(|| pr.head_sha.clone()),
                is_draft: Some(pr.is_draft),
                from_github_sync: existing.external_readonly,
                ..Default::default()
            },
        )
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use bridge_core::AgentRole;

    use super::*;

    fn caller(id: &str, role: AgentRole) -> McpCaller {
        McpCaller {
            agent_id: id.to_string(),
            role,
            model: None,
            member: None,
            held_to: None,
            call: None,
            dispatched: true,
            dispatched_profile: Some(bridge_core::PermissionProfile::WorktreeEdit),
            dispatched_run_id: None,
            mcp_session_id: None,
        }
    }

    #[test]
    fn enforces_bridge_agent_namespace_for_branch_creation() {
        let opus = caller("opus-mac", AgentRole::Agent);
        let admin = caller("zane", AgentRole::Admin);

        assert_eq!(
            validate_agent_owned_bridge_branch("bridge/opus-mac/fresh-feature", &opus).unwrap(),
            "bridge/opus-mac/fresh-feature"
        );
        // Cross-agent branch creation is forbidden for non-admins.
        assert!(matches!(
            validate_agent_owned_bridge_branch("bridge/neon-mac/fresh-feature", &opus),
            Err(BridgeError::Forbidden)
        ));
        // Main, master, traversal, refspec smuggling, and .lock are always rejected.
        for bad in [
            "main",
            "master",
            "bridge/opus-mac/../main",
            "bridge/opus-mac/a:main",
            "bridge/opus-mac/bad.lock",
            "-flag",
        ] {
            assert!(
                validate_agent_owned_bridge_branch(bad, &opus).is_err(),
                "expected rejection for '{bad}'"
            );
        }
        // Admins may manage any valid bridge/<owner>/<slug> namespace.
        assert_eq!(
            validate_agent_owned_bridge_branch("bridge/opus-mac/fresh-feature", &admin).unwrap(),
            "bridge/opus-mac/fresh-feature"
        );
    }
}
