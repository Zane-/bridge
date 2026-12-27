//! Non-server CLI subcommands: `mcp-stdio`, `token`, `project`, `sync-github`, `config-snippet`, `doctor`.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use bridge_connectors::GitHubBridge;
use bridge_core::{AgentRole, BridgeStore, CreateToken, UpsertProject, redact_webhook_url};
use bridge_dispatch::{DispatchConfig, DispatcherRunner, RunOptions, starter_config_toml};
use bridge_store::SqliteStore;

use crate::cli::{
    CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_FALLBACK_DISCORD_TOKEN_ENV, ConfigSnippetArgs, DispatchArgs,
    DoctorArgs, McpStdioArgs, ProjectCmd, SyncGitHubArgs, TokenCmd, default_dispatch_config_path,
    resolve_db_path, resolve_discord_bot_token, resolve_hub_url, resolve_project_slug,
};
use crate::hooks::check_gh_available;
use crate::snippets::build_config_snippets;

pub(super) async fn run_mcp_stdio(args: McpStdioArgs) -> Result<()> {
    let hub = resolve_hub_url(args.hub.as_deref());
    let token = std::env::var(&args.token_env)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    bridge_mcp::run_stdio_bridge(hub, token).await?;
    Ok(())
}

pub(super) async fn run_token(action: TokenCmd) -> Result<()> {
    match action {
        TokenCmd::Create {
            agent,
            role,
            name,
            model,
            db,
        } => {
            let db_path = resolve_db_path(db.as_deref());
            let parsed_role = AgentRole::from_str(&role)?;
            let label = name.unwrap_or_else(|| format!("{agent}-{parsed_role}"));
            let store = open_store(&db_path)?;
            let created = store
                .create_token(CreateToken {
                    name: label,
                    agent_id: agent,
                    role: parsed_role,
                    model,
                })
                .await?;
            println!("Token created (save this secret now — it will not be shown again):");
            println!("  id:      {}", created.record.id);
            println!("  name:    {}", created.record.name);
            println!("  agent:   {}", created.record.agent_id);
            println!("  role:    {}", created.record.role);
            if let Some(model) = created.record.model.as_deref() {
                println!("  model:   {model}");
            }
            println!("  prefix:  {}", created.record.token_prefix);
            println!("  token:   {}", created.plaintext);
        }
        TokenCmd::List { db } => {
            let db_path = resolve_db_path(db.as_deref());
            let store = open_store(&db_path)?;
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
                    "{}  agent={}  role={}  model={}  prefix={}  name=\"{}\"  status={}",
                    tok.id,
                    tok.agent_id,
                    tok.role,
                    tok.model.as_deref().unwrap_or("-"),
                    tok.token_prefix,
                    tok.name,
                    status
                );
            }
        }
        TokenCmd::Revoke { id, db } => {
            let db_path = resolve_db_path(db.as_deref());
            let store = open_store(&db_path)?;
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
        ProjectCmd::Upsert(args) => {
            let args = *args;
            let db_path = resolve_db_path(args.db.as_deref());
            let store = open_store(&db_path)?;
            let codepaths = if args.codepaths.is_empty() {
                None
            } else {
                Some(args.codepaths)
            };
            let mut project = store
                .upsert_project(UpsertProject {
                    slug: args.slug,
                    name: args.name,
                    repo: args.repo,
                    default_branch: args.default_branch,
                    goal: args.goal,
                    codepaths,
                    conventions: args.conventions,
                    discord_channel_id: args.discord_channel_id,
                    discord_webhook_url: args.discord_webhook_url,
                })
                .await?;
            // Never echo webhook secret tokens to stdout/logs.
            project.discord_webhook_url = project
                .discord_webhook_url
                .as_deref()
                .map(redact_webhook_url);
            println!("{}", serde_json::to_string_pretty(&project)?);
        }
        ProjectCmd::List { db } => {
            let db_path = resolve_db_path(db.as_deref());
            let store = open_store(&db_path)?;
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
    let project_slug = resolve_project_slug(args.project.as_deref())
        .ok_or_else(|| anyhow::anyhow!("--project (or BRIDGE_PROJECT) is required"))?;
    let db_path = resolve_db_path(args.db.as_deref());
    let store = Arc::new(open_store(&db_path)?);
    let repo = if let Some(r) = args
        .repo
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        r
    } else {
        let project = store
            .get_project(&project_slug)
            .await?
            .ok_or_else(|| anyhow::anyhow!("project '{project_slug}' not found"))?;
        project
            .repo
            .filter(|r| !r.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "project '{project_slug}' has no configured repo; pass --repo <owner/repo>"
                )
            })?
    };

    let pr_slice = (!args.pr_numbers.is_empty()).then_some(args.pr_numbers.as_slice());
    let bridge = GitHubBridge::with_system_gh(store);
    let report = bridge.sync_open_prs(&project_slug, &repo, pr_slice).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub(super) fn run_config_snippet(args: &ConfigSnippetArgs) {
    let hub_url = resolve_hub_url(args.hub_url.as_deref());
    let project = resolve_project_slug(args.project.as_deref());
    let response = build_config_snippets(
        &hub_url,
        project.as_deref(),
        args.token_placeholder.as_deref(),
    );
    for snippet in response.snippets {
        println!("=== {} ({}) ===", snippet.title, snippet.language);
        println!("{}", snippet.description);
        println!("{}\n", snippet.code);
    }
}

