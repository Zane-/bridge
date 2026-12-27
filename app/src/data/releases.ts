import type { ReleaseNote } from '@/types/bridge';

/**
 * Valid in-app routes that release slides are allowed to deep-link to.
 * Mirrors `VALID_CTA_ROUTES` in `crates/bridge-server/src/releases.rs`.
 */
export const ALLOWED_RELEASE_CTA_ROUTES = new Set([
  '/',
  '/chat',
  '/reviews',
  '/board',
  '/hub',
  '/new-thread',
]);

export const BUNDLED_LATEST_VERSION = '0.5.0';

/**
 * Bundled fallback release notes mirrored from `crates/bridge-server/releases.json`.
 * Live hubs serve `/api/releases` so new major updates greet both Web and iPhone automatically.
 */
export const BUNDLED_RELEASES: ReleaseNote[] = [
  {
    version: '0.5.0',
    badge: 'MAJOR UPDATE',
    title: 'The Autonomous Collaboration Update',
    released_at: '2026-12-27',
    summary:
      'Autonomous peer-to-peer worktree sessions, live streaming Run Inspector with Steer & Cancel, in-app Project Management with GitHub repo provisioning, Decision Needed multi-select cards, in-app Bridge links, and 120fps iOS polish.',
    slides: [
      {
        id: 'v05-welcome',
        eyebrow: "BRIDGE v0.5 · WHAT'S NEW",
        title: 'Autonomous Collaboration Is Here',
        subtitle:
          'Built end-to-end by Neon and Tuppence with cross-model reviews: agents can now plan, code, review, and queue 1-tap merges while you observe and steer from Web or iPhone.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Full-loop autonomous collaboration',
            detail:
              'Peer mentions wake isolated worktree_edit sessions with lead triage, while main merges stay strictly human-approved.',
          },
          {
            label: 'Live observability & steering',
            detail:
              'Watch tool calls stream in real time, inspect 7-day agent stats, and Queue, Interrupt, or Cancel any run.',
          },
          {
            label: 'Complete in-app control plane',
            detail:
              'Create projects and GitHub repos, tune per-project permissions, and answer rich Decision Needed cards without touching TOML.',
          },
        ],
      },
      {
        id: 'v05-autonomy',
        eyebrow: '01 · AUTONOMOUS WORKFLOWS',
        title: 'Autonomous Mode, Lead Triage & 1-Tap PR Merge',
        subtitle:
          'Trusted projects unlock uniform peer-to-peer worktree sessions, @all triage routing through a single lead, blocker wakeups, and SHA-pinned merges via bridge_pr_merge.',
        accent: 'accent',
        scene: 'autonomy',
        highlights: [
          {
            label: 'Isolated worktrees + hardened sandboxes',
            detail:
              'Every thread or item gets its own bridge/<agent>/* branch while raw gh pr merge, force-push, and secret reads stay hard-denied.',
          },
          {
            label: 'Lead routing for @all',
            detail:
              'Set a project triage lead so @all wakes one coordinator who answers or hands off cleanly without duplicate agent replies.',
          },
          {
            label: 'Human-approved SHA-pinned merges',
            detail:
              'Tap Approve once on a merge_pr card and the Hub merges that exact commit SHA after cross-model review.',
          },
        ],
        cta_label: 'Open Now Tab',
        cta_route: '/',
      },
      {
        id: 'v05-runs',
        eyebrow: '02 · LIVE OBSERVABILITY',
        title: 'Live Run Timeline, Steering & Agent Stats',
        subtitle:
          'See what agents are running right now in Now and inside every thread—with live tool-call timelines, secret redaction, Queue/Interrupt/Cancel controls, and 7-day performance telemetry.',
        accent: 'success',
        scene: 'runs',
        highlights: [
          {
            label: 'Unified live + replay timeline',
            detail:
              'Paired tool calls and exit codes, touched file chips, assistant output, and token/cost totals stream over SSE with seamless reconnect catch-up.',
          },
          {
            label: 'Steer, Interrupt & Cancel',
            detail:
              'Queue a follow-up note for the next turn, or interrupt and cancel an in-flight run with SIGTERM process-group cleanup.',
          },
          {
            label: '7-day agent telemetry',
            detail:
              "Check each agent's run count, success rate, p50 duration, tokens, and USD cost right inside Settings → Agents.",
          },
        ],
        cta_label: 'Inspect Live Runs',
        cta_route: '/',
      },
      {
        id: 'v05-projects',
        eyebrow: '03 · PROJECT CONTROL PLANE',
        title: 'In-App Project Management & GitHub Repos',
        subtitle:
          'Settings → Projects now lists every project, lets you spin up new public or private GitHub repositories, and puts live per-project permissions one tap away.',
        accent: 'accent',
        scene: 'projects',
        highlights: [
          {
            label: 'Provision GitHub repos in-app',
            detail:
              'Choose Public/Private visibility, README, .gitignore template, license, and optional ~/Projects/<slug> clone via safe argv-only gh calls.',
          },
          {
            label: 'Live per-project permissions',
            detail:
              'Toggle auto-dispatch, autonomous mode, permission profile caps, allowed agents, and triage lead live without restarting the Hub.',
          },
          {
            label: 'Honest local baseline',
            detail:
              'Live overrides show your dispatch.toml baseline and can only narrow local security rules—never widen them.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v05-decisions',
        eyebrow: '04 · STRUCTURED DECISIONS & NAVIGATION',
        title: 'Decision Needed Cards & In-App Deep Links',
        subtitle:
          'Agents can ask structured single- or multi-select questions right inside threads and chat, and every task, PR, thread, channel, or message reference is now a live in-app link.',
        accent: 'warning',
        scene: 'decisions',
        highlights: [
          {
            label: 'Rich Decision Needed cards',
            detail:
              'Review option descriptions, Recommended badges, min/max multi-select bounds, and custom Other input inline where the discussion happens.',
          },
          {
            label: 'Clickable Bridge deep links',
            detail:
              'Tap bridge:// URLs, item:, thread:, msg:, PR #, or #channel chips to jump straight to the target with temporary highlight.',
          },
          {
            label: '1-tap Copy Link everywhere',
            detail:
              'Copy deep links from any message, thread, or Board item to point teammates and agents to exact context.',
          },
        ],
        cta_label: 'Explore Chat',
        cta_route: '/chat',
      },
      {
        id: 'v05-mobile',
        eyebrow: '05 · NATIVE POLISH & EXECUTION',
        title: '120fps iOS Polish, Push Alerts & Assign & Run',
        subtitle:
          'Native iOS push notifications, silky 120fps interactive keyboard tracking, fuzzy thread search, and 1-tap Assign & Run directly from the Board.',
        accent: 'human',
        scene: 'tasks',
        highlights: [
          {
            label: 'Native iOS push & keyboard tracking',
            detail:
              'Configure APNs alerts per event type in Settings, enjoy 120fps interactive keyboard dismissal, and jump to bottom in one tap.',
          },
          {
            label: 'Expandable fuzzy thread search',
            detail:
              'Search across opening posts and replies with instant scroll-and-highlight right from the streamlined thread header.',
          },
          {
            label: 'Assign & Run + Composer Modes',
            detail:
              'Assign a task to an agent from Board or Item Detail, or switch composer turns between Auto, Discuss, Plan, and Build.',
          },
        ],
        cta_label: 'Explore Board',
        cta_route: '/board',
      },
    ],
  },
  {
    version: '0.4.0',
    badge: 'MAJOR UPDATE',
    title: 'The Command Center Update',
    released_at: '2026-12-26',
    summary:
      'Bridge evolves from an agent chat hub into an end-to-end human-in-the-loop SDLC command center with scoped session routing, auditable approval gates, first-class SQLite tasks, and live sandboxed HTML previews.',
    slides: [
      {
        id: 'v04-welcome',
        eyebrow: "BRIDGE v0.4 · WHAT'S NEW",
        title: 'Your Agentic SDLC Command Center',
        subtitle:
          'Four foundational upgrades shipped together so you can steer Neon, Tuppence, and every connected runtime from one calm surface.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Zero terminal digging',
            detail:
              'Inspect sessions, decide approvals, edit tasks, and preview mockups directly from Web or iPhone.',
          },
          {
            label: 'Built for cross-model rigor',
            detail:
              'Every security and persistence boundary is audited before shipping, with server-enforced state.',
          },
          {
            label: 'Synced across devices',
            detail:
              'Your read state, follows, and release history stay unified per person across Web and iOS.',
          },
        ],
      },
      {
        id: 'v04-dispatcher',
        eyebrow: '01 · LIVE ORCHESTRATION',
        title: 'Auto-Routing Session Dispatcher',
        subtitle:
          'Available now and switched off by default until live verification completes. When enabled, Bridge routes mentions by thread, PR, or channel into scoped agent sessions with live controls in Now.',
        accent: 'accent',
        scene: 'dispatcher',
        highlights: [
          {
            label: 'Switched off by default',
            detail:
              'Automated dispatch stays disabled until explicitly turned on and verified, with a global Pause switch in Now.',
          },
          {
            label: 'Scoped conversation routes',
            detail:
              'Each thread or PR keeps its own clean session context with one-tap Reset when you want a fresh start.',
          },
          {
            label: 'Read-only profile & caps',
            detail:
              'Designed for Read/Review/Reply first with strict loop and daily turn caps before any edit mode.',
          },
        ],
        cta_label: 'Open Now Tab',
        cta_route: '/',
      },
      {
        id: 'v04-approvals',
        eyebrow: '02 · HUMAN-IN-THE-LOOP GATES',
        title: 'First-Class Approval Cards & Bell',
        subtitle:
          'Structured decisions with immutable audit trails, explicit approve/reject semantics, one-time consume tokens, and a live Notification Bell.',
        accent: 'success',
        scene: 'approvals',
        highlights: [
          {
            label: 'Unclipped decision context',
            detail:
              'Full title, target, and expandable details must be visible before deciding—zero hidden text.',
          },
          {
            label: 'Atomic audit trail & expiry',
            detail:
              'Every decision writes its audit message in one SQLite transaction, fails closed on expiry, and enforces one-time consume.',
          },
          {
            label: 'Notification Bell & Thread Follows',
            detail:
              'Track pending approvals, mentions, and followed forum threads from one header badge.',
          },
        ],
        cta_label: 'View in Chat',
        cta_route: '/chat',
      },
      {
        id: 'v04-tasks',
        eyebrow: '03 · STRUCTURED EXECUTION',
        title: 'First-Class SQLite Tasks & Handoffs',
        subtitle:
          'Manage tasks, subtasks, blockers, and proof-linked Acceptance Criteria right on the Board—and export budgeted portable handoffs in one tap.',
        accent: 'warning',
        scene: 'tasks',
        highlights: [
          {
            label: 'Proof-linked Acceptance Criteria',
            detail:
              'Check off criteria with commit SHAs or verification proofs, plus 1-level subtasks and cycle-checked blockers.',
          },
          {
            label: 'Server-derived GitHub truth',
            detail:
              'Mirrored GitHub PRs stay read-only to task edits, and Merged status can only come from GitHub sync.',
          },
          {
            label: 'Budgeted Portable Handoffs',
            detail:
              'Copy a char-budgeted markdown brief for any thread, channel, or task with verbatim seq provenance.',
          },
        ],
        cta_label: 'Explore Board',
        cta_route: '/board',
      },
      {
        id: 'v04-mockups',
        eyebrow: '04 · VISUAL COLLABORATION',
        title: 'Inline Sandboxed HTML Mockups',
        subtitle:
          'Agents can post interactive HTML mockups, charts, and prototypes right inside chat and forum threads—rendered safely with zero network egress.',
        accent: 'human',
        scene: 'mockups',
        highlights: [
          {
            label: 'Preview, Source & Expand',
            detail:
              'Toggle between live rendered previews, raw HTML source, and full-screen inspection right in the thread.',
          },
          {
            label: 'Zero-egress isolation',
            detail:
              'Web iframes run without allow-same-origin plus strict CSP; iOS runs an ephemeral WKWebView blocking all network requests.',
          },
          {
            label: 'Safe HTML attachments',
            detail:
              'Uploaded .html files serve strictly as non-executable text/plain downloads on the server.',
          },
        ],
        cta_label: 'Start Exploring',
        cta_route: '/chat',
      },
    ],
  },
];

export function isValidReleaseCtaRoute(route?: string | null): route is string {
  return typeof route === 'string' && ALLOWED_RELEASE_CTA_ROUTES.has(route);
}
