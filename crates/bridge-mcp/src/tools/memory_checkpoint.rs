//! MCP handler for `bridge_memory_checkpoint` (living workstream checkpoints and playbooks).

use std::collections::BTreeMap;

use bridge_core::{
    BridgeError, BridgeResult, CheckpointSections, CreateProjectMemory, MemberRole,
    MemoryConfidence, MemoryFilter, MemoryLink, MemoryLinkRel, MemoryRecallMode, MemoryScope,
    PlaybookSections, ProjectMemory, SkillMode, UpdateProjectMemory, build_checkpoint_triggers,
    format_checkpoint_body, format_playbook_body, normalize_checkpoint_slug,
    normalize_playbook_slug, parse_checkpoint_sections, redact_secrets, validate_memory_spec,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::memory_helpers::{
    MemoryWriteContext, SupersedesCheck, can_mutate_hub_memory,
    check_pinned_budget_for_existing_update, check_supersedes_links, clean_opt, clear_staging_meta,
    finalize_staged_budget_decision, mark_pinned_budget_staged_meta,
    maybe_cancel_resolved_pinned_budget_approvals, merge_memory_scope, notify_memory_mutations,
    resolve_auto_unique_slug, resolve_project, resolve_write_context, union_strings,
};
use crate::tools::{parse_args, require_non_empty};

pub(super) const DEFAULT_CHECKPOINT_PRIORITY: u8 = 65;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckpointKind {
    Checkpoint,
    Playbook,
}

impl CheckpointKind {
    fn parse(raw: Option<&str>) -> BridgeResult<Self> {
        let Some(clean) = clean_opt(raw) else {
            return Ok(Self::Checkpoint);
        };
        match clean.to_ascii_lowercase().as_str() {
            "checkpoint" => Ok(Self::Checkpoint),
            "playbook" => Ok(Self::Playbook),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid checkpoint kind '{other}' (expected 'checkpoint' or 'playbook')"
            ))),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint",
            Self::Playbook => "playbook",
        }
    }

    fn normalize_slug(self, workstream: &str) -> BridgeResult<String> {
        match self {
            Self::Checkpoint => normalize_checkpoint_slug(workstream),
            Self::Playbook => normalize_playbook_slug(workstream),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckpointMode {
    Compact,
    Supersede,
}

impl CheckpointMode {
    fn parse(raw: Option<&str>) -> BridgeResult<Self> {
        let Some(clean) = clean_opt(raw) else {
            return Ok(Self::Compact);
        };
        match clean.to_ascii_lowercase().as_str() {
            "compact" => Ok(Self::Compact),
            "supersede" => Ok(Self::Supersede),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid checkpoint mode '{other}' (expected 'compact' or 'supersede')"
            ))),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Supersede => "supersede",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    workstream: String,
    title: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    goal: Option<String>,
    #[serde(default)]
    current_state: Option<String>,
    #[serde(default)]
    key_decisions: Vec<String>,
    #[serde(default)]
    touched_files: Vec<String>,
    #[serde(default)]
    open_risks: Vec<String>,
    #[serde(default)]
    next_steps: Vec<String>,
    #[serde(default)]
    symptom: Option<String>,
    #[serde(default)]
    root_cause: Option<String>,
    #[serde(default)]
    diagnostic_steps: Vec<String>,
    #[serde(default)]
    fix_pattern: Option<String>,
    #[serde(default)]
    regression_tests: Vec<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    milestone_id: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    concepts: Vec<String>,
    #[serde(default, alias = "triggers")]
    extra_triggers: Vec<String>,
    #[serde(default)]
    scope_agents: Vec<String>,
    #[serde(default)]
    scope_modes: Vec<SkillMode>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default, alias = "recall")]
    recall_mode: Option<MemoryRecallMode>,
}

