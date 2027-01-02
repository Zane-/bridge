//! Which fields of each store input hold free text.

use std::future::Future;

use super::{redact_known_credentials, redact_secrets};
use crate::{
    AcceptanceCriterion, AcquireLock, ApprovalOptionInput, ApprovalOptionSpec, ClaimItem,
    CloseHandout, CompleteDispatchRun, CreateApproval, CreateAttachment, CreateAutopilotRule,
    CreateGoal, CreateGoalCheckin, CreateItem, CreateMilestone, CreateProjectSkill, CreateThread,
    DecideApproval, FinalizeGoalCheckin, GoalChecklistItem, PostMessage, RecordAutopilotRun,
    RecordGoalEvidence, RegisterAgent, ReviewFinding, SetTyping, SkillEvalCase, SkillEvals,
    SkillTriggers, SubmitReview, UpdateAutopilotRule, UpdateFinding, UpdateGoal, UpdateItem,
    UpdateMilestone, UpdateProjectSkill, UpdateThread, UpsertProject,
};

tokio::task_local! {
    static PERSON: String;
}

/// Runs a request that a person made as `handle`, so [`mask_agent_text`] leaves their text alone.
///
/// Only for requests the hub knows a person made. Work the request spawns runs outside it.
pub async fn typed_by_person<F: Future>(handle: String, request: F) -> F::Output {
    PERSON.scope(handle, request).await
}

/// Whether a person is writing `input` under their own handle (see [`typed_by_person`]).
///
/// A person's request that records something under another handle, as the dispatcher's can, is
/// not theirs.
#[must_use]
pub fn is_typed_by_person<T: MaskCredentials>(input: &T) -> bool {
    PERSON
        .try_with(|person| {
            input
                .recorded_under()
                .is_none_or(|author| author.trim().eq_ignore_ascii_case(person))
        })
        .unwrap_or(false)
}

/// Whether the running request was made by a person (see [`typed_by_person`]).
#[must_use]
pub fn request_by_person() -> bool {
    PERSON.try_with(|_| ()).is_ok()
}

/// Masks the free text of `input`, unless a person is writing it (see [`is_typed_by_person`]).
#[must_use]
pub fn mask_agent_text<T: MaskCredentials>(input: T) -> T {
    if is_typed_by_person(&input) {
        input
    } else {
        masked(input)
    }
}

/// Masks the free text of `input`, whoever wrote it.
#[must_use]
pub fn masked<T: MaskCredentials>(mut input: T) -> T {
    input.mask_credentials();
    input
}

/// Input whose free text can be masked in place.
pub trait MaskCredentials {
    /// Masks credentials in every free-text field.
    fn mask_credentials(&mut self);

    /// The handle the input is recorded under, when it names one.
    fn recorded_under(&self) -> Option<&str> {
        None
    }
}

impl MaskCredentials for String {
    fn mask_credentials(&mut self) {
        *self = redact_secrets(self);
    }
}

impl<T: MaskCredentials> MaskCredentials for Option<T> {
    fn mask_credentials(&mut self) {
        if let Some(value) = self {
            value.mask_credentials();
        }
    }
}

impl<T: MaskCredentials> MaskCredentials for Vec<T> {
    fn mask_credentials(&mut self) {
        for value in self {
            value.mask_credentials();
        }
    }
}

/// Names every field of an input, so that adding one doesn't compile until it is put on a side:
/// masked, or kept because other records match on it (handles, IDs, branches, SHAs, URLs).
macro_rules! mask_fields {
    ($($input:ident $(by $author:ident)? { mask: [$($mask:ident),*], keep: [$($keep:ident),*] })*) => {$(
        impl MaskCredentials for $input {
            fn mask_credentials(&mut self) {
                let Self { $($mask,)* $($keep: _,)* } = self;
                $($mask.mask_credentials();)*
            }
            $(fn recorded_under(&self) -> Option<&str> {
                Some(&self.$author)
            })?
        }
    )*};
}

