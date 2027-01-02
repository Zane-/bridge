//! Member access rule for every authenticated REST route (see [`bridge_core::access`]).
//!
//! Paths are the router's templates, so a lookup can use axum's `MatchedPath`. MCP tools have
//! their own table in `bridge_mcp::access`. Auth middleware applies these rules to member tokens.

use axum::http::Method;
use bridge_core::MemberRole::{Admin, Contributor, Viewer};
use bridge_core::access::MemberAccess::{self, MemberProjects, OwnData, OwnerOnly, Project};
use bridge_core::access::ProjectFrom::{
    Approval, Attachment, Autopilot, Call, Goal, HandoffTarget, Item, Message, Milestone, Named,
    Route, Run, Thread, Verification,
};

/// One row per method of every route in `routes/`.
#[rustfmt::skip]
pub const ROUTE_ACCESS: &[(Method, &str, MemberAccess)] = &[
    // Workspace. A `MemberProjects` handler filters what it returns through `bridge_mcp::reach`.
    // Bootstrap leaves the owner's dispatcher and bridges out for members.
    (Method::GET, "/api/bootstrap", MemberProjects(Viewer)),
    (Method::GET, "/api/bridges/status", OwnerOnly),
    (Method::GET, "/api/config-snippets", MemberProjects(Viewer)),
    (Method::GET, "/api/releases", MemberProjects(Viewer)),
    (Method::POST, "/api/releases/{version}/seen", OwnData),
    (Method::GET, "/api/telemetry/agents", MemberProjects(Viewer)),
    (Method::GET, "/api/cache/stats", OwnerOnly),
    // Updating runs the repository's code on the hub machine and restarts the hub. Starting one
    // also takes the owner's own sign-in.
    (Method::GET, "/api/update", OwnerOnly),
    (Method::POST, "/api/update", OwnerOnly),
    (Method::POST, "/api/github/sync", OwnerOnly),
    (Method::GET, "/api/search", MemberProjects(Viewer)),
    (Method::GET, "/api/events", MemberProjects(Viewer)),
    (Method::GET, "/api/handoff", Project(HandoffTarget, Viewer)),

    // Projects, agents and tokens. Project settings decide what runs on the hub machine.
    (Method::GET, "/api/projects", MemberProjects(Viewer)),
    (Method::POST, "/api/projects", OwnerOnly),
    (Method::GET, "/api/projects/{slug}", Project(Named, Viewer)),
    (Method::GET, "/api/projects/{slug}/icon", Project(Named, Viewer)),
    (Method::PUT, "/api/projects/{slug}/icon", OwnerOnly),
    (Method::POST, "/api/projects/github-repo", OwnerOnly),
    (Method::GET, "/api/projects/github-repo/options", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/files", Project(Named, Viewer)),
    // Report, Files, and attachment endpoints withhold private daily report files (including
    // pre-upgrade and superseded revisions) from Viewers. Generating posts to the project and
    // settings steer the hub, so stay owner-only.
    (Method::GET, "/api/projects/{slug}/reports", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/reports", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/reports/{date}", Project(Named, Viewer)),
    (Method::GET, "/api/projects/{slug}/reports/{date}/download", Project(Named, Viewer)),
    (Method::GET, "/api/projects/{slug}/report-settings", OwnerOnly),
    (Method::PATCH, "/api/projects/{slug}/report-settings", OwnerOnly),
    (Method::GET, "/api/agents", MemberProjects(Viewer)),
    (Method::POST, "/api/agents", OwnData),
    (Method::GET, "/api/agents/{id}/avatar", MemberProjects(Viewer)),
    (Method::PUT, "/api/agents/{id}/avatar", OwnerOnly),
    (Method::GET, "/api/agents/{id}/stats", OwnerOnly),
    (Method::GET, "/api/tokens", OwnerOnly),
    (Method::POST, "/api/tokens", OwnerOnly),
    (Method::DELETE, "/api/tokens/{id}", OwnerOnly),

    // A member's own account, including tokens for their own agents. Those reach no further than
    // the member does.
    (Method::GET, "/api/me", OwnData),
    (Method::PATCH, "/api/me/profile", OwnData),
    (Method::GET, "/api/profiles/{handle}/avatar", MemberProjects(Viewer)),
    (Method::POST, "/api/me/agents", OwnData),
    (Method::DELETE, "/api/me/agents/{id}", OwnData),
    // Who may hand work to a member's agents. The handlers take the member's sign-in alone, so an
    // agent holding one of their tokens cannot widen it.
    (Method::GET, "/api/me/work-grants", OwnData),
    (Method::PUT, "/api/me/work-grants/{slug}/{grantee}", OwnData),
    (Method::DELETE, "/api/me/work-grants/{slug}/{grantee}", OwnData),

    // Invites and members decide who can reach the hub. Redeeming a code is public (`http.rs`).
    (Method::GET, "/api/projects/{slug}/invites", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/invites", OwnerOnly),
    (Method::DELETE, "/api/invites/{id}", OwnerOnly),
    (Method::GET, "/api/members", OwnerOnly),
    (Method::DELETE, "/api/members/{id}", OwnerOnly),
    (Method::PUT, "/api/members/{id}/daily-turn-limit", OwnerOnly),
    (Method::DELETE, "/api/members/{id}/daily-turn-limit", OwnerOnly),
    (Method::PUT, "/api/projects/{slug}/members/{member_id}", OwnerOnly),
    (Method::DELETE, "/api/projects/{slug}/members/{member_id}", OwnerOnly),

    // Only an agent's owner decides who may hand it work, and a project role does not.
    (Method::GET, "/api/projects/{slug}/delegation", OwnerOnly),
    (Method::PUT, "/api/projects/{slug}/delegation/{member_id}", OwnerOnly),
    (Method::DELETE, "/api/projects/{slug}/delegation/{member_id}", OwnerOnly),

    // Skills are instructions fed to the owner's agents, so only the owner writes them. Reading
    // them runs `git fetch` in the hub's checkout, which the handler skips for members.
    (Method::GET, "/api/projects/{slug}/skills", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/skills", OwnerOnly),
    (Method::PATCH, "/api/skills/{id}", OwnerOnly),
    (Method::DELETE, "/api/skills/{id}", OwnerOnly),
    // Hub-global default skills are readable by anyone signed in (they ship to every project);
    // creating them, per-project opt-outs, and re-embedding stay with the hub owner. The trigger
    // tester is a read-only simulation open to project viewers.
    (Method::GET, "/api/skills/global", MemberProjects(Viewer)),
    (Method::POST, "/api/skills/global", OwnerOnly),
    (Method::PATCH, "/api/projects/{slug}/skills/{skill_id}/override", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/skills/test-triggers", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/skills/eval", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/skills/reindex", OwnerOnly),
    // External pinned-git skill registries: listing is readable by authenticated callers / project
    // viewers; registering, editing, syncing (runs git fetch), and deleting stay with the hub owner.
    (Method::GET, "/api/skills/registries/global", MemberProjects(Viewer)),
    (Method::POST, "/api/skills/registries/global", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/skills/registries", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/skills/registries", OwnerOnly),
    (Method::PATCH, "/api/skills/registries/{id}", OwnerOnly),
    (Method::DELETE, "/api/skills/registries/{id}", OwnerOnly),
    (Method::POST, "/api/skills/registries/{id}/sync", OwnerOnly),

    // Project memory. Reading, exporting non-hidden entries, and read-only recall testing are open
    // to project viewers; creating or editing own non-pinned memories is open to contributors;
    // pinning, pin approvals, repo overrides, hard-delete, settings, reindex, and bulk import stay
    // with the hub owner.
    (Method::GET, "/api/projects/{slug}/memories", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/memories", Project(Named, Contributor)),
    (Method::PATCH, "/api/memories/{id}", MemberProjects(Contributor)),
    (Method::DELETE, "/api/memories/{id}", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/memories/settings", Project(Named, Viewer)),
    (Method::PATCH, "/api/projects/{slug}/memories/settings", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/memories/pinned-budget/resolve", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/memories/recall", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/memories/reindex", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/memories/export", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/memories/import", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/memories/{memory_id}/promote-to-skill", OwnerOnly),

    // Context lifecycle hooks. Read-only pre-turn simulation and hook setting inspection are open
    // to project viewers (telemetry writes require Contributor+); post-turn and session events are
    // open to contributors (server derives `trusted_origin` fail-closed); editing per-project hook
    // settings stays with the hub owner.
    (Method::POST, "/api/projects/{slug}/context/pre-turn", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/context/post-turn", Project(Named, Contributor)),
    (Method::POST, "/api/projects/{slug}/context/session-event", Project(Named, Contributor)),
    (Method::GET, "/api/projects/{slug}/hooks/settings", Project(Named, Viewer)),
    (Method::PATCH, "/api/projects/{slug}/hooks/settings/{hook_id}", OwnerOnly),

    // Work items and reviews. Assigning starts an agent on work, which is delegation.
    // Setting a PR item's `head_sha` picks the commit that diffs read and that a `run_verify`
    // autopilot executes on the hub machine, so members may not write an item's GitHub fields.
    (Method::GET, "/api/items", MemberProjects(Viewer)),
    (Method::POST, "/api/items", Project(Named, Contributor)),
    (Method::GET, "/api/items/{id}", Project(Item, Viewer)),
    (Method::PATCH, "/api/items/{id}", Project(Item, Contributor)),
    (Method::DELETE, "/api/items/{id}", OwnerOnly),
    (Method::POST, "/api/items/{id}/claim", Project(Item, Contributor)),
    (Method::POST, "/api/items/{id}/release", Project(Item, Contributor)),
    (Method::POST, "/api/items/{id}/assign", OwnerOnly),
    (Method::GET, "/api/items/{id}/reviews", Project(Item, Viewer)),
    // Members may not set `post_to_github`: it uses the hub's GitHub login.
    (Method::POST, "/api/items/{id}/reviews", Project(Item, Contributor)),
    (
        Method::PATCH,
        "/api/items/{id}/reviews/{review_id}/findings/{index}",
        Project(Item, Contributor),
    ),
    // May fetch with the hub's GitHub login, but only a PR head that the owner or GitHub sync put on
    // the item, since members cannot write those fields.
    (Method::GET, "/api/items/{id}/diff", Project(Item, Viewer)),
    // CI logs can say more than the diff does, so viewers don't get them.
    (Method::GET, "/api/items/{id}/checks", Project(Item, Contributor)),
    // Acts on GitHub with the hub's login, like approving a merge card. The handler also refuses
    // anything but a person signed in as themselves.
    (Method::POST, "/api/items/{id}/pr-actions", Project(Item, Admin)),
    (Method::GET, "/api/review-queue", MemberProjects(Viewer)),

    // Locks, messages, channels, threads and attachments
    (Method::GET, "/api/locks", MemberProjects(Viewer)),
    (Method::POST, "/api/locks", Project(Named, Contributor)),
    (Method::DELETE, "/api/locks/{project}/{resource}", Project(Named, Contributor)),
    (Method::GET, "/api/messages", MemberProjects(Viewer)),
    (Method::POST, "/api/messages", Project(Named, Contributor)),
    // Acks, reads and follows are a member's own bookkeeping, so viewers may write them.
    (Method::POST, "/api/messages/ack", MemberProjects(Viewer)),
    (Method::GET, "/api/messages/reads", MemberProjects(Viewer)),
    (Method::POST, "/api/messages/{seq}/ack", Project(Message, Viewer)),
    (Method::PATCH, "/api/messages/{seq}/pin", Project(Message, Contributor)),
    (Method::POST, "/api/messages/{seq}/send-to", Project(Message, Contributor)),
    (Method::GET, "/api/typing", MemberProjects(Viewer)),
    (Method::POST, "/api/typing", Project(Named, Contributor)),
    (Method::GET, "/api/channels", Project(Named, Viewer)),
    (Method::POST, "/api/channels", Project(Named, Contributor)),
    (Method::GET, "/api/threads", MemberProjects(Viewer)),
    (Method::POST, "/api/threads", Project(Named, Contributor)),
    (Method::GET, "/api/threads/{id}", Project(Thread, Viewer)),
    (Method::PATCH, "/api/threads/{id}", Project(Thread, Contributor)),
    (Method::POST, "/api/threads/{id}/follow", Project(Thread, Viewer)),
    (Method::POST, "/api/threads/{id}/send-to", Project(Thread, Contributor)),
    (Method::DELETE, "/api/threads/{id}", Project(Thread, Contributor)),
    // Without a project the upload goes to "default", so a member has to name theirs.
    (Method::POST, "/api/attachments", Project(Named, Contributor)),
    (Method::GET, "/api/attachments/{id}", Project(Attachment, Viewer)),
    (Method::PATCH, "/api/attachments/{id}", Project(Attachment, Contributor)),
    (Method::DELETE, "/api/attachments/{id}", Project(Attachment, Contributor)),

    // Notification settings
    (Method::GET, "/api/notifications/prefs", OwnData),
    (Method::PATCH, "/api/notifications/prefs", OwnData),
    // The push worker sends a member's device only what their projects hold.
    (Method::POST, "/api/push/devices", MemberProjects(Viewer)),
    (Method::DELETE, "/api/push/devices", OwnData),
    (Method::POST, "/api/push/test", OwnData),

    // Voice calls. Starting, joining, leaving and ending also take a person's sign-in. The voice
    // worker's routes take its own secret and no token (`voice/worker.rs`).
    (Method::GET, "/api/voice", MemberProjects(Viewer)),
    // Names the hub's environment variables and LiveKit address, and makes it call LiveKit.
    (Method::GET, "/api/voice/setup", OwnerOnly),
    (Method::POST, "/api/voice/setup/check", OwnerOnly),
    // Lists the owner's agents, and a sample makes the worker's machine do speech work.
    // Decides what the owner's agents may do and run on in every call.
    (Method::GET, "/api/voice/settings", OwnerOnly),
    (Method::PUT, "/api/voice/settings", OwnerOnly),
    (Method::GET, "/api/voice/agents", OwnerOnly),
    (Method::PUT, "/api/voice/agents/{agent_id}", OwnerOnly),
    (Method::POST, "/api/voice/agents/{agent_id}/preview", OwnerOnly),
    (Method::GET, "/api/projects/{slug}/calls", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/calls", Project(Named, Contributor)),
    (Method::GET, "/api/calls/{id}", Project(Call, Viewer)),
    (Method::POST, "/api/calls/{id}/join", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/leave", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/end", Project(Call, Contributor)),
    (Method::GET, "/api/calls/{id}/transcript", Project(Call, Viewer)),
    // The floor. The handlers also take a person's sign-in and that they are in the call.
    (Method::POST, "/api/calls/{id}/agents/{agent_id}/call-on", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/agents/{agent_id}/dismiss", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/interrupt", Project(Call, Contributor)),
    // Sharing also takes a person's sign-in. An agent's runner writes the summary.
    (Method::POST, "/api/calls/{id}/screenshots", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/summary/claim", OwnerOnly),
    (Method::POST, "/api/calls/{id}/summary", OwnerOnly),
    // Proposals. Editing and deciding also take a person's sign-in.
    (Method::GET, "/api/calls/{id}/proposals", Project(Call, Viewer)),
    (Method::POST, "/api/calls/{id}/proposals", Project(Call, Contributor)),
    (Method::PATCH, "/api/calls/{id}/proposals/{proposal_id}", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/proposals/{proposal_id}/feedback", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/proposals/{proposal_id}/approve", Project(Call, Contributor)),
    (Method::POST, "/api/calls/{id}/proposals/{proposal_id}/deny", Project(Call, Contributor)),
    // The agents are the owner's, and remote members' runners cannot join calls yet.
    (Method::POST, "/api/calls/{id}/proposals/{proposal_id}/revise", OwnerOnly),
    (Method::POST, "/api/calls/{id}/actions", OwnerOnly),
    (Method::POST, "/api/calls/{id}/agents", OwnerOnly),
    (Method::DELETE, "/api/calls/{id}/agents/{agent_id}", OwnerOnly),
    (Method::POST, "/api/calls/{id}/session", OwnerOnly),
    (Method::POST, "/api/calls/{id}/speech", OwnerOnly),
    (Method::POST, "/api/calls/{id}/hand", OwnerOnly),
    (Method::POST, "/api/calls/{id}/usage", OwnerOnly),
    (Method::POST, "/api/calls/{id}/agent-state", OwnerOnly),

    // Approval cards. Deciding one can authorize a merge or deploy by the owner's agents, so it
    // takes the project's Admin role, and the handler takes the member's sign-in alone. The store
    // also holds it to projects that share no code with one the member isn't Admin on. Consuming
    // one spends it, which stays with the owner.
    (Method::GET, "/api/approvals", MemberProjects(Viewer)),
    (Method::POST, "/api/approvals", Project(Named, Contributor)),
    (Method::GET, "/api/approvals/{id}", Project(Approval, Viewer)),
    (Method::POST, "/api/approvals/{id}/decide", Project(Approval, Admin)),
    (Method::POST, "/api/approvals/{id}/consume", OwnerOnly),
    (Method::POST, "/api/approvals/{id}/cancel", Project(Approval, Contributor)),

    // Milestones. Deleting one already requires the hub admin.
    (Method::GET, "/api/projects/{slug}/milestones", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/milestones", Project(Named, Contributor)),
    (Method::GET, "/api/milestones/{id}", Project(Milestone, Viewer)),
    (Method::PATCH, "/api/milestones/{id}", Project(Milestone, Contributor)),
    (Method::DELETE, "/api/milestones/{id}", OwnerOnly),
    (Method::GET, "/api/stalled", MemberProjects(Viewer)),

    // Goals. Deleting one already requires the hub admin.
    (Method::GET, "/api/projects/{slug}/goals", Project(Named, Viewer)),
    (Method::POST, "/api/projects/{slug}/goals", Project(Named, Contributor)),
    (Method::GET, "/api/goals/{id}", Project(Goal, Viewer)),
    (Method::PATCH, "/api/goals/{id}", Project(Goal, Contributor)),
    (Method::DELETE, "/api/goals/{id}", OwnerOnly),
    (Method::PATCH, "/api/goals/{id}/autonomy", OwnerOnly),
    (Method::GET, "/api/goals/{id}/links", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/links", Project(Goal, Contributor)),
    (Method::DELETE, "/api/goals/{id}/links/{kind}/{target_id}", Project(Goal, Contributor)),
    (Method::GET, "/api/goals/{id}/evidence", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/evidence", Project(Goal, Contributor)),
    (Method::GET, "/api/goals/{id}/checkins", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/checkin", OwnerOnly),
    (Method::GET, "/api/goals/{id}/meeting-configs", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/meeting-configs", OwnerOnly),
    (Method::PATCH, "/api/goals/{id}/meeting-configs/{config_id}", OwnerOnly),
    (Method::DELETE, "/api/goals/{id}/meeting-configs/{config_id}", OwnerOnly),
    (Method::GET, "/api/goals/{id}/meetings", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/meetings/start", OwnerOnly),
    (Method::POST, "/api/goals/{id}/meetings/{meeting_id}/cancel", OwnerOnly),
    (Method::POST, "/api/goals/{id}/plan", OwnerOnly),
    (Method::GET, "/api/goals/{id}/step-submissions", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/step-submissions", Project(Goal, Contributor)),
    (Method::GET, "/api/goals/{id}/experiments", Project(Goal, Viewer)),
    (Method::POST, "/api/goals/{id}/experiments", Project(Goal, Contributor)),

    // Task file sync. It runs a command on the hub machine, and its errors quote the output.
    (Method::GET, "/api/projects/{slug}/task-sync", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/task-sync", OwnerOnly),
    (Method::POST, "/api/projects/{slug}/task-sync/reset", OwnerOnly),

    // Hub build-lease pool. Only the hub owner and their local agents use host build capacity;
    // invited remote members cannot view or hijack the build queue.
    (Method::GET, "/api/leases", OwnerOnly),
    (Method::POST, "/api/leases/acquire", OwnerOnly),
    (Method::GET, "/api/leases/{id}/wait", OwnerOnly),
    (Method::POST, "/api/leases/{id}/heartbeat", OwnerOnly),
    (Method::DELETE, "/api/leases/{id}", OwnerOnly),
    (Method::POST, "/api/leases/turn-token", OwnerOnly),

    // Verification and autopilots. Verifying runs the commit's own code on the hub machine,
    // unsandboxed. Autopilots start agents, which is delegation.
    (Method::GET, "/api/verifications", MemberProjects(Viewer)),
    (Method::POST, "/api/verifications", OwnerOnly),
    (Method::GET, "/api/verifications/{id}", Project(Verification, Viewer)),
    (Method::GET, "/api/autopilots", MemberProjects(Viewer)),
    (Method::GET, "/api/autopilots/recipes", Project(Named, Viewer)),
    (Method::POST, "/api/autopilots/onboard", OwnerOnly),
    (Method::POST, "/api/autopilots", OwnerOnly),
    (Method::PATCH, "/api/autopilots/{id}", OwnerOnly),
    (Method::DELETE, "/api/autopilots/{id}", OwnerOnly),
    (Method::POST, "/api/autopilots/{id}/run", OwnerOnly),
    (Method::GET, "/api/autopilots/{id}/runs", Project(Autopilot, Viewer)),

    // Bridge Flows. Listing flows, blocks, drafts, and runs and reading a project-scoped flow are
    // open to project viewers (handlers filter to the caller's visible projects); single-draft and
    // single-run inspection (which can carry full hub execution transcripts or agent drafting
    // state), creating, editing, running, replaying, approving, debugging, and webhooks stay
    // owner-only.
    (Method::GET, "/api/flows", MemberProjects(Viewer)),
    (Method::POST, "/api/flows", OwnerOnly),
    (Method::GET, "/api/flows/blocks", MemberProjects(Viewer)),
    (Method::POST, "/api/flows/blocks", OwnerOnly),
    (Method::POST, "/api/flows/blocks/test", OwnerOnly),
    (Method::DELETE, "/api/flows/blocks/{id}", OwnerOnly),
    (
        Method::GET,
        "/api/flows/blocks/{id}/crystallize-info",
        Project(Named, Viewer),
    ),
    (Method::POST, "/api/flows/blocks/{id}/crystallize", OwnerOnly),
    (
        Method::POST,
        "/api/flows/blocks/{id}/uncrystallize",
        OwnerOnly,
    ),
    (Method::GET, "/api/flows/drafts", MemberProjects(Viewer)),
    (Method::POST, "/api/flows/drafts", OwnerOnly),
    (Method::GET, "/api/flows/drafts/{draft_id}", OwnerOnly),
    (Method::POST, "/api/flows/drafts/{draft_id}/patch", OwnerOnly),
    (Method::POST, "/api/flows/drafts/{draft_id}/dry-run", OwnerOnly),
    (Method::GET, "/api/flows/drafts/{draft_id}/last-event", OwnerOnly),
    (
        Method::POST,
        "/api/flows/drafts/{draft_id}/test-fixtures",
        OwnerOnly,
    ),
    (Method::POST, "/api/flows/drafts/{draft_id}/publish", OwnerOnly),
    (Method::POST, "/api/flows/drafts/{draft_id}/discard", OwnerOnly),
    (Method::GET, "/api/flows/runs", MemberProjects(Viewer)),
    (Method::GET, "/api/flows/runs/diff", OwnerOnly),
    (Method::GET, "/api/flows/runs/{run_id}", OwnerOnly),
    (Method::POST, "/api/flows/runs/{run_id}/replay", OwnerOnly),
    (Method::POST, "/api/flows/runs/{run_id}/approve", OwnerOnly),
    (Method::POST, "/api/flows/runs/{run_id}/cancel", OwnerOnly),
    (Method::POST, "/api/flows/runs/{run_id}/debug", OwnerOnly),
    (Method::POST, "/api/flows/runs/{run_id}/proposals", OwnerOnly),
    (Method::GET, "/api/flows/proposals/{id}", OwnerOnly),
    (Method::POST, "/api/flows/proposals/{id}/dry-run", OwnerOnly),
    (Method::POST, "/api/flows/proposals/{id}/apply", OwnerOnly),
    (Method::DELETE, "/api/flows/fixtures/{fixture_id}", OwnerOnly),
    (Method::POST, "/api/flows/packs/import", OwnerOnly),
    (Method::POST, "/api/flows/webhooks/{project}/{hook_id}", OwnerOnly),
    (Method::GET, "/api/flows/{id}", Project(Named, Viewer)),
    (Method::PUT, "/api/flows/{id}", OwnerOnly),
    (Method::DELETE, "/api/flows/{id}", OwnerOnly),
    (Method::POST, "/api/flows/{id}/toggle", OwnerOnly),
    (Method::POST, "/api/flows/{id}/clone", OwnerOnly),
    (Method::POST, "/api/flows/{id}/run", OwnerOnly),
    (Method::GET, "/api/flows/{id}/last-event", Project(Named, Viewer)),
    (Method::GET, "/api/flows/{id}/fixtures", Project(Named, Viewer)),
    (Method::POST, "/api/flows/{id}/fixtures", OwnerOnly),
    (Method::POST, "/api/flows/{id}/test-fixtures", OwnerOnly),
    (Method::GET, "/api/flows/{id}/pack", Project(Named, Viewer)),

    // Agent runs. Transcripts can quote files from the owner's machine; steering is delegation.
    // Run memory recall traces for non-subagent runs are readable by project viewers (subagent
    // runs are filtered out by `ProjectFrom::Run` and the handler).
    (Method::GET, "/api/runs", MemberProjects(Contributor)),
    (Method::GET, "/api/runs/{id}", Project(Run, Contributor)),
    (Method::GET, "/api/runs/{id}/memories", Project(Run, Viewer)),
    (Method::GET, "/api/runs/{id}/context-trace", Project(Run, Viewer)),
    (Method::POST, "/api/runs/{id}/cancel", OwnerOnly),
    (Method::POST, "/api/runs/{id}/steer", OwnerOnly),

    // Cross-model subagents. Spawning and cancelling subagents steers the owner's orchestrator
    // and local dispatchers, so subagent state stays strictly with the hub owner.
    (Method::GET, "/api/subagents", OwnerOnly),
    (Method::GET, "/api/subagents/{id}", OwnerOnly),
    (Method::POST, "/api/subagents/{id}/cancel", OwnerOnly),

    // Dispatcher. A member runs `bridge dispatch` for their own agents, so what it needs is open
    // to contributors and each handler holds them to those agents. Settings, pause, the queue and
    // route resets steer the hub and stay with the owner.
    (Method::GET, "/api/dispatch/status", MemberProjects(Contributor)),
    (Method::GET, "/api/dispatch/models", OwnerOnly),
    (Method::GET, "/api/dispatch/config", OwnerOnly),
    (Method::PUT, "/api/dispatch/config", OwnerOnly),
    (Method::POST, "/api/dispatch/config/validate", OwnerOnly),
    (Method::GET, "/api/dispatch/agents", OwnerOnly),
    (Method::PATCH, "/api/dispatch/agents/{agent_id}", OwnerOnly),
    (Method::GET, "/api/dispatch/projects", OwnerOnly),
    (Method::PATCH, "/api/dispatch/projects/{slug}", OwnerOnly),
    (Method::POST, "/api/dispatch/pause", OwnerOnly),
    // A member's runner keeps its own cursor.
    (Method::POST, "/api/dispatch/cursor", OwnData),
    (Method::GET, "/api/dispatch/waiters", MemberProjects(Contributor)),
    (Method::GET, "/api/dispatch/queue", Project(Named, Contributor)),
    (Method::PUT, "/api/dispatch/queue", OwnerOnly),
    (Method::DELETE, "/api/dispatch/queue", OwnerOnly),
    (Method::PUT, "/api/dispatch/queue/agents/{id}", OwnData),
    (Method::GET, "/api/dispatch/goal-autonomy", Project(Named, Contributor)),
    (Method::GET, "/api/dispatch/routes", OwnerOnly),
    (Method::POST, "/api/dispatch/routes/{id}/reset", OwnerOnly),
    (Method::POST, "/api/dispatch/routes/{id}/state", Project(Route, Contributor)),
    (Method::POST, "/api/dispatch/claim", Project(Named, Contributor)),
    (Method::POST, "/api/dispatch/not-started", Project(Named, Contributor)),
    (Method::GET, "/api/dispatch/runs", OwnerOnly),
    (Method::POST, "/api/dispatch/runs/retire-stale", MemberProjects(Contributor)),
    (Method::PATCH, "/api/dispatch/runs/{id}/workspace", Project(Run, Contributor)),
    (Method::POST, "/api/dispatch/runs/{id}/complete", Project(Run, Contributor)),
    (Method::POST, "/api/dispatch/runs/{id}/events", Project(Run, Contributor)),
    (Method::GET, "/api/dispatch/daily-count", OwnData),
];

/// The rule for a request. A route without one is closed to members.
#[must_use]
pub fn route_access(method: &Method, matched_path: &str) -> MemberAccess {
    ROUTE_ACCESS
        .iter()
        .find(|(m, path, _)| m == method && *path == matched_path)
        .map_or(OwnerOnly, |(_, _, access)| *access)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

    /// Method handlers this test can't match to a rule, so a route using one fails it.
    const UNSUPPORTED_METHODS: [&str; 6] = ["any", "connect", "head", "on", "options", "trace"];

    /// The voice worker's routes take its own secret instead of a hub token, so they have no rule.
    /// `route_layer` covers only the routes added before it.
    #[test]
    fn every_voice_worker_route_is_behind_the_worker_secret()
    -> Result<(), Box<dyn std::error::Error>> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/voice/worker.rs");
        let source = std::fs::read_to_string(path)?;
        let (guarded, rest) = source
            .split_once(".route_layer(")
            .ok_or("the worker routes have no guard")?;
        for (method, path) in registered_routes(guarded)? {
            assert!(
                path.starts_with("/api/voice/worker/"),
                "{method} {path} is outside the worker's own paths"
            );
        }
        assert_eq!(registered_routes(rest)?, Vec::new());
        Ok(())
    }

    /// The routes registered in `http.rs`. They need no token, so they have no rule.
    const PUBLIC_ROUTES: [(&str, &str); 6] = [
        ("DELETE", "/api/auth/session"),
        ("GET", "/"),
        ("GET", "/health"),
        ("POST", "/api/auth/session"),
        ("POST", "/api/invites/preview"),
        ("POST", "/api/invites/redeem"),
    ];

    /// The text of a call's arguments, given what follows its opening parenthesis.
    fn call_arguments(rest: &str) -> Option<&str> {
        let mut depth = 1_usize;
        for (at, ch) in rest.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return rest.get(..at);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Whether `arguments` builds a handler for `method`, as in `get(..)` or `.delete(..)`.
    fn uses_method(arguments: &str, method: &str) -> bool {
        arguments
            .match_indices(&format!("{method}("))
            .any(|(at, _)| {
                arguments
                    .get(..at)
                    .and_then(|before| before.chars().next_back())
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
            })
    }

    /// Every `(METHOD, path)` registered in one source file, or what couldn't be read.
    fn registered_routes(source: &str) -> Result<Vec<(String, String)>, String> {
        for unsupported in [".route_service(", ".nest(", ".nest_service(", ".fallback"] {
            if source.contains(unsupported) {
                return Err(format!("{unsupported} hides routes from this test"));
            }
        }
        let mut routes = Vec::new();
        for rest in source.split(".route(").skip(1) {
            let arguments = call_arguments(rest).ok_or("unbalanced .route( call")?;
            let (path, handlers) = arguments
                .trim_start()
                .strip_prefix('"')
                .and_then(|quoted| quoted.split_once('"'))
                .ok_or_else(|| format!("route path is not a literal: {arguments}"))?;
            if handlers.contains("_service(")
                || UNSUPPORTED_METHODS.iter().any(|m| uses_method(handlers, m))
            {
                return Err(format!("{path} has a handler this test can't check"));
            }
            let before = routes.len();
            for method in METHODS {
                if uses_method(handlers, method) {
                    routes.push((method.to_ascii_uppercase(), path.to_string()));
                }
            }
            if routes.len() == before {
                return Err(format!("no known method for {path}"));
            }
        }
        Ok(routes)
    }

    fn routes_in_source() -> Result<BTreeSet<(String, String)>, Box<dyn std::error::Error>> {
        let mut all = BTreeSet::new();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                return Err(format!("{} is not scanned by this test", path.display()).into());
            }
            all.extend(registered_routes(&std::fs::read_to_string(path)?)?);
        }
        Ok(all)
    }

    #[test]
    fn http_rs_registers_only_public_routes() -> Result<(), Box<dyn std::error::Error>> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/http.rs");
        // The app fallback serves embedded files only.
        let source = std::fs::read_to_string(path)?.replacen(".fallback(assets::serve_spa)", "", 1);
        let registered: BTreeSet<_> = registered_routes(&source)?.into_iter().collect();
        let public: BTreeSet<_> = PUBLIC_ROUTES
            .iter()
            .map(|(method, path)| ((*method).to_string(), (*path).to_string()))
            .collect();
        assert_eq!(registered, public);
        Ok(())
    }

    #[test]
    fn routes_the_coverage_test_cannot_check_are_rejected() {
        for source in [
            r#".route("/api/x", get(a).head(b))"#,
            r#".route("/api/x", get(a).options(b))"#,
            r#".route("/api/x", any(a))"#,
            r#".route("/api/x", get(a).on(MethodFilter::TRACE, b))"#,
            r#".route("/api/x", get(a).post_service(b))"#,
            ".route(PATH, get(a))",
            r#".nest("/api/x", other())"#,
        ] {
            assert!(registered_routes(source).is_err(), "{source}");
        }
        assert_eq!(
            registered_routes(r#".route("/api/x", get(a).delete(b))"#),
            Ok(vec![
                ("GET".to_string(), "/api/x".to_string()),
                ("DELETE".to_string(), "/api/x".to_string()),
            ])
        );
    }

    #[test]
    fn every_rest_route_has_exactly_one_member_access_rule()
    -> Result<(), Box<dyn std::error::Error>> {
        let declared: BTreeSet<(String, String)> = ROUTE_ACCESS
            .iter()
            .map(|(method, path, _)| (method.to_string(), (*path).to_string()))
            .collect();
        assert_eq!(
            declared.len(),
            ROUTE_ACCESS.len(),
            "a route is listed twice"
        );

        let registered = routes_in_source()?;
        let undeclared: Vec<_> = registered.difference(&declared).collect();
        assert_eq!(undeclared, Vec::<&(String, String)>::new(), "add a rule");
        let stale: Vec<_> = declared.difference(&registered).collect();
        assert_eq!(stale, Vec::<&(String, String)>::new(), "remove the rule");
        Ok(())
    }

    #[test]
    fn viewers_may_only_write_their_own_bookkeeping() {
        let writes: Vec<&str> = ROUTE_ACCESS
            .iter()
            .filter(|(m, _, access)| *m != Method::GET && access.min_role() == Some(Viewer))
            .map(|(_, path, _)| *path)
            .collect();
        assert_eq!(
            writes,
            [
                // Read-only skill trigger tester simulation for project viewers.
                "/api/projects/{slug}/skills/test-triggers",
                // Read-only skill eval runner simulation for project viewers.
                "/api/projects/{slug}/skills/eval",
                // Read-only recall simulator query for project viewers (telemetry writes require Contributor+).
                "/api/projects/{slug}/memories/recall",
                // Read-only pre-turn context hook simulator for project viewers (telemetry writes require Contributor+).
                "/api/projects/{slug}/context/pre-turn",
                "/api/messages/ack",
                "/api/messages/{seq}/ack",
                "/api/threads/{id}/follow",
                "/api/push/devices",
            ]
        );
    }

    #[test]
    fn hub_administration_is_owner_only_and_unknown_routes_are_closed() {
        // What `bridge dispatch` calls, and nothing else under `/api/dispatch/`.
        let runner_routes = [
            "GET /api/dispatch/status",
            "POST /api/dispatch/cursor",
            "GET /api/dispatch/waiters",
            "GET /api/dispatch/queue",
            "PUT /api/dispatch/queue/agents/{id}",
            "GET /api/dispatch/goal-autonomy",
            "POST /api/dispatch/routes/{id}/state",
            "POST /api/dispatch/claim",
            "POST /api/dispatch/not-started",
            "POST /api/dispatch/runs/retire-stale",
            "PATCH /api/dispatch/runs/{id}/workspace",
            "POST /api/dispatch/runs/{id}/complete",
            "POST /api/dispatch/runs/{id}/events",
            "GET /api/dispatch/daily-count",
        ];
        for (method, path, access) in ROUTE_ACCESS {
            if (path.starts_with("/api/dispatch/")
                && !runner_routes.contains(&format!("{method} {path}").as_str()))
                || path.starts_with("/api/tokens")
                || path.contains("/invites")
                || path.contains("/members")
                || path.contains("/delegation")
            {
                assert_eq!(*access, OwnerOnly, "{method} {path}");
            }
        }
        assert_eq!(
            route_access(&Method::POST, "/api/approvals/{id}/decide"),
            Project(Approval, Admin)
        );
        for (method, path) in [
            (Method::GET, "/api/cache/stats"),
            (Method::POST, "/api/verifications"),
            (
                Method::POST,
                "/api/projects/{slug}/memories/pinned-budget/resolve",
            ),
            (Method::POST, "/api/approvals/{id}/consume"),
            (Method::DELETE, "/api/milestones/{id}"),
            (Method::DELETE, "/api/goals/{id}"),
        ] {
            assert_eq!(route_access(&method, path), OwnerOnly, "{method} {path}");
        }
        assert_eq!(route_access(&Method::GET, "/api/nope"), OwnerOnly);
        assert_eq!(route_access(&Method::DELETE, "/api/items/{id}"), OwnerOnly);
    }
}