fn build_body_and_touched_files(
    kind: CheckpointKind,
    args: &CheckpointMemoryArgs,
) -> BridgeResult<(String, Vec<String>)> {
    let raw_body = clean_opt(args.body.as_deref());
    let structured = match kind {
        CheckpointKind::Checkpoint => {
            let sections = CheckpointSections {
                goal: args.goal.clone().unwrap_or_default(),
                current_state: args.current_state.clone().unwrap_or_default(),
                key_decisions: args.key_decisions.clone(),
                touched_files: args.touched_files.clone(),
                open_risks: args.open_risks.clone(),
                next_steps: args.next_steps.clone(),
            };
            if sections.is_empty() {
                String::new()
            } else {
                format_checkpoint_body(&sections)
            }
        }
        CheckpointKind::Playbook => {
            let sections = PlaybookSections {
                symptom: args.symptom.clone().unwrap_or_default(),
                root_cause: args.root_cause.clone().unwrap_or_default(),
                diagnostic_steps: args.diagnostic_steps.clone(),
                fix_pattern: args.fix_pattern.clone().unwrap_or_default(),
                regression_tests: args.regression_tests.clone(),
            };
            if sections.is_empty() {
                String::new()
            } else {
                format_playbook_body(&sections)
            }
        }
    };

    let body = match (structured.is_empty(), raw_body) {
        (false, None) => structured,
        (true, Some(raw)) => raw,
        (false, Some(raw)) => format!("{structured}\n\n{raw}"),
        (true, None) => {
            return Err(BridgeError::InvalidInput(format!(
                "provide structured {} fields or a non-empty 'body'",
                kind.as_str()
            )));
        }
    };

    let mut touched_files = args.touched_files.clone();
    if kind == CheckpointKind::Checkpoint {
        let parsed = parse_checkpoint_sections(&body);
        if !parsed.touched_files.is_empty() {
            touched_files = union_strings(&touched_files, &parsed.touched_files);
        }
    }

    Ok((body, touched_files))
}

fn meta_str(meta: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    meta.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn memory_matches_workstream(mem: &ProjectMemory, kind: CheckpointKind, base_slug: &str) -> bool {
    if mem.slug.eq_ignore_ascii_case(base_slug) {
        return true;
    }
    mem.meta
        .get("workstream")
        .and_then(Value::as_str)
        .is_some_and(|w| {
            kind.normalize_slug(w)
                .is_ok_and(|normalized| normalized.eq_ignore_ascii_case(base_slug))
        })
}

async fn find_living_workstream_snapshot(
    state: &McpState,
    project_slug: &str,
    kind: CheckpointKind,
    base_slug: &str,
) -> BridgeResult<Option<ProjectMemory>> {
    let candidates = state
        .store
        .list_memories(MemoryFilter {
            project_slug: Some(project_slug.to_string()),
            kind: Some(kind.as_str().to_string()),
            exclude_hidden: true,
            ..Default::default()
        })
        .await?;

    let mut matches: Vec<ProjectMemory> = candidates
        .into_iter()
        .filter(|m| {
            m.project_slug == project_slug
                && m.recall != MemoryRecallMode::Hidden
                && m.confidence != MemoryConfidence::NeedsReview
                && m.kind.eq_ignore_ascii_case(kind.as_str())
                && memory_matches_workstream(m, kind, base_slug)
        })
        .collect();

    matches.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(matches.into_iter().next())
}

fn build_checkpoint_meta(
    existing_meta: Option<&BTreeMap<String, Value>>,
    workstream: &str,
    mode: CheckpointMode,
    milestone_id: Option<&str>,
    item_id: Option<&str>,
    thread_id: Option<&str>,
) -> BTreeMap<String, Value> {
    let mut meta = existing_meta.cloned().unwrap_or_default();
    meta.insert(
        "workstream".to_string(),
        Value::String(workstream.to_string()),
    );
    meta.insert(
        "checkpoint_mode".to_string(),
        Value::String(mode.as_str().to_string()),
    );
    if let Some(ms) = milestone_id {
        meta.insert("milestone_id".to_string(), Value::String(ms.to_string()));
    }
    if let Some(item) = item_id {
        meta.insert("item_id".to_string(), Value::String(item.to_string()));
    }
    if let Some(thread) = thread_id {
        meta.insert("thread_id".to_string(), Value::String(thread.to_string()));
    }
    meta
}

struct TriggerSpec<'a> {
    kind: CheckpointKind,
    workstream: &'a str,
    base_slug: &'a str,
    touched_files: &'a [String],
    milestone_id: Option<&'a str>,
    item_id: Option<&'a str>,
    thread_id: Option<&'a str>,
    extra_triggers: &'a [String],
}

fn resolve_triggers(spec: &TriggerSpec<'_>) -> Vec<String> {
    let mut extras = spec.extra_triggers.to_vec();
    if spec.kind == CheckpointKind::Playbook {
        extras.push(spec.base_slug.to_string());
    }
    build_checkpoint_triggers(
        spec.workstream,
        spec.touched_files,
        spec.milestone_id,
        spec.item_id,
        spec.thread_id,
        &extras,
    )
}

