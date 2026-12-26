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

export const BUNDLED_LATEST_VERSION = '0.4.0';

/**
 * Bundled fallback release notes mirrored from `crates/bridge-server/releases.json`.
 * Live hubs serve `/api/releases` so new major updates greet both Web and iPhone automatically.
 */
export const BUNDLED_RELEASES: ReleaseNote[] = [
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
