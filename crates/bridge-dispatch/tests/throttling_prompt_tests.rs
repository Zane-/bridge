//! Tests ensuring dispatched turn prompts include exponential-backoff throttling directives.

use bridge_core::PermissionProfile;
use bridge_dispatch::{ProjectMergePolicy, TurnPromptInput, build_turn_prompt};

fn make_input(profile: PermissionProfile) -> TurnPromptInput<'static> {
    TurnPromptInput {
        agent_id: "agent-a",
        project: None,
        thread: None,
        project_slug: "demo",
        scope_key: "channel:general",
        reply_channel: "general",
        permission_profile: profile,
        cwd: None,
        worktree_branch: None,
        worktree_rotated_from: None,
        worktree_dirty_warning: None,
        allow_approval_gated_merge: false,
        merge_policy: ProjectMergePolicy::ApprovalCardRequired,
        resumed: false,
        prior_context: &[],
        new_messages: &[],
        lead_roster: None,
        skills_section: None,
        project_memory_section: None,
        collaborator: false,
        subagent: None,
    }
}

#[test]
fn both_dispatched_profiles_include_throttled_exponential_backoff_directive() {
    for profile in [
        PermissionProfile::ReadReviewReply,
        PermissionProfile::WorktreeEdit,
    ] {
        let prompt = build_turn_prompt(&make_input(profile));
        assert!(
            prompt.contains("Throttling & exponential backoff:"),
            "missing throttling section for {profile:?}"
        );
        assert!(
            prompt.contains(r#"code: "throttled""#),
            "missing throttled code guidance for {profile:?}"
        );
        assert!(
            prompt.contains("retry_after_secs"),
            "missing retry_after_secs guidance for {profile:?}"
        );
        assert!(
            prompt.contains("exponential backoff"),
            "missing exponential backoff guidance for {profile:?}"
        );
        assert!(
            prompt.contains("bridge_lock_release"),
            "missing exempt relief tools note for {profile:?}"
        );
    }
}