struct CompactExistingParams<'a> {
    project_slug: &'a str,
    caller: &'a McpCaller,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    pinned_char_budget: usize,
    existing: ProjectMemory,
    kind: CheckpointKind,
    workstream: &'a str,
    title: String,
    body: String,
    triggers: Vec<String>,
    args: CheckpointMemoryArgs,
    meta: BTreeMap<String, Value>,
}

struct ProvenanceInput<'a> {
    kind: CheckpointKind,
    mode: CheckpointMode,
    workstream: &'a str,
    base_slug: &'a str,
    touched_files: &'a [String],
    args: &'a CheckpointMemoryArgs,
    prior_meta: Option<&'a BTreeMap<String, Value>>,
    preserve_existing_meta: bool,
}

fn resolve_provenance_and_triggers(
    input: &ProvenanceInput<'_>,
) -> (Vec<String>, BTreeMap<String, Value>) {
    let eff_milestone_id = clean_opt(input.args.milestone_id.as_deref())
        .or_else(|| input.prior_meta.and_then(|m| meta_str(m, "milestone_id")));
    let eff_item_id = clean_opt(input.args.item_id.as_deref())
        .or_else(|| input.prior_meta.and_then(|m| meta_str(m, "item_id")));
    let eff_thread_id = clean_opt(input.args.thread_id.as_deref())
        .or_else(|| input.prior_meta.and_then(|m| meta_str(m, "thread_id")));

    let triggers = resolve_triggers(&TriggerSpec {
        kind: input.kind,
        workstream: input.workstream,
        base_slug: input.base_slug,
        touched_files: input.touched_files,
        milestone_id: eff_milestone_id.as_deref(),
        item_id: eff_item_id.as_deref(),
        thread_id: eff_thread_id.as_deref(),
        extra_triggers: &input.args.extra_triggers,
    });
    let meta = build_checkpoint_meta(
        input
            .preserve_existing_meta
            .then_some(input.prior_meta)
            .flatten(),
        input.workstream,
        input.mode,
        eff_milestone_id.as_deref(),
        eff_item_id.as_deref(),
        eff_thread_id.as_deref(),
    );
    (triggers, meta)
}

struct PreparedCompact {
    recall: MemoryRecallMode,
    confidence: Option<MemoryConfidence>,
    concepts: Vec<String>,
    scope: MemoryScope,
    priority: u8,
    validated_title: String,
    validated_body: String,
}

fn prepare_compact_fields(params: &CompactExistingParams<'_>) -> BridgeResult<PreparedCompact> {
    let existing = &params.existing;
    let recall = match params.args.recall_mode {
        Some(explicit) => explicit,
        None if existing.recall == MemoryRecallMode::Hidden => MemoryRecallMode::Ambient,
        None => existing.recall,
    };
    let confidence =
        (existing.recall == MemoryRecallMode::Hidden).then_some(params.ctx.default_confidence);
    let concepts = if params.args.concepts.is_empty() {
        existing.concepts.clone()
    } else {
        union_strings(&existing.concepts, &params.args.concepts)
    };
    let scope = merge_memory_scope(
        &existing.scope,
        params.args.scope_agents.clone(),
        params.args.scope_modes.clone(),
    );
    let priority = params.args.priority.unwrap_or(existing.priority);

    let validated = validate_memory_spec(
        Some(&existing.slug),
        &params.title,
        &params.body,
        params.kind.as_str(),
        &concepts,
        &params.triggers,
        &scope,
        priority,
        &existing.links,
        &params.meta,
    )?;

    Ok(PreparedCompact {
        recall,
        confidence,
        concepts,
        scope,
        priority,
        validated_title: validated.title,
        validated_body: validated.body,
    })
}

fn build_compact_update_patch(
    title: String,
    body: String,
    kind: CheckpointKind,
    triggers: Vec<String>,
    prepared: PreparedCompact,
    meta: BTreeMap<String, Value>,
) -> UpdateProjectMemory {
    UpdateProjectMemory {
        title: Some(title),
        body: Some(body),
        recall: Some(prepared.recall),
        kind: Some(kind.as_str().to_string()),
        concepts: Some(prepared.concepts),
        triggers: Some(triggers),
        scope: Some(prepared.scope),
        priority: Some(prepared.priority),
        confidence: prepared.confidence,
        meta: Some(meta),
        ..Default::default()
    }
}