mask_fields! {
    PostMessage by author_id {
        mask: [body],
        keep: [project_slug, channel, author_id, author_display, author_role, mentions, source,
               external_ref]
    }
    CreateThread by author_id {
        mask: [title, body, tags],
        keep: [project_slug, category, author_id, author_model, pinned]
    }
    UpdateThread {
        mask: [title, body, tags],
        keep: [category, pinned, locked, archived, wake_mode]
    }
    AcceptanceCriterion { mask: [text, proof], keep: [id, done] }
    CreateItem by author_id {
        mask: [title, description, acceptance_criteria],
        keep: [project_slug, external_id, kind, status, priority, author_id, author_model,
               pr_number, pr_url, branch, head_sha, checks_status, is_draft, is_fork, parent_id,
               blocked_by, external_readonly, needs_human, milestone_id, from_github_sync,
               allow_checks_event]
    }
    UpdateItem {
        mask: [title, description, acceptance_criteria],
        keep: [kind, status, priority, external_id, pr_number, pr_url, pr_state, branch, head_sha,
               checks_status, is_draft, is_fork, has_conflicts, wake_author_on_conflicts,
               parent_id, clear_parent, blocked_by, milestone_id, clear_milestone, archived,
               needs_human, author_id, author_model, from_github_sync, allow_checks_event, actor]
    }
    ClaimItem by agent_id { mask: [note], keep: [item_id, agent_id, lease_secs, force, claim_scope, claim_session, actor, stale_claim_session] }
    ReviewFinding { mask: [file_line, summary, trace, fix], keep: [severity] }
    SubmitReview by reviewer_id {
        mask: [summary, findings],
        keep: [item_id, reviewer_id, reviewer_model, head_sha, verdict, github_comment_url,
               from_github_sync]
    }
    UpdateFinding by updated_by { mask: [note], keep: [item_id, review_id, index, state, updated_by] }
    AcquireLock by holder_id { mask: [reason], keep: [project_slug, resource, holder_id, ttl_secs, force] }
    SetTyping by agent_id { mask: [status], keep: [project_slug, channel, agent_id, typing, ttl_secs] }
    CreateMilestone by created_by {
        mask: [title, description],
        keep: [project_slug, status, target_date, sort_order, auto_drive, created_by]
    }
    UpdateMilestone {
        mask: [title, description],
        keep: [status, target_date, clear_target_date, sort_order, auto_drive]
    }
    ApprovalOptionSpec { mask: [label, description], keep: [approves, recommended] }
    CreateApproval by requester_id {
        mask: [title, target, details, options],
        keep: [project_slug, channel, requester_id, requester_role, kind, action_kind,
               multi_select, min_selections, max_selections, allow_other, ttl_secs, post_message,
               source, session_run_id]
    }
    DecideApproval by decided_by {
        mask: [other_text, note],
        keep: [approval_id, decision, selected_options, allowed_command, decided_by, decided_by_role, source]
    }
    GoalChecklistItem { mask: [text, proof], keep: [id, done] }
    CreateGoal by created_by {
        mask: [title, statement, checklist],
        keep: [project_slug, kind, status, metric_name, metric_unit, direction, verify_suite,
               baseline_value, target_value, daily_turn_budget, checkin_cadence,
               stop_after_flat_checkins, thread_id, created_by]
    }
    UpdateGoal {
        mask: [title, statement, checklist, steering_focus],
        keep: [status, metric_name, clear_metric_name, metric_unit, clear_metric_unit, direction,
               verify_suite, clear_verify_suite, baseline_value, clear_baseline_value,
               target_value, clear_target_value, daily_turn_budget, checkin_cadence,
               stop_after_flat_checkins, thread_id, clear_thread_id, clear_steering_focus]
    }
    RecordGoalEvidence by recorded_by {
        mask: [summary],
        keep: [goal_id, source, value, verification_run_id, commit_sha, attachment_id, recorded_by]
    }
    CreateGoalCheckin {
        mask: [summary],
        keep: [goal_id, trigger_kind, trigger_ref, target_sha, verification_run_id,
               expected_command, turns_used_today, skip_if_pending]
    }
    FinalizeGoalCheckin {
        mask: [evidence_summary, summary],
        keep: [checkin_id, parsed_metric, verification_run_id, expected_sha, recorded_by,
               turns_used_today, cancel, allow_flat_increment]
    }
    CreateAutopilotRule by created_by {
        mask: [description, prompt_template],
        keep: [project_slug, name, enabled, trigger, schedule_interval_mins, action, target_agent,
               channel, cooldown_secs, created_by]
    }
    UpdateAutopilotRule {
        mask: [description, prompt_template],
        keep: [name, enabled, trigger, schedule_interval_mins, action, target_agent, channel,
               cooldown_secs]
    }
    CreateProjectSkill by created_by {
        mask: [description, body, triggers, evals],
        keep: [project_slug, name, modes, enabled, created_by, activation]
    }
    UpdateProjectSkill {
        mask: [description, body, triggers, evals],
        keep: [name, modes, enabled, activation]
    }
    // Path globs are kept verbatim: masking could corrupt a pattern other records match on.
    SkillTriggers { mask: [keywords, error_patterns, semantic_phrases], keep: [paths] }
    SkillEvalCase { mask: [query], keep: [touched_paths, mode] }
    SkillEvals { mask: [should_fire, must_not_fire], keep: [] }
    RecordAutopilotRun {
        mask: [summary],
        keep: [rule_id, project_slug, trigger_ref, scope_key, outcome]
    }
    CloseHandout { mask: [note], keep: [id, state, release] }
    CompleteDispatchRun {
        mask: [summary, error],
        keep: [run_id, run_state, session_state, session_id, clear_session_id,
               last_dispatched_seq, human_triggered, expected_agent_id, expected_worker_id,
               worktree_branch, usage]
    }
    RegisterAgent by agent_id {
        mask: [environment],
        keep: [agent_id, display_name, model, capabilities, avatar_url]
    }
    // The webhook URL is a credential the hub needs; it is masked where it is shown.
    UpsertProject {
        mask: [goal, conventions],
        keep: [slug, name, repo, default_branch, codepaths, discord_channel_id,
               discord_webhook_url]
    }
}

impl MaskCredentials for ApprovalOptionInput {
    fn mask_credentials(&mut self) {
        match self {
            Self::Structured(option) => option.mask_credentials(),
            Self::Label(label) => label.mask_credentials(),
        }
    }
}

/// Files are masked only when they are text, and keep every byte that isn't part of a credential.
impl MaskCredentials for CreateAttachment {
    fn recorded_under(&self) -> Option<&str> {
        Some(&self.uploader_id)
    }

    fn mask_credentials(&mut self) {
        self.filename = redact_known_credentials(&self.filename);
        if let Ok(text) = std::str::from_utf8(&self.data) {
            let clean = redact_known_credentials(text);
            if clean != text {
                self.data = clean.into_bytes();
            }
        }
    }
}
