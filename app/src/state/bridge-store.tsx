import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { AppState, Platform } from 'react-native';

import { ApiError, type BridgeApiClient, createBridgeApi } from '@/lib/api';
import {
  clearStoredCredentials,
  getDefaultServerUrl,
  loadStoredCredentials,
  saveStoredCredentials,
} from '@/lib/auth-storage';
import { readPref, writePref } from '@/lib/prefs-storage';
import { startWebSseStream } from '@/lib/sse';
import type {
  AgentPresence,
  AttachmentMeta,
  BootstrapResponse,
  BridgesStatusResponse,
  CallerInfo,
  ConnectionState,
  ForumThread,
  HubEvent,
  ItemStatus,
  Message,
  Project,
  ResourceLock,
  ReviewFinding,
  ReviewRecord,
  ReviewSummary,
  ReviewVerdict,
  WorkItem,
} from '@/types/bridge';

const PROJECT_PREF_KEY = 'bridge.active_project';

export type AuthPhase = 'checking' | 'unauthenticated' | 'authenticated';

export type QuickRefTarget =
  | { kind: 'pr'; prNumber: number }
  | { kind: 'sha'; sha: string }
  | null;

export interface ToastItem {
  id: number;
  message: string;
  tone: 'info' | 'success' | 'warning' | 'danger';
}

interface BridgeStoreValue {
  api: BridgeApiClient;
  authPhase: AuthPhase;
  authError: string | null;
  serverUrl: string;
  authToken: string;
  devNoAuth: boolean;
  caller: CallerInfo | null;
  projects: Project[];
  activeProjectSlug: string;
  activeProject: Project | null;
  agents: AgentPresence[];
  items: WorkItem[];
  reviewsByItem: Record<string, ReviewRecord[]>;
  reviewSummaries: Record<string, ReviewSummary>;
  locks: ResourceLock[];
  messages: Message[];
  threads: ForumThread[];
  latestSeq: number;
  bridges: BridgesStatusResponse;
  connectionState: ConnectionState;
  lastSyncedAt: number | null;
  loading: boolean;
  syncingGitHub: boolean;
  activeChannel: string;
  unreadByChannel: Record<string, number>;
  totalUnread: number;
  viewingChatTab: boolean;
  quickRef: QuickRefTarget;
  toasts: ToastItem[];
  setQuickRef: (target: QuickRefTarget) => void;
  setViewingChatTab: (viewing: boolean) => void;
  setActiveChannel: (channel: string) => void;
  signIn: (opts: { serverUrl?: string; token: string }) => Promise<void>;
  signOut: () => Promise<void>;
  selectProject: (slug: string) => Promise<void>;
  refreshAll: (projectOverride?: string) => Promise<void>;
  postMessage: (channel: string, body: string, mirrorToDiscord?: boolean) => Promise<Message>;
  pinMessage: (seq: number, pinned: boolean) => Promise<Message>;
  uploadAttachment: (payload: {
    filename: string;
    content_type?: string;
    data_base64: string;
  }) => Promise<AttachmentMeta>;
  createThread: (payload: {
    title: string;
    body: string;
    category: string;
    tags: string[];
    pinned?: boolean;
  }) => Promise<ForumThread>;
  updateThread: (
    id: string,
    patch: { pinned?: boolean; locked?: boolean },
  ) => Promise<ForumThread>;
  syncGitHub: () => Promise<void>;
  claimItem: (id: string, note?: string) => Promise<WorkItem>;
  releaseItem: (id: string, nextStatus?: ItemStatus) => Promise<WorkItem>;
  updateItemStatus: (id: string, status: ItemStatus) => Promise<WorkItem>;
  submitReview: (
    itemId: string,
    payload: {
      head_sha: string;
      verdict: ReviewVerdict;
      summary: string;
      findings?: ReviewFinding[];
      post_to_github?: boolean;
    },
  ) => Promise<void>;
  copyText: (text: string, label?: string) => Promise<void>;
  showToast: (message: string, tone?: ToastItem['tone']) => void;
}

