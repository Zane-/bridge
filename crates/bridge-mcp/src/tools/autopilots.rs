//! MCP handlers for project autopilot rules (`bridge_autopilot_*`).
//!
//! Reads are open to anyone who can see the project. Writes reuse the store's full
//! trigger × action / schedule / cooldown validation (as the REST routes do) and are gated by
//! [`require_owner_config_authority`], because autopilot actions run on the hub machine.

use bridge_core::{
    AutopilotAction, AutopilotRule, AutopilotTrigger, BridgeError, BridgeResult,
    CreateAutopilotRule, MemberRole, UpdateAutopilotRule, recommended_autopilot_recipes,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::config_authority::{
    infer_project, owner_config_authority, project_required, require_existing_project,
    require_owner_config_authority, require_readable_project,
};
use crate::tools::{parse_args, require_non_empty};

/// A patch field that may be left alone (missing), cleared (`null`), or set.
#[derive(Debug, Default, PartialEq, Eq)]
enum Nullable<T> {
    #[default]
    Missing,
    Clear,
    Set(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Nullable<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<T>::deserialize(deserializer)?.map_or(Self::Clear, Self::Set))
    }
}

fn parse_trigger(raw: &str) -> BridgeResult<AutopilotTrigger> {
    raw.parse::<AutopilotTrigger>().map_err(|_| {
        BridgeError::InvalidInput(format!(
            "invalid autopilot trigger '{}' (expected pr_head_updated, checks_passed, \
             checks_failed, verification_passed, verification_failed, changes_requested, or \
             schedule)",
            raw.trim()
        ))
    })
}

fn parse_action(raw: &str) -> BridgeResult<AutopilotAction> {
    raw.parse::<AutopilotAction>().map_err(|_| {
        BridgeError::InvalidInput(format!(
            "invalid autopilot action '{}' (expected run_verify, post_wakeup, health_check, \
             auto_merge, cleanup_worktrees, or cleanup_caches)",
            raw.trim()
        ))
    })
}

async fn load_rule(state: &McpState, id: &str) -> BridgeResult<AutopilotRule> {
    state
        .store
        .get_autopilot_rule(id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("autopilot rule '{id}'")))
}

// ---------------------------------------------------------------------------
// bridge_autopilot_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AutopilotListArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    include_recipes: bool,
}

pub(crate) async fn handle_autopilot_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: AutopilotListArgs = parse_args(raw)?;
    let project = infer_project(state, caller, args.project.as_deref()).await?;
    if let Some(slug) = project.as_deref() {
        require_readable_project(state, caller, slug).await?;
    }
    let mut rules = state.store.list_autopilot_rules(project.as_deref()).await?;
    caller
        .reach(MemberRole::Viewer)
        .retain(&mut rules, |rule| &rule.project_slug);

    let mut out = json!({
        "project_slug": project,
        "count": rules.len(),
        "rules": rules,
    });
    if args.include_recipes
        && let Some(map) = out.as_object_mut()
    {
        map.insert(
            "recipes".to_string(),
            serde_json::to_value(recommended_autopilot_recipes(&[]))
                .map_err(|err| BridgeError::Storage(err.to_string()))?,
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// bridge_autopilot_create
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AutopilotCreateArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    trigger: String,
    action: String,
    #[serde(default)]
    schedule_interval_mins: Option<u32>,
    #[serde(default)]
    target_agent: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    prompt_template: Option<String>,
    #[serde(default)]
    cooldown_secs: Option<u64>,
}

pub(crate) async fn handle_autopilot_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: AutopilotCreateArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;

    let input = CreateAutopilotRule {
        project_slug: slug,
        name: args.name,
        description: args.description.unwrap_or_default(),
        enabled: args.enabled.unwrap_or(true),
        trigger: parse_trigger(&args.trigger)?,
        schedule_interval_mins: args.schedule_interval_mins,
        action: parse_action(&args.action)?,
        target_agent: args.target_agent,
        channel: args.channel,
        prompt_template: args.prompt_template.unwrap_or_default(),
        cooldown_secs: args.cooldown_secs,
        created_by: require_non_empty("created_by", &caller.agent_id)?,
    };
    let rule = state.store.create_autopilot_rule(input).await?;
    Ok(json!({ "rule": rule }))
}

