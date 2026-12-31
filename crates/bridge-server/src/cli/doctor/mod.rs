//! `bridge doctor`: will agents run if you walk away now?
//!
//! Checks the database, `dispatch.toml`, tokens, project folders, the running hub and its
//! dispatcher, agent CLI sign-ins, push and voice calls. Every problem is one plain line, and any failure makes
//! the command exit non-zero. It starts no agent turns and never prints a secret.

mod agent_cli;
mod hub;
mod push;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
mod voice;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, bail};
use bridge_core::{
    AgentDispatchSettings, AgentRole, BridgeStore, PermissionProfile, ProjectDispatchSettings,
    TokenRecord, now_utc,
};
use bridge_dispatch::{
    AgentDispatchConfig, DispatchConfig, EffectiveProjectPolicy, effective_agent_config,
};
use bridge_store::SqliteStore;
use jiff::Timestamp;

use crate::cli::{
    CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_FALLBACK_DISCORD_TOKEN_ENV, DoctorArgs, ENV_BRIDGE_TOKEN,
    default_dispatch_config_path, non_empty_env, resolve_db_path, resolve_discord_bot_token,
    resolve_hub_url,
};
use crate::hooks::check_gh_available;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    /// Worth knowing, but agents still run.
    Warn,
    /// Agents, or a push or calls you rely on, will not work.
    Fail,
}

/// Everything found, in the order it was checked.
#[derive(Debug, Default)]
struct Report {
    lines: Vec<(Level, &'static str, String)>,
}

impl Report {
    fn ok(&mut self, area: &'static str, text: impl Into<String>) {
        self.lines.push((Level::Ok, area, text.into()));
    }

    fn warn(&mut self, area: &'static str, text: impl Into<String>) {
        self.lines.push((Level::Warn, area, text.into()));
    }

    fn fail(&mut self, area: &'static str, text: impl Into<String>) {
        self.lines.push((Level::Fail, area, text.into()));
    }

    fn failures(&self) -> usize {
        self.lines
            .iter()
            .filter(|(level, ..)| *level == Level::Fail)
            .count()
    }

