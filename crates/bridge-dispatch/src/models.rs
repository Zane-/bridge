//! Runtime harness model catalog discovery for the Bridge Auto-Routing Session Dispatcher.
//!
//! Combines curated, live-verified harness catalogs (e.g. Claude Code) with live CLI discovery
//! (`agy models` for Antigravity, with curated fallback on timeout/error) so the Hub and mobile
//! Settings UI always serve a validated dropdown tailored to each configured agent harness.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bridge_core::{
    AgentHarnessInfo, DispatchModelCatalogResponse, HarnessCatalog, curated_agy_catalog,
    curated_claude_catalog, parse_agy_models_output,
};
use tracing::{debug, warn};

use crate::config::{AgentDispatchConfig, DispatchConfig, DriverRuntime};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

fn extract_default_effort(extra_args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < extra_args.len() {
        let trimmed = extra_args[i].trim();
        if trimmed == "--effort" {
            return extra_args
                .get(i + 1)
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty());
        }
        if let Some(val) = trimmed.strip_prefix("--effort=") {
            let cleaned = val.trim().to_ascii_lowercase();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
        i += 1;
    }
    None
}

fn agent_info_from_config(agent: &AgentDispatchConfig) -> AgentHarnessInfo {
    AgentHarnessInfo {
        agent_id: agent.agent_id.trim().to_string(),
        display_name: agent.display_name.clone(),
        runtime: agent.runtime.as_str().to_string(),
        default_model: agent
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToString::to_string),
        default_effort: extract_default_effort(&agent.extra_args),
        allowed_projects: agent.allowed_projects.clone(),
    }
}

/// Builds an instant (non-blocking) validated model catalog from `cfg` using curated harness
/// definitions. Call [`discover_model_catalog`] on a blocking worker to enrich `agy` entries
/// with live output from `agy models`.
#[must_use]
pub fn curated_model_catalog_for_config(cfg: &DispatchConfig) -> DispatchModelCatalogResponse {
    let agents: Vec<AgentHarnessInfo> = cfg.agents.iter().map(agent_info_from_config).collect();
    let harnesses = vec![curated_claude_catalog(), curated_agy_catalog()];
    DispatchModelCatalogResponse { agents, harnesses }
}

fn run_command_with_timeout(binary: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child.wait_with_output().ok()?;
                if !output.status.success() {
                    return None;
                }
                return Some(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn discover_agy_catalog(cfg: &DispatchConfig) -> HarnessCatalog {
    let agy_bin = cfg
        .agents
        .iter()
        .find(|a| a.runtime == DriverRuntime::Agy)
        .and_then(|a| a.binary.as_deref())
        .unwrap_or_else(|| Path::new("agy"));

    if let Some(stdout) = run_command_with_timeout(agy_bin, &["models"], DISCOVERY_TIMEOUT) {
        let mut models = parse_agy_models_output(&stdout);
        if !models.is_empty() {
            // Preserve curated entries' ordering/descriptions if any extra model is absent,
            // while keeping the live CLI output authoritative.
            let seen: BTreeSet<String> = models.iter().map(|m| m.id.clone()).collect();
            debug!(
                binary = %agy_bin.display(),
                count = seen.len(),
                "discovered live Antigravity CLI models"
            );
            // Put Gemini Neon models first for convenient picking, keeping live relative order otherwise.
            models.sort_by_key(|m| {
                if m.id.starts_with("gemini-4-neon-") {
                    0_u8
                } else if m.id.starts_with("gemini-pro-orchestrator") {
                    1_u8
                } else if m.id.starts_with("gemini-") {
                    2_u8
                } else {
                    3_u8
                }
            });
            return HarnessCatalog {
                runtime: "agy".to_string(),
                display_name: "Antigravity".to_string(),
                source: "live_cli".to_string(),
                models,
            };
        }
    } else {
        warn!(
            binary = %agy_bin.display(),
            "live `agy models` discovery failed or timed out; falling back to curated catalog"
        );
    }
    curated_agy_catalog()
}

/// Discovers the validated per-harness model catalog for `cfg` (blocking up to 5 seconds to query
/// `agy models`, falling back cleanly to curated catalogs).
#[must_use]
pub fn discover_model_catalog(cfg: &DispatchConfig) -> DispatchModelCatalogResponse {
    let agents: Vec<AgentHarnessInfo> = cfg.agents.iter().map(agent_info_from_config).collect();
    let has_agy = cfg.agents.iter().any(|a| a.runtime == DriverRuntime::Agy);
    let agy_catalog = if has_agy {
        discover_agy_catalog(cfg)
    } else {
        curated_agy_catalog()
    };
    DispatchModelCatalogResponse {
        agents,
        harnesses: vec![curated_claude_catalog(), agy_catalog],
    }
}