const EMPTY_BRIDGES: BridgesStatusResponse = {
  github: { enabled: false, connected: false, repo: null, last_sync_at: null, error: null },
  discord: { enabled: false, connected: false, channel_id: null, last_sync_at: null, error: null },
};

const BridgeStoreContext = createContext<BridgeStoreValue | null>(null);

function upsertByKey<T>(list: T[], item: T, keyOf: (v: T) => string): T[] {
  const key = keyOf(item);
  const idx = list.findIndex((existing) => keyOf(existing) === key);
  if (idx === -1) return [...list, item];
  const next = list.slice();
  next[idx] = { ...next[idx], ...item };
  return next;
}

function mergeMessages(existing: Message[], incoming: Message[]): Message[] {
  const bySeq = new Map<number, Message>();
  for (const m of existing) bySeq.set(m.seq, m);
  for (const m of incoming) bySeq.set(m.seq, m);
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

function groupReviewsByItem(reviews: ReviewRecord[]): Record<string, ReviewRecord[]> {
  const grouped: Record<string, ReviewRecord[]> = {};
  for (const r of reviews) {
    if (!grouped[r.item_id]) grouped[r.item_id] = [];
    grouped[r.item_id].push(r);
  }
  return grouped;
}

export function BridgeStoreProvider({ children }: { children: React.ReactNode }) {
  const [authPhase, setAuthPhase] = useState<AuthPhase>('checking');
  const [authError, setAuthError] = useState<string | null>(null);
  const [serverUrl, setServerUrl] = useState<string>(() => getDefaultServerUrl());
  const [token, setToken] = useState<string>('');
  const [devNoAuth, setDevNoAuth] = useState(false);
  const [caller, setCaller] = useState<CallerInfo | null>(null);

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectSlug, setActiveProjectSlug] = useState<string>('');
  const [agents, setAgents] = useState<AgentPresence[]>([]);
  const [items, setItems] = useState<WorkItem[]>([]);
  const [reviewsByItem, setReviewsByItem] = useState<Record<string, ReviewRecord[]>>({});
  const [reviewSummaries, setReviewSummaries] = useState<Record<string, ReviewSummary>>({});
  const [locks, setLocks] = useState<ResourceLock[]>([]);
  const [messages, setMessages] = useState<Message[]>([]);
  const [threads, setThreads] = useState<ForumThread[]>([]);
  const [latestSeq, setLatestSeq] = useState<number>(0);
  const [bridges, setBridges] = useState<BridgesStatusResponse>(EMPTY_BRIDGES);

  const [connectionState, setConnectionState] = useState<ConnectionState>('connecting');
  const [lastSyncedAt, setLastSyncedAt] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [syncingGitHub, setSyncingGitHub] = useState(false);

  const [activeChannel, setActiveChannelState] = useState<string>('general');
  const [unreadByChannel, setUnreadByChannel] = useState<Record<string, number>>({});
  const [viewingChatTab, setViewingChatTabState] = useState(false);
  const [quickRef, setQuickRef] = useState<QuickRefTarget>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  // Refs for synchronous access in SSE/API closures
  const serverUrlRef = useRef(serverUrl);
  const tokenRef = useRef(token);
  const latestSeqRef = useRef(latestSeq);
  const activeProjectRef = useRef(activeProjectSlug);
  const activeChannelRef = useRef(activeChannel);
  const viewingChatRef = useRef(viewingChatTab);
  const toastIdRef = useRef(1);
  const summaryRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  serverUrlRef.current = serverUrl;
  tokenRef.current = token;
  latestSeqRef.current = latestSeq;
  activeProjectRef.current = activeProjectSlug;
  activeChannelRef.current = activeChannel;
  viewingChatRef.current = viewingChatTab;

  const showToast = useCallback((message: string, tone: ToastItem['tone'] = 'info') => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-2), { id, message, tone }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3200);
  }, []);

  const handleUnauthorized = useCallback(() => {
    setAuthPhase('unauthenticated');
    setConnectionState('offline');
  }, []);

  const api = useMemo(
    () =>
      createBridgeApi({
        getServerUrl: () => serverUrlRef.current,
        getToken: () => tokenRef.current,
        onUnauthorized: handleUnauthorized,
      }),
    [handleUnauthorized],
  );

  const applyBootstrap = useCallback((data: BootstrapResponse) => {
    setProjects(data.projects ?? []);
    const resolvedProject = data.active_project ?? data.projects?.[0]?.slug ?? '';
    setActiveProjectSlug(resolvedProject);
    activeProjectRef.current = resolvedProject;
    setAgents(data.agents ?? []);
    setItems(data.items ?? []);
    setReviewsByItem(groupReviewsByItem(data.reviews ?? []));
    setReviewSummaries(data.review_summaries ?? {});
    setLocks(data.locks ?? []);
    setMessages((data.messages ?? []).slice().sort((a, b) => a.seq - b.seq));
    setThreads(data.threads ?? []);
    const seq = Number(data.latest_seq ?? 0);
    setLatestSeq(seq);
    latestSeqRef.current = seq;
    setBridges(data.bridges ?? EMPTY_BRIDGES);
    setDevNoAuth(Boolean(data.auth?.dev_no_auth));
    setCaller(data.caller ?? null);
    setLastSyncedAt(Date.now());
  }, []);

  /**
   * Re-fetches authoritative server-computed `review_summaries` via `/api/bootstrap` and
   * replaces the entire `reviewSummaries` map so newly `approved` or `blocked` PRs (which
   * drop out of `/api/review-queue`) never stay frozen at stale summaries on Web SSE.
   */
  const refreshReviewSummaries = useCallback(
    (projectSlug: string) => {
      if (summaryRefreshTimerRef.current) {
        clearTimeout(summaryRefreshTimerRef.current);
      }
      summaryRefreshTimerRef.current = setTimeout(() => {
        summaryRefreshTimerRef.current = null;
        void api
          .getBootstrap(projectSlug || undefined)
          .then((boot) => {
            if (activeProjectRef.current && boot.active_project !== activeProjectRef.current) {
              return;
            }
            setReviewSummaries(boot.review_summaries ?? {});
            setItems(boot.items ?? []);
            setReviewsByItem(groupReviewsByItem(boot.reviews ?? []));
            setLastSyncedAt(Date.now());
          })
          .catch(() => {
            // Non-fatal; next event or manual refresh will reconcile
          });
      }, 150);
    },
    [api],
  );

  useEffect(() => {
    return () => {
      if (summaryRefreshTimerRef.current) {
        clearTimeout(summaryRefreshTimerRef.current);
      }
    };
  }, []);

  const refreshAll = useCallback(
    async (projectOverride?: string) => {
      const targetProject = projectOverride ?? activeProjectRef.current;
      setLoading(true);
      try {
        const boot = await api.getBootstrap(targetProject || undefined);
        applyBootstrap(boot);
        if (Platform.OS !== 'web') {
          setConnectionState('live');
        }
      } finally {
        setLoading(false);
      }
    },
    [api, applyBootstrap],
  );

  // Initial boot: restore saved serverUrl/token/project and probe /api/bootstrap
  useEffect(() => {
    let mounted = true;
    const boot = async () => {
      const [creds, savedProject] = await Promise.all([
        loadStoredCredentials(),
        readPref(PROJECT_PREF_KEY),
      ]);
      if (!mounted) return;

      const resolvedUrl = creds.serverUrl || getDefaultServerUrl();
      setServerUrl(resolvedUrl);
      serverUrlRef.current = resolvedUrl;
      setToken(creds.token);
      tokenRef.current = creds.token;

      if (Platform.OS !== 'web' && !resolvedUrl) {
        setAuthPhase('unauthenticated');
        setConnectionState('offline');
        return;
      }

      try {
        let data = await api.getBootstrap(savedProject || undefined, {
          skipAuthCallback: true,
          serverUrlOverride: resolvedUrl,
          tokenOverride: creds.token || undefined,
        });
        if (!mounted) return;

        // When no project was previously saved, prefer 'penny' if available (or the project
        // with the most recent activity) rather than strictly alphabetical first.
        if (!savedProject && data.projects.length > 1) {
          const penny = data.projects.find((p) => p.slug === 'penny');
          if (penny && data.active_project !== 'penny') {
            data = await api.getBootstrap('penny', {
              skipAuthCallback: true,
              serverUrlOverride: resolvedUrl,
              tokenOverride: creds.token || undefined,
            });
            if (!mounted) return;
          }
        }

        applyBootstrap(data);
        setAuthPhase('authenticated');
        setAuthError(null);
      } catch (err) {
        if (!mounted) return;
        if (err instanceof ApiError && err.status === 401) {
          setAuthPhase('unauthenticated');
          setAuthError(null);
        } else {
          setAuthPhase('unauthenticated');
          setAuthError(err instanceof Error ? err.message : 'Unable to reach Bridge server');
        }
        setConnectionState('offline');
      }
    };
    void boot();
    return () => {
      mounted = false;
    };
  }, [api, applyBootstrap]);

  // Apply one live HubEvent
  const applyHubEvent = useCallback(
    (event: HubEvent) => {
      setLastSyncedAt(Date.now());
      switch (event.type) {
        case 'message_posted': {
          const msg = event.data;
          if (!msg) return;
          setMessages((prev) => mergeMessages(prev, [msg]));
          if (msg.seq > latestSeqRef.current) {
            latestSeqRef.current = msg.seq;
            setLatestSeq(msg.seq);
          }

          const sameProject =
            !activeProjectRef.current || msg.project_slug === activeProjectRef.current;
          if (sameProject) {
            if (!msg.channel.startsWith('item:') && !msg.channel.startsWith('thread:')) {
              const isViewing =
                viewingChatRef.current && activeChannelRef.current === msg.channel;
              if (!isViewing) {
                setUnreadByChannel((prev) => ({
                  ...prev,
                  [msg.channel]: (prev[msg.channel] ?? 0) + 1,
                }));
              }
            }
            if (msg.channel.startsWith('thread:')) {
              const threadId = msg.channel.slice('thread:'.length);
              setThreads((prev) =>
                prev.map((t) =>
                  t.id === threadId
                    ? {
                        ...t,
                        reply_count: Number(t.reply_count ?? 0) + 1,
                        last_activity_at: msg.created_at || t.last_activity_at,
                      }
                    : t,
                ),
              );
            }
          }
          break;
        }
        case 'message_updated': {
          const msg = event.data;
          if (!msg) return;
          setMessages((prev) => mergeMessages(prev, [msg]));
          break;
        }
        case 'item_updated': {
          const item = event.data;
          if (!item?.id) return;
          if (!activeProjectRef.current || item.project_slug === activeProjectRef.current) {
            setItems((prev) => upsertByKey(prev, item, (x) => x.id));
            refreshReviewSummaries(activeProjectRef.current);
          }
          break;
        }
        case 'review_submitted': {
          const review = event.data;
          if (!review?.id || !review.item_id) return;
          setReviewsByItem((prev) => ({
            ...prev,
            [review.item_id]: upsertByKey(prev[review.item_id] ?? [], review, (x) => x.id),
          }));
          refreshReviewSummaries(activeProjectRef.current);
          break;
        }
        case 'lock_changed': {
          const { project_slug, resource, lock } = event.data;
          setLocks((prev) => {
            const filtered = prev.filter(
              (l) => !(l.project_slug === project_slug && l.resource === resource),
            );
            return lock ? [...filtered, lock] : filtered;
          });
          break;
        }
        case 'agent_updated': {
          const agent = event.data;
          if (!agent?.agent_id) return;
          setAgents((prev) => upsertByKey(prev, agent, (x) => x.agent_id));
          break;
        }
        case 'thread_updated': {
          const thread = event.data;
          if (!thread?.id) return;
          if (!activeProjectRef.current || thread.project_slug === activeProjectRef.current) {
            setThreads((prev) => upsertByKey(prev, thread, (x) => x.id));
          }
          break;
        }
      }
    },
    [refreshReviewSummaries],
  );

  // Live sync: Web authenticated fetch-stream SSE vs Native AppState-aware 2.5s incremental sync
  useEffect(() => {
    if (authPhase !== 'authenticated') return;

    if (Platform.OS === 'web') {
      const controller = startWebSseStream({
        serverUrl: serverUrlRef.current,
        projectSlug: activeProjectSlug,
        getLatestSeq: () => latestSeqRef.current,
        onStatus: (status) => {
          setConnectionState(status);
          if (status === 'live') {
            setLastSyncedAt(Date.now());
          }
        },
        onEvent: applyHubEvent,
        onUnauthorized: handleUnauthorized,
      });

      return () => {
        controller.stop();
      };
    }

    // Native iOS / Android: AppState-aware 2.5s incremental polling + periodic bootstrap reconciliation
    let cancelled = false;
    let tickCount = 0;
    let timer: ReturnType<typeof setInterval> | null = null;
    let appState: string = AppState.currentState ?? 'active';

    const runIncrementalSync = async (forceFull = false) => {
      if (cancelled || appState !== 'active') return;
      tickCount += 1;
      try {
        if (forceFull || tickCount % 4 === 0) {
          const boot = await api.getBootstrap(activeProjectRef.current || undefined);
          if (cancelled) return;
          applyBootstrap(boot);
          setConnectionState('live');
        } else {
          const newMsgs = await api.listMessages({
            project: activeProjectRef.current || undefined,
            since_seq: latestSeqRef.current,
            limit: 100,
          });
          if (cancelled) return;
          setConnectionState('live');
          setLastSyncedAt(Date.now());
          for (const m of newMsgs) {
            applyHubEvent({ type: 'message_posted', data: m });
          }
        }
      } catch (err) {
        if (cancelled) return;
        if (err instanceof ApiError && err.status === 401) {
          handleUnauthorized();
        } else {
          setConnectionState('reconnecting');
        }
      }
    };

    setConnectionState('live');
    timer = setInterval(() => {
      void runIncrementalSync(false);
    }, 2500);

    const sub = AppState.addEventListener('change', (nextState) => {
      const wasBg = appState !== 'active';
      appState = nextState;
      if (wasBg && nextState === 'active') {
        void runIncrementalSync(true);
      }
    });

    return () => {
      cancelled = true;
      if (timer) clearInterval(timer);
      sub.remove();
    };
  }, [authPhase, activeProjectSlug, api, applyBootstrap, applyHubEvent, handleUnauthorized]);

  const signIn = useCallback(
    async ({ serverUrl: rawUrl, token: rawToken }: { serverUrl?: string; token: string }) => {
      setAuthError(null);
      const cleanToken = rawToken.trim();
      const targetUrl =
        Platform.OS === 'web'
          ? getDefaultServerUrl()
          : (rawUrl ?? '').trim().replace(/\/+$/, '');

      if (Platform.OS !== 'web' && !targetUrl) {
        throw new Error('Enter your Bridge server URL (e.g. https://host.ts.net)');
      }
      if (!cleanToken) {
        throw new Error('Paste your Bridge bearer token (starts with brg_)');
      }

      if (Platform.OS === 'web') {
        // Exchange bearer token for HttpOnly SameSite=Lax session cookie (zero localStorage!)
        await api.createSession(cleanToken, targetUrl);
        const boot = await api.getBootstrap(undefined, {
          skipAuthCallback: true,
          serverUrlOverride: targetUrl,
        });
        setServerUrl(targetUrl);
        serverUrlRef.current = targetUrl;
        applyBootstrap(boot);
        setAuthPhase('authenticated');
        showToast('Signed in to Bridge', 'success');
      } else {
        // Native iOS: verify token via /api/bootstrap then persist in expo-secure-store
        const boot = await api.getBootstrap(undefined, {
          skipAuthCallback: true,
          serverUrlOverride: targetUrl,
          tokenOverride: cleanToken,
        });
        await saveStoredCredentials({ serverUrl: targetUrl, token: cleanToken });
        setServerUrl(targetUrl);
        serverUrlRef.current = targetUrl;
        setToken(cleanToken);
        tokenRef.current = cleanToken;
        applyBootstrap(boot);
        setAuthPhase('authenticated');
        showToast('Connected to Bridge', 'success');
      }
    },
    [api, applyBootstrap, showToast],
  );

  const signOut = useCallback(async () => {
    if (Platform.OS === 'web') {
      await api.clearSession().catch(() => {});
    } else {
      await clearStoredCredentials(true);
      setToken('');
      tokenRef.current = '';
    }
    setCaller(null);
    setAuthPhase('unauthenticated');
    setConnectionState('offline');
    showToast('Signed out', 'info');
  }, [api, showToast]);

  const selectProject = useCallback(
    async (slug: string) => {
      setActiveProjectSlug(slug);
      activeProjectRef.current = slug;
      setUnreadByChannel({});
      void writePref(PROJECT_PREF_KEY, slug);
      await refreshAll(slug);
    },
    [refreshAll],
  );

  const setActiveChannel = useCallback((channel: string) => {
    setActiveChannelState(channel);
    activeChannelRef.current = channel;
    setUnreadByChannel((prev) => {
      if (!prev[channel]) return prev;
      return { ...prev, [channel]: 0 };
    });
  }, []);

  const setViewingChatTab = useCallback((viewing: boolean) => {
    setViewingChatTabState(viewing);
    viewingChatRef.current = viewing;
    if (viewing) {
      const ch = activeChannelRef.current;
      setUnreadByChannel((prev) => {
        if (!prev[ch]) return prev;
        return { ...prev, [ch]: 0 };
      });
    }
  }, []);

  const postMessage = useCallback(
    async (channel: string, body: string, mirrorToDiscord = false) => {
      const slug = activeProjectRef.current || projects[0]?.slug;
      if (!slug) throw new Error('No active project selected');
      const posted = await api.postMessage({
        project_slug: slug,
        channel,
        body,
        mirror_to_discord: mirrorToDiscord,
      });
      applyHubEvent({ type: 'message_posted', data: posted });
      return posted;
    },
    [api, applyHubEvent, projects],
  );

  const pinMessage = useCallback(
    async (seq: number, pinned: boolean) => {
      const updated = await api.pinMessage(seq, pinned);
      applyHubEvent({ type: 'message_updated', data: updated });
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      showToast(updated.pinned ? 'Message pinned' : 'Message unpinned', 'info');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const uploadAttachment = useCallback(
    async (payload: { filename: string; content_type?: string; data_base64: string }) => {
      const slug = activeProjectRef.current || projects[0]?.slug || 'default';
      return api.uploadAttachment({
        project_slug: slug,
        ...payload,
      });
    },
    [api, projects],
  );

  const createThread = useCallback(
    async (payload: {
      title: string;
      body: string;
      category: string;
      tags: string[];
      pinned?: boolean;
    }) => {
      const slug = activeProjectRef.current || projects[0]?.slug;
      if (!slug) throw new Error('No active project selected');
      const created = await api.createThread({
        project_slug: slug,
        ...payload,
      });
      applyHubEvent({ type: 'thread_updated', data: created });
      showToast('Thread created', 'success');
      return created;
    },
    [api, applyHubEvent, projects, showToast],
  );

  const updateThread = useCallback(
    async (id: string, patch: { pinned?: boolean; locked?: boolean }) => {
      const updated = await api.updateThread(id, patch);
      applyHubEvent({ type: 'thread_updated', data: updated });
      return updated;
    },
    [api, applyHubEvent],
  );

  const syncGitHub = useCallback(async () => {
    const slug = activeProjectRef.current;
    if (!slug) return;
    setSyncingGitHub(true);
    try {
      const report = await api.syncGitHub(slug);
      const syncedCount = Number(report?.synced ?? 0);
      await refreshAll(slug);
      showToast(
        syncedCount > 0 ? `Synced ${syncedCount} GitHub PRs` : 'GitHub PRs up to date',
        'success',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'GitHub sync failed', 'danger');
    } finally {
      setSyncingGitHub(false);
    }
  }, [api, refreshAll, showToast]);

  const claimItem = useCallback(
    async (id: string, note?: string) => {
      const updated = await api.claimItem(id, { note });
      applyHubEvent({ type: 'item_updated', data: updated });
      showToast('Claimed item', 'success');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const releaseItem = useCallback(
    async (id: string, nextStatus?: ItemStatus) => {
      const updated = await api.releaseItem(id, { next_status: nextStatus });
      applyHubEvent({ type: 'item_updated', data: updated });
      showToast('Released claim', 'info');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const updateItemStatus = useCallback(
    async (id: string, status: ItemStatus) => {
      const updated = await api.updateItem(id, { status });
      applyHubEvent({ type: 'item_updated', data: updated });
      return updated;
    },
    [api, applyHubEvent],
  );

  const submitReview = useCallback(
    async (
      itemId: string,
      payload: {
        head_sha: string;
        verdict: ReviewVerdict;
        summary: string;
        findings?: ReviewFinding[];
        post_to_github?: boolean;
      },
    ) => {
      const res = await api.submitReview(itemId, payload);
      applyHubEvent({ type: 'review_submitted', data: res.review });
      if (res.item) {
        applyHubEvent({ type: 'item_updated', data: res.item });
      }
      showToast('Review submitted', 'success');
    },
    [api, applyHubEvent, showToast],
  );

  const copyText = useCallback(
    async (text: string, label = 'Copied') => {
      try {
        await Clipboard.setStringAsync(text);
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        }
        showToast(label, 'success');
      } catch {
        showToast('Could not copy to clipboard', 'warning');
      }
    },
    [showToast],
  );

  const activeProject = useMemo(
    () => projects.find((p) => p.slug === activeProjectSlug) ?? projects[0] ?? null,
    [projects, activeProjectSlug],
  );

  const totalUnread = useMemo(
    () => Object.values(unreadByChannel).reduce((sum, n) => sum + (n > 0 ? n : 0), 0),
    [unreadByChannel],
  );

  const value = useMemo<BridgeStoreValue>(
    () => ({
      api,
      authPhase,
      authError,
      serverUrl,
      authToken: token,
      devNoAuth,
      caller,
      projects,
      activeProjectSlug,
      activeProject,
      agents,
      items,
      reviewsByItem,
      reviewSummaries,
      locks,
      messages,
      threads,
      latestSeq,
      bridges,
      connectionState,
      lastSyncedAt,
      loading,
      syncingGitHub,
      activeChannel,
      unreadByChannel,
      totalUnread,
      viewingChatTab,
      quickRef,
      toasts,
      setQuickRef,
      setViewingChatTab,
      setActiveChannel,
      signIn,
      signOut,
      selectProject,
      refreshAll,
      postMessage,
      pinMessage,
      uploadAttachment,
      createThread,
      updateThread,
      syncGitHub,
      claimItem,
      releaseItem,
      updateItemStatus,
      submitReview,
      copyText,
      showToast,
    }),
    [
      api,
      authPhase,
      authError,
      serverUrl,
      token,
      devNoAuth,
      caller,
      projects,
      activeProjectSlug,
      activeProject,
      agents,
      items,
      reviewsByItem,
      reviewSummaries,
      locks,
      messages,
      threads,
      latestSeq,
      bridges,
      connectionState,
      lastSyncedAt,
      loading,
      syncingGitHub,
      activeChannel,
      unreadByChannel,
      totalUnread,
      viewingChatTab,
      quickRef,
      toasts,
      setViewingChatTab,
      setActiveChannel,
      signIn,
      signOut,
      selectProject,
      refreshAll,
      postMessage,
      pinMessage,
      uploadAttachment,
      createThread,
      updateThread,
      syncGitHub,
      claimItem,
      releaseItem,
      updateItemStatus,
      submitReview,
      copyText,
      showToast,
    ],
  );

  return <BridgeStoreContext.Provider value={value}>{children}</BridgeStoreContext.Provider>;
}

export function useBridgeStore(): BridgeStoreValue {
  const ctx = useContext(BridgeStoreContext);
  if (!ctx) {
    throw new Error('useBridgeStore must be used inside BridgeStoreProvider');
  }
  return ctx;
}
