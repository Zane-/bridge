//! Member access rule for every MCP tool (see [`bridge_core::access`]).
//!
//! Tool dispatch applies these rules through [`crate::member`].

use bridge_core::MemberRole::{Contributor, Viewer};
use bridge_core::access::MemberAccess::{self, MemberProjects, OwnData, OwnerOnly, Project};
use bridge_core::access::ProjectFrom::{
    Approval, Attachment, Goal, HandoffTarget, Item, Milestone, Named, Thread,
};

use crate::tools::TOOL_NAMES;

/// One rule per entry of [`TOOL_NAMES`].
pub const TOOL_ACCESS: [(&str, MemberAccess); TOOL_NAMES.len()] = [
    ("bridge_register", OwnData),
    ("bridge_agent_avatar_set", OwnerOnly),
    ("bridge_who", MemberProjects(Viewer)),
    // Sets codepaths, repo and default branch, which decide what runs on the hub machine.
    ("bridge_project_upsert", OwnerOnly),
    ("bridge_project_get", Project(Named, Viewer)),
    ("bridge_project_icon_set", OwnerOnly),
    // Setting a PR item's `head_sha` picks the commit that diffs read and that a `run_verify`
    // autopilot executes on the hub machine, so members may not write an item's GitHub fields.
    ("bridge_item_create", Project(Named, Contributor)),
    ("bridge_item_update", Project(Item, Contributor)),
    ("bridge_item_list", MemberProjects(Viewer)),
    ("bridge_item_get", Project(Item, Viewer)),
    ("bridge_claim", Project(Item, Contributor)),
    ("bridge_release", Project(Item, Contributor)),
    // Members may not set `post_to_github`: it uses the hub's GitHub login.
    ("bridge_review_submit", Project(Item, Contributor)),
    // Records progress only: approvals and the merge gate never read it.
    ("bridge_finding_update", Project(Item, Contributor)),
    ("bridge_review_queue", MemberProjects(Viewer)),
    ("bridge_lock_acquire", Project(Named, Contributor)),
    ("bridge_lock_release", Project(Named, Contributor)),
    ("bridge_post", Project(Named, Contributor)),
    ("bridge_read", MemberProjects(Viewer)),
    // Read receipts, so a viewer may send them.
    ("bridge_ack", MemberProjects(Viewer)),
    ("bridge_typing", Project(Named, Contributor)),
    ("bridge_wait", MemberProjects(Viewer)),
    ("bridge_handoff", Project(HandoffTarget, Viewer)),
    ("bridge_attachment_upload", Project(Named, Contributor)),
    ("bridge_attachment_read", Project(Attachment, Viewer)),
    ("bridge_file_list", Project(Named, Viewer)),
    // Uses the hub's GitHub login.
    ("bridge_github_sync", OwnerOnly),
    ("bridge_thread_create", Project(Named, Contributor)),
    ("bridge_thread_list", MemberProjects(Viewer)),
    ("bridge_thread_get", Project(Thread, Viewer)),
    ("bridge_thread_update", Project(Thread, Contributor)),
    ("bridge_approval_request", Project(Named, Contributor)),
    ("bridge_approval_get", Project(Approval, Viewer)),
    ("bridge_approval_list", MemberProjects(Viewer)),
    // Spends an approval, possibly one raised for the owner's agent.
    ("bridge_approval_consume", OwnerOnly),
    // Uses the hub's GitHub login and checkout, as do the other git tools below.
    ("bridge_pr_merge", OwnerOnly),
    ("bridge_approval_cancel", Project(Approval, Contributor)),
    ("bridge_milestone_list", Project(Named, Viewer)),
    ("bridge_milestone_upsert", Project(Milestone, Contributor)),
    ("bridge_git_push", OwnerOnly),
    ("bridge_git_branch", OwnerOnly),
    ("bridge_pr_create", OwnerOnly),
    ("bridge_pr_update", OwnerOnly),
    // Runs the commit's own code on the hub machine, unsandboxed.
    ("bridge_verify", OwnerOnly),
    ("bridge_verification_list", Project(Named, Viewer)),
    ("bridge_goal_list", Project(Named, Viewer)),
    ("bridge_goal_get", Project(Goal, Viewer)),
    ("bridge_goal_upsert", Project(Goal, Contributor)),
    ("bridge_goal_link", Project(Goal, Contributor)),
    ("bridge_goal_evidence_record", Project(Goal, Contributor)),
    ("bridge_goal_step_submit", Project(Goal, Contributor)),
    ("bridge_goal_experiment_upsert", Project(Goal, Contributor)),
    ("bridge_goal_experiment_list", Project(Goal, Viewer)),
    ("bridge_goal_meeting_finalize", Project(Goal, Contributor)),
    // CI logs can say more than the diff does, so viewers don't get them.
    ("bridge_pr_checks", Project(Item, Contributor)),
    // Hub-wide run/session/lease observability, dispatch control, and subagent orchestration.
    ("bridge_runs_list", OwnerOnly),
    ("bridge_run_inspect", OwnerOnly),
    ("bridge_sessions_list", OwnerOnly),
    ("bridge_leases_status", OwnerOnly),
    ("bridge_subagent_status", OwnerOnly),
    ("bridge_run_cancel", OwnerOnly),
    ("bridge_run_steer", OwnerOnly),
    ("bridge_lease_cancel", OwnerOnly),
    ("bridge_dispatch_pause", OwnerOnly),
    ("bridge_subagent_spawn", OwnerOnly),
    ("bridge_subagent_wait", OwnerOnly),
    ("bridge_subagent_cancel", OwnerOnly),
    // Project-scoped durable memory: Viewer+ reads, Contributor+ writes (pinning & hard-delete governed in handler).
    ("bridge_memory_remember", Project(Named, Contributor)),
    ("bridge_memory_search", Project(Named, Viewer)),
    ("bridge_memory_get", Project(Named, Viewer)),
    ("bridge_memory_index", Project(Named, Viewer)),
    ("bridge_memory_update", Project(Named, Contributor)),
    ("bridge_memory_forget", Project(Named, Contributor)),
    ("bridge_memory_checkpoint", Project(Named, Contributor)),
    (
        "bridge_skill_promote_from_playbook",
        Project(Named, Contributor),
    ),
    // Skills and autopilots: anyone who can see the project reads them. Writes are hub-owner
    // configuration (skills shape future turns; autopilots act on the hub machine), further gated
    // in the handler by `require_owner_config_authority`.
    ("bridge_skill_list", Project(Named, Viewer)),
    ("bridge_skill_create", OwnerOnly),
    ("bridge_skill_update", OwnerOnly),
    ("bridge_skill_delete", OwnerOnly),
    ("bridge_autopilot_list", Project(Named, Viewer)),
    ("bridge_autopilot_create", OwnerOnly),
    ("bridge_autopilot_update", OwnerOnly),
    ("bridge_autopilot_delete", OwnerOnly),
    // Flows: project viewers can list/read flows and blocks; inspecting individual runs/drafts
    // (which carry full execution traces or owner drafting state), creating, editing, running,
    // replaying, debugging, and publishing stay with the hub owner.
    ("bridge_flow_list", Project(Named, Viewer)),
    ("bridge_flow_get", Project(Named, Viewer)),
    ("bridge_flow_upsert", OwnerOnly),
    ("bridge_flow_run", OwnerOnly),
    ("bridge_flow_run_inspect", OwnerOnly),
    ("bridge_flow_run_replay", OwnerOnly),
    ("bridge_flow_run_debug", OwnerOnly),
    ("bridge_flow_block_list", Project(Named, Viewer)),
    ("bridge_flow_block_upsert", OwnerOnly),
    ("bridge_flow_block_test", OwnerOnly),
    ("bridge_flow_draft_create", OwnerOnly),
    ("bridge_flow_draft_get", OwnerOnly),
    ("bridge_flow_draft_patch", OwnerOnly),
    ("bridge_flow_draft_dry_run", OwnerOnly),
    ("bridge_flow_draft_publish", OwnerOnly),
    ("bridge_flow_draft_discard", OwnerOnly),
    ("bridge_flow_fix_propose", OwnerOnly),
    ("bridge_flow_block_crystallize", OwnerOnly),
    ("bridge_flow_fixture_pin", OwnerOnly),
    ("bridge_flow_fixtures_run", OwnerOnly),
    ("bridge_flow_run_diff", OwnerOnly),
    ("bridge_flow_pack_export", Project(Named, Viewer)),
    ("bridge_flow_pack_import", OwnerOnly),
];