pub(super) async fn run_doctor(args: DoctorArgs) -> Result<()> {
    let db_path = resolve_db_path(args.db.as_deref());
    println!("Bridge Doctor");
    println!("  database:   {}", db_path.display());

    let store = open_store(&db_path)?;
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
    match resolve_discord_bot_token(env_name) {
        Some((resolved_env, _)) => println!("  discord:    {resolved_env}=set (redacted)"),
        None if env_name == CLI_DEFAULT_DISCORD_TOKEN_ENV => println!(
            "  discord:    {CLI_DEFAULT_DISCORD_TOKEN_ENV} / {CLI_FALLBACK_DISCORD_TOKEN_ENV}=not set"
        ),
        None => println!("  discord:    {env_name}=not set"),
    }

    if active_tokens == 0 {
        println!();
        println!(
            "Hint: mint an admin token before starting `bridge serve`:\n  \
             bridge token create --agent alice --role admin --name local-admin --db {}",
            db_path.display()
        );
    }

    Ok(())
}

pub(super) async fn run_dispatch(args: DispatchArgs) -> Result<()> {
    let config_path = args.config.unwrap_or_else(default_dispatch_config_path);

    if args.init_config {
        if config_path.exists() {
            bail!(
                "refusing to overwrite existing dispatch config at '{}'; remove it or pass a different --config path",
                config_path.display()
            );
        }
        if let Some(parent) = config_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("create parent directory for '{}'", config_path.display())
            })?;
        }
        std::fs::write(&config_path, starter_config_toml()).with_context(|| {
            format!("write starter dispatch config '{}'", config_path.display())
        })?;
        println!(
            "Wrote disabled starter dispatch config to {}",
            config_path.display()
        );
        println!(
            "Next: inspect it, run `bridge dispatch --config {} --dry-run --once`, and opt in explicitly.",
            config_path.display()
        );
        return Ok(());
    }

    let config = DispatchConfig::load(&config_path)?;
    let runner = DispatcherRunner::from_config(config, args.dry_run, &BTreeMap::new())?;
    let stats = runner
        .run(RunOptions {
            dry_run: args.dry_run,
            once: args.once,
            since_seq: args.since_seq,
        })
        .await?;
    if args.once || args.dry_run {
        println!(
            "dispatch complete: dispatched={} skipped={} coalesced={}",
            stats.dispatched, stats.skipped, stats.coalesced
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