async fn execute_compact_existing(
    state: &McpState,
    params: CompactExistingParams<'_>,
) -> BridgeResult<Value> {
    if !can_mutate_hub_memory(
        &params.existing,
        params.caller,
        params.ctx,
        params.require_pin_approval,
    ) {
        return Err(BridgeError::Forbidden);
    }

    let mut prepared = prepare_compact_fields(&params)?;
    let CompactExistingParams {
        project_slug,
        caller,
        ctx,
        require_pin_approval,
        pinned_char_budget,
        existing,
        kind,
        workstream,
        title,
        body,
        triggers,
        mut meta,
        ..
    } = params;

    let mut demoted_ids = if prepared.recall == MemoryRecallMode::Hidden {
        Vec::new()
    } else {
        check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug,
                links: &existing.links,
                caller,
                ctx,
                require_pin_approval,
                source_id: Some(&existing.id),
            },
        )
        .await?
    };

    let budget_overflow = if prepared.recall == MemoryRecallMode::Pinned {
        check_pinned_budget_for_existing_update(
            state,
            &existing,
            &prepared.validated_title,
            &prepared.validated_body,
            &demoted_ids,
            pinned_char_budget,
        )
        .await?
    } else {
        None
    };
    if budget_overflow.is_some() {
        prepared.recall = MemoryRecallMode::Hidden;
        prepared.confidence = Some(MemoryConfidence::NeedsReview);
        mark_pinned_budget_staged_meta(&mut meta);
        demoted_ids.clear();
    } else if prepared.confidence != Some(MemoryConfidence::NeedsReview)
        && existing.confidence != MemoryConfidence::NeedsReview
    {
        clear_staging_meta(&mut meta);
    }

    let patch = build_compact_update_patch(title, body, kind, triggers, prepared, meta);
    let updated = state.store.update_memory(&existing.id, patch).await?;
    if let Some(check) = budget_overflow {
        return finalize_staged_budget_decision(
            state,
            project_slug,
            &caller.agent_id,
            updated,
            &check,
            None,
        )
        .await;
    }

    maybe_cancel_resolved_pinned_budget_approvals(
        state,
        project_slug,
        &existing.meta,
        &updated,
        "Resolved via bridge_memory_checkpoint",
    )
    .await;
    notify_memory_mutations(state, project_slug, &updated.id, &demoted_ids).await;
    Ok(json!({
        "status": "compacted",
        "mode": CheckpointMode::Compact.as_str(),
        "workstream": redact_secrets(workstream),
        "memory": updated,
    }))
}

struct CreateCheckpointParams<'a> {
    project_slug: &'a str,
    caller: &'a McpCaller,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    prior: Option<ProjectMemory>,
    kind: CheckpointKind,
    mode: CheckpointMode,
    workstream: &'a str,
    base_slug: &'a str,
    title: String,
    body: String,
    touched_files: &'a [String],
    args: CheckpointMemoryArgs,
}

fn format_checkpoint_create_response(
    mode: CheckpointMode,
    workstream: &str,
    prior_id: Option<&str>,
    demoted_ids: &[String],
    saved: &ProjectMemory,
) -> Value {
    let safe_workstream = redact_secrets(workstream);
    if let Some(superseded_id) = prior_id {
        json!({
            "status": "superseded",
            "mode": mode.as_str(),
            "workstream": safe_workstream,
            "superseded_id": superseded_id,
            "superseded_ids": demoted_ids,
            "memory": saved,
        })
    } else {
        json!({
            "status": "created",
            "mode": mode.as_str(),
            "workstream": safe_workstream,
            "superseded_ids": demoted_ids,
            "memory": saved,
        })
    }
}

