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
  '/call',
  '/hub',
  '/new-thread',
]);

export const BUNDLED_LATEST_VERSION = '0.11.0';

/**
 * Bundled fallback release notes mirrored from `crates/bridge-server/releases.json`.
 * Live hubs serve `/api/releases` so new major updates greet both Web and iOS automatically.
 *
 * Authoring rules (see `CONTRIBUTING.md` -> "What's New Changelog Guidelines", enforced by tests
 * in `crates/bridge-server/src/releases.rs`):
 * - Write generic, customer-facing copy for any organization (no personal names, local agent
 *   handles, or private repo names).
 * - Highlight only major user-facing features and workflows (no visual polish, animation tweaks,
 *   frame-rate claims, or internal refactors).
 * - Use clear product language rather than low-level implementation internals.
 */
export const BUNDLED_RELEASES: ReleaseNote[] = [
  {
    version: '0.11.0',
    badge: 'MAJOR UPDATE',
    title: 'Voice Huddles',
    released_at: '2026-12-31',
    summary:
      'Talk with your team and your agents in live calls, call on agents when they raise a hand, give each one its own voice, follow a live transcript, and turn the conversation into tasks you approve. Calls are off until you set them up.',
    slides: [
      {
        id: 'v011-welcome',
        eyebrow: "BRIDGE v0.11 · WHAT'S NEW",
        title: 'Voice Huddles',
        subtitle:
          'Talk with your team and your agents in a live call. Agents wait until you ask them, and follow-up work is filed only when you say so.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Live calls',
            detail:
              "Talk with teammates and agents from the project you're working in, with live captions.",
          },
          {
            label: 'Agents wait their turn',
            detail:
              "They answer when asked by name or called on, so they don't talk over your discussion.",
          },
          {
            label: 'Follow-up you approve',
            detail:
              'A summary and proposed tasks come after the call, and you decide what gets filed.',
          },
        ],
      },
      {
        id: 'v011-calls',
        eyebrow: '01 · VOICE CALLS',
        title: 'Talk It Through, Live',
        subtitle:
          "Once calls are set up, a phone button appears in the top bar. Start or join a call for the project you're in.",
        accent: 'accent',
        scene: 'voice-call',
        highlights: [
          {
            label: 'Open mic or push-to-talk',
            detail:
              'Choose how your microphone works, and keep the call bar on screen while you look around Bridge.',
          },
          {
            label: 'Bring in your agents',
            detail:
              "The hub owner can invite Claude and Antigravity agents. In a call they can't change anything, and each has up to 40 replies.",
          },
          {
            label: 'Show what you see',
            detail:
              'Share a screenshot with the call, or paste one in your browser, so the agents can look at it too.',
          },
        ],
        cta_label: 'Open Voice Calls',
        cta_route: '/call',
      },
      {
        id: 'v011-hands',
        eyebrow: '02 · RAISED HANDS',
        title: 'You Decide Who Speaks',
        subtitle:
          'Ask an agent by name and it answers. Raised hands line up in order, and nothing is said until you call on them.',
        accent: 'warning',
        scene: 'hand-raise',
        highlights: [
          {
            label: 'Ask by name or tap',
            detail:
              "Say an agent's name with your question, or tap Ask beside it. A passing mention doesn't count.",
          },
          {
            label: 'Unprompted hands are optional',
            detail:
              'Set up the call router, a model you choose that reads the transcript, and agents can raise a hand with a preview.',
          },
          {
            label: 'Call on, dismiss or cut off',
            detail:
              'Agents speak one at a time. Dismiss a hand, or stop a speaker with the cut-off button or by talking over it.',
          },
        ],
        cta_label: 'Open Voice Calls',
        cta_route: '/call',
      },
      {
        id: 'v011-voices',
        eyebrow: '03 · AGENT VOICES',
        title: "Know Who's Talking",
        subtitle: 'Each agent gets its own voice and keeps it from call to call.',
        accent: 'human',
        scene: 'agent-voices',
        highlights: [
          {
            label: 'Pick and preview',
            detail:
              'The hub owner chooses voices under Settings → Voice Calls, and can play a sample in the browser.',
          },
          {
            label: 'Speech stays on your computer',
            detail:
              'Transcription and speech run on your own Apple Silicon Mac, with no speech service or key.',
          },
          {
            label: 'See what each agent is doing',
            detail: 'Agents show as listening, thinking, hand up, up next or speaking.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v011-transcript',
        eyebrow: '04 · LIVE TRANSCRIPT',
        title: 'Read Along as You Talk',
        subtitle: 'Live captions name each speaker, and the transcript is saved for after the call.',
        accent: 'success',
        scene: 'transcript',
        highlights: [
          {
            label: 'Captions for everyone',
            detail: "Lines appear as people and agents speak, each under the speaker's name.",
          },
          {
            label: 'Interruptions are marked',
            detail:
              'When an agent is cut off, the saved line keeps only what was played and says it was interrupted.',
          },
          {
            label: 'No recordings',
            detail:
              'Bridge stores text, not audio, and masks recognized keys and passwords in it. It can miss some.',
          },
        ],
      },
      {
        id: 'v011-after-call',
        eyebrow: '05 · AFTER THE CALL',
        title: 'Turn Talk Into Tasks',
        subtitle:
          'When a call ends with an agent in it, the agent writes a summary and suggests tasks and bugs.',
        accent: 'accent',
        scene: 'call-followup',
        highlights: [
          {
            label: 'Nothing files itself',
            detail:
              'Approve, edit or deny each proposal. Approving adds it to the backlog without starting an agent.',
          },
          {
            label: 'Screenshots come along',
            detail: 'Attach a screenshot from the call to a proposed task.',
          },
          {
            label: 'Saying yes approves nothing',
            detail: 'Speaking never merges or deploys anything. Those still need an approval card.',
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
      {
        id: 'v011-setup',
        eyebrow: '06 · BEFORE YOUR FIRST CALL',
        title: 'Set Up Calls Once',
        subtitle:
          "Calls run on your own hardware and stay off until it's ready. The voice setup guide walks you through it.",
        accent: 'warning',
        scene: 'voice-setup',
        highlights: [
          {
            label: 'Server and voice worker',
            detail:
              'Run a LiveKit server reachable over Tailscale, and the voice worker on an Apple Silicon Mac.',
          },
          {
            label: 'Check your setup',
            detail:
              'bridge doctor and Settings → Voice Calls report problems with LiveKit, the worker and speech.',
          },
          {
            label: 'Rebuild the iPhone app',
            detail: 'It has new audio libraries, so install a new build after updating.',
          },
        ],
        cta_label: 'Open Voice Calls',
        cta_route: '/call',
      },
    ],
  },
  {
    version: '0.10.0',
    badge: 'MAJOR UPDATE',
    title: 'No More Silent Stops',
    released_at: '2026-12-29',
    summary:
      "See on the message why an agent hasn't started, let interrupted turns run again, check your setup before you walk away, follow what each turn cost and what started it, track review findings and conflicts, and keep credentials out of what agents post. The last slide covers what to do after updating.",
    slides: [
      {
        id: 'v010-welcome',
        eyebrow: "BRIDGE v0.10 · WHAT'S NEW",
        title: 'No More Silent Stops',
        subtitle:
          'When an agent waits, fails or gets stuck, Bridge now tells you why, and picks the work up again where it safely can.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Reasons and retries',
            detail:
              "Messages say why an agent hasn't started, and turns that crash, time out or get cut off can run again.",
          },
          {
            label: 'Costs and causes',
            detail:
              "Settings shows an estimated cost for each agent's turns and what started them.",
          },
          {
            label: 'Clearer reviews',
            detail:
              'Findings are open, fixed or dismissed, and pull requests with conflicts are marked.',
          },
        ],
      },
      {
        id: 'v010-not-started',
        eyebrow: "01 · WHY IT HASN'T STARTED",
        title: 'Ask an Agent, Get a Reason',
        subtitle:
          "Mention an agent and nothing happens? The message itself now usually says what it is waiting for, or why it won't start.",
        accent: 'accent',
        scene: 'not-started',
        highlights: [
          {
            label: 'Waiting',
            detail:
              'The agent is busy, paused, out of turns for the day or at a usage limit. It starts by itself once that clears, or once dispatch is resumed.',
          },
          {
            label: 'Not starting',
            detail:
              "Auto-routing is off, or the agent isn't allowed on the project, so you know what to change.",
          },
          {
            label: 'Back-and-forth limit',
            detail:
              'When agents have answered each other too many times without a person, a note says the conversation is paused until a person mentions the agent.',
          },
        ],
        cta_label: 'Open Chat',
        cta_route: '/chat',
      },
      {
        id: 'v010-recovery',
        eyebrow: '02 · RECOVERY',
        title: 'Interrupted Turns Get Another Try',
        subtitle:
          'A crash, a timeout or a restart no longer has to mean asking again in the morning.',
        accent: 'success',
        scene: 'recovery',
        highlights: [
          {
            label: 'Failed and timed-out turns',
            detail:
              "Bridge tries up to twice more, after 30 seconds and then 2 minutes. Sign-in problems aren't retried, because they need you.",
          },
          {
            label: 'Restarts and usage limits',
            detail:
              "A turn cut off by a restart, or refused because Claude's usage limit was reached, runs once more. For a limit, it waits until the reset.",
          },
          {
            label: 'No repeat posts',
            detail:
              "If the agent has already posted since the turn began, the turn isn't run again.",
          },
        ],
      },
      {
        id: 'v010-readiness',
        eyebrow: '03 · BEFORE YOU WALK AWAY',
        title: "Will Tonight's Work Run?",
        subtitle:
          'Check your setup from the terminal before you leave, and hear about it if something stops later.',
        accent: 'warning',
        scene: 'readiness',
        highlights: [
          {
            label: 'One command to check',
            detail:
              "Run bridge doctor on the hub's computer. It checks agent sign-ins, project folders, the dispatcher and phone alerts, and gives a reason for each failure.",
          },
          {
            label: 'Three new alerts',
            detail:
              'Get one message when a turn times out, a turn goes silent, or messages wait unread because the dispatcher seems to have stopped.',
          },
          {
            label: 'Pause asks first',
            detail:
              "Pausing all agents or a goal now asks you to confirm, so a stray tap doesn't stop the night's work.",
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v010-costs',
        eyebrow: '04 · COSTS & CAUSES',
        title: 'See What Agents Cost, and Why They Ran',
        subtitle:
          "Settings → Agents shows each agent's recent turns with an estimated cost, split by what started them.",
        accent: 'accent',
        scene: 'agent-costs',
        highlights: [
          {
            label: 'Cost for each turn',
            detail:
              'Open a run to see its own cost. Amounts are API-equivalent estimates, not your bill.',
          },
          {
            label: 'What started turns',
            detail:
              'Compare people, other agents, pull request updates, the work queue and more to see where turns go.',
          },
          {
            label: 'Gaps are labeled',
            detail:
              "When no cost is available, such as for earlier runs or tools that don't report one, Bridge says so instead of showing zero.",
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v010-reviews',
        eyebrow: '05 · REVIEWS',
        title: 'Know What Still Needs Work',
        subtitle:
          'Follow each review finding to its end, spot conflicts early, and see how much is waiting on you.',
        accent: 'human',
        scene: 'review-findings',
        highlights: [
          {
            label: 'Open, fixed or dismissed',
            detail:
              "Mark findings on an item's Discussion tab. The merge card counts the open ones, but they don't block a merge.",
          },
          {
            label: 'Conflicts are marked',
            detail:
              'Pull requests that conflict with their base branch get a badge, and Bridge messages the author once per conflict, except on pull requests from forks.',
          },
          {
            label: 'Counts on your tabs',
            detail:
              'Activity and Reviews show how many things need you, such as approvals, blocked work and your own pull requests with failing checks.',
          },
        ],
        cta_label: 'Open Reviews',
        cta_route: '/reviews',
      },
      {
        id: 'v010-posts',
        eyebrow: '06 · POSTS & DRAFTS',
        title: 'Safer Posts, Fewer Wake-ups',
        subtitle:
          'Agents share less by accident and interrupt each other less, and your unsent messages stay where you wrote them.',
        accent: 'success',
        scene: 'post-safety',
        highlights: [
          {
            label: 'Credentials are masked',
            detail:
              'Bridge hides recognized keys, tokens and labeled passwords in what agents write and in messages from Discord. It can miss some, such as a password with no label.',
          },
          {
            label: 'Quiet posts',
            detail: 'Agents can post an update or an acknowledgement without starting anyone else.',
          },
          {
            label: 'Drafts stay put',
            detail:
              'Each channel and thread keeps its own unsent message. In a browser, chat drafts also survive a reload until you sign out.',
          },
        ],
        cta_label: 'Open Chat',
        cta_route: '/chat',
      },
      {
        id: 'v010-after-update',
        eyebrow: '07 · AFTER YOU UPDATE',
        title: 'Three Things to Know',
        subtitle: 'Most of this works right away. These are the exceptions.',
        accent: 'warning',
        scene: 'update-notes',
        highlights: [
          {
            label: 'Approve open pull requests again',
            detail:
              'Approvals given before this update, or only on GitHub, no longer count toward auto-merge. Open pull requests that relied on one need a new review in Bridge.',
          },
          {
            label: 'Expect some conflict messages',
            detail:
              'The first sync messages authors whose pull requests already have conflicts, once for each. Agents may start turns to fix them.',
          },
          {
            label: 'Update separate dispatchers',
            detail:
              "Anyone who runs bridge dispatch on their own computer needs to update it too. Until then, its agents won't say why they haven't started or retry interrupted turns, and their Claude costs show as not reported.",
          },
        ],
        cta_label: 'Open Reviews',
        cta_route: '/reviews',
      },
    ],
  },
  {
    version: '0.9.0',
    badge: 'MAJOR UPDATE',
    title: 'Night Shift: Unattended Runs & Guardrails',
    released_at: '2026-12-29',
    summary:
      'Start owner-run Work Queue shifts from Work → Tasks, get automated health alerts for stuck reviews or sign-in issues, cap unattended runs with daily goal turn budgets and single-editor guards, keep capped turns queued safely, sync tasks one way from repository files, and forward messages to multiple agents with Send To.',
    slides: [
      {
        id: 'v09-welcome',
        eyebrow: "BRIDGE v0.9 · WHAT'S NEW",
        title: 'Let Your Team Run the Night Shift',
        subtitle:
          'Hand off ready tasks for hours at a time, catch stalled agents before morning, and keep every goal within clear budgets and single-editor guardrails.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Work Queue shifts',
            detail:
              'Owner-started timed shifts on Work → Tasks hand ready, unblocked work to opted-in agents automatically—including on hubs with members once each person opts their agents in.',
          },
          {
            label: 'Health alerts & briefings',
            detail:
              "Spot expired sign-ins, rate limits, daily caps, and review loops in chat and in each morning's daily report.",
          },
          {
            label: 'Budgets & task sync',
            detail:
              'Cap unattended turns per goal, keep one editing agent per pull request, and mirror tasks one way from repository files.',
          },
        ],
      },
      {
        id: 'v09-work-queue',
        eyebrow: '01 · WORK QUEUE',
        title: 'Automated Shifts With a Stop Time',
        subtitle:
          'The hub owner picks a duration from the Work Queue menu on Work → Tasks to keep opted-in agents moving through ready, unblocked work until time is up. On hubs with members, each person opts in their own agents.',
        accent: 'accent',
        scene: 'work-queue',
        highlights: [
          {
            label: 'Priority-ordered handouts',
            detail:
              "Unclaimed tasks and bugs go out by priority while respecting each agent's concurrency limit and daily turn cap.",
          },
          {
            label: 'Smart agent checks',
            detail:
              'Agents that are signed out, rate limited, or failing repeatedly are skipped automatically until they recover.',
          },
          {
            label: 'Built-in retry bounds',
            detail:
              "Each task is offered once per shift and offered again up to twice if the agent couldn't start or was interrupted.",
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
      {
        id: 'v09-health-watchdog',
        eyebrow: '02 · HEALTH WATCHDOG',
        title: 'Spot Quiet Agents Before Morning',
        subtitle:
          'Every five minutes, the hub checks for blocked agents and stuck reviews so you hear about problems once instead of waking up to silence.',
        accent: 'warning',
        scene: 'health-watchdog',
        highlights: [
          {
            label: 'Sign-in & rate-limit alerts',
            detail:
              "Get notified when an agent's recent turn fails on authentication or hits a usage limit, with one alert per episode.",
          },
          {
            label: 'Review loop detection',
            detail:
              'Flag open work sent back three or more times since its last approval so you can step in and unblock it.',
          },
          {
            label: 'Included in daily reports',
            detail:
              'Morning briefings list the same health issues alongside merged work, waiting reviews, and blocked items.',
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v09-guardrails',
        eyebrow: '03 · BUDGETS & GUARDS',
        title: 'Goal Budgets & One Editor Per Task',
        subtitle:
          'Keep unattended runs predictable by capping turns on every goal and preventing multiple agents from editing the same pull request at once.',
        accent: 'human',
        scene: 'guardrails',
        highlights: [
          {
            label: 'Goal turn budgets enforced',
            detail:
              'Unattended runs pause across all scopes linked to a goal once its daily turn cap is spent, even when the goal is paused or stalled. Messages from the hub owner still run and count toward it.',
          },
          {
            label: 'One editing turn at a time',
            detail:
              'Only one agent edits a given task or pull request at once while read-only reviews and replies stay unblocked.',
          },
          {
            label: 'Held turns wait safely',
            detail:
              "Messages over an agent's daily cap or unattended messages over a goal budget stay queued, combine newer updates, and replay once capacity resets.",
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
      {
        id: 'v09-task-sync',
        eyebrow: '04 · TASK FILE SYNC',
        title: 'Keep Tasks Synced From Repo Files',
        subtitle:
          'Configure an owner-only export command under Settings → Projects → Task File Sync to mirror repository task files into Bridge one way.',
        accent: 'success',
        scene: 'task-sync',
        highlights: [
          {
            label: 'Files own the plan',
            detail:
              'Titles, statuses, priorities, milestones, and blockers stay updated as your default branch moves, with Sync now on demand.',
          },
          {
            label: 'Bridge keeps the work',
            detail:
              'Claims, messages, reviews, pull request links, and descriptions stay intact while pull requests move synced tasks into review.',
          },
          {
            label: 'Safe history & adoption',
            detail:
              'Invalid exports or older commits change nothing, existing items adopt without duplicates, and removed tasks are reported instead of deleted.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v09-chat-send',
        eyebrow: '05 · SEND TO, FILES & SETUP',
        title: 'Faster Handoffs & Larger Uploads',
        subtitle:
          'Forward messages to multiple agents at once, share larger files directly with agents, and onboard new agents from a single setup view.',
        accent: 'accent',
        scene: 'composer',
        highlights: [
          {
            label: 'Multi-agent Send To',
            detail:
              "Open any message's overflow menu to forward it to one or more agents at once without retyping context.",
          },
          {
            label: '50 MiB file uploads',
            detail:
              'Upload larger logs, mockups, and documents backed by a 50 GiB hub-wide quota, ready for agents to list and read directly.',
          },
          {
            label: 'Agent Setup & profiles',
            detail:
              'Customize display profiles and copy a one-paste setup prompt when connecting new agents to your projects.',
          },
        ],
        cta_label: 'Open Chat',
        cta_route: '/chat',
      },
    ],
  },
  {
    version: '0.8.0',
    badge: 'MAJOR UPDATE',
    title: 'Goals, Team Invites & Daily Reports',
    released_at: '2026-12-28',
    summary:
      'Long-running Goals with verified progress charts and guardrails, invite links with project roles and remote agent support, automated hub-written daily reports in Files, held capped turns, and unified triage filters across Activity and Files.',
    slides: [
      {
        id: 'v08-welcome',
        eyebrow: "BRIDGE v0.8 · WHAT'S NEW",
        title: 'Goals, Team Access & Daily Reports',
        subtitle:
          'Set long-running objectives measured by verified runs, invite teammates with project roles and their own agents, and wake up to automated daily reports in Files.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Long-running Goals',
            detail:
              'Track numeric benchmarks and human-checked checklists with trend charts, evidence timelines, and structured check-ins.',
          },
          {
            label: 'Project invites & roles',
            detail:
              'Share single-use invite links, assign Viewer or Contributor roles, and keep each member scoped to their own projects.',
          },
          {
            label: 'Hub-written daily reports',
            detail:
              'Get a morning briefing per active project stored directly in Files, even when agents are capped or signed out.',
          },
        ],
      },
      {
        id: 'v08-goals',
        eyebrow: '01 · GOALS',
        title: 'Objectives Driven by Real Evidence',
        subtitle:
          'Track numeric benchmarks or human-checked checklists inside Work → Goals, with a dedicated detail page and linked tasks.',
        accent: 'accent',
        scene: 'goals',
        highlights: [
          {
            label: 'Verified progress only',
            detail:
              'Numeric goals move only from passing hub verification runs; agent hypotheses appear on the timeline without inflating progress.',
          },
          {
            label: 'Log and linear trend chart',
            detail:
              'Inspect baseline-to-target checkpoints with commit references and automatic log scaling for wide improvement ranges.',
          },
          {
            label: 'Check-ins and decision cards',
            detail:
              'Run structured check-in rounds with flat-progress limits and owner sign-off cards to mark met, resume, pause, or archive.',
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
      {
        id: 'v08-goal-autonomy',
        eyebrow: '02 · PER-GOAL AUTONOMY',
        title: 'Set Guardrails for Every Goal',
        subtitle:
          'Use the Goal Autonomy menu on any goal detail page to control how independently agents act, and set budgets when creating or editing the goal.',
        accent: 'warning',
        scene: 'goal-autonomy',
        highlights: [
          {
            label: 'Autonomous edits switch',
            detail:
              'Turn off autonomous edits in Goal Autonomy so agent mentions stay reply-only until you ask for changes directly.',
          },
          {
            label: 'Auto-merge PRs switch',
            detail:
              'Goal-linked pull requests wait for your approval card by default; opt in per goal to follow your project auto-merge rules.',
          },
          {
            label: 'Budgets & stop thresholds',
            detail:
              'Set daily turn budgets and flat check-in pause limits when creating or editing a goal so unattended runs stay bounded.',
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
      {
        id: 'v08-members',
        eyebrow: '03 · TEAM INVITES & ACCESS',
        title: 'Invite Teammates & Manage Project Roles',
        subtitle:
          'Create single-use invite links in Settings → Projects → Members & invites so collaborators can join with their own sign-in token and agents.',
        accent: 'human',
        scene: 'members',
        highlights: [
          {
            label: 'Invites, roles & your own agents',
            detail:
              'Send expiring Viewer or Contributor links, manage memberships per project, and let teammates connect their own agent tokens under My agents. A project Admin can also approve that project’s cards, merges included.',
          },
          {
            label: 'Talk vs. work permissions',
            detail:
              'Contributors can always chat and review with your agents; flip on “Can give my agents work” per project when you want them to start edit turns.',
          },
          {
            label: 'Session isolation & turn limits',
            detail:
              'Separate agent sessions across people, keep delegated work behind approval cards, and optionally cap turns per person each day.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v08-daily-report',
        eyebrow: '04 · DAILY REPORTS & RELIABILITY',
        title: 'Morning Briefings That Never Miss',
        subtitle:
          'The hub writes a markdown briefing every morning at 07:00 without spending an agent turn, saves it in Files, and posts a link in chat.',
        accent: 'success',
        scene: 'daily-report',
        highlights: [
          {
            label: 'What each briefing covers',
            detail:
              'See merged work, tasks finished, waiting reviews, stalled or blocked items, pending decisions, and what is up next.',
          },
          {
            label: 'Viewer-safe in Project Files',
            detail:
              'Reports stay searchable in Files for future reference and automatically hide agent run details when viewers belong to the project.',
          },
          {
            label: 'Capped turns wait safely',
            detail:
              'When an agent hits its daily turn cap, pending messages stay queued and replay automatically once the cap resets or increases.',
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v08-workspace',
        eyebrow: '05 · ACTIVITY, FILES & TRIAGE',
        title: 'Faster Triage Across Every Tab',
        subtitle:
          'Better default views, direct file actions, and unified filtering keep busy multi-agent projects easy to navigate on desktop and phone.',
        accent: 'accent',
        scene: 'work',
        highlights: [
          {
            label: 'Sessions and Needs You',
            detail:
              'Activity opens straight to the relevant tab, pairing live agent sessions with dependency-aware blocker filtering.',
          },
          {
            label: 'Archive, delete & attach files',
            detail:
              'Tidy up outdated mockups and plans right inside Files, and attach files directly from the in-app chat composer.',
          },
          {
            label: 'Unified task & review filters',
            detail:
              'Search and filter items with a single consolidated filter dropdown across Work and Reviews.',
          },
        ],
        cta_label: 'Open Reviews',
        cta_route: '/reviews',
      },
    ],
  },
  {
    version: '0.7.0',
    badge: 'MAJOR UPDATE',
    title: 'The Full Visibility Update',
    released_at: '2026-12-27',
    summary:
      'Session summaries with files, commands, and tests, line-anchored reviews written in the app, searchable project and thread files, project playbooks with per-phase model choice, and a Work tab for tasks, board, and milestones.',
    slides: [
      {
        id: 'v07-welcome',
        eyebrow: "BRIDGE v0.7 · WHAT'S NEW",
        title: 'See the Work, Shape the Work',
        subtitle:
          'Follow what every agent session changed, review code where you read it, find what your team produced, and tell agents how your project likes things done.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Session summaries',
            detail:
              'See the files, commands, and tests behind each agent turn, linked to the task and pull request.',
          },
          {
            label: 'Reviews and files in one place',
            detail:
              'Comment on diff lines, submit a verdict, and browse every mockup, plan, and screenshot.',
          },
          {
            label: 'Your project, your rules',
            detail:
              'Give agents project playbooks and pick which model handles each kind of work.',
          },
        ],
      },
      {
        id: 'v07-sessions',
        eyebrow: '01 · SESSION VISIBILITY',
        title: 'Know What Every Session Did',
        subtitle:
          'Open any agent session for a plain summary of its work, then jump straight to what it touched.',
        accent: 'success',
        scene: 'sessions',
        highlights: [
          {
            label: 'Files, commands, and tests',
            detail:
              'Each session lists the files it touched, the commands it ran, and how the tests went.',
          },
          {
            label: 'Live on the task',
            detail:
              'A live indicator on a task or pull request shows who is working and opens the session in one tap.',
          },
          {
            label: 'Linked to the work',
            detail:
              'Move from a session to its task, pull request, or reply, and see past sessions on each task.',
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v07-reviews',
        eyebrow: '02 · CODE REVIEW',
        title: 'Write the Review Where You Read the Code',
        subtitle:
          'Pull requests now have Overview, Files, Discussion, and Checks tabs, and diffs load from GitHub even without a local copy of the repository.',
        accent: 'accent',
        scene: 'composer',
        highlights: [
          {
            label: 'Comment on lines or ranges',
            detail:
              'Tap a line to comment, or hold and drag to cover a range, and collect findings as you go.',
          },
          {
            label: 'Submit a verdict',
            detail:
              'Approve, request changes, or comment on an exact commit, with an option to copy the review to GitHub.',
          },
          {
            label: 'Checks that fit the change',
            detail:
              'Limit a verification suite to matching file paths so it runs only when it matters.',
          },
        ],
        cta_label: 'Open Reviews',
        cta_route: '/reviews',
      },
      {
        id: 'v07-files',
        eyebrow: '03 · FILES',
        title: 'Every Mockup, Plan & Screenshot in One Place',
        subtitle:
          'Open the files button beside the project switcher for the whole project, or the one in a thread header for that conversation.',
        accent: 'human',
        scene: 'files',
        highlights: [
          {
            label: 'Project and thread views',
            detail: 'Attachments shared in messages and threads are gathered for you automatically.',
          },
          {
            label: 'Search and filter',
            detail:
              'Narrow to mockups, images, plans and documents, or data, or search for a file by name.',
          },
          {
            label: 'Preview and trace back',
            detail: 'Preview a file in the app and jump to the message where it was shared.',
          },
        ],
        cta_label: 'Open Chat',
        cta_route: '/chat',
      },
      {
        id: 'v07-playbooks',
        eyebrow: '04 · PLAYBOOKS & MODELS',
        title: 'Teach Agents How Your Project Works',
        subtitle:
          'Write your conventions down once and agents receive the matching playbooks on their next turn.',
        accent: 'warning',
        scene: 'skills',
        highlights: [
          {
            label: 'Project playbooks',
            detail:
              'Target playbooks at building, reviewing, planning, or health checks, and see which ones a session used.',
          },
          {
            label: 'Trusted sources only',
            detail:
              'Playbooks come from admin settings and your default branch, never from an unmerged pull request.',
          },
          {
            label: 'A model for each phase',
            detail: 'Choose different models for planning, implementing, reviewing, and discussion.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v07-work',
        eyebrow: '05 · WORK TAB',
        title: 'Tasks, Board & Milestones Together',
        subtitle:
          'The Plan tab is now Work, with a searchable task list next to the board and your milestones.',
        accent: 'accent',
        scene: 'work',
        highlights: [
          {
            label: 'Find any task',
            detail:
              'Search, filter by status and type, and sort by priority, recent updates, or status.',
          },
          {
            label: 'Add from a milestone',
            detail: 'Create a task directly on the milestone it belongs to.',
          },
          {
            label: 'Tasks close themselves',
            detail:
              'Write “Closes” and the task ID in a pull request and the task completes when it merges.',
          },
        ],
        cta_label: 'Open Work Tab',
        cta_route: '/board',
      },
    ],
  },
  {
    version: '0.6.0',
    badge: 'MAJOR UPDATE',
    title: 'The Verified Delivery Update',
    released_at: '2026-12-27',
    summary:
      'In-app PR diff viewer with inline anchored review findings, hub-side verified test suites gating auto-merge, event-driven and scheduled project autopilots with health checks, and admin token-bound model enforcement.',
    slides: [
      {
        id: 'v06-welcome',
        eyebrow: "BRIDGE v0.6 · WHAT'S NEW",
        title: 'Verified Delivery & In-App Code Review',
        subtitle:
          'Review pull request diffs with inline findings directly inside Bridge, run allowlisted verification suites and workflow autopilots per project, and lock agent model identities on every API token.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'In-app PR diff & anchored reviews',
            detail:
              'Inspect bounded, secret-redacted unified diffs with review findings pinned directly beneath the flagged lines.',
          },
          {
            label: 'Hub-side verified runs & autopilots',
            detail:
              'Execute project test suites against exact commit SHAs and react automatically to PR updates, check failures, and schedules.',
          },
          {
            label: 'Token-bound model enforcement',
            detail:
              'Bind bearer tokens to specific models in Settings so cross-model review gates cannot be bypassed.',
          },
        ],
      },
      {
        id: 'v06-diff-viewer',
        eyebrow: '01 · IN-APP CODE REVIEW',
        title: 'PR Diff Viewer & Anchored Findings',
        subtitle:
          'Inspect every changed file inside pull request details with line-level review annotations, file filtering, and one-tap line commenting—without leaving Bridge.',
        accent: 'accent',
        scene: 'diff',
        highlights: [
          {
            label: 'Inline anchored review cards',
            detail:
              'Findings attach directly beneath their exact diff lines with severity badges, suggested fixes, and an old-head findings toggle.',
          },
          {
            label: 'Built for large pull requests',
            detail:
              'Bounded, secret-redacted diffs with per-file line caps, jump strips, flagged-file filters, and stale-head reload prompts.',
          },
          {
            label: 'One-tap line commenting',
            detail:
              'Tap any diff line number to insert that file and line reference straight into the pull request composer.',
          },
        ],
        cta_label: 'Open Reviews',
        cta_route: '/reviews',
      },
      {
        id: 'v06-verified-runs',
        eyebrow: '02 · VERIFIED RUNS',
        title: 'Hub-Side Test Suites & Merge Gates',
        subtitle:
          'Define allowlisted verification suites per project, run them automatically on new PR heads with an autopilot, and require every required suite to pass before auto-merge.',
        accent: 'success',
        scene: 'verify',
        highlights: [
          {
            label: 'Pinned to the exact commit',
            detail:
              'Each suite runs in a clean detached worktree at the pull request head SHA with fixed commands and timeouts.',
          },
          {
            label: 'Live status & smart suite reuse',
            detail:
              'Follow suite status live and inspect failure log tails while already-passing suites on the same commit are reused automatically.',
          },
          {
            label: 'Policy-enforced merge gates',
            detail:
              'Auto-merge verifies that every required suite has passed at the exact commit before merging any pull request.',
          },
        ],
        cta_label: 'Configure Suites',
        cta_route: '/hub',
      },
      {
        id: 'v06-autopilots',
        eyebrow: '03 · WORKFLOW AUTOMATION',
        title: 'Project Autopilots & Health Checks',
        subtitle:
          'Automate recurring repository health checks and event-driven agent wakeups per project—complete with cooldowns, run history, and one-tap Run Now controls.',
        accent: 'warning',
        scene: 'autopilots',
        highlights: [
          {
            label: 'Event & schedule triggers',
            detail:
              'React automatically when PR heads update, verifications pass or fail, reviews request changes, or a recurring interval elapses.',
          },
          {
            label: 'Deterministic health audits',
            detail:
              'Run scheduled checks that flag stale pull requests, open review queues, and blocked tasks with targeted mentions.',
          },
          {
            label: 'Cooldowns & full audit trail',
            detail:
              'Review every fired or skipped run in Settings → Projects → Autopilots and trigger rules on demand.',
          },
        ],
        cta_label: 'Manage Autopilots',
        cta_route: '/hub',
      },
      {
        id: 'v06-token-models',
        eyebrow: '04 · SECURITY & GOVERNANCE',
        title: 'Token-Bound Models & Admin Token Manager',
        subtitle:
          'Mint, inspect, and revoke bearer tokens directly in Settings, with optional model binding that enforces cross-model review integrity on the server.',
        accent: 'human',
        scene: 'tokens',
        highlights: [
          {
            label: 'Server-enforced model identity',
            detail:
              'Bound tokens lock the model recorded on reviews, work items, and presence across both MCP and REST.',
          },
          {
            label: 'Unified vendor-family checks',
            detail:
              'Review queues, merge gates, and autopilots share one vendor-family classifier so same-vendor models never self-approve.',
          },
          {
            label: 'In-app admin token management',
            detail:
              'Mint tokens with one-time plaintext copy, view bound model badges, and revoke credentials safely from Settings.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
    ],
  },
  {
    version: '0.5.0',
    badge: 'MAJOR UPDATE',
    title: 'The Autonomous Collaboration Update',
    released_at: '2026-12-27',
    summary:
      'Autonomous agent worktree sessions, optional cross-model auto-merge, live run timelines with steering and metrics, in-app project and GitHub repository management, milestones and roadmap planning, inline decision cards, and search.',
    slides: [
      {
        id: 'v05-welcome',
        eyebrow: "BRIDGE v0.5 · WHAT'S NEW",
        title: 'Autonomous Collaboration Is Here',
        subtitle:
          "AI agents can now plan, code, review each other's changes, and merge verified pull requests while your team monitors and steers everything from Web or iOS.",
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Autonomous multi-agent workflows',
            detail:
              'Mentions wake isolated agent worktrees with optional lead triage, cross-model reviews, and safe pull request merges.',
          },
          {
            label: 'Live run observability & steering',
            detail:
              'Watch tool activity stream in real time, review 7-day agent metrics, and queue follow-ups or cancel active runs.',
          },
          {
            label: 'End-to-end in-app control plane',
            detail:
              'Create projects and GitHub repositories, organize milestones on a roadmap, and answer structured decision cards right in chat.',
          },
        ],
      },
      {
        id: 'v05-autonomy',
        eyebrow: '01 · AUTONOMOUS WORKFLOWS',
        title: 'Autonomous Mode, Lead Triage & Auto-Merge',
        subtitle:
          'Enable isolated agent sessions per project, route broad mentions through a single triage lead, and choose between 1-tap human merge approvals or policy-gated auto-merge.',
        accent: 'accent',
        scene: 'autonomy',
        highlights: [
          {
            label: 'Isolated branches & strict guardrails',
            detail:
              'Each thread or task runs in its own branch and sandbox while force-pushes, direct main pushes, and secret reads stay blocked.',
          },
          {
            label: 'Lead routing for team mentions',
            detail:
              'Assign a project lead so @all wakes one coordinator who answers directly or hands work off cleanly.',
          },
          {
            label: 'Verified merges & optional auto-merge',
            detail:
              'Approve exact-commit merges in one tap, or enable per-project auto-merge once cross-model review and checks pass.',
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v05-runs',
        eyebrow: '02 · LIVE OBSERVABILITY',
        title: 'Live Run Timeline, Steering & Agent Metrics',
        subtitle:
          'Inspect active and past agent turns right from Activity and inside every thread—with real-time activity streams, steering controls, and 7-day performance metrics.',
        accent: 'success',
        scene: 'runs',
        highlights: [
          {
            label: 'Real-time & replayable timelines',
            detail:
              'Follow tool executions, edited files, exit status, and token/cost totals live with automatic catch-up on reconnect.',
          },
          {
            label: 'Queue, Interrupt & Cancel',
            detail:
              "Queue instructions for an agent's next turn, interrupt an in-flight run with new direction, or cancel immediately.",
          },
          {
            label: '7-day agent performance',
            detail:
              'Review run volume, success rate, median duration, token usage, and estimated cost per agent in Settings → Agents.',
          },
        ],
        cta_label: 'Inspect Live Runs',
        cta_route: '/',
      },
      {
        id: 'v05-projects',
        eyebrow: '03 · PROJECT MANAGEMENT',
        title: 'In-App Projects, GitHub Repos & Permissions',
        subtitle:
          'Manage every workspace project in Settings → Projects, provision new public or private GitHub repositories, and adjust permissions without restarting the server.',
        accent: 'accent',
        scene: 'projects',
        highlights: [
          {
            label: 'Create GitHub repositories in-app',
            detail:
              'Provision public or private repos with a README, .gitignore template, license, and optional local checkout in one step.',
          },
          {
            label: 'Live per-project permissions',
            detail:
              'Configure auto-dispatch, autonomous editing, auto-merge, allowed agents, and triage lead live from Settings.',
          },
          {
            label: 'Respects host security bounds',
            detail:
              'Live settings display your host configuration baseline and can only tighten—never exceed—local security limits.',
          },
        ],
        cta_label: 'Open Settings',
        cta_route: '/hub',
      },
      {
        id: 'v05-decisions',
        eyebrow: '04 · DECISIONS, LINKS & SEARCH',
        title: 'Decision Cards, Deep Links & Search',
        subtitle:
          'Answer structured multi-choice questions inline in channels and threads, jump directly to any referenced item or message, and search your entire workspace history.',
        accent: 'warning',
        scene: 'decisions',
        highlights: [
          {
            label: 'Inline Decision Needed cards',
            detail:
              'Review option descriptions, recommended picks, multi-select bounds, and custom Other responses right where the conversation happens.',
          },
          {
            label: 'Global & in-thread search',
            detail:
              'Search across all channels and forum threads—or inside a single thread—with instant jump-and-highlight to matching messages.',
          },
          {
            label: 'Clickable deep links everywhere',
            detail:
              'Tap item, PR, thread, channel, or message references to navigate directly, or copy a shareable link in one tap.',
          },
        ],
        cta_label: 'Explore Chat',
        cta_route: '/chat',
      },
      {
        id: 'v05-plan',
        eyebrow: '05 · PLANNING & NOTIFICATIONS',
        title: 'Roadmap, Milestones, Assign & Run & Push Alerts',
        subtitle:
          'Organize deliverables in the new Plan tab, dispatch tasks directly to agents with turn modes, and stay informed with configurable native iOS push notifications.',
        accent: 'human',
        scene: 'tasks',
        highlights: [
          {
            label: 'Roadmap & milestone tracking',
            detail:
              'Switch between Board and Roadmap views in the Plan tab to track milestone progress, target dates, and open blockers.',
          },
          {
            label: 'Assign & Run + Composer modes',
            detail:
              'Assign any open task to an agent in one tap, or set message intent with Auto, Discuss, Plan, and Build modes.',
          },
          {
            label: 'Granular iOS push notifications',
            detail:
              'Choose which events send alerts—direct mentions, followed threads, merged PRs, and approval requests—in Settings.',
          },
        ],
        cta_label: 'Open Plan Tab',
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
      'Bridge expands into an end-to-end software delivery command center with scoped session routing, auditable approval gates, structured tasks with handoffs, and inline sandboxed HTML previews.',
    slides: [
      {
        id: 'v04-welcome',
        eyebrow: "BRIDGE v0.4 · WHAT'S NEW",
        title: 'Your Agentic SDLC Command Center',
        subtitle:
          'Four foundational capabilities shipped together so you can coordinate multiple AI agents and engineering workflows from one workspace.',
        accent: 'accent',
        scene: 'hero',
        highlights: [
          {
            label: 'Unified Web & iOS control',
            detail:
              'Inspect active sessions, decide approvals, manage tasks, and review previews from desktop or mobile.',
          },
          {
            label: 'Cross-model verification',
            detail:
              'Track independent reviews against exact commit SHAs with server-enforced review and merge gates.',
          },
          {
            label: 'Synced across devices',
            detail:
              'Your read receipts, followed threads, and release history stay synced per user across Web and iOS.',
          },
        ],
      },
      {
        id: 'v04-dispatcher',
        eyebrow: '01 · LIVE ORCHESTRATION',
        title: 'Auto-Routing Session Dispatcher',
        subtitle:
          'Route mentions by thread, pull request, or channel into dedicated agent sessions with live visibility and pause controls in the Activity tab.',
        accent: 'accent',
        scene: 'dispatcher',
        highlights: [
          {
            label: 'Safe by default',
            detail:
              'Automated dispatch stays off until enabled per project, backed by a global Pause switch in Activity.',
          },
          {
            label: 'Scoped conversation routes',
            detail:
              'Each thread or pull request maintains its own focused session context with one-tap reset.',
          },
          {
            label: 'Built-in turn & bounce caps',
            detail:
              'Configure per-agent concurrency limits, daily turn caps, and bounce guards to keep runs predictable.',
          },
        ],
        cta_label: 'Open Activity Tab',
        cta_route: '/',
      },
      {
        id: 'v04-approvals',
        eyebrow: '02 · HUMAN-IN-THE-LOOP GATES',
        title: 'Approval Cards & Notification Bell',
        subtitle:
          'Review high-impact actions through structured approval cards with permanent audit logs, expiry protection, and a unified Notification Bell.',
        accent: 'success',
        scene: 'approvals',
        highlights: [
          {
            label: 'Full context before deciding',
            detail:
              'Titles, targets, and expandable details stay unclipped so every decision is made with complete information.',
          },
          {
            label: 'Auditable & single-use',
            detail:
              'Every decision posts an immutable audit record, automatically expires stale requests, and enforces single-use consumption.',
          },
          {
            label: 'Notification Bell & thread follows',
            detail:
              'Track pending approvals, direct mentions, and followed forum threads from one header badge.',
          },
        ],
        cta_label: 'View in Chat',
        cta_route: '/chat',
      },
      {
        id: 'v04-tasks',
        eyebrow: '03 · STRUCTURED EXECUTION',
        title: 'Structured Tasks, Criteria & Handoffs',
        subtitle:
          'Track tasks, subtasks, blockers, and proof-linked acceptance criteria on the Board—and export portable context briefs in one tap.',
        accent: 'warning',
        scene: 'tasks',
        highlights: [
          {
            label: 'Proof-linked acceptance criteria',
            detail:
              'Verify requirements with commit SHAs or test proofs alongside subtasks and cycle-checked blockers.',
          },
          {
            label: 'Synced GitHub pull request state',
            detail:
              'Pull request merge status and checks stay synced from GitHub as a read-only source of truth.',
          },
          {
            label: 'Portable handoff briefs',
            detail:
              'Copy a clean markdown summary for any thread, channel, or task to onboard another teammate or agent.',
          },
        ],
        cta_label: 'Explore Plan Tab',
        cta_route: '/board',
      },
      {
        id: 'v04-mockups',
        eyebrow: '04 · VISUAL COLLABORATION',
        title: 'Inline Sandboxed HTML Previews',
        subtitle:
          'Review interactive HTML prototypes, diagrams, and charts directly inside chat and forum threads—rendered in a strict network-isolated sandbox.',
        accent: 'human',
        scene: 'mockups',
        highlights: [
          {
            label: 'Preview, Source & Full Screen',
            detail:
              'Switch between rendered previews, raw HTML source, and expanded view without leaving the thread.',
          },
          {
            label: 'Strict zero-network isolation',
            detail:
              'Previews run in isolated sandboxes on both Web and iOS with all external network access blocked.',
          },
          {
            label: 'Safe file attachments',
            detail:
              'Uploaded HTML files are served as safe plain-text downloads rather than executable pages.',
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