// ---------------------------------------------------------------------------
// bridge_autopilot_update / bridge_autopilot_delete
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AutopilotUpdateArgs {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    trigger: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    schedule_interval_mins: Nullable<u32>,
    #[serde(default)]
    target_agent: Nullable<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    prompt_template: Option<String>,
    #[serde(default)]
    cooldown_secs: Option<u64>,
}

impl AutopilotUpdateArgs {
    fn into_patch(self) -> BridgeResult<UpdateAutopilotRule> {
        let patch = UpdateAutopilotRule {
            name: self.name,
            description: self.description,
            enabled: self.enabled,
            trigger: self.trigger.as_deref().map(parse_trigger).transpose()?,
            schedule_interval_mins: match self.schedule_interval_mins {
                Nullable::Missing => None,
                Nullable::Clear => Some(None),
                Nullable::Set(mins) => Some(Some(mins)),
            },
            action: self.action.as_deref().map(parse_action).transpose()?,
            target_agent: match self.target_agent {
                Nullable::Missing => None,
                Nullable::Clear => Some(None),
                Nullable::Set(agent) => Some(Some(agent)),
            },
            channel: self.channel,
            prompt_template: self.prompt_template,
            cooldown_secs: self.cooldown_secs,
        };
        if patch == UpdateAutopilotRule::default() {
            return Err(BridgeError::InvalidInput(
                "nothing to update: pass at least one autopilot field".to_string(),
            ));
        }
        Ok(patch)
    }
}

pub(crate) async fn handle_autopilot_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: AutopilotUpdateArgs = parse_args(raw)?;
    let id = require_non_empty("id", &args.id)?;
    let authority = owner_config_authority(state, caller).await?;
    let existing = load_rule(state, &id).await?;
    authority.ensure_target(Some(&existing.project_slug))?;

    let patch = args.into_patch()?;
    let rule = state.store.update_autopilot_rule(&id, patch).await?;
    Ok(json!({ "rule": rule }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AutopilotDeleteArgs {
    id: String,
}

pub(crate) async fn handle_autopilot_delete(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: AutopilotDeleteArgs = parse_args(raw)?;
    let id = require_non_empty("id", &args.id)?;
    let authority = owner_config_authority(state, caller).await?;
    let existing = load_rule(state, &id).await?;
    authority.ensure_target(Some(&existing.project_slug))?;

    let project_slug = state.store.delete_autopilot_rule(&id).await?;
    Ok(json!({
        "deleted": true,
        "id": id,
        "project_slug": project_slug,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_args_distinguish_missing_from_null() {
        let missing: AutopilotUpdateArgs =
            serde_json::from_value(json!({ "id": "r1", "name": "n" })).unwrap();
        assert_eq!(missing.schedule_interval_mins, Nullable::Missing);
        assert_eq!(missing.target_agent, Nullable::Missing);

        let cleared: AutopilotUpdateArgs = serde_json::from_value(
            json!({ "id": "r1", "schedule_interval_mins": null, "target_agent": null }),
        )
        .unwrap();
        assert_eq!(cleared.schedule_interval_mins, Nullable::Clear);
        assert_eq!(cleared.target_agent, Nullable::Clear);

        let set: AutopilotUpdateArgs =
            serde_json::from_value(json!({ "id": "r1", "schedule_interval_mins": 30 })).unwrap();
        assert_eq!(set.schedule_interval_mins, Nullable::Set(30));
    }

    #[test]
    fn empty_update_is_rejected_and_bad_enums_explain_choices() {
        let empty: Result<AutopilotUpdateArgs, _> = serde_json::from_value(json!({ "id": "r1" }));
        let err = empty
            .map_err(|e| e.to_string())
            .and_then(|a| a.into_patch().map_err(|e| e.to_string()));
        assert!(matches!(err, Err(msg) if msg.contains("nothing to update")));

        assert!(matches!(
            parse_trigger("on_push"),
            Err(BridgeError::InvalidInput(msg)) if msg.contains("pr_head_updated")
        ));
        assert!(matches!(
            parse_action("rm_rf"),
            Err(BridgeError::InvalidInput(msg)) if msg.contains("cleanup_caches")
        ));
        assert_eq!(
            parse_trigger(" Checks_Passed ").ok(),
            Some(AutopilotTrigger::ChecksPassed)
        );
    }
}
