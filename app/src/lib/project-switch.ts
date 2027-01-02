/**
 * Pure state-transition helpers that keep project switching monotonic and race-free
 * across bootstrap refreshes, project-scoped polls, iOS push notification taps, and
 * deep-linked goal screens.
 */

export interface BootstrapRequestToken {
  readonly epoch: number;
  readonly seq: number;
  readonly loadingSeq: number | null;
  readonly expectedProject: string | null;
}

export interface ProjectSwitchToken {
  readonly epoch: number;
  readonly switchSeq: number;
  readonly slug: string;
}

export interface ScopedRequestToken {
  readonly epoch: number;
  readonly project: string | null;
}

export class ProjectSwitchTracker {
  private projectEpoch = 0;
  private switchSeq = 0;
  private bootstrapSeq = 0;
  private loadingSeq = 0;
  private lastAppliedBootstrapSeq = 0;
  private currentProject = '';

  getEpoch(): number {
    return this.projectEpoch;
  }

  getCurrentProject(): string {
    return this.currentProject;
  }

  /**
   * Starts a user- or deep-link-initiated switch to `slug`, invalidating every
   * previously issued bootstrap, loading-owner, and project-scoped request token.
   */
  beginProjectSwitch(slug: string): ProjectSwitchToken {
    const normalized = slug.trim();
    this.projectEpoch += 1;
    this.switchSeq += 1;
    this.bootstrapSeq += 1;
    this.loadingSeq += 1;
    this.lastAppliedBootstrapSeq = 0;
    this.currentProject = normalized;
    return {
      epoch: this.projectEpoch,
      switchSeq: this.switchSeq,
      slug: normalized,
    };
  }

  /** True if no newer project switch or session reset has occurred since `token`. */
  isSwitchCurrent(token: ProjectSwitchToken): boolean {
    return token.epoch === this.projectEpoch && token.switchSeq === this.switchSeq;
  }

  /** Invalidates all in-flight requests on sign-in / sign-out / unauthorized transitions. */
  resetSession(): void {
    this.projectEpoch += 1;
    this.switchSeq += 1;
    this.bootstrapSeq += 1;
    this.loadingSeq += 1;
    this.lastAppliedBootstrapSeq = 0;
    this.currentProject = '';
  }

  beginBootstrap(
    targetProject?: string | null,
    opts?: { tracksLoading?: boolean },
  ): BootstrapRequestToken {
    this.bootstrapSeq += 1;
    let loadingSeq: number | null = null;
    if (opts?.tracksLoading) {
      this.loadingSeq += 1;
      loadingSeq = this.loadingSeq;
    }
    const expected = targetProject?.trim() || null;
    return {
      epoch: this.projectEpoch,
      seq: this.bootstrapSeq,
      loadingSeq,
      expectedProject: expected,
    };
  }

  shouldApplyBootstrap(token: BootstrapRequestToken): boolean {
    if (token.epoch !== this.projectEpoch) {
      return false;
    }
    if (token.seq < this.lastAppliedBootstrapSeq) {
      return false;
    }
    if (
      this.currentProject &&
      token.expectedProject &&
      token.expectedProject !== this.currentProject
    ) {
      return false;
    }
    return true;
  }

  /**
   * Atomically validates and records a bootstrap response. Returns false when a newer
   * project switch, session reset, or newer bootstrap response has superseded `token`.
   */
  commitBootstrap(
    token: BootstrapRequestToken,
    resolvedProject?: string | null,
  ): boolean {
    if (!this.shouldApplyBootstrap(token)) {
      return false;
    }
    if (token.seq > this.lastAppliedBootstrapSeq) {
      this.lastAppliedBootstrapSeq = token.seq;
    }
    const normalized = resolvedProject?.trim() || '';
    if (normalized) {
      this.currentProject = normalized;
    }
    return true;
  }

  /**
   * True only for the most recent loading-owning bootstrap in the current epoch, so:
   * - a silent background bootstrap never prevents `refreshAll` from clearing `loading`, and
   * - a superseded `refreshAll` never prematurely clears a newer switch's spinner.
   */
  isLatestLoadingBootstrap(token: BootstrapRequestToken): boolean {
    return (
      token.epoch === this.projectEpoch &&
      token.loadingSeq !== null &&
      token.loadingSeq === this.loadingSeq
    );
  }

  beginScopedRequest(project?: string | null): ScopedRequestToken {
    return {
      epoch: this.projectEpoch,
      project: project?.trim() || null,
    };
  }

  isScopedRequestCurrent(token: ScopedRequestToken): boolean {
    if (token.epoch !== this.projectEpoch) {
      return false;
    }
    if (token.project && this.currentProject && token.project !== this.currentProject) {
      return false;
    }
    return true;
  }
}

export interface NotificationResponseLike {
  actionIdentifier?: string | null;
  notification?: {
    date?: number | null;
    request?: {
      identifier?: string | null;
      content?: {
        data?: Record<string, unknown> | null;
      } | null;
    } | null;
  } | null;
}

/**
 * Builds a stable deduplication key for a notification response so `getLastNotificationResponseAsync()`
 * cannot replay an already-handled tap on subsequent renders or project switches.
 */
export function getNotificationResponseKey(
  response: NotificationResponseLike | null | undefined,
): string | null {
  if (!response?.notification?.request?.content?.data) return null;
  const identifier = response.notification.request.identifier?.trim();
  const action = response.actionIdentifier?.trim() || 'default';
  if (identifier) {
    return `${identifier}:${action}`;
  }
  const date = response.notification.date ?? 0;
  try {
    const serialized = JSON.stringify(response.notification.request.content.data);
    return `anon:${date}:${action}:${serialized}`;
  } catch {
    return `anon:${date}:${action}`;
  }
}

export class NotificationTapDeduper {
  private readonly seen = new Set<string>();

  claim(response: NotificationResponseLike | null | undefined): boolean {
    const key = getNotificationResponseKey(response);
    if (!key) return false;
    if (this.seen.has(key)) return false;
    this.seen.add(key);
    return true;
  }
}

/**
 * Decides whether a deep-linked goal screen should align the active project once for the
 * loaded goal, without snapping back if the user subsequently switches projects manually.
 */
export function resolveGoalProjectSync(params: {
  lastSyncedKey: string | null;
  goalId?: string | null;
  goalProjectSlug?: string | null;
  currentProjectSlug?: string | null;
}): { nextSyncedKey: string | null; targetProjectSlug: string | null } {
  const goalId = params.goalId?.trim() || '';
  const goalProject = params.goalProjectSlug?.trim() || '';
  const currentProject = params.currentProjectSlug?.trim() || '';
  if (!goalId || !goalProject || !currentProject) {
    return { nextSyncedKey: params.lastSyncedKey, targetProjectSlug: null };
  }
  const nextKey = `${goalId}:${goalProject}`;
  if (params.lastSyncedKey === nextKey) {
    return { nextSyncedKey: params.lastSyncedKey, targetProjectSlug: null };
  }
  return {
    nextSyncedKey: nextKey,
    targetProjectSlug: goalProject !== currentProject ? goalProject : null,
  };
}
