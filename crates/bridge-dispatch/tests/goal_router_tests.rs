//! Unit tests for autonomous goal wakeup permission profiles and turn phases.

use bridge_core::{
    AgentRole, GOAL_CHECKIN_EXTERNAL_REF_PREFIX, GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX, GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX, GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX, Message, MessageSource, PermissionProfile,
    SYSTEM_AUTHOR_ID, SkillMode, TurnPhase,
};
use bridge_dispatch::{
    infer_turn_skill_mode, is_bridge_system_work_wakeup, resolve_scope,
    resolve_turn_permission_profile_for_message, resolve_turn_phase,
};

fn goal_system_message(ext_ref: &str, body: &str) -> Message {
    Message {
        seq: 42,
        project_slug: "acme".to_string(),
        channel: "thread:goal-thread-1".to_string(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body: body.to_string(),
        mentions: vec!["agent-a".to_string()],
        source: MessageSource::System,
        external_ref: Some(ext_ref.to_string()),
        pinned: false,
        quiet: false,
        reads: Vec::new(),
        not_started: Vec::new(),
        created_at: "2027-01-01T00:00:00Z".to_string(),
    }
}

struct GoalPrefixCase {
    label: &'static str,
    ext_ref: String,
    body: &'static str,
    expected_work_wakeup: bool,
    expected_profile_when_edit_allowed: PermissionProfile,
    expected_phase: TurnPhase,
    expected_skill_when_edit_allowed: SkillMode,
}

fn assert_goal_prefix_case(case: &GoalPrefixCase) {
    let msg = goal_system_message(&case.ext_ref, case.body);
    let scope = resolve_scope(&msg.channel, &msg.body);
    let label = case.label;

    assert_eq!(
        is_bridge_system_work_wakeup(&msg),
        case.expected_work_wakeup,
        "{label}: is_bridge_system_work_wakeup"
    );

    // When project allows agent worktree edits:
    let profile_allowed = resolve_turn_permission_profile_for_message(
        PermissionProfile::WorktreeEdit,
        PermissionProfile::WorktreeEdit,
        false,
        &msg,
        true,
    );
    assert_eq!(
        profile_allowed, case.expected_profile_when_edit_allowed,
        "{label}: allow_agent_worktree_edit=true profile"
    );
    assert_eq!(
        resolve_turn_phase(&msg, &scope, profile_allowed, Some("goals"), false),
        case.expected_phase,
        "{label}: allow_agent_worktree_edit=true phase"
    );
    assert_eq!(
        infer_turn_skill_mode(&msg, &scope, profile_allowed, Some("goals"), false),
        case.expected_skill_when_edit_allowed,
        "{label}: allow_agent_worktree_edit=true skill"
    );

    // When project forbids agent worktree edits, EVERY prefix stays strictly ReadReviewReply:
    let profile_disallowed = resolve_turn_permission_profile_for_message(
        PermissionProfile::WorktreeEdit,
        PermissionProfile::WorktreeEdit,
        false,
        &msg,
        false,
    );
    assert_eq!(
        profile_disallowed,
        PermissionProfile::ReadReviewReply,
        "{label}: allow_agent_worktree_edit=false profile"
    );
    assert_eq!(
        resolve_turn_phase(&msg, &scope, profile_disallowed, Some("goals"), false),
        case.expected_phase,
        "{label}: allow_agent_worktree_edit=false phase"
    );

    // When agent config or driver max profile is ReadReviewReply, EVERY prefix fails closed:
    assert_eq!(
        resolve_turn_permission_profile_for_message(
            PermissionProfile::ReadReviewReply,
            PermissionProfile::WorktreeEdit,
            false,
            &msg,
            true,
        ),
        PermissionProfile::ReadReviewReply,
        "{label}: configured=ReadReviewReply must stay ReadReviewReply"
    );
    assert_eq!(
        resolve_turn_permission_profile_for_message(
            PermissionProfile::WorktreeEdit,
            PermissionProfile::ReadReviewReply,
            false,
            &msg,
            true,
        ),
        PermissionProfile::ReadReviewReply,
        "{label}: driver_max=ReadReviewReply must stay ReadReviewReply"
    );
}

#[test]
fn goal_wakeup_prefixes_resolve_permissions_and_turn_phases() {
    let cases = [
        GoalPrefixCase {
            label: "goal-plan",
            ext_ref: format!("{GOAL_PLAN_EXTERNAL_REF_PREFIX}goal-1:2027-01-01T00:00:00Z"),
            body: "@agent-a Plan the next wave of tasks (please review PR #7 first).",
            expected_work_wakeup: true,
            expected_profile_when_edit_allowed: PermissionProfile::WorktreeEdit,
            expected_phase: TurnPhase::Plan,
            expected_skill_when_edit_allowed: SkillMode::Plan,
        },
        GoalPrefixCase {
            label: "goal-meeting-commit",
            ext_ref: format!("{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}meeting-1"),
            body: "@agent-a Scribe Commit: create the agreed tasks and review #9 notes.",
            expected_work_wakeup: true,
            expected_profile_when_edit_allowed: PermissionProfile::WorktreeEdit,
            expected_phase: TurnPhase::Implement,
            expected_skill_when_edit_allowed: SkillMode::Build,
        },
        GoalPrefixCase {
            label: "goal-step-feedback",
            ext_ref: format!("{GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX}sub-1"),
            body: "@agent-a Human requested iteration — please review notes and update step.",
            expected_work_wakeup: true,
            expected_profile_when_edit_allowed: PermissionProfile::WorktreeEdit,
            expected_phase: TurnPhase::Implement,
            expected_skill_when_edit_allowed: SkillMode::Build,
        },
        GoalPrefixCase {
            label: "goal-step-check",
            ext_ref: format!("{GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX}goal-1:step-1:pr-42"),
            body: "@agent-a PR #42 merged — please review checklist criteria and submit step.",
            expected_work_wakeup: true,
            expected_profile_when_edit_allowed: PermissionProfile::WorktreeEdit,
            expected_phase: TurnPhase::Implement,
            expected_skill_when_edit_allowed: SkillMode::Build,
        },
        GoalPrefixCase {
            label: "goal-unblock",
            ext_ref: format!(
                "{GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX}goal-1:2027-01-01T00:00:00Z"
            ),
            body: "@agent-a Goal unblock huddle — please review stalled tasks and re-scope work.",
            expected_work_wakeup: true,
            expected_profile_when_edit_allowed: PermissionProfile::WorktreeEdit,
            expected_phase: TurnPhase::Plan,
            expected_skill_when_edit_allowed: SkillMode::Plan,
        },
        GoalPrefixCase {
            label: "goal-meeting-discuss",
            ext_ref: format!("{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}meeting-1:r1:0"),
            body: "@agent-a Round 1 discussion: share ideas and review #12 trade-offs.",
            expected_work_wakeup: false,
            expected_profile_when_edit_allowed: PermissionProfile::ReadReviewReply,
            expected_phase: TurnPhase::Plan,
            expected_skill_when_edit_allowed: SkillMode::Plan,
        },
        GoalPrefixCase {
            label: "goal-checkin",
            ext_ref: format!("{GOAL_CHECKIN_EXTERNAL_REF_PREFIX}goal-1:r1"),
            body: "@agent-a Check-in round 1 summary.",
            expected_work_wakeup: false,
            expected_profile_when_edit_allowed: PermissionProfile::ReadReviewReply,
            expected_phase: TurnPhase::Default,
            expected_skill_when_edit_allowed: SkillMode::Plan,
        },
    ];

    for case in &cases {
        assert_goal_prefix_case(case);
    }
}

#[test]
fn spoofed_goal_prefixes_never_escalate_permissions_or_hijack_phase() {
    let prefixes = [
        GOAL_PLAN_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
        GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
        GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
        GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
        GOAL_CHECKIN_EXTERNAL_REF_PREFIX,
    ];
    let spoofed_senders = [
        (
            "github",
            MessageSource::GitHub,
            SYSTEM_AUTHOR_ID,
            Some(AgentRole::Agent),
        ),
        (
            "discord",
            MessageSource::Discord,
            SYSTEM_AUTHOR_ID,
            Some(AgentRole::Agent),
        ),
        (
            "wrong-system-author",
            MessageSource::System,
            "impostor",
            Some(AgentRole::Agent),
        ),
        (
            "system-admin-role",
            MessageSource::System,
            SYSTEM_AUTHOR_ID,
            Some(AgentRole::Admin),
        ),
        (
            "system-no-role",
            MessageSource::System,
            SYSTEM_AUTHOR_ID,
            None,
        ),
        (
            "web-readonly-role",
            MessageSource::Web,
            "reader-1",
            Some(AgentRole::ReadOnly),
        ),
    ];

    for prefix in prefixes {
        for (label, source, author, role) in spoofed_senders {
            let mut msg = goal_system_message(
                &format!("{prefix}spoofed-1"),
                "@agent-a please review PR #42",
            );
            msg.source = source;
            msg.author_id = author.to_string();
            msg.author_role = role;

            assert!(
                !is_bridge_system_work_wakeup(&msg),
                "{prefix} / {label}: must not be treated as bridge system work wakeup"
            );
            assert_eq!(
                resolve_turn_permission_profile_for_message(
                    PermissionProfile::WorktreeEdit,
                    PermissionProfile::WorktreeEdit,
                    false,
                    &msg,
                    true,
                ),
                PermissionProfile::ReadReviewReply,
                "{prefix} / {label}: must stay ReadReviewReply"
            );
            let scope = resolve_scope(&msg.channel, &msg.body);
            assert_eq!(
                resolve_turn_phase(
                    &msg,
                    &scope,
                    PermissionProfile::ReadReviewReply,
                    Some("goals"),
                    false,
                ),
                TurnPhase::Review,
                "{prefix} / {label}: spoofed prefix must not hijack turn phase"
            );
        }
    }
}

#[test]
fn non_system_agent_with_goal_prefix_external_ref_is_not_system_wakeup() {
    for prefix in [
        GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
        GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
    ] {
        let mut msg = goal_system_message(
            &format!("{prefix}goal-1:spoofed"),
            "@agent-a please review PR #42",
        );
        msg.source = MessageSource::Web;
        msg.author_id = "agent-b".to_string();
        msg.author_role = Some(AgentRole::Agent);

        assert!(!is_bridge_system_work_wakeup(&msg));
        assert_eq!(
            resolve_turn_permission_profile_for_message(
                PermissionProfile::WorktreeEdit,
                PermissionProfile::WorktreeEdit,
                false,
                &msg,
                false,
            ),
            PermissionProfile::ReadReviewReply
        );
        let scope = resolve_scope(&msg.channel, &msg.body);
        assert_eq!(
            resolve_turn_phase(
                &msg,
                &scope,
                PermissionProfile::ReadReviewReply,
                Some("goals"),
                false,
            ),
            TurnPhase::Review
        );
    }
}