    fn print(&self) {
        for (level, area, text) in &self.lines {
            let mark = match level {
                Level::Ok => "ok",
                Level::Warn => "warn",
                Level::Fail => "FAIL",
            };
            println!("  {mark:<5} {area:<11} {text}");
        }
    }
}

/// A bearer token the dispatcher signs in with, and the record it belongs to when known.
struct SignIn {
    plaintext: String,
    record: Option<TokenRecord>,
}

pub(super) async fn run_doctor(args: DoctorArgs) -> Result<()> {
    println!("Bridge Doctor");
    let report = diagnose(&args, now_utc()).await;
    report.print();
    println!();
    match report.failures() {
        0 => {
            println!("No failures found.");
            Ok(())
        }
        1 => bail!("1 check failed, listed above as FAIL"),
        n => bail!("{n} checks failed, listed above as FAIL"),
    }
}

async fn diagnose(args: &DoctorArgs, now: Timestamp) -> Report {
    let mut report = Report::default();
    let db_path = resolve_db_path(args.db.as_deref());
    let store = check_database(&mut report, &db_path).await;

    let config_path = args
        .dispatch_config
        .clone()
        .unwrap_or_else(default_dispatch_config_path);
    let config = load_config(&mut report, &config_path);
    let hub_url = match (args.hub.as_deref(), config.as_ref()) {
        (None, Some(config)) => config.hub_url.clone(),
        (explicit, _) => resolve_hub_url(explicit),
    };

    let saved = match store.as_ref() {
        Some(store) => saved_settings(&mut report, store).await,
        None => Saved::default(),
    };
    let agents = config.as_ref().map_or_else(Vec::new, |config| {
        check_routing(&mut report, config, &saved)
    });
    let sign_ins = match config.as_ref() {
        Some(config) => check_tokens(&mut report, store.as_ref(), config, &agents).await,
        None => Vec::new(),
    };

    let target = hub::Target {
        url: &hub_url,
        config_path: &config_path,
        config: config.as_ref(),
        agents: &agents,
        sign_ins: &sign_ins,
        external_dispatcher: args.external_dispatcher,
        now,
    };
    hub::check(&mut report, store.as_ref(), &target).await;

    // A dispatcher you start yourself has your terminal's PATH, not the launcher's.
    let launcher_dir = db_path.parent().filter(|_| !args.external_dispatcher);
    agent_cli::check(&mut report, store.as_ref(), &agents, launcher_dir).await;
    check_connectors(&mut report, args).await;
    report
}

async fn check_database(report: &mut Report, path: &Path) -> Option<SqliteStore> {
    // Opening would create it, and an empty database looks healthy.
    if !path.is_file() {
        report.fail(
            "database",
            format!("there is no database at {}", path.display()),
        );
        return None;
    }
    let store = match SqliteStore::open(path) {
        Ok(store) => store,
        Err(err) => {
            report.fail("database", format!("cannot open {}: {err}", path.display()));
            return None;
        }
    };
    match (store.list_tokens().await, store.list_projects().await) {
        (Ok(tokens), Ok(projects)) => {
            let active = tokens.iter().filter(|t| t.revoked_at.is_none()).count();
            if active == 0 {
                report.fail(
                    "database",
                    format!(
                        "no active tokens, so nobody can sign in. Run `bridge token create --agent \
                         <you> --role admin --db {}`",
                        path.display()
                    ),
                );
            } else {
                report.ok(
                    "database",
                    format!(
                        "{} ({active} active tokens, {} projects)",
                        path.display(),
                        projects.len()
                    ),
                );
            }
            Some(store)
        }
        (Err(err), _) | (_, Err(err)) => {
            report.fail("database", format!("cannot read {}: {err}", path.display()));
            None
        }
    }
}

fn load_config(report: &mut Report, path: &Path) -> Option<DispatchConfig> {
    if !path.is_file() {
        report.fail(
            "config",
            format!(
                "there is no {}, so no agent is started automatically. Run `bridge dispatch \
                 --init-config` to create one",
                path.display()
            ),
        );
        return None;
    }
    match DispatchConfig::load(path) {
        Ok(config) => {
            if config.enabled {
                report.ok("config", path.display().to_string());
            } else {
                report.fail(
                    "config",
                    format!(
                        "auto-routing is off: {} has enabled = false at the top",
                        path.display()
                    ),
                );
            }
            Some(config)
        }
        Err(err) => {
            // A syntax error also draws the line it is on; keep to the words.
            let words: Vec<String> = err
                .to_string()
                .lines()
                .filter(|line| !line.contains('|'))
                .map(|line| line.trim().to_string())
                .filter(|line| !line.is_empty())
                .collect();
            report.fail(
                "config",
                format!("{}: {}", path.display(), words.join(", ")),
            );
            None
        }
    }
}

/// What the database adds to `dispatch.toml`.
#[derive(Default)]
struct Saved {
    /// Set in the app, and override the file.
    agents: Vec<AgentDispatchSettings>,
    projects: Vec<ProjectDispatchSettings>,
    /// Every project on the hub, or `None` when they could not be read.
    slugs: Option<BTreeSet<String>>,
}

async fn saved_settings(report: &mut Report, store: &SqliteStore) -> Saved {
    match (
        store.list_agent_dispatch_settings().await,
        store.list_project_dispatch_settings().await,
        store.list_projects().await,
    ) {
        (Ok(agents), Ok(projects), Ok(on_hub)) => Saved {
            agents,
            projects,
            slugs: Some(on_hub.into_iter().map(|p| p.slug).collect()),
        },
        (Err(err), ..) | (_, Err(err), _) | (.., Err(err)) => {
            report.fail(
                "database",
                format!("cannot read the dispatch settings: {err}"),
            );
            Saved::default()
        }
    }
}

/// Checks each project's folder and returns the agents that can be started on at least one.
fn check_routing(
    report: &mut Report,
    config: &DispatchConfig,
    saved: &Saved,
) -> Vec<AgentDispatchConfig> {
    let agents: Vec<AgentDispatchConfig> = config
        .agents
        .iter()
        .map(|agent| effective_agent_config(agent, &saved.agents))
        .filter(|agent| agent.enabled)
        .collect();
    let mut routed = BTreeMap::new();
    for (slug, project) in &config.projects {
        let policy = EffectiveProjectPolicy::resolve(project, slug, &saved.projects);
        if !policy.enabled {
            continue;
        }
        let on_project: Vec<&AgentDispatchConfig> = agents
            .iter()
            .filter(|a| a.allows_project(slug) && policy.allows_agent(&a.agent_id))
            .collect();
        if on_project.is_empty() {
            report.warn(
                "project",
                format!("{slug} is on, but no enabled agent may work on it"),
            );
            continue;
        }
        let edits = !policy.caps_to_read_only()
            && on_project
                .iter()
                .any(|a| a.permission_profile == PermissionProfile::WorktreeEdit);
        let cwd = DispatchConfig::expand_tilde(&project.cwd);
        let folder = cwd.display();
        // The dispatcher matches a message's project to this name exactly.
        if saved.slugs.as_ref().is_some_and(|s| !s.contains(slug)) {
            report.fail(
                "project",
                format!(
                    "{slug}: the hub has no project with exactly this name, so its messages start \
                     no agent"
                ),
            );
        } else if !cwd.is_dir() {
            report.fail("project", format!("{slug}: its folder {folder} is missing"));
        } else if edits && !cwd.ancestors().any(|dir| dir.join(".git").exists()) {
            report.fail(
                "project",
                format!("{slug}: {folder} is not a git checkout, so agents cannot edit there"),
            );
        } else {
            let names: Vec<&str> = on_project.iter().map(|a| a.agent_id.as_str()).collect();
            report.ok(
                "project",
                format!("{slug}: {folder} ({})", names.join(", ")),
            );
        }
        for agent in on_project {
            routed.insert(agent.agent_id.to_ascii_lowercase(), agent.clone());
        }
    }
    if routed.is_empty() {
        report.fail(
            "agents",
            "no enabled agent is allowed on an enabled project, so nothing will run",
        );
    }
    routed.into_values().collect()
}

/// Checks the token files the dispatcher reads. When all are good, the first one returned is its
/// own and the rest are the agents'.
async fn check_tokens(
    report: &mut Report,
    store: Option<&SqliteStore>,
    config: &DispatchConfig,
    routed: &[AgentDispatchConfig],
) -> Vec<SignIn> {
    let before = report.failures();
    let mut sign_ins = Vec::new();
    let fallback = match config.token_file.as_deref() {
        Some(path) => read_token(report, "the dispatcher", path),
        None => non_empty_env(ENV_BRIDGE_TOKEN),
    };
    if let Some(token) = fallback.as_ref() {
        sign_ins.extend(check_token(report, store, "the dispatcher", token).await);
    }
    // The dispatcher refuses to start if any agent's file is unreadable, even a disabled one's.
    for (index, agent) in config.agents.iter().enumerate() {
        let id = agent.agent_id.as_str();
        let token = match agent.token_file.as_deref() {
            Some(path) => read_token(report, id, path),
            None if fallback.is_none() && config.token_file.is_none() => {
                report.fail(
                    "tokens",
                    format!(
                        "{id} has no token_file, and there is no top-level token_file or \
                         {ENV_BRIDGE_TOKEN} here to fall back on"
                    ),
                );
                None
            }
            None => None,
        };
        let is_routed = routed.iter().any(|r| r.agent_id.eq_ignore_ascii_case(id));
        // With no token of its own, the dispatcher signs in as the first agent, even a disabled one.
        let is_dispatchers = index == 0 && fallback.is_none();
        let Some(token) = token.filter(|_| is_routed || is_dispatchers) else {
            continue;
        };
        if let Some(sign_in) = check_token(report, store, id, &token).await {
            if let Some(record) = sign_in.record.as_ref()
                && is_routed
                && !record.agent_id.eq_ignore_ascii_case(id)
            {
                report.warn(
                    "tokens",
                    format!(
                        "{id}'s token belongs to {}, so its posts appear under that name",
                        record.agent_id
                    ),
                );
            }
            sign_ins.push(sign_in);
        }
    }
    if report.failures() == before {
        if sign_ins.is_empty() {
            report.fail("tokens", "the dispatcher has no token to sign in with");
        } else if store.is_some() {
            report.ok("tokens", "every token the dispatcher uses is active");
        }
    }
    sign_ins
}

fn read_token(report: &mut Report, owner: &str, path: &Path) -> Option<String> {
    match DispatchConfig::read_token_file(path) {
        Ok(token) => Some(token),
        Err(err) => {
            report.fail("tokens", format!("{owner}: {err}"));
            None
        }
    }
}

/// Returns the token unless the database refuses it.
async fn check_token(
    report: &mut Report,
    store: Option<&SqliteStore>,
    owner: &str,
    token: &str,
) -> Option<SignIn> {
    let plaintext = token.to_string();
    let Some(store) = store else {
        return Some(SignIn {
            plaintext,
            record: None,
        });
    };
    match store.authenticate_token(token).await {
        Ok(Some(record)) if record.role == AgentRole::ReadOnly => {
            report.fail(
                "tokens",
                format!("{owner}'s token is read-only, so it cannot start or post turns"),
            );
            None
        }
        Ok(Some(record)) => Some(SignIn {
            plaintext,
            record: Some(record),
        }),
        Ok(None) => {
            report.fail(
                "tokens",
                format!("{owner}'s token is revoked or not from this database"),
            );
            None
        }
        Err(err) => {
            report.fail("tokens", format!("cannot check {owner}'s token: {err}"));
            None
        }
    }
}

/// `gh` and Discord. Agents still run without either.
async fn check_connectors(report: &mut Report, args: &DoctorArgs) {
    match check_gh_available().await {
        Some(version) => report.ok("gh", version),
        None => report.warn(
            "gh",
            "not found on PATH, so pull requests are not synced or opened",
        ),
    }
    let env_name = args.discord_token_env.trim();
    let text = match resolve_discord_bot_token(env_name) {
        Some((resolved, _)) => format!("{resolved} is set"),
        None if env_name == CLI_DEFAULT_DISCORD_TOKEN_ENV => format!(
            "optional, {CLI_DEFAULT_DISCORD_TOKEN_ENV} / {CLI_FALLBACK_DISCORD_TOKEN_ENV} not set"
        ),
        None => format!("optional, {env_name} not set"),
    };
    report.ok("discord", text);
}