async fn execute_create_or_supersede(
    state: &McpState,
    params: CreateCheckpointParams<'_>,
) -> BridgeResult<Value> {
    let CreateCheckpointParams {
        project_slug,
        caller,
        ctx,
        require_pin_approval,
        prior,
        kind,
        mode,
        workstream,
        base_slug,
        title,
        body,
        touched_files,
        args,
    } = params;

    if let Some(ref prev) = prior
        && !can_mutate_hub_memory(prev, caller, ctx, require_pin_approval)
    {
        return Err(BridgeError::Forbidden);
    }

    let (triggers, meta) = resolve_provenance_and_triggers(&ProvenanceInput {
        kind,
        mode,
        workstream,
        base_slug,
        touched_files,
        args: &args,
        prior_meta: prior.as_ref().map(|p| &p.meta),
        preserve_existing_meta: false,
    });
    let links: Vec<MemoryLink> = prior.as_ref().map_or_default(|prev| {
        vec![MemoryLink {
            rel: MemoryLinkRel::Supersedes,
            target: prev.id.clone(),
        }]
    });
    let scope = MemoryScope {
        agents: args.scope_agents,
        modes: args.scope_modes,
    };
    let priority = args.priority.unwrap_or(DEFAULT_CHECKPOINT_PRIORITY);
    let recall = args.recall_mode.unwrap_or(MemoryRecallMode::Ambient);
    let slug = resolve_auto_unique_slug(state, project_slug, base_slug).await?;

    let spec = validate_memory_spec(
        Some(&slug),
        &title,
        &body,
        kind.as_str(),
        &args.concepts,
        &triggers,
        &scope,
        priority,
        &links,
        &meta,
    )?;

    let demoted_ids = check_supersedes_links(
        state,
        &SupersedesCheck {
            project_slug,
            links: &spec.links,
            caller,
            ctx,
            require_pin_approval,
            source_id: None,
        },
    )
    .await?;

    let saved = state
        .store
        .create_memory(CreateProjectMemory {
            project_slug: project_slug.to_string(),
            slug: Some(slug),
            title,
            body,
            recall,
            kind: kind.as_str().to_string(),
            concepts: args.concepts,
            triggers,
            scope,
            priority,
            source: ctx.source,
            repo_path: None,
            author_id: caller.agent_id.clone(),
            confidence: ctx.default_confidence,
            links,
            meta,
        })
        .await?;

    notify_memory_mutations(state, project_slug, &saved.id, &demoted_ids).await;
    Ok(format_checkpoint_create_response(
        mode,
        workstream,
        prior.as_ref().map(|p| p.id.as_str()),
        &demoted_ids,
        &saved,
    ))
}

pub(crate) async fn handle_memory_checkpoint(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: CheckpointMemoryArgs = parse_args(raw)?;
    let project_slug =
        resolve_project(state, caller, args.project.clone(), MemberRole::Contributor).await?;
    let ctx = resolve_write_context(state, caller, &project_slug).await?;

    let workstream = require_non_empty("workstream", &args.workstream)?;
    let title = require_non_empty("title", &args.title)?;
    let kind = CheckpointKind::parse(args.kind.as_deref())?;
    let mode = CheckpointMode::parse(args.mode.as_deref())?;

    if let Some(requested) = args.recall_mode
        && !matches!(
            requested,
            MemoryRecallMode::Ambient | MemoryRecallMode::Indexed
        )
    {
        return Err(BridgeError::InvalidInput(format!(
            "checkpoint recall_mode must be 'ambient' or 'indexed' (got '{requested}'; use bridge_memory_update to request pinning under budget governance)"
        )));
    }

    let base_slug = kind.normalize_slug(&workstream)?;
    let (body, touched_files) = build_body_and_touched_files(kind, &args)?;
    let settings = state.store.get_memory_settings(&project_slug).await?;
    let living = find_living_workstream_snapshot(state, &project_slug, kind, &base_slug).await?;

    let prior = match mode {
        CheckpointMode::Compact => {
            let compact_target = match living {
                Some(active) => Some(active),
                None => state
                    .store
                    .get_memory_by_slug(&project_slug, &base_slug)
                    .await?
                    .filter(|existing| {
                        existing.kind.eq_ignore_ascii_case(kind.as_str())
                            && existing.confidence != MemoryConfidence::NeedsReview
                    }),
            };
            if let Some(existing) = compact_target {
                let (triggers, meta) = resolve_provenance_and_triggers(&ProvenanceInput {
                    kind,
                    mode,
                    workstream: &workstream,
                    base_slug: &base_slug,
                    touched_files: &touched_files,
                    args: &args,
                    prior_meta: Some(&existing.meta),
                    preserve_existing_meta: true,
                });
                return execute_compact_existing(
                    state,
                    CompactExistingParams {
                        project_slug: &project_slug,
                        caller,
                        ctx,
                        require_pin_approval: settings.require_pin_approval,
                        pinned_char_budget: settings.pinned_char_budget,
                        existing,
                        kind,
                        workstream: &workstream,
                        title,
                        body,
                        triggers,
                        args,
                        meta,
                    },
                )
                .await;
            }
            None
        }
        CheckpointMode::Supersede => living,
    };

    execute_create_or_supersede(
        state,
        CreateCheckpointParams {
            project_slug: &project_slug,
            caller,
            ctx,
            require_pin_approval: settings.require_pin_approval,
            prior,
            kind,
            mode,
            workstream: &workstream,
            base_slug: &base_slug,
            title,
            body,
            touched_files: &touched_files,
            args,
        },
    )
    .await
}