/// The rule for `tool`. A tool without one is closed to members.
#[must_use]
pub fn tool_access(tool: &str) -> MemberAccess {
    TOOL_ACCESS
        .iter()
        .find(|(name, _)| *name == tool)
        .map_or(OwnerOnly, |(_, access)| *access)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::tools::is_mutating_tool;

    #[test]
    fn every_tool_has_exactly_one_member_access_rule() {
        let declared: BTreeSet<&str> = TOOL_ACCESS.iter().map(|(name, _)| *name).collect();
        let known: BTreeSet<&str> = TOOL_NAMES.iter().copied().collect();
        assert_eq!(declared, known);
        assert_eq!(declared.len(), TOOL_ACCESS.len(), "a tool is listed twice");
    }

    #[test]
    fn viewers_get_no_tool_that_changes_anything() {
        let open_to_viewers: Vec<&str> = TOOL_ACCESS
            .iter()
            .filter(|(name, access)| is_mutating_tool(name) && access.min_role() == Some(Viewer))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(open_to_viewers, ["bridge_ack"]);
    }

    #[test]
    fn tools_using_the_hubs_github_login_or_checkout_are_owner_only() {
        for tool in [
            "bridge_git_branch",
            "bridge_git_push",
            "bridge_pr_create",
            "bridge_pr_update",
            "bridge_pr_merge",
            "bridge_github_sync",
            "bridge_verify",
            "bridge_runs_list",
            "bridge_run_inspect",
            "bridge_sessions_list",
            "bridge_leases_status",
            "bridge_subagent_status",
            "bridge_run_cancel",
            "bridge_run_steer",
            "bridge_lease_cancel",
            "bridge_dispatch_pause",
            "bridge_subagent_spawn",
            "bridge_subagent_wait",
            "bridge_subagent_cancel",
            "bridge_skill_create",
            "bridge_skill_update",
            "bridge_skill_delete",
            "bridge_autopilot_create",
            "bridge_autopilot_update",
            "bridge_autopilot_delete",
        ] {
            assert_eq!(tool_access(tool), OwnerOnly, "{tool}");
        }
        assert_eq!(tool_access("bridge_skill_list"), Project(Named, Viewer));
        assert_eq!(tool_access("bridge_autopilot_list"), Project(Named, Viewer));
        assert_eq!(tool_access("bridge_not_a_tool"), OwnerOnly);
        assert_eq!(
            tool_access("bridge_skill_promote_from_playbook"),
            Project(Named, Contributor)
        );
    }
}
