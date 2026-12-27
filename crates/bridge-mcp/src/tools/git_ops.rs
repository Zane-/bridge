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

use bridge_core::{BridgeError, BridgeResult, ItemStatus, UpdateItem};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::CreatePullRequestSpec;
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

    let item_to_link = if let Some(ref raw_item_id) = args.item_id {
        let trimmed = raw_item_id.trim();
        if trimmed.is_empty() {
            None
        } else {
            let item = state
                .store
                .get_item(trimmed)
                .await?
                .ok_or_else(|| BridgeError::NotFound(format!("work item '{trimmed}'")))?;
            if item.project_slug != project.slug {
                return Err(BridgeError::InvalidInput(format!(
                    "work item '{}' belongs to project '{}', not '{}'",
                    item.id, item.project_slug, project.slug
                )));
            }
            Some(item)
        }
    } else {
        None
    };

    let pr = state
        .hooks
        .create_github_pr(
            &project.slug,
            CreatePullRequestSpec {
                head,
                base,
                title,
                body: args.body,
                draft: args.draft,
            },
        )
        .await?;

    let mut item_updated = false;
    if let Some(item) = item_to_link {
        let next_status = if !pr.is_draft
            && matches!(
                item.status,
                ItemStatus::Backlog | ItemStatus::Ready | ItemStatus::InProgress
            ) {
            Some(ItemStatus::InReview)
        } else {
            None
        };
        let patch = UpdateItem {
            status: next_status,
            pr_number: Some(pr.pr_number),
            pr_url: Some(pr.url.clone()),
            branch: Some(pr.head.clone()),
            head_sha: (!pr.head_sha.is_empty()).then(|| pr.head_sha.clone()),
            is_draft: Some(pr.is_draft),
            ..Default::default()
        };
        let _ = state.store.update_item(&item.id, patch).await?;
        item_updated = true;
    }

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

#[cfg(test)]
mod tests {
    use bridge_core::AgentRole;

    use super::*;

    fn caller(id: &str, role: AgentRole) -> McpCaller {
        McpCaller {
            agent_id: id.to_string(),
            role,
            model: None,
            dispatched: true,
            dispatched_profile: Some(bridge_core::PermissionProfile::WorktreeEdit),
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
