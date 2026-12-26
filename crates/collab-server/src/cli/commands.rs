//! Non-server CLI subcommands: `mcp-stdio`, `token`, `project`, `sync-github`, `config-snippet`, `doctor`.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use collab_bridges::GitHubBridge;
use collab_core::{AgentRole, CollabStore, CreateToken, UpsertProject};
use collab_store::SqliteStore;

use crate::cli::{
    ConfigSnippetArgs, DoctorArgs, McpStdioArgs, ProjectCmd, SyncGitHubArgs, TokenCmd,
};
use crate::hooks::check_gh_available;
use crate::snippets::build_config_snippets;

pub(super) async fn run_mcp_stdio(args: McpStdioArgs) -> Result<()> {
    let token = std::env::var(&args.token_env)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    collab_mcp::run_stdio_bridge(args.hub, token).await?;
    Ok(())
}

pub(super) async fn run_token(action: TokenCmd) -> Result<()> {
    match action {
        TokenCmd::Create {
            agent,
            role,
            name,
            db,
        } => {
            let parsed_role = AgentRole::from_str(&role)?;
            let label = name.unwrap_or_else(|| format!("{agent}-{parsed_role}"));
            let store = open_store(&db)?;
            let created = store
                .create_token(CreateToken {
                    name: label,
                    agent_id: agent,
                    role: parsed_role,
                })
                .await?;
            println!("Token created (save this secret now — it will not be shown again):");
            println!("  id:      {}", created.record.id);
            println!("  name:    {}", created.record.name);
            println!("  agent:   {}", created.record.agent_id);
            println!("  role:    {}", created.record.role);
            println!("  prefix:  {}", created.record.token_prefix);
            println!("  token:   {}", created.plaintext);
        }
        TokenCmd::List { db } => {
            let store = open_store(&db)?;
            let tokens = store.list_tokens().await?;
            if tokens.is_empty() {
                println!("No tokens found.");
                return Ok(());
            }
            for tok in tokens {
                let status = tok
                    .revoked_at
                    .as_deref()
                    .map_or_else(|| "active".to_string(), |ts| format!("revoked({ts})"));
                println!(
                    "{}  agent={}  role={}  prefix={}  name=\"{}\"  status={}",
                    tok.id, tok.agent_id, tok.role, tok.token_prefix, tok.name, status
                );
            }
        }
        TokenCmd::Revoke { id, db } => {
            let store = open_store(&db)?;
            let revoked = store.revoke_token(&id).await?;
            println!(
                "Revoked token {} (prefix={}, agent={}) at {}",
                revoked.id,
                revoked.token_prefix,
                revoked.agent_id,
                revoked.revoked_at.as_deref().unwrap_or("now")
            );
        }
    }
    Ok(())
}

pub(super) async fn run_project(action: ProjectCmd) -> Result<()> {
    match action {
        ProjectCmd::Upsert {
            slug,
            name,
            goal,
            repo,
            default_branch,
            codepaths,
            conventions,
            discord_channel_id,
            db,
        } => {
            let store = open_store(&db)?;
            let codepaths = if codepaths.is_empty() {
                None
            } else {
                Some(codepaths)
            };
            let project = store
                .upsert_project(UpsertProject {
                    slug,
                    name,
                    repo,
                    default_branch,
                    goal,
                    codepaths,
                    conventions,
                    discord_channel_id,
                })
                .await?;
            println!("{}", serde_json::to_string_pretty(&project)?);
        }
        ProjectCmd::List { db } => {
            let store = open_store(&db)?;
            let projects = store.list_projects().await?;
            if projects.is_empty() {
                println!("No projects found.");
                return Ok(());
            }
            for proj in projects {
                println!(
                    "{}  name=\"{}\"  repo={}  branch={}",
                    proj.slug,
                    proj.name,
                    proj.repo.as_deref().unwrap_or("-"),
                    proj.default_branch
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn run_sync_github(args: SyncGitHubArgs) -> Result<()> {
    let store = Arc::new(open_store(&args.db)?);
    let repo = if let Some(r) = args
        .repo
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        r
    } else {
        let project = store
            .get_project(&args.project)
            .await?
            .ok_or_else(|| anyhow::anyhow!("project '{}' not found", args.project))?;
        project
            .repo
            .filter(|r| !r.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "project '{}' has no configured repo; pass --repo <owner/repo>",
                    args.project
                )
            })?
    };

    let pr_slice = (!args.pr_numbers.is_empty()).then_some(args.pr_numbers.as_slice());
    let bridge = GitHubBridge::with_system_gh(store);
    let report = bridge.sync_open_prs(&args.project, &repo, pr_slice).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub(super) fn run_config_snippet(args: &ConfigSnippetArgs) {
    let response = build_config_snippets(
        &args.hub_url,
        Some(&args.project),
        args.token_placeholder.as_deref(),
    );
    for snippet in response.snippets {
        println!("=== {} ({}) ===", snippet.title, snippet.language);
        println!("{}", snippet.description);
        println!("{}\n", snippet.code);
    }
}

pub(super) async fn run_doctor(args: DoctorArgs) -> Result<()> {
    println!("Collab Doctor");
    println!("  database:   {}", args.db.display());

    let store = open_store(&args.db)?;
    let tokens = store.list_tokens().await?;
    let active_tokens = tokens.iter().filter(|t| t.revoked_at.is_none()).count();
    let revoked_tokens = tokens.len().saturating_sub(active_tokens);
    let projects = store.list_projects().await?;

    println!("  db_status:  ok");
    println!("  tokens:     {active_tokens} active, {revoked_tokens} revoked");
    println!("  projects:   {}", projects.len());

    match check_gh_available().await {
        Some(ver) => println!("  gh_cli:     available ({ver})"),
        None => println!("  gh_cli:     not found on PATH"),
    }

    let env_name = args.discord_token_env.trim();
    let discord_present = std::env::var(env_name).is_ok_and(|v| !v.trim().is_empty());
    println!(
        "  discord:    {}={}",
        env_name,
        if discord_present {
            "set (redacted)"
        } else {
            "not set"
        }
    );

    if active_tokens == 0 {
        println!();
        println!(
            "Hint: mint an admin token before starting `collab serve`:\n  \
             collab token create --agent zane --role admin --name local-admin --db {}",
            args.db.display()
        );
    }

    Ok(())
}

fn open_store(db: &Path) -> Result<SqliteStore> {
    if db.as_os_str().is_empty() {
        bail!("database path must not be empty");
    }
    SqliteStore::open(db).with_context(|| format!("failed to open SQLite DB '{}'", db.display()))
}
