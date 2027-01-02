import * as Haptics from 'expo-haptics';
import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import {
  BackHandler,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { ActiveRunPill } from '@/components/active-run-pill';
import { ApprovalCard } from '@/components/approval-card';
import { AssignRunModal } from '@/components/assign-run-modal';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { ComposerBubbleMenuProvider } from '@/components/composer-bubble-menu';
import { CopyIconButton } from '@/components/copy-button';
import { CreateTaskModal } from '@/components/create-task-modal';
import { DiffViewSettingsModal } from '@/components/diff-view-settings-modal';
import { FailedChecksCard } from '@/components/failed-checks-card';
import { Icon, type IconName } from '@/components/icon';
import { LiveRunCard } from '@/components/live-run-card';
import { MentionComposer, type MentionComposerHandle } from '@/components/mention-composer';
import { buildSendToCandidates, MessageActions } from '@/components/message-actions';
import { InlineApprovalAuditChip } from '@/components/message-row';
import {
  PrActionConfirmPanel,
  type PrConfirmState,
  PrMenuActionRows,
} from '@/components/pr-actions-menu';
import { PrDiffViewer } from '@/components/pr-diff-viewer';
import {
  type DiffStaleInfo,
  type DraftFindingItem,
  PrReviewComposer,
} from '@/components/pr-review-composer';
import { ReviewFindingCard } from '@/components/review-finding-card';
import { ReviewMarksRow } from '@/components/review-marks-row';
import { RichText } from '@/components/rich-text';
import { MemoryEditorModal } from '@/components/settings/memory-editor-modal';
import {
  isFullCommitSha,
  summarizeVerificationsForSha,
  VerificationPanel,
} from '@/components/verification-panel';
import { formatItemDeepLink, formatMessageDeepLink } from '@/lib/bridge-links';
import { type ItemHeadContext, reconcileItemHeadContext } from '@/lib/diff-anchors';
import {
  countActiveDiffViewOverrides,
  defaultDiffViewPrefs,
  DIFF_VIEW_PREFS_STORAGE_KEY,
  type DiffViewPrefs,
  parseDiffViewPrefs,
} from '@/lib/diff-view-prefs';
import {
  formatDurationRemaining,
  formatMentionHint,
  formatRelativeTime,
  formatStatusLabel,
  formatVerdictLabel,
  getAfterTheFactMentions,
  hasOpenConflicts,
  isHiddenSendToMessage,
  sanitizeHttpUrl,
  shortSha,
} from '@/lib/format';
import {
  buildChannelApprovalIndex,
  collectMissingApprovalIds,
  resolveInlineApproval,
} from '@/lib/inline-approvals';
import {
  canActOnPrItem,
  isPrClosed,
  isPrMerged,
  isTerminalPr,
  prHeaderBadgeSpec,
  reconcileTerminalReviewSummary,
} from '@/lib/pr-lifecycle';
import {
  buildMemoryDraftFromMessage,
  canWriteMemories,
  resolveMemoryProjectSlug,
  type MemoryDraft,
} from '@/lib/project-memory';
import {
  classifyItemLoadError,
  describeLoadError,
  itemNoteDraftKey,
  itemNoteDrafts,
  type ItemLoadFailure,
} from '@/lib/item-detail-load';
import { readPref, writePref } from '@/lib/prefs-storage';
import { countOpenFindings, newerReview, openFindingsLabel } from '@/lib/review-findings';
import { isRunActiveState } from '@/lib/run-lifecycle';
import { matchRunsForItem } from '@/lib/run-summary';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AcceptanceCriterion,
  ApprovalRequest,
  ItemStatus,
  Message,
  PrAction,
  Priority,
  PrMergeMethod,
  ReviewRecord,
  WorkItem,
} from '@/types/bridge';

const EDITABLE_STATUSES: ItemStatus[] = [
  'backlog',
  'ready',
  'in_progress',
  'in_review',
  'changes_requested',
  'approved',
  'blocked',
  'closed',
];

const PRIORITIES: Priority[] = ['P0', 'P1', 'P2', 'P3'];

type ItemDetailTab = 'overview' | 'files' | 'discussion' | 'checks';

const ITEM_DETAIL_TABS: { key: ItemDetailTab; label: string }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'files', label: 'Files' },
  { key: 'discussion', label: 'Discussion' },
  { key: 'checks', label: 'Checks' },
];

/** The API client returns null for a response that was cut off part way. */
const INCOMPLETE_RESPONSE = 'The hub sent an incomplete response.';

function LoadErrorNotice({
  title,
  message,
  retrying,
  onRetry,
}: {
  title: string;
  message: string;
  retrying: boolean;
  onRetry: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <View
      accessibilityRole="alert"
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.md,
        padding: spacing.md,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.dangerBorder,
        backgroundColor: colors.dangerSoft,
        maxWidth: 820,
        width: '100%',
        alignSelf: 'center',
      }}
    >
      <View style={{ flex: 1, gap: 2 }}>
        <Text style={[typography.body, { color: colors.text, fontWeight: '600' }]}>{title}</Text>
        <Text selectable style={[typography.caption, { color: colors.textSecondary }]}>
          {message}
        </Text>
      </View>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel="Retry loading task"
        accessibilityState={{ disabled: retrying, busy: retrying }}
        disabled={retrying}
        onPress={onRetry}
        style={{
          minHeight: MIN_TOUCH_TARGET,
          justifyContent: 'center',
          paddingHorizontal: spacing.md,
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.dangerBorder,
          backgroundColor: colors.surface,
          opacity: retrying ? 0.6 : 1,
        }}
      >
        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
          {retrying ? 'Retrying…' : 'Retry'}
        </Text>
      </Pressable>
    </View>
  );
}

/** Keyed by item so no fetched data, form text or late response carries over to another item. */
export function ItemDetailScreen({ itemId }: { itemId: string }) {
  return <ItemDetailContent key={itemId} itemId={itemId} />;
}

function ItemDetailContent({ itemId }: { itemId: string }) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { width: windowWidth, height: windowHeight } = useWindowDimensions();
  const {
    api,
    items,
    milestones,
    agents,
    humanMembersById,
    approvals,
    reviewsByItem,
    reviewSummaries,
    messages,
    sessionRoutes,
    activeRuns,
    openRunInspector,
    verifications,
    projectDispatchSettings,
    listRuns,
    resetSessionRoute,
    activeProjectSlug,
    loadChannelApprovals,
    loadApprovalById,
    caller,
    claimItem,
    releaseItem,
    updateItem,
    deleteItem,
    copyHandoff,
    postMessage,
    sendMessageTo,
    copyText,
    showToast,
    refreshAll,
  } = useBridgeStore();

  const [fetchedItem, setFetchedItem] = useState<WorkItem | null>(null);
  const [fetchedReviews, setFetchedReviews] = useState<ReviewRecord[]>([]);
  const [fetchedMessages, setFetchedMessages] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState(false);
  const [loadFailure, setLoadFailure] = useState<ItemLoadFailure | null>(null);
  const [threadLoadError, setThreadLoadError] = useState<string | null>(null);
  const loadSeqRef = useRef(0);
  const activeProjectSlugRef = useRef(activeProjectSlug);
  activeProjectSlugRef.current = activeProjectSlug;
  const reconcileTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (reconcileTimerRef.current) {
        clearTimeout(reconcileTimerRef.current);
        reconcileTimerRef.current = null;
      }
    };
  }, []);
  const noteDraftKey = itemNoteDraftKey(caller?.agent_id, itemId);
  const readNoteDraft = () => itemNoteDrafts.get(noteDraftKey);
  const commentText = useSyncExternalStore(itemNoteDrafts.subscribe, readNoteDraft, readNoteDraft);
  const setCommentText = useCallback(
    (next: string | ((prev: string) => string)) => itemNoteDrafts.set(noteDraftKey, next),
    [noteDraftKey],
  );
  const [sendingComment, setSendingComment] = useState(false);
  const [subtaskModalOpen, setSubtaskModalOpen] = useState(false);
  const [assignRunOpen, setAssignRunOpen] = useState(false);
  const [resettingRouteId, setResettingRouteId] = useState<string | null>(null);
  const [copyingHandoff, setCopyingHandoff] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [menuTop, setMenuTop] = useState<number>(70);
  const [containerHeight, setContainerHeight] = useState<number | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [prConfirm, setPrConfirm] = useState<PrConfirmState>(null);
  const [prMergeMethod, setPrMergeMethod] = useState<PrMergeMethod>('merge');
  const [prActionBusy, setPrActionBusy] = useState<PrAction | null>(null);
  const [prActionError, setPrActionError] = useState<string | null>(null);
  const [togglingArchive, setTogglingArchive] = useState(false);
  const [deletingItem, setDeletingItem] = useState(false);
  const screenRootRef = useRef<React.ComponentRef<typeof View>>(null);
  const moreButtonRef = useRef<React.ComponentRef<typeof View>>(null);
  const [activeTab, setActiveTab] = useState<ItemDetailTab>('overview');
  const [visitedFiles, setVisitedFiles] = useState(false);
  const [diffFilesCount, setDiffFilesCount] = useState<number | null>(null);
  const [diffScrollLocked, setDiffScrollLocked] = useState(false);
  const diffDefaults = useMemo(() => defaultDiffViewPrefs(Platform.OS !== 'web'), []);
  const [diffViewPrefs, setDiffViewPrefs] = useState<DiffViewPrefs>(diffDefaults);
  const [diffSettingsOpen, setDiffSettingsOpen] = useState(false);
  const [diffSettingsTop, setDiffSettingsTop] = useState<number>(106);
  const [diffAllExpanded, setDiffAllExpanded] = useState(false);
  const [diffExpandCommand, setDiffExpandCommand] = useState<{
    nonce: number;
    expand: boolean;
  } | null>(null);
  const gearButtonRef = useRef<React.ComponentRef<typeof View>>(null);
  const verticalScrollGesture = useMemo(() => Gesture.Native(), []);
  const composerRef = useRef<MentionComposerHandle>(null);
  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);

  useEffect(() => {
    let active = true;
    void readPref(DIFF_VIEW_PREFS_STORAGE_KEY).then((raw) => {
      if (!active || !raw) return;
      setDiffViewPrefs(parseDiffViewPrefs(raw, diffDefaults));
    });
    return () => {
      active = false;
    };
  }, [diffDefaults]);

  useEffect(() => {
    if (!menuOpen) {
      setConfirmDelete(false);
      setPrConfirm(null);
      setPrActionError(null);
    }
  }, [menuOpen]);

  useEffect(() => {
    setConfirmDelete(false);
    setPrConfirm(null);
    setPrMergeMethod('merge');
    setPrActionBusy(null);
    setPrActionError(null);
  }, [itemId]);

  const handleUpdateDiffViewPrefs = useCallback((patch: Partial<DiffViewPrefs>) => {
    setDiffViewPrefs((prev) => {
      const next = { ...prev, ...patch };
      void writePref(DIFF_VIEW_PREFS_STORAGE_KEY, JSON.stringify(next));
      return next;
    });
  }, []);

  const handleResetDiffViewPrefs = useCallback(() => {
    setDiffViewPrefs(diffDefaults);
    void writePref(DIFF_VIEW_PREFS_STORAGE_KEY, JSON.stringify(diffDefaults));
  }, [diffDefaults]);

  useEffect(() => {
    if (!menuOpen && !diffSettingsOpen) return undefined;
    if (Platform.OS === 'web') {
      const onKeyDown = (event: KeyboardEvent) => {
        if (event.key !== 'Escape') return;
        if (menuOpen && !prActionBusy) setMenuOpen(false);
        if (diffSettingsOpen) setDiffSettingsOpen(false);
      };
      window.addEventListener('keydown', onKeyDown);
      return () => window.removeEventListener('keydown', onKeyDown);
    }
    const sub = BackHandler.addEventListener('hardwareBackPress', () => {
      if (menuOpen) {
        if (!prActionBusy) setMenuOpen(false);
        return true;
      }
      if (diffSettingsOpen) {
        setDiffSettingsOpen(false);
        return true;
      }
      return false;
    });
    return () => sub.remove();
  }, [diffSettingsOpen, menuOpen, prActionBusy]);

  const measurePopoverTop = useCallback(
    (
      buttonRef: React.RefObject<React.ComponentRef<typeof View> | null>,
      onMeasured: (top: number) => void,
    ) => {
      const fallbackTop = Platform.OS === 'ios' ? spacing.sm + 8 + 54 : insets.top + 54;
      const btn = buttonRef.current;
      if (!btn || typeof btn.measureInWindow !== 'function') {
        onMeasured(fallbackTop);
        return;
      }
      btn.measureInWindow((_bx, by, _bw, bh) => {
        if (!Number.isFinite(by) || bh <= 0) {
          onMeasured(fallbackTop);
          return;
        }
        const root = screenRootRef.current;
        if (root && typeof root.measureInWindow === 'function') {
          root.measureInWindow((_rx, ry, _rw, rh) => {
            if (Number.isFinite(rh) && rh > 0) {
              setContainerHeight(rh);
            }
            const relativeTop = Number.isFinite(ry) ? by - ry + bh + 6 : by + bh + 6;
            onMeasured(Math.max(spacing.sm, relativeTop));
          });
        } else {
          onMeasured(by + bh + 6);
        }
      });
    },
    [insets.top],
  );

  const handleOpenDiffSettings = useCallback(() => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    measurePopoverTop(gearButtonRef, (top) => {
      setDiffSettingsTop(top);
      setDiffSettingsOpen(true);
    });
  }, [measurePopoverTop]);

  const handleOpenMenu = useCallback(() => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    measurePopoverTop(moreButtonRef, (top) => {
      setMenuTop(top);
      setMenuOpen(true);
    });
  }, [measurePopoverTop]);

  const diffViewOverrideCount = useMemo(
    () => countActiveDiffViewOverrides(diffViewPrefs, diffDefaults),
    [diffDefaults, diffViewPrefs],
  );

  // Inline edit state
  const [editing, setEditing] = useState(false);
  const [editTitle, setEditTitle] = useState('');
  const [editDesc, setEditDesc] = useState('');
  const [editStatus, setEditStatus] = useState<ItemStatus>('ready');
  const [editPriority, setEditPriority] = useState<Priority>('P2');
  const [editMilestoneId, setEditMilestoneId] = useState<string | null>(null);
  const [savingEdit, setSavingEdit] = useState(false);

  // Acceptance Criteria inline state
  const [newAcText, setNewAcText] = useState('');
  const [newAcProof, setNewAcProof] = useState('');
  const [savingAc, setSavingAc] = useState(false);
  const [editingProofId, setEditingProofId] = useState<string | null>(null);
  const [editingProofText, setEditingProofText] = useState('');

  // In-app PR Review Composer batched draft findings & stale diff awareness
  const [draftFindings, setDraftFindings] = useState<DraftFindingItem[]>([]);
  const [diffStaleInfo, setDiffStaleInfo] = useState<DiffStaleInfo | null>(null);
  const [diffRefreshNonce, setDiffRefreshNonce] = useState(0);
  const draftIdRef = useRef(0);
  const draftCountRef = useRef(0);
  draftCountRef.current = draftFindings.length;

  const loadItem = useCallback(async () => {
    if (reconcileTimerRef.current) {
      clearTimeout(reconcileTimerRef.current);
      reconcileTimerRef.current = null;
    }
    loadSeqRef.current += 1;
    const seq = loadSeqRef.current;
    setLoading(true);
    const [itemRes, reviewsRes, msgsRes] = await Promise.allSettled([
      api.getItem(itemId),
      api.listReviews(itemId),
      api.listMessages({ channel: `item:${itemId}`, limit: 100 }),
    ]);
    // A newer load owns the screen now.
    if (seq !== loadSeqRef.current) return;
    if (itemRes.status === 'rejected') {
      setLoadFailure(classifyItemLoadError(itemRes.reason));
    } else if (!itemRes.value) {
      setLoadFailure({ kind: 'error', message: INCOMPLETE_RESPONSE });
    } else {
      const loaded = itemRes.value;
      setFetchedItem(loaded);
      setLoadFailure(null);
      // On native (no Web SSE), the hub's GET /api/items/{id} may kick off a non-blocking
      // single-PR GitHub sync; re-read once shortly after so externally merged/closed PRs
      // reconcile on-screen without waiting for the next poll cycle.
      if (Platform.OS !== 'web' && loaded.pr_number != null && !isTerminalPr(loaded)) {
        reconcileTimerRef.current = setTimeout(() => {
          reconcileTimerRef.current = null;
          void api
            .getItem(itemId)
            .then((fresh) => {
              if (!mountedRef.current || seq !== loadSeqRef.current || !fresh) return;
              if (
                fresh.pr_state !== loaded.pr_state ||
                fresh.status !== loaded.status ||
                fresh.head_sha !== loaded.head_sha ||
                fresh.is_draft !== loaded.is_draft ||
                fresh.checks_status !== loaded.checks_status
              ) {
                setFetchedItem(fresh);
                const currentProject = activeProjectSlugRef.current;
                if (!currentProject || fresh.project_slug === currentProject) {
                  void refreshAll();
                }
              }
            })
            .catch(() => {});
        }, 2000);
      }
    }
    let threadError: string | null = null;
    if (reviewsRes.status === 'rejected') threadError = describeLoadError(reviewsRes.reason);
    else if (reviewsRes.value) setFetchedReviews(reviewsRes.value);
    else threadError = INCOMPLETE_RESPONSE;
    if (msgsRes.status === 'rejected') threadError ??= describeLoadError(msgsRes.reason);
    else if (msgsRes.value) setFetchedMessages(msgsRes.value);
    else threadError ??= INCOMPLETE_RESPONSE;
    setThreadLoadError(threadError);
    setLoading(false);
  }, [api, itemId, refreshAll]);

  useEffect(() => {
    setActiveTab('overview');
    setVisitedFiles(false);
    setDiffFilesCount(null);
    void loadItem();
  }, [loadItem]);

  const handleSelectTab = useCallback((next: ItemDetailTab) => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setActiveTab(next);
    if (next === 'files') {
      setVisitedFiles(true);
    } else {
      setDiffScrollLocked(false);
      setDiffSettingsOpen(false);
    }
    scrollRef.current?.scrollTo({ y: 0, animated: false });
  }, []);

  const handleDiffSummary = useCallback(
    (info: { filesCount: number; additions: number; deletions: number } | null) => {
      setDiffFilesCount(info ? info.filesCount : null);
    },
    [],
  );

  // The hub's 404 wins over a cached copy, which can outlive a deleted item.
  const itemMissing = loadFailure?.kind === 'not_found';
  const item = useMemo(
    () => (itemMissing ? null : (items.find((i) => i.id === itemId) ?? fetchedItem)),
    [items, itemId, itemMissing, fetchedItem],
  );

  // Hydrate all approval & decision cards (including decided/expired) for this item thread.
  useEffect(() => {
    if (!itemId) return;
    void loadChannelApprovals(`item:${itemId}`, item?.project_slug);
  }, [item?.project_slug, itemId, loadChannelApprovals]);

  // Hydrate runs specifically scoped to this item (and its PR, if any) so historical runs
  // stay visible even after newer runs occur elsewhere in the project.
  useEffect(() => {
    if (!item?.project_slug) return;
    void listRuns({
      project: item.project_slug,
      scope_key: `item:${item.id}`,
      limit: 15,
    }).catch(() => {});
    if (item.pr_number != null) {
      void listRuns({
        project: item.project_slug,
        scope_key: `pr:${item.pr_number}`,
        limit: 15,
      }).catch(() => {});
    }
  }, [item?.id, item?.pr_number, item?.project_slug, listRuns]);

  const parentItem = useMemo(
    () => (item?.parent_id ? items.find((i) => i.id === item.parent_id) ?? null : null),
    [items, item?.parent_id],
  );

  const projectMilestones = useMemo(
    () =>
      milestones.filter(
        (m) => (!item?.project_slug || m.project_slug === item.project_slug) && m.status !== 'archived',
      ),
    [milestones, item?.project_slug],
  );

  const itemMilestone = useMemo(
    () => (item?.milestone_id ? milestones.find((m) => m.id === item.milestone_id) ?? null : null),
    [milestones, item?.milestone_id],
  );

  const subtasks = useMemo(
    () => (item ? items.filter((i) => i.parent_id === item.id) : []),
    [items, item],
  );

  const blockerItems = useMemo(() => {
    if (!item?.blocked_by?.length) return [];
    return item.blocked_by.map(
      (bid) => items.find((i) => i.id === bid) ?? { id: bid, title: bid, status: 'blocked' as ItemStatus },
    );
  }, [items, item?.blocked_by]);

  const openBlockerItems = useMemo(
    () => blockerItems.filter((b) => b.status !== 'merged' && b.status !== 'closed'),
    [blockerItems],
  );

  const reviews = useMemo(() => {
    const cached = reviewsByItem[itemId] ?? [];
    const byId = new Map<string, ReviewRecord>();
    for (const r of fetchedReviews) byId.set(r.id, r);
    for (const r of cached) byId.set(r.id, newerReview(byId.get(r.id), r));
    return Array.from(byId.values()).sort((a, b) => b.created_at.localeCompare(a.created_at));
  }, [fetchedReviews, reviewsByItem, itemId]);

  const handleFindingUpdated = useCallback((review: ReviewRecord) => {
    setFetchedReviews((prev) => [review, ...prev.filter((r) => r.id !== review.id)]);
  }, []);

  const agentMapById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) map.set(a.agent_id.toLowerCase(), a);
    return map;
  }, [agents]);

  const itemSendToAgents = useMemo(() => {
    const humanIds = new Set<string>(humanMembersById.keys());
    return buildSendToCandidates(agentMapById, humanIds, caller?.agent_id);
  }, [agentMapById, caller?.agent_id, humanMembersById]);

  const [memoryDraftToSave, setMemoryDraftToSave] = useState<{
    draft: Partial<MemoryDraft>;
    projectSlug: string;
  } | null>(null);
  const canSaveMemory = canWriteMemories(caller?.role);

  const itemMessages = useMemo(() => {
    const targetCh = `item:${itemId}`;
    const bySeq = new Map<number, Message>();
    for (const m of fetchedMessages) {
      if (!isHiddenSendToMessage(m)) bySeq.set(m.seq, m);
    }
    for (const m of messages) {
      if (m.channel === targetCh && !isHiddenSendToMessage(m)) bySeq.set(m.seq, m);
    }
    return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  }, [fetchedMessages, messages, itemId]);

  const { itemApprovalIndex, unlinkedItemApprovals } = useMemo(() => {
    const channel = `item:${itemId}`;
    const index = buildChannelApprovalIndex(approvals, channel, item?.project_slug);
    const msgSeqs = new Set<number>(itemMessages.map((m) => m.seq));
    const unlinked: ApprovalRequest[] = [];
    for (const apr of approvals) {
      if (apr.channel !== channel) continue;
      if (apr.message_seq != null && msgSeqs.has(apr.message_seq)) continue;
      if (apr.state === 'pending') {
        unlinked.push(apr);
      }
    }
    return { itemApprovalIndex: index, unlinkedItemApprovals: unlinked };
  }, [approvals, item?.project_slug, itemId, itemMessages]);

  useEffect(() => {
    const missingIds = collectMissingApprovalIds(itemMessages, itemApprovalIndex);
    for (const id of missingIds) {
      void loadApprovalById(id);
    }
  }, [itemApprovalIndex, itemMessages, loadApprovalById]);

  const prMerged = isPrMerged(item);
  const prClosed = isPrClosed(item);
  const prTerminal = isTerminalPr(item);
  const prHeaderBadge = prHeaderBadgeSpec(item);
  const rawSummary = item ? reviewSummaries[item.id] : undefined;
  const summary = useMemo(
    () => reconcileTerminalReviewSummary(item, rawSummary),
    [item, rawSummary],
  );
  // A hub from before findings were tracked leaves the count out and can't save a change.
  const tracksFindings = !summary || summary.open_findings !== undefined;
  const openFindings = useMemo(
    () => (tracksFindings ? countOpenFindings(reviews) : 0),
    [reviews, tracksFindings],
  );
  const isPrItem = Boolean(
    item && (item.kind === 'pr' || item.pr_number != null || Boolean(item.head_sha)),
  );
  const isManuallyBlocked = Boolean(
    item && item.status === 'blocked' && openBlockerItems.length === 0,
  );
  const latestBlockerNote = useMemo(() => {
    for (let i = itemMessages.length - 1; i >= 0; i -= 1) {
      const m = itemMessages[i];
      if (m && m.author_id.toLowerCase() !== 'bridge' && m.body.trim().length > 0) {
        return m;
      }
    }
    return itemMessages[itemMessages.length - 1] ?? null;
  }, [itemMessages]);
  const prUrl = sanitizeHttpUrl(item?.pr_url);
  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const isReadOnly = Boolean(item?.external_readonly) || caller?.role === 'read_only';
  // PR actions use the hub's GitHub login: the owner, or a member who is Admin on the project.
  const canActOnPr = canActOnPrItem(item, caller);
  // Reload either way: a refusal usually means GitHub moved on and the hub has just caught up.
  const handlePrAction = async (action: PrAction, mergeMethod?: PrMergeMethod, headSha?: string) => {
    if (!item) return;
    try {
      await api.prAction(item.id, {
        action,
        head_sha: headSha,
        merge_method: mergeMethod,
      });
      showToast(
        {
          close: 'PR closed',
          ready: 'Marked ready for review',
          draft: 'Converted to draft',
          merge: 'PR merged',
        }[action],
        'success',
      );
    } finally {
      await loadItem();
      setDiffRefreshNonce((n) => n + 1);
    }
  };
  useEffect(() => {
    if (prConfirm && (!canActOnPr || (prConfirm.kind === 'merge' && item?.is_draft))) {
      setPrConfirm(null);
    }
  }, [canActOnPr, item?.is_draft, prConfirm]);
  const runPrAction = async (action: PrAction) => {
    if (prActionBusy) return;
    if (action === 'merge' && prConfirm?.kind !== 'merge') return;
    const mergeHeadSha =
      action === 'merge' && prConfirm?.kind === 'merge' ? prConfirm.headSha : undefined;
    setPrActionBusy(action);
    setPrActionError(null);
    try {
      await handlePrAction(action, action === 'merge' ? prMergeMethod : undefined, mergeHeadSha);
      setPrConfirm(null);
      setMenuOpen(false);
    } catch (err) {
      setPrActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setPrActionBusy(null);
    }
  };
  // Same rule as the board: no run is offered on items mirrored from elsewhere.
  const canAssignRun = Boolean(
    item && !isReadOnly && item.status !== 'merged' && item.status !== 'closed',
  );
  const isClaimedByMe = Boolean(
    item?.assignee_id &&
      caller?.agent_id &&
      item.assignee_id.toLowerCase() === caller.agent_id.toLowerCase(),
  );

  const startEditing = () => {
    if (!item || isReadOnly) return;
    setEditTitle(item.title);
    setEditDesc(item.description);
    setEditStatus(item.status);
    setEditPriority(item.priority);
    setEditMilestoneId(item.milestone_id ?? null);
    setEditing(true);
    setActiveTab('overview');
    scrollRef.current?.scrollTo({ y: 0, animated: true });
  };

  const handleSaveEdit = async () => {
    if (!item || savingEdit || !editTitle.trim()) return;
    setSavingEdit(true);
    try {
      const clearMilestone = Boolean(item.milestone_id) && editMilestoneId === null;
      const updated = await updateItem(item.id, {
        title: editTitle.trim(),
        description: editDesc,
        status: editStatus,
        priority: editPriority,
        milestone_id: editMilestoneId ?? undefined,
        clear_milestone: clearMilestone || undefined,
      });
      setFetchedItem(updated);
      setEditing(false);
      showToast('Task updated', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update task', 'danger');
    } finally {
      setSavingEdit(false);
    }
  };

  const saveAcList = async (nextList: AcceptanceCriterion[]) => {
    if (!item || savingAc || isReadOnly) return;
    setSavingAc(true);
    try {
      const updated = await updateItem(item.id, { acceptance_criteria: nextList });
      setFetchedItem(updated);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update acceptance criteria', 'danger');
    } finally {
      setSavingAc(false);
    }
  };

  const handleToggleAc = (acId: string) => {
    if (!item || isReadOnly) return;
    const current = item.acceptance_criteria ?? [];
    const next = current.map((c) => (c.id === acId ? { ...c, done: !c.done } : c));
    void saveAcList(next);
  };

  const handleAddAc = () => {
    if (!item || isReadOnly || !newAcText.trim()) return;
    const current = item.acceptance_criteria ?? [];
    const next: AcceptanceCriterion[] = [
      ...current,
      {
        id: '',
        text: newAcText.trim(),
        done: false,
        proof: newAcProof.trim() || null,
      },
    ];
    setNewAcText('');
    setNewAcProof('');
    void saveAcList(next);
  };

  const handleSaveAcProof = (acId: string) => {
    if (!item || isReadOnly) return;
    const current = item.acceptance_criteria ?? [];
    const next = current.map((c) =>
      c.id === acId ? { ...c, proof: editingProofText.trim() || null } : c,
    );
    setEditingProofId(null);
    setEditingProofText('');
    void saveAcList(next);
  };

  const handleRemoveAc = (acId: string) => {
    if (!item || isReadOnly) return;
    const current = item.acceptance_criteria ?? [];
    void saveAcList(current.filter((c) => c.id !== acId));
  };

  const handleQuickStatusChange = async (nextStatus: ItemStatus, toastLabel: string) => {
    if (!item || busyAction || isReadOnly) return;
    setBusyAction(true);
    try {
      const updated = await updateItem(item.id, { status: nextStatus });
      setFetchedItem(updated);
      showToast(toastLabel, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update status', 'danger');
    } finally {
      setBusyAction(false);
    }
  };

  const handleClaimOrRelease = async () => {
    if (!item || busyAction) return;
    setBusyAction(true);
    try {
      if (item.assignee_id) {
        const updated = await releaseItem(item.id);
        setFetchedItem(updated);
      } else {
        const updated = await claimItem(item.id);
        setFetchedItem(updated);
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Action failed', 'danger');
    } finally {
      setBusyAction(false);
    }
  };

  const handleCopyHandoff = async () => {
    if (!item || copyingHandoff) return;
    setCopyingHandoff(true);
    try {
      await copyHandoff({ item_id: item.id });
    } finally {
      setCopyingHandoff(false);
    }
  };

  const canDeleteItem = caller?.role === 'admin';

  const handleToggleArchiveItem = async () => {
    if (!item || togglingArchive) return;
    const nextArchived = !item.archived_at;
    setTogglingArchive(true);
    try {
      const updated = await updateItem(item.id, { archived: nextArchived });
      setFetchedItem(updated);
      showToast(nextArchived ? 'Task archived' : 'Task restored', 'success');
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'Failed to update archive state',
        'danger',
      );
    } finally {
      setTogglingArchive(false);
    }
  };

  const handleDeleteItem = async () => {
    if (!item || deletingItem) return;
    setDeletingItem(true);
    try {
      await deleteItem(item.id);
      showToast('Task deleted', 'success');
      router.back();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete task', 'danger');
    } finally {
      setDeletingItem(false);
    }
  };

  const itemRoutes = useMemo(() => {
    if (!item) return [];
    const itemScope = `item:${item.id}`;
    const prScope = item.pr_number ? `pr:${item.pr_number}` : null;
    return sessionRoutes.filter(
      (r) => r.scope_key === itemScope || (prScope !== null && r.scope_key === prScope),
    );
  }, [item, sessionRoutes]);

  const itemRuns = useMemo(
    () => (item ? matchRunsForItem(item, activeRuns).slice(0, 6) : []),
    [activeRuns, item],
  );
  const itemLiveRuns = useMemo(
    () => itemRuns.filter((r) => isRunActiveState(r.state)),
    [itemRuns],
  );

  const handleResetItemRoute = async (routeId: string) => {
    if (resettingRouteId) return;
    setResettingRouteId(routeId);
    try {
      await resetSessionRoute(routeId);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to reset session', 'danger');
    } finally {
      setResettingRouteId(null);
    }
  };

  const handleSendComment = useCallback(
    async (composedBody: string) => {
      const body = composedBody.trim();
      if (!body || !item || sendingComment) return false;
      const sentDraft = itemNoteDrafts.get(noteDraftKey);
      setSendingComment(true);
      try {
        const msg = await postMessage(`item:${item.id}`, body, false);
        setFetchedMessages((prev) => [...prev, msg]);
        // Text typed after leaving and reopening the item during the send is a new note.
        setCommentText((prev) => (mountedRef.current || prev === sentDraft ? '' : prev));
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to post note', 'danger');
        return false;
      } finally {
        setSendingComment(false);
      }
    },
    [item, noteDraftKey, postMessage, sendingComment, setCommentText, showToast],
  );

  const handleCommentOnDiffLine = useCallback(
    (filePath: string, startLine: number | null, endLine?: number | null) => {
      let ref = filePath;
      if (startLine !== null) {
        if (endLine != null && endLine !== startLine) {
          const lo = Math.min(startLine, endLine);
          const hi = Math.max(startLine, endLine);
          ref = `${filePath}:${lo}-${hi}`;
        } else {
          ref = `${filePath}:${startLine}`;
        }
      }
      const tag = `\`${ref}\` `;
      setCommentText((prev) => {
        if (!prev.trim()) return tag;
        if (prev.includes(ref)) return prev;
        return `${prev.trimEnd()}\n${tag}`;
      });
      setActiveTab('discussion');
      setTimeout(() => composerRef.current?.focus(), 60);
      showToast(`Drafting comment on ${ref}`, 'info');
    },
    [setCommentText, showToast],
  );

  const handlePostInlineComment = useCallback(
    async ({ fileLine, body }: { fileLine: string; body: string }) => {
      if (!item) return;
      const trimmed = body.trim();
      if (!trimmed) return;
      const composed = `\`${fileLine}\` ${trimmed}`;
      try {
        const msg = await postMessage(`item:${item.id}`, composed, false);
        setFetchedMessages((prev) => [...prev, msg]);
        showToast(`Posted comment on ${fileLine}`, 'success');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to post inline comment', 'danger');
        throw err;
      }
    },
    [item, postMessage, showToast],
  );

  const prevHeadContextRef = useRef<ItemHeadContext>({
    itemId: item?.id,
    headSha: item?.head_sha,
  });

  // Clear batched draft findings when switching items or when PR head advances.
  // Keep the last non-null item id so drafts never carry over across a transient null item,
  // and only clear diffStaleInfo when switching items (never on a same-item head advance,
  // because PrDiffViewer's child effect sets stale/targetMismatch earlier in the same commit).
  useEffect(() => {
    const transition = reconcileItemHeadContext(
      prevHeadContextRef.current,
      item?.id,
      item?.head_sha,
    );
    prevHeadContextRef.current = transition.nextContext;

    if (transition.clearDrafts) {
      const clearedCount = draftCountRef.current;
      setDraftFindings([]);
      if (transition.headChangedOnSameItem && clearedCount > 0) {
        const nextHeadSha = item?.head_sha;
        showToast(
          nextHeadSha
            ? `PR head moved to ${shortSha(nextHeadSha, 7)} — cleared ${clearedCount} draft ${clearedCount === 1 ? 'finding' : 'findings'}`
            : `PR head changed — cleared ${clearedCount} draft ${clearedCount === 1 ? 'finding' : 'findings'}`,
          'warning',
        );
      }
    }
    if (transition.clearDiffStaleInfo) {
      setDiffStaleInfo(null);
    }
  }, [item?.id, item?.head_sha, showToast]);

  const handleRefreshDiff = useCallback(() => {
    setDiffRefreshNonce((n) => n + 1);
    void loadItem();
  }, [loadItem]);

  const handleAddDraftFinding = useCallback((finding: Omit<DraftFindingItem, 'id'>) => {
    draftIdRef.current += 1;
    setDraftFindings((prev) => [...prev, { ...finding, id: `draft-${draftIdRef.current}` }]);
  }, []);

  const handleUpdateDraftFinding = useCallback(
    (id: string, patch: Omit<DraftFindingItem, 'id'>) => {
      setDraftFindings((prev) => prev.map((d) => (d.id === id ? { ...patch, id } : d)));
    },
    [],
  );

  const handleRemoveDraftFinding = useCallback((id: string) => {
    setDraftFindings((prev) => prev.filter((d) => d.id !== id));
  }, []);

  const handleClearDrafts = useCallback(() => {
    setDraftFindings([]);
  }, []);

  const handleReviewSubmitted = useCallback(
    (review?: ReviewRecord) => {
      if (review) {
        setFetchedReviews((prev) => [review, ...prev.filter((r) => r.id !== review.id)]);
      }
      void loadItem();
    },
    [loadItem],
  );

  const acList = item?.acceptance_criteria ?? [];
  const acDoneCount = acList.filter((c) => c.done).length;

  const verificationSummary = useMemo(() => {
    if (!item || !isFullCommitSha(item.head_sha)) return null;
    const projSettings = projectDispatchSettings.find(
      (p) => p.project_slug.toLowerCase() === item.project_slug.toLowerCase(),
    );
    const configuredSuites = projSettings?.verify_suites ?? [];
    return summarizeVerificationsForSha(
      verifications,
      configuredSuites,
      item.project_slug,
      item.head_sha,
    );
  }, [item, projectDispatchSettings, verifications]);

  const activeItemRunsCount = useMemo(
    () =>
      itemRuns.filter(
        (r) => r.state === 'running' || r.state === 'queued' || r.state === 'claimed',
      ).length,
    [itemRuns],
  );

  const acIncomplete = acList.length > 0 && acDoneCount < acList.length;

  const checksDotColor = useMemo(() => {
    if (
      verificationSummary?.status === 'failed' ||
      (isPrItem && !prTerminal && (summary?.gate_blockers?.length ?? 0) > 0 && !summary?.merge_gate_passed) ||
      isManuallyBlocked
    ) {
      return colors.danger;
    }
    if (verificationSummary?.status === 'running' || activeItemRunsCount > 0) {
      return colors.accent;
    }
    if (verificationSummary?.status === 'advisory_failed' || acIncomplete) {
      return colors.warning;
    }
    if (
      (isPrItem && !prTerminal && summary?.merge_gate_passed) ||
      verificationSummary?.status === 'verified' ||
      (acList.length > 0 && acDoneCount === acList.length)
    ) {
      return colors.success;
    }
    return null;
  }, [
    acDoneCount,
    acIncomplete,
    acList.length,
    activeItemRunsCount,
    colors,
    isManuallyBlocked,
    isPrItem,
    prTerminal,
    summary,
    verificationSummary,
  ]);

  const discussionCount = itemMessages.length + reviews.length;

  const renderBlockedTaskCard = () => {
    if (!item || item.status !== 'blocked') return null;
    const noteAuthor = latestBlockerNote
      ? latestBlockerNote.author_display ||
        findAgent(latestBlockerNote.author_id)?.display_name ||
        latestBlockerNote.author_id
      : null;
    const notePreview = latestBlockerNote
      ? latestBlockerNote.body.replace(/\s+/g, ' ').trim()
      : null;

    if (openBlockerItems.length > 0) {
      return (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.md,
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="clock" size={14} color={colors.textSecondary} />
              <Text style={[typography.headline, { color: colors.text }]}>
                Waiting on dependencies
              </Text>
            </View>
            <Badge
              label={`${openBlockerItems.length} open`}
              tone="neutral"
            />
          </View>
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            Unblocks automatically once these upstream items finish:
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            {openBlockerItems.map((b) => (
              <Pressable
                key={b.id}
                accessibilityRole="button"
                onPress={() => router.push(`/item/${encodeURIComponent(b.id)}`)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  maxWidth: '100%',
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text
                  numberOfLines={1}
                  style={[typography.caption, { color: colors.text, fontWeight: '600', flexShrink: 1 }]}
                >
                  {b.title}
                </Text>
                <Badge label={formatStatusLabel(b.status)} tone="neutral" />
                <Icon name="chevron-right" size={12} color={colors.textMuted} />
              </Pressable>
            ))}
          </View>
        </View>
      );
    }

    return (
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.warningBorder,
          padding: spacing.md,
          gap: spacing.sm,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="alert" size={14} color={colors.warning} />
            <Text style={[typography.headline, { color: colors.warning }]}>
              Blocked — Needs You
            </Text>
          </View>
          <Badge label="Operator decision" tone="warning" />
        </View>

        {notePreview ? (
          <Pressable
            accessibilityRole="button"
            onPress={() => handleSelectTab('discussion')}
            style={({ pressed }) => ({
              backgroundColor: colors.canvas,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              padding: spacing.sm,
              gap: 4,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                {`Latest note · ${noteAuthor}`}
              </Text>
              {latestBlockerNote ? (
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                  {formatRelativeTime(latestBlockerNote.created_at)}
                </Text>
              ) : null}
            </View>
            <Text
              numberOfLines={3}
              style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}
            >
              {notePreview}
            </Text>
          </Pressable>
        ) : (
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            This task is manually marked Blocked with no open upstream dependencies. Unblock, defer, or close it below.
          </Text>
        )}

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
          {!isReadOnly ? (
            <>
              <Pressable
                accessibilityRole="button"
                disabled={busyAction}
                onPress={() => void handleQuickStatusChange('ready', 'Unblocked — moved to Ready')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: busyAction || pressed ? 0.72 : 1,
                })}
              >
                <Icon name="check" size={12} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Move to Ready
                </Text>
              </Pressable>

              <Pressable
                accessibilityRole="button"
                disabled={busyAction}
                onPress={() => void handleQuickStatusChange('backlog', 'Moved to Backlog')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: busyAction || pressed ? 0.72 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                  Move to Backlog
                </Text>
              </Pressable>

              <Pressable
                accessibilityRole="button"
                disabled={busyAction}
                onPress={() => void handleQuickStatusChange('closed', 'Marked task done')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.successSoft,
                  borderWidth: 1,
                  borderColor: colors.successBorder,
                  opacity: busyAction || pressed ? 0.72 : 1,
                })}
              >
                <Icon name="check-circle" size={12} color={colors.success} />
                <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                  Mark Done
                </Text>
              </Pressable>
            </>
          ) : null}

          {itemMessages.length > 0 ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => handleSelectTab('discussion')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 6,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {`Discussion (${itemMessages.length})`}
              </Text>
              <Icon name="chevron-right" size={12} color={colors.textMuted} />
            </Pressable>
          ) : null}
        </View>
      </View>
    );
  };

  return (
    <ComposerBubbleMenuProvider>
      <View
        ref={screenRootRef}
        collapsable={false}
        style={{ flex: 1, backgroundColor: colors.canvas }}
      >
        {/* Modal Header */}
      <View
        style={{
          paddingTop: Platform.OS === 'ios' ? spacing.sm : insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        {Platform.OS === 'ios' ? (
          <View
            style={{
              width: 38,
              height: 4,
              borderRadius: 2,
              backgroundColor: colors.neutralBorder,
              alignSelf: 'center',
              marginBottom: 4,
            }}
          />
        ) : null}
        <View
          style={{
            minHeight: 54,
            paddingHorizontal: spacing.lg,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={() => router.back()}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: MIN_TOUCH_TARGET,
            }}
          >
            <Icon name="chevron-left" size={20} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.accent }]}>Close</Text>
          </Pressable>

          {item ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              {(() => {
                const showFilesGear = activeTab === 'files' && item.kind === 'pr';
                return (
                  <>
                    {!isReadOnly ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={editing ? 'Cancel Edit' : 'Edit task'}
                        onPress={() => (editing ? setEditing(false) : startEditing())}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'center',
                          gap: 5,
                          minWidth: 36,
                          minHeight: 36,
                          paddingHorizontal: showFilesGear && !editing ? 0 : spacing.sm,
                          borderRadius: radius.md,
                          backgroundColor: editing ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: editing ? colors.accentBorder : colors.border,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon
                          name={editing ? 'close' : 'edit'}
                          size={14}
                          color={editing ? colors.accent : colors.textSecondary}
                        />
                        {!showFilesGear || editing ? (
                          <Text
                            style={[
                              typography.caption,
                              {
                                color: editing ? colors.accent : colors.textSecondary,
                                fontWeight: '600',
                              },
                            ]}
                          >
                            {editing ? 'Cancel Edit' : 'Edit'}
                          </Text>
                        ) : null}
                      </Pressable>
                    ) : null}

                    {prUrl ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => void Linking.openURL(prUrl)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 5,
                          minHeight: 36,
                          paddingHorizontal: spacing.sm,
                          borderRadius: radius.md,
                          backgroundColor: colors.accentSoft,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon name="external-link" size={14} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          PR
                        </Text>
                      </Pressable>
                    ) : null}

                    {showFilesGear ? (
                      <View ref={gearButtonRef} collapsable={false}>
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel="Diff view settings"
                          onPress={handleOpenDiffSettings}
                          style={({ pressed }) => ({
                            width: 36,
                            height: 36,
                            borderRadius: radius.md,
                            alignItems: 'center',
                            justifyContent: 'center',
                            backgroundColor:
                              diffSettingsOpen || pressed
                                ? colors.accentSoft
                                : colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor:
                              diffSettingsOpen || pressed ? colors.accentBorder : colors.border,
                          })}
                        >
                          <Icon
                            name="settings"
                            size={16}
                            filled={diffSettingsOpen}
                            color={diffSettingsOpen ? colors.accent : colors.textSecondary}
                          />
                          {diffViewOverrideCount > 0 && !diffSettingsOpen ? (
                            <View
                              style={{
                                position: 'absolute',
                                top: 6,
                                right: 6,
                                width: 6,
                                height: 6,
                                borderRadius: 3,
                                backgroundColor: colors.accent,
                              }}
                            />
                          ) : null}
                        </Pressable>
                      </View>
                    ) : null}

                    <View ref={moreButtonRef} collapsable={false}>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel="Task actions"
                        onPress={handleOpenMenu}
                        style={({ pressed }) => ({
                          width: 36,
                          height: 36,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          alignItems: 'center',
                          justifyContent: 'center',
                          backgroundColor:
                            menuOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor:
                            menuOpen || pressed ? colors.accentBorder : colors.border,
                        })}
                      >
                        <Icon
                          name="more"
                          size={18}
                          color={menuOpen ? colors.accent : colors.textSecondary}
                        />
                        {item.archived_at && !menuOpen ? (
                          <View
                            pointerEvents="none"
                            style={{
                              position: 'absolute',
                              top: 6,
                              right: 6,
                              width: 6,
                              height: 6,
                              borderRadius: 3,
                              backgroundColor: colors.warning,
                            }}
                          />
                        ) : null}
                      </Pressable>
                    </View>
                  </>
                );
              })()}
            </View>
          ) : null}
        </View>

        {/* Compact Pinned Item Header & 4-Tab Bar (Overview | Files | Discussion | Checks) */}
        {item ? (
          <View
            style={{
              paddingHorizontal: spacing.lg,
              paddingBottom: spacing.sm,
              gap: spacing.sm,
              maxWidth: 820,
              width: '100%',
              alignSelf: 'center',
            }}
          >
            <View style={{ gap: 6 }}>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
                <Badge label={item.priority} tone={item.priority === 'P0' ? 'danger' : 'neutral'} mono />
                <Badge label={formatStatusLabel(item.status)} tone="accent" />
                {item.archived_at ? <Badge label="Archived" tone="warning" icon="archive" /> : null}
                {prHeaderBadge ? (
                  <Badge
                    label={prHeaderBadge.label}
                    tone={prHeaderBadge.tone}
                    icon="code-branch"
                    mono
                  />
                ) : null}
                {hasOpenConflicts(item) ? <Badge label="Conflicts" tone="danger" icon="alert" /> : null}
                {itemMilestone ? (
                  <Badge label={itemMilestone.title} tone="neutral" icon="sparkles" />
                ) : null}
                {item.external_id ? <Badge label={item.external_id} tone="muted" mono /> : null}
                {item.external_readonly ? <Badge label="Mirrored" tone="muted" icon="lock" /> : null}
                {itemLiveRuns.map((run) => {
                  const runAgent = agents.find(
                    (a) => a.agent_id.toLowerCase() === run.agent_id.toLowerCase(),
                  );
                  return (
                    <ActiveRunPill
                      key={run.id}
                      run={run}
                      agentLabel={runAgent?.display_name || run.agent_id}
                      onPress={openRunInspector}
                    />
                  );
                })}
              </View>

              <Text
                selectable
                numberOfLines={2}
                style={[
                  typography.headline,
                  { color: colors.text, fontSize: 18, lineHeight: 23, fontWeight: '700' },
                ]}
              >
                {item.title}
              </Text>

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.sm }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`By ${item.author_id}${item.author_model ? ` (${item.author_model})` : ''}`}
                </Text>
                {item.branch ? (
                  <Text
                    selectable
                    numberOfLines={1}
                    style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5, maxWidth: 210 }]}
                  >
                    {item.branch}
                  </Text>
                ) : null}
                {item.head_sha ? (
                  <Pressable
                    onPress={() =>
                      void copyText(item.head_sha!, `Copied SHA ${shortSha(item.head_sha, 8)}`)
                    }
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: 6,
                      paddingVertical: 2,
                      borderRadius: radius.xs,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                    }}
                  >
                    <Text style={[typography.mono, { color: colors.text, fontSize: 11 }]}>
                      {shortSha(item.head_sha, 8)}
                    </Text>
                    <Icon name="copy" size={10} color={colors.textMuted} />
                  </Pressable>
                ) : null}
              </View>
            </View>

            {item.archived_at ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 7,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 160 }}>
                  <Icon name="archive" size={13} color={colors.warning} />
                  <Text style={[typography.caption, { color: colors.warning, fontWeight: '600', flexShrink: 1 }]}>
                    Archived — hidden from active Tasks and Board
                  </Text>
                </View>
                {!isReadOnly ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Restore task"
                    disabled={togglingArchive}
                    onPress={() => void handleToggleArchiveItem()}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 4,
                      borderRadius: radius.sm,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: colors.warningBorder,
                      opacity: togglingArchive || pressed ? 0.72 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                      {togglingArchive ? 'Restoring…' : 'Restore'}
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            ) : null}

            {/* 4-Tab Segmented Switcher */}
            <View
              accessibilityRole="tablist"
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 3,
                padding: 3,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.canvas,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              {ITEM_DETAIL_TABS.map((tab) => {
                const selected = activeTab === tab.key;
                const badgeText =
                  tab.key === 'files'
                    ? draftFindings.length > 0
                      ? `${draftFindings.length}`
                      : diffFilesCount !== null
                        ? `${diffFilesCount}`
                        : null
                    : tab.key === 'discussion' && discussionCount > 0
                      ? `${discussionCount}`
                      : null;
                const showChecksDot = tab.key === 'checks' && checksDotColor !== null;

                return (
                  <Pressable
                    key={tab.key}
                    accessibilityRole="tab"
                    accessibilityState={{ selected }}
                    onPress={() => handleSelectTab(tab.key)}
                    style={({ pressed }) => ({
                      flex: 1,
                      minHeight: 36,
                      paddingHorizontal: 6,
                      borderRadius: radius.sm,
                      borderCurve: 'continuous',
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 4,
                      backgroundColor: selected ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : 'transparent',
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    {showChecksDot ? (
                      <View
                        style={{
                          width: 6,
                          height: 6,
                          borderRadius: 3,
                          backgroundColor: checksDotColor,
                        }}
                      />
                    ) : null}
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.caption,
                        {
                          color: selected ? colors.accent : colors.textSecondary,
                          fontWeight: selected ? '700' : '500',
                          fontSize: 12.5,
                        },
                      ]}
                    >
                      {tab.label}
                    </Text>
                    {badgeText ? (
                      <View
                        style={{
                          minWidth: 16,
                          height: 16,
                          paddingHorizontal: 4,
                          borderRadius: radius.full,
                          alignItems: 'center',
                          justifyContent: 'center',
                          backgroundColor:
                            tab.key === 'files' && draftFindings.length > 0
                              ? colors.accent
                              : selected
                                ? colors.surface
                                : colors.surfaceRaised,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            {
                              fontSize: 10,
                              fontWeight: '700',
                              color:
                                tab.key === 'files' && draftFindings.length > 0
                                  ? colors.onAccent
                                  : selected
                                    ? colors.accent
                                    : colors.textMuted,
                            },
                          ]}
                        >
                          {badgeText}
                        </Text>
                      </View>
                    ) : null}
                  </Pressable>
                );
              })}
            </View>
          </View>
        ) : null}
      </View>

      {loading && !item ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
          <BridgeLoader size="lg" framed label="Loading task…" />
        </View>
      ) : !item ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: spacing.xl }}>
          {loadFailure?.kind === 'error' ? (
            <LoadErrorNotice
              title="Couldn’t load this task"
              message={loadFailure.message}
              retrying={loading}
              onRetry={() => void loadItem()}
            />
          ) : (
            <Text style={[typography.headline, { color: colors.textMuted }]}>Work item not found</Text>
          )}
        </View>
      ) : (
        <>
          {loadFailure?.kind === 'error' || threadLoadError ? (
            <View
              style={{
                paddingHorizontal: spacing.lg,
                paddingTop: spacing.md,
                maxWidth: 820,
                width: '100%',
                alignSelf: 'center',
              }}
            >
              <LoadErrorNotice
                title={
                  loadFailure?.kind === 'error'
                    ? 'Couldn’t refresh this task'
                    : 'Couldn’t load all messages and reviews'
                }
                message={
                  loadFailure?.kind === 'error' ? loadFailure.message : (threadLoadError ?? '')
                }
                retrying={loading}
                onRetry={() => void loadItem()}
              />
            </View>
          ) : null}
          <GestureDetector gesture={verticalScrollGesture}>
            <ScrollView
              ref={scrollRef}
              style={{ flex: 1 }}
              scrollEnabled={activeTab !== 'files' || !diffScrollLocked}
              keyboardDismissMode={Platform.OS === 'ios' ? 'interactive' : 'on-drag'}
              keyboardShouldPersistTaps="handled"
              contentContainerStyle={{
                padding: spacing.lg,
                paddingBottom:
                  activeTab === 'discussion' ? spacing.xxl : spacing.xxl + insets.bottom,
                gap: spacing.lg,
                maxWidth: 820,
                width: '100%',
                alignSelf: 'center',
              }}
            >
            {/* ======================== OVERVIEW TAB ======================== */}
            {activeTab === 'overview' ? (
              <View style={{ gap: spacing.lg }}>
                {/* Mirrored Read-Only Notice */}
                {item.external_readonly ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      borderRadius: radius.md,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                    }}
                  >
                    <Icon name="lock" size={14} color={colors.textMuted} />
                    <Text style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
                      Mirrored read-only task from the project&apos;s repository. Edit its task file there rather than in Bridge.
                    </Text>
                  </View>
                ) : null}

                {/* Inline Task Editor */}
                {editing && !isReadOnly ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      padding: spacing.md,
                      gap: spacing.md,
                    }}
                  >
                    <Text style={[typography.sectionTitle, { color: colors.accent }]}>EDIT TASK</Text>
                    <BridgeTextInput
                      value={editTitle}
                      onChangeText={setEditTitle}
                      placeholder="Task title"
                      placeholderTextColor={colors.textMuted}
                      style={{
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        paddingHorizontal: spacing.md,
                        paddingVertical: 8,
                        fontSize: 15,
                        fontWeight: '600',
                      }}
                    />
                    <View style={{ gap: 6 }}>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>STATUS</Text>
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                        {EDITABLE_STATUSES.map((st) => {
                          const active = editStatus === st;
                          return (
                            <Pressable
                              key={st}
                              onPress={() => setEditStatus(st)}
                              style={{
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 5,
                                borderRadius: radius.sm,
                                backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                                borderWidth: 1,
                                borderColor: active ? colors.accentBorder : colors.border,
                              }}
                            >
                              <Text
                                style={[
                                  typography.caption,
                                  { color: active ? colors.accent : colors.textSecondary },
                                ]}
                              >
                                {formatStatusLabel(st)}
                              </Text>
                            </Pressable>
                          );
                        })}
                      </View>
                    </View>
                    <View style={{ gap: 6 }}>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>PRIORITY</Text>
                      <View style={{ flexDirection: 'row', gap: 6 }}>
                        {PRIORITIES.map((p) => {
                          const active = editPriority === p;
                          return (
                            <Pressable
                              key={p}
                              onPress={() => setEditPriority(p)}
                              style={{
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 5,
                                borderRadius: radius.sm,
                                backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                                borderWidth: 1,
                                borderColor: active ? colors.accentBorder : colors.border,
                              }}
                            >
                              <Text
                                style={[
                                  typography.mono,
                                  { fontSize: 12, color: active ? colors.accent : colors.textSecondary },
                                ]}
                              >
                                {p}
                              </Text>
                            </Pressable>
                          );
                        })}
                      </View>
                    </View>
                    {projectMilestones.length > 0 ? (
                      <View style={{ gap: 6 }}>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>MILESTONE</Text>
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                          <Pressable
                            onPress={() => setEditMilestoneId(null)}
                            style={{
                              paddingHorizontal: spacing.sm,
                              paddingVertical: 5,
                              borderRadius: radius.sm,
                              backgroundColor: editMilestoneId === null ? colors.accentSoft : colors.surfaceRaised,
                              borderWidth: 1,
                              borderColor: editMilestoneId === null ? colors.accentBorder : colors.border,
                            }}
                          >
                            <Text
                              style={[
                                typography.caption,
                                { color: editMilestoneId === null ? colors.accent : colors.textSecondary },
                              ]}
                            >
                              Unscheduled
                            </Text>
                          </Pressable>
                          {projectMilestones.map((m) => {
                            const active = editMilestoneId === m.id;
                            return (
                              <Pressable
                                key={m.id}
                                onPress={() => setEditMilestoneId(m.id)}
                                style={{
                                  paddingHorizontal: spacing.sm,
                                  paddingVertical: 5,
                                  borderRadius: radius.sm,
                                  backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                                  borderWidth: 1,
                                  borderColor: active ? colors.accentBorder : colors.border,
                                }}
                              >
                                <Text
                                  numberOfLines={1}
                                  style={[
                                    typography.caption,
                                    { color: active ? colors.accent : colors.textSecondary },
                                  ]}
                                >
                                  {m.title}
                                </Text>
                              </Pressable>
                            );
                          })}
                        </View>
                      </View>
                    ) : null}
                    <BridgeTextInput
                      value={editDesc}
                      onChangeText={setEditDesc}
                      placeholder="Markdown description…"
                      placeholderTextColor={colors.textMuted}
                      multiline
                      style={{
                        minHeight: 84,
                        maxHeight: 200,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        paddingHorizontal: spacing.md,
                        paddingVertical: 8,
                        fontSize: 14,
                        textAlignVertical: 'top',
                      }}
                    />
                    <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
                      <Pressable
                        onPress={() => setEditing(false)}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>Cancel</Text>
                      </Pressable>
                      <Pressable
                        disabled={savingEdit || !editTitle.trim()}
                        onPress={() => void handleSaveEdit()}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          backgroundColor: colors.accent,
                          opacity: savingEdit ? 0.5 : 1,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                          {savingEdit ? 'Saving…' : 'Save Changes'}
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : null}

                {/* At-a-glance Merge Gate Summary Card (PRs) or Blocked Action Card (non-PR tasks) */}
                {isPrItem && summary ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor:
                        summary.merge_gate_passed || prMerged
                          ? colors.successBorder
                          : summary.review_bucket === 'needs_author' ||
                              summary.review_bucket === 'needs_owner'
                            ? colors.dangerBorder
                            : colors.border,
                      padding: spacing.md,
                      gap: spacing.sm,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        style={[
                          typography.headline,
                          {
                            color:
                              summary.merge_gate_passed || prMerged
                                ? colors.success
                                : prClosed
                                  ? colors.textMuted
                                  : colors.accent,
                          },
                        ]}
                      >
                        {summary.review_status}
                      </Text>
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        {summary.is_draft ? <Badge label="DRAFT" tone="muted" /> : null}
                        {prMerged ? (
                          <Badge label="PR merged" tone="success" />
                        ) : prClosed ? (
                          <Badge label="PR closed" tone="muted" />
                        ) : summary.next_actor ? (
                          <Badge
                            label={summary.merge_gate_passed ? 'Gate passed' : `Next: ${summary.next_actor}`}
                            tone={summary.merge_gate_passed ? 'success' : 'warning'}
                          />
                        ) : null}
                      </View>
                    </View>

                    <ReviewMarksRow marks={summary.review_marks} />

                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap', paddingTop: 2 }}>
                      {item.kind === 'pr' ? (
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => handleSelectTab('files')}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.sm,
                            backgroundColor: colors.accentSoft,
                            borderWidth: 1,
                            borderColor: colors.accentBorder,
                            opacity: pressed ? 0.78 : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                            Review Files
                          </Text>
                          <Icon name="chevron-right" size={12} color={colors.accent} />
                        </Pressable>
                      ) : null}
                      {openFindings > 0 ? (
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => handleSelectTab('discussion')}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.sm,
                            backgroundColor: colors.warningSoft,
                            borderWidth: 1,
                            borderColor: colors.warningBorder,
                            opacity: pressed ? 0.78 : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                            {openFindingsLabel(openFindings)}
                          </Text>
                          <Icon name="chevron-right" size={12} color={colors.warning} />
                        </Pressable>
                      ) : null}
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => handleSelectTab('checks')}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor: colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: colors.border,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                          {(summary.gate_blockers ?? []).length > 0
                            ? `${summary.gate_blockers!.length} ${summary.gate_blockers!.length === 1 ? 'Blocker' : 'Blockers'} · Checks`
                            : acList.length > 0
                              ? `View Checks · AC ${acDoneCount}/${acList.length}`
                              : 'View Checks'}
                        </Text>
                        <Icon name="chevron-right" size={12} color={colors.textMuted} />
                      </Pressable>
                    </View>
                  </View>
                ) : !isPrItem && item.status === 'blocked' ? (
                  renderBlockedTaskCard()
                ) : null}

                {/* Description */}
                {item.description ? (
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      Description
                    </Text>
                    <View
                      style={{
                        backgroundColor: colors.surface,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        borderWidth: 1,
                        borderColor: colors.border,
                        padding: spacing.lg,
                      }}
                    >
                      <RichText content={item.description} />
                    </View>
                  </View>
                ) : null}

                {/* Lease / Ownership Bar */}
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.md,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.md,
                  }}
                >
                  <View style={{ flex: 1, gap: 2 }}>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>ASSIGNMENT</Text>
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                      {item.assignee_id
                        ? `${findAgent(item.assignee_id)?.display_name || item.assignee_id}${
                            item.lease_expires_at
                              ? ` · lease ${formatDurationRemaining(item.lease_expires_at)}`
                              : ''
                          }`
                        : 'Unclaimed'}
                    </Text>
                  </View>
                  {!item.assignee_id || isClaimedByMe || caller?.role === 'admin' ? (
                    <Pressable
                      accessibilityRole="button"
                      disabled={busyAction}
                      onPress={() => void handleClaimOrRelease()}
                      style={({ pressed }) => ({
                        minHeight: 38,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.md,
                        backgroundColor: item.assignee_id ? colors.surfaceRaised : colors.accent,
                        borderWidth: item.assignee_id ? 1 : 0,
                        borderColor: colors.border,
                        alignItems: 'center',
                        justifyContent: 'center',
                        opacity: busyAction ? 0.5 : pressed ? 0.78 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.subhead,
                          {
                            color: item.assignee_id ? colors.text : colors.onAccent,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        {item.assignee_id ? 'Release' : 'Claim'}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>

                {/* Agent Dispatch Quick Action Card */}
                {canAssignRun ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      gap: spacing.sm,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1 }}>
                        <Icon name="terminal" size={14} color={colors.accent} />
                        <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                          Agent Dispatch
                        </Text>
                      </View>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setAssignRunOpen(true)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 5,
                          paddingHorizontal: spacing.md,
                          paddingVertical: 6,
                          borderRadius: radius.full,
                          backgroundColor: colors.accent,
                          opacity: pressed ? 0.8 : 1,
                        })}
                      >
                        <Icon name="terminal" size={12} color={colors.onAccent} />
                        <Text
                          style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}
                        >
                          Assign & Run
                        </Text>
                      </Pressable>
                    </View>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {itemRuns.length > 0
                        ? `${itemRuns.length} ${itemRuns.length === 1 ? 'session' : 'sessions'} recorded (${activeItemRunsCount} active) — inspect live telemetry in Checks.`
                        : 'Assign an agent to spin up an isolated worktree session directly on this item.'}
                    </Text>
                  </View>
                ) : null}

                {/* Hierarchy & Blockers */}
                {parentItem || subtasks.length > 0 || blockerItems.length > 0 || (!item.parent_id && !isReadOnly) ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      gap: spacing.sm,
                    }}
                  >
                    {parentItem ? (
                      <Pressable
                        onPress={() => router.push(`/item/${encodeURIComponent(parentItem.id)}`)}
                        style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}
                      >
                        <Text style={[typography.caption, { color: colors.textMuted }]}>PARENT:</Text>
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.accent, fontWeight: '600', flex: 1 }]}
                        >
                          {parentItem.title}
                        </Text>
                        <Icon name="chevron-right" size={14} color={colors.accent} />
                      </Pressable>
                    ) : null}

                    {blockerItems.length > 0 ? (
                      <View style={{ gap: 6 }}>
                        <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                          {`BLOCKED BY (${blockerItems.length})`}
                        </Text>
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                          {blockerItems.map((b) => (
                            <Pressable
                              key={b.id}
                              onPress={() => router.push(`/item/${encodeURIComponent(b.id)}`)}
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 5,
                                maxWidth: '100%',
                                flexShrink: 1,
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 5,
                                borderRadius: radius.sm,
                                backgroundColor: colors.dangerSoft,
                                borderWidth: 1,
                                borderColor: colors.dangerBorder,
                              }}
                            >
                              <Icon name="alert" size={12} color={colors.danger} />
                              <Text
                                style={[
                                  typography.caption,
                                  { color: colors.danger, fontWeight: '600', flexShrink: 1 },
                                ]}
                              >
                                {b.title}
                              </Text>
                            </Pressable>
                          ))}
                        </View>
                      </View>
                    ) : null}

                    {!item.parent_id ? (
                      <View style={{ gap: spacing.xs }}>
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                            {`SUBTASKS (${subtasks.length})`}
                          </Text>
                          {!isReadOnly ? (
                            <Pressable
                              onPress={() => setSubtaskModalOpen(true)}
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 4,
                                borderRadius: radius.sm,
                                backgroundColor: colors.accentSoft,
                                borderWidth: 1,
                                borderColor: colors.accentBorder,
                              }}
                            >
                              <Icon name="plus" size={12} color={colors.accent} />
                              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                                Add subtask
                              </Text>
                            </Pressable>
                          ) : null}
                        </View>
                        {subtasks.map((sub) => (
                          <Pressable
                            key={sub.id}
                            onPress={() => router.push(`/item/${encodeURIComponent(sub.id)}`)}
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.sm,
                              paddingVertical: 6,
                              paddingHorizontal: spacing.sm,
                              borderRadius: radius.sm,
                              backgroundColor: colors.surfaceRaised,
                            }}
                          >
                            <Text numberOfLines={1} style={[typography.subhead, { color: colors.text, flex: 1 }]}>
                              {sub.title}
                            </Text>
                            <Badge label={formatStatusLabel(sub.status)} tone="neutral" />
                          </Pressable>
                        ))}
                      </View>
                    ) : null}
                  </View>
                ) : null}
              </View>
            ) : null}

            {/* ======================== FILES TAB (preserved once visited) ======================== */}
            {visitedFiles || activeTab === 'files' ? (
              <View
                style={{
                  display: activeTab === 'files' ? 'flex' : 'none',
                  gap: spacing.lg,
                }}
              >
                {item.kind === 'pr' ? (
                  <>
                    <PrDiffViewer
                      item={item}
                      reviews={reviews}
                      messages={itemMessages}
                      onCommentOnLine={handleCommentOnDiffLine}
                      onPostInlineComment={
                        caller?.role !== 'read_only' ? handlePostInlineComment : undefined
                      }
                      canReview={Boolean(item.head_sha && caller?.role !== 'read_only')}
                      draftFindings={draftFindings}
                      onAddDraftFinding={handleAddDraftFinding}
                      onRemoveDraftFinding={handleRemoveDraftFinding}
                      onDiffStateChange={setDiffStaleInfo}
                      refreshNonce={diffRefreshNonce}
                      onDiffSummary={handleDiffSummary}
                      viewPrefs={diffViewPrefs}
                      onUpdateViewPrefs={handleUpdateDiffViewPrefs}
                      onScrollLockChange={setDiffScrollLocked}
                      parentScrollGesture={verticalScrollGesture}
                      expandCommand={diffExpandCommand}
                      onExpandedStateChange={setDiffAllExpanded}
                    />

                    {item.head_sha && caller?.role !== 'read_only' ? (
                      <PrReviewComposer
                        item={item}
                        draftFindings={draftFindings}
                        onAddDraftFinding={handleAddDraftFinding}
                        onUpdateDraftFinding={handleUpdateDraftFinding}
                        onRemoveDraftFinding={handleRemoveDraftFinding}
                        onClearDrafts={handleClearDrafts}
                        onReviewSubmitted={handleReviewSubmitted}
                        diffStaleInfo={diffStaleInfo}
                        onRefreshDiff={handleRefreshDiff}
                      />
                    ) : null}
                  </>
                ) : (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.lg,
                      alignItems: 'center',
                      gap: spacing.sm,
                    }}
                  >
                    <Icon name="code-branch" size={22} color={colors.textMuted} />
                    <Text style={[typography.headline, { color: colors.text }]}>
                      No pull request diff yet
                    </Text>
                    <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
                      {item.branch
                        ? `Branch ${item.branch} has not been linked to a pull request yet.`
                        : 'Changed files and inline review comments appear here once a PR is linked to this item.'}
                    </Text>
                  </View>
                )}
              </View>
            ) : null}

            {/* ======================== DISCUSSION TAB ======================== */}
            {activeTab === 'discussion' ? (
              <View style={{ gap: spacing.lg }}>
                {/* Reviews & Findings */}
                {reviews.length > 0 || item.kind === 'pr' ? (
                  <View style={{ gap: spacing.sm }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`Reviews (${reviews.length})`}
                    </Text>
                    {reviews.length === 0 ? (
                      <Text style={[typography.subhead, { color: colors.textMuted }]}>
                        No reviews recorded yet for this item.
                      </Text>
                    ) : (
                      reviews.map((rev) => {
                        const isStale = Boolean(
                          item.head_sha &&
                            rev.head_sha &&
                            rev.head_sha.toLowerCase() !== item.head_sha.toLowerCase(),
                        );
                        const revTone: BadgeTone = isStale
                          ? 'muted'
                          : rev.verdict === 'approved'
                            ? 'success'
                            : rev.verdict === 'changes_requested'
                              ? 'danger'
                              : 'neutral';
                        const commentUrl = sanitizeHttpUrl(rev.github_comment_url);

                        return (
                          <View
                            key={rev.id}
                            style={{
                              backgroundColor: colors.surface,
                              borderRadius: radius.md,
                              borderCurve: 'continuous',
                              borderWidth: 1,
                              borderColor: colors.border,
                              padding: spacing.md,
                              gap: spacing.sm,
                              opacity: isStale ? 0.72 : 1,
                            }}
                          >
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                justifyContent: 'space-between',
                                flexWrap: 'wrap',
                                gap: spacing.xs,
                              }}
                            >
                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                                <Avatar
                                  name={findAgent(rev.reviewer_id)?.display_name || rev.reviewer_id}
                                  agentId={rev.reviewer_id}
                                  avatarUrl={findAgent(rev.reviewer_id)?.avatar_url}
                                  size={26}
                                />
                                <View>
                                  <Text style={[typography.headline, { color: colors.text }]}>
                                    {findAgent(rev.reviewer_id)?.display_name || rev.reviewer_id}
                                  </Text>
                                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                                    {`${shortSha(rev.head_sha, 8)} · ${formatRelativeTime(rev.created_at)}`}
                                  </Text>
                                </View>
                              </View>

                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                                {isStale ? <Badge label="Old head" tone="muted" icon="alert" /> : null}
                                <Badge label={formatVerdictLabel(rev.verdict)} tone={revTone} />
                              </View>
                            </View>

                            <RichText content={rev.summary} />

                            {rev.findings.length > 0 ? (
                              <View style={{ gap: spacing.xs, marginTop: spacing.xs }}>
                                {rev.findings.map((_, idx) => (
                                  <ReviewFindingCard
                                    key={`${rev.id}-f-${idx}`}
                                    review={rev}
                                    index={idx}
                                    canUpdate={Boolean(tracksFindings && caller && caller.role !== 'read_only')}
                                    onUpdated={handleFindingUpdated}
                                  />
                                ))}
                              </View>
                            ) : null}

                            {commentUrl ? (
                              <Pressable
                                onPress={() => void Linking.openURL(commentUrl)}
                                style={{ flexDirection: 'row', alignItems: 'center', gap: 4, alignSelf: 'flex-start' }}
                              >
                                <Icon name="external-link" size={13} color={colors.accent} />
                                <Text style={[typography.caption, { color: colors.accent }]}>
                                  View GitHub comment
                                </Text>
                              </Pressable>
                            ) : null}
                          </View>
                        );
                      })
                    )}
                  </View>
                ) : null}

                {/* Task-Scoped Discussion Messages */}
                <View style={{ gap: spacing.sm }}>
                  <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                    {`Task Thread (${itemMessages.length})`}
                  </Text>
                  {unlinkedItemApprovals.length > 0 ? (
                    <View style={{ gap: spacing.sm }}>
                      {unlinkedItemApprovals.map((apr) => (
                        <ApprovalCard key={apr.id} approval={apr} compact />
                      ))}
                    </View>
                  ) : null}
                  {itemMessages.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Mention an agent below to discuss or work on this task collaboratively.
                    </Text>
                  ) : (
                    itemMessages.map((m) => {
                      const agent = findAgent(m.author_id);
                      const humanMember = humanMembersById.get(m.author_id.toLowerCase());
                      const isHuman =
                        m.author_role === 'admin' ||
                        Boolean(humanMember) ||
                        (m.source === 'web' && !agent);
                      const resolved = resolveInlineApproval(m, itemApprovalIndex);
                      return (
                        <View
                          key={m.seq}
                          style={{
                            backgroundColor: isHuman ? colors.humanSoft : colors.surface,
                            borderRadius: radius.md,
                            borderWidth: 1,
                            borderColor: isHuman ? colors.humanBorder : colors.border,
                            padding: spacing.md,
                            gap: spacing.xs,
                          }}
                        >
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'flex-start',
                              justifyContent: 'space-between',
                              gap: spacing.xs,
                            }}
                          >
                            <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs, flex: 1, minWidth: 0 }}>
                              <Text style={[typography.headline, { color: colors.text }]}>
                                {m.author_display ||
                                  humanMember?.display_name ||
                                  agent?.display_name ||
                                  m.author_id}
                              </Text>
                              {isHuman ? <Badge label="Human" tone="accent" icon="shield" /> : null}
                              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                                {formatRelativeTime(m.created_at)}
                              </Text>
                            </View>
                            <CopyIconButton text={m.body} label="Copy task note" />
                          </View>
                          {resolved?.mode === 'card' ? (
                            <ApprovalCard approval={resolved.approval} compact />
                          ) : resolved?.mode === 'audit_chip' ? (
                            <InlineApprovalAuditChip
                              approval={resolved.approval}
                              rawBody={m.body}
                              foldLong={false}
                            />
                          ) : (
                            <RichText content={m.body} />
                          )}
                          {(() => {
                            const extra = getAfterTheFactMentions(
                              m.body,
                              m.mentions,
                              agentMapById,
                            );
                            if (extra.length === 0) return null;
                            return (
                              <View
                                style={{
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  flexWrap: 'wrap',
                                  gap: 4,
                                  marginTop: 2,
                                }}
                              >
                                <View
                                  style={{
                                    flexDirection: 'row',
                                    alignItems: 'center',
                                    flexWrap: 'wrap',
                                    gap: 4,
                                    paddingHorizontal: 7,
                                    paddingVertical: 2,
                                    borderRadius: radius.full,
                                    backgroundColor: colors.accentSoft,
                                    borderWidth: 1,
                                    borderColor: colors.accentBorder,
                                  }}
                                >
                                  <Icon name="paperplane" size={10} color={colors.accent} />
                                  <Text
                                    style={[
                                      typography.caption,
                                      { color: colors.accent, fontSize: 11, fontWeight: '600' },
                                    ]}
                                  >
                                    Sent to{' '}
                                    {extra
                                      .map((h) =>
                                        h.toLowerCase() === 'all'
                                          ? 'Everyone'
                                          : agentMapById.get(h.toLowerCase())?.display_name || `@${h}`,
                                      )
                                      .join(', ')}
                                  </Text>
                                </View>
                              </View>
                            );
                          })()}
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'flex-end',
                              marginTop: 2,
                            }}
                          >
                            <MessageActions
                              onCopyLink={() => {
                                void copyText(formatMessageDeepLink(m), `Copied link to #${m.seq}`);
                              }}
                              onSaveAsMemory={
                                (() => {
                                  const msgMemorySlug = resolveMemoryProjectSlug(
                                    m.project_slug,
                                    item.project_slug,
                                    activeProjectSlug,
                                  );
                                  if (!canSaveMemory || !msgMemorySlug) return undefined;
                                  return () =>
                                    setMemoryDraftToSave({
                                      projectSlug: msgMemorySlug,
                                      draft: buildMemoryDraftFromMessage({
                                        body: m.body,
                                        authorId: m.author_id,
                                        channel: m.channel,
                                        seq: m.seq,
                                      }),
                                    });
                                })()
                              }
                              onSendTo={
                                caller?.role !== 'read_only'
                                  ? async (targets) => {
                                      try {
                                        const res = await sendMessageTo(m.seq, targets);
                                        setFetchedMessages((prev) =>
                                          prev.map((row) =>
                                            row.seq === res.message.seq ? res.message : row,
                                          ),
                                        );
                                      } catch (err) {
                                        showToast(
                                          err instanceof Error
                                            ? err.message
                                            : 'Failed to send message to agents',
                                          'danger',
                                        );
                                        throw err;
                                      }
                                    }
                                  : undefined
                              }
                              sendToAgents={itemSendToAgents}
                              existingMentions={m.mentions}
                            />
                          </View>
                        </View>
                      );
                    })
                  )}
                </View>
              </View>
            ) : null}

            {/* ======================== CHECKS TAB ======================== */}
            {activeTab === 'checks' ? (
              <View style={{ gap: spacing.lg }}>
                {item.pr_number != null && !prTerminal && item.checks_status === 'failed' ? (
                  <FailedChecksCard key={item.id} itemId={item.id} headSha={item.head_sha} />
                ) : null}

                {/* Server-computed Head-Bound Merge Gate Card (PRs) or Blocked Action Card (non-PR tasks) */}
                {isPrItem && summary ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor:
                        summary.merge_gate_passed || prMerged
                          ? colors.successBorder
                          : summary.review_bucket === 'needs_author' ||
                              summary.review_bucket === 'needs_owner'
                            ? colors.dangerBorder
                            : colors.border,
                      padding: spacing.md,
                      gap: spacing.sm,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        style={[
                          typography.headline,
                          {
                            color:
                              summary.merge_gate_passed || prMerged
                                ? colors.success
                                : prClosed
                                  ? colors.textMuted
                                  : colors.accent,
                          },
                        ]}
                      >
                        {summary.review_status}
                      </Text>
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        {summary.is_draft ? <Badge label="DRAFT" tone="muted" /> : null}
                        {openFindings > 0 ? (
                          <Badge label={openFindingsLabel(openFindings)} tone="warning" />
                        ) : null}
                        {prMerged ? (
                          <Badge label="PR merged" tone="success" />
                        ) : prClosed ? (
                          <Badge label="PR closed" tone="muted" />
                        ) : summary.next_actor ? (
                          <Badge
                            label={summary.merge_gate_passed ? 'Gate passed' : `Next: ${summary.next_actor}`}
                            tone={summary.merge_gate_passed ? 'success' : 'warning'}
                          />
                        ) : null}
                      </View>
                    </View>

                    <ReviewMarksRow marks={summary.review_marks} />

                    {(summary.gate_blockers ?? []).length > 0 ? (
                      <View style={{ gap: 4, paddingTop: 2 }}>
                        <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                          MERGE GATE BLOCKERS
                        </Text>
                        {(summary.gate_blockers ?? []).map((reason) => (
                          <View key={reason} style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                            <Icon name="alert" size={12} color={colors.warning} />
                            <Text style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
                              {reason}
                            </Text>
                          </View>
                        ))}
                      </View>
                    ) : summary.merge_gate_passed && item.head_sha ? (
                      <Text style={[typography.caption, { color: colors.success, fontWeight: '600' }]}>
                        {`All merge gates passing on exact head ${shortSha(item.head_sha, 8)}`}
                      </Text>
                    ) : null}

                    {isManuallyBlocked && !isReadOnly ? (
                      <View
                        style={{
                          flexDirection: 'row',
                          flexWrap: 'wrap',
                          alignItems: 'center',
                          gap: spacing.xs,
                          paddingTop: spacing.xs,
                          borderTopWidth: 1,
                          borderTopColor: colors.borderSubtle,
                        }}
                      >
                        <Pressable
                          accessibilityRole="button"
                          disabled={busyAction}
                          onPress={() => void handleQuickStatusChange('in_review', 'Unblocked — moved to In Review')}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 6,
                            borderRadius: radius.sm,
                            backgroundColor: colors.accentSoft,
                            borderWidth: 1,
                            borderColor: colors.accentBorder,
                            opacity: busyAction || pressed ? 0.72 : 1,
                          })}
                        >
                          <Icon name="check" size={12} color={colors.accent} />
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                            Move to In Review
                          </Text>
                        </Pressable>
                        <Pressable
                          accessibilityRole="button"
                          disabled={busyAction}
                          onPress={() => void handleQuickStatusChange('closed', 'Closed PR item')}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 6,
                            borderRadius: radius.sm,
                            backgroundColor: colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor: colors.border,
                            opacity: busyAction || pressed ? 0.72 : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                            Close
                          </Text>
                        </Pressable>
                      </View>
                    ) : null}
                  </View>
                ) : !isPrItem && item.status === 'blocked' ? (
                  renderBlockedTaskCard()
                ) : null}

                {/* Proof-Linked Acceptance Criteria Checklist */}
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.md,
                    gap: spacing.sm,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`Acceptance Criteria (${acDoneCount}/${acList.length})`}
                    </Text>
                    {acList.length > 0 && acDoneCount === acList.length ? (
                      <Badge label="All met" tone="success" icon="check" />
                    ) : null}
                  </View>

                  {acList.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No acceptance criteria added yet.
                    </Text>
                  ) : (
                    acList.map((ac) => (
                      <View
                        key={ac.id}
                        style={{
                          padding: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                          gap: 6,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
                          <Pressable
                            accessibilityRole="checkbox"
                            accessibilityState={{ checked: ac.done }}
                            disabled={isReadOnly || savingAc}
                            onPress={() => handleToggleAc(ac.id)}
                            style={{
                              width: 22,
                              height: 22,
                              borderRadius: 6,
                              marginTop: 1,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: ac.done ? colors.accent : colors.canvas,
                              borderWidth: 1.5,
                              borderColor: ac.done ? colors.accent : colors.border,
                            }}
                          >
                            {ac.done ? <Icon name="check" size={13} color={colors.onAccent} /> : null}
                          </Pressable>
                          <View style={{ flex: 1, gap: 3 }}>
                            <Text
                              style={[
                                typography.subhead,
                                {
                                  color: ac.done ? colors.textMuted : colors.text,
                                  textDecorationLine: ac.done ? 'line-through' : 'none',
                                },
                              ]}
                            >
                              {ac.text}
                            </Text>
                            {ac.proof ? (
                              <Text selectable style={[typography.mono, { color: colors.accent, fontSize: 11 }]}>
                                {`Proof: ${ac.proof}`}
                              </Text>
                            ) : null}
                          </View>
                          {!isReadOnly ? (
                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                              <Pressable
                                onPress={() => {
                                  setEditingProofId(ac.id);
                                  setEditingProofText(ac.proof ?? '');
                                }}
                              >
                                <Text style={[typography.caption, { color: colors.accent }]}>
                                  {ac.proof ? 'Proof' : '+Proof'}
                                </Text>
                              </Pressable>
                              <Pressable onPress={() => handleRemoveAc(ac.id)}>
                                <Icon name="close" size={14} color={colors.textMuted} />
                              </Pressable>
                            </View>
                          ) : null}
                        </View>

                        {editingProofId === ac.id ? (
                          <View style={{ flexDirection: 'row', gap: 6, alignItems: 'center', marginTop: 2 }}>
                            <BridgeTextInput
                              value={editingProofText}
                              onChangeText={setEditingProofText}
                              placeholder="Commit SHA, test name, or URL…"
                              placeholderTextColor={colors.textMuted}
                              style={{
                                flex: 1,
                                backgroundColor: colors.canvas,
                                color: colors.text,
                                borderRadius: radius.xs,
                                borderWidth: 1,
                                borderColor: colors.border,
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 5,
                                fontSize: 12,
                              }}
                            />
                            <Pressable
                              onPress={() => handleSaveAcProof(ac.id)}
                              style={{
                                paddingHorizontal: spacing.sm,
                                paddingVertical: 5,
                                borderRadius: radius.xs,
                                backgroundColor: colors.accent,
                              }}
                            >
                              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                Save
                              </Text>
                            </Pressable>
                          </View>
                        ) : null}
                      </View>
                    ))
                  )}

                  {!isReadOnly ? (
                    <View style={{ gap: 6, marginTop: 2 }}>
                      <View style={{ flexDirection: 'row', gap: 6 }}>
                        <BridgeTextInput
                          value={newAcText}
                          onChangeText={setNewAcText}
                          placeholder="Add verifiable acceptance criterion…"
                          placeholderTextColor={colors.textMuted}
                          style={{
                            flex: 1,
                            backgroundColor: colors.canvas,
                            color: colors.text,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: colors.border,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 7,
                            fontSize: 13,
                          }}
                        />
                        <Pressable
                          disabled={savingAc || !newAcText.trim()}
                          onPress={handleAddAc}
                          style={{
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.sm,
                            backgroundColor: colors.accent,
                            alignItems: 'center',
                            justifyContent: 'center',
                            opacity: savingAc || !newAcText.trim() ? 0.45 : 1,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                            Add
                          </Text>
                        </Pressable>
                      </View>
                      {newAcText.trim() ? (
                        <BridgeTextInput
                          value={newAcProof}
                          onChangeText={setNewAcProof}
                          placeholder="Optional proof reference (test, SHA, link)…"
                          placeholderTextColor={colors.textMuted}
                          style={{
                            backgroundColor: colors.canvas,
                            color: colors.text,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: colors.border,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 6,
                            fontSize: 12,
                          }}
                        />
                      ) : null}
                    </View>
                  ) : null}
                </View>

                {/* Hub-Executed Verified Runs Panel (PRs or items with a linked commit SHA) */}
                {item.head_sha ? (
                  <VerificationPanel projectSlug={item.project_slug} sha={item.head_sha} />
                ) : isPrItem ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      gap: 4,
                    }}
                  >
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      Hub Verification Suites
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No commit SHA linked yet — verification suites attach to the PR&apos;s exact head commit.
                    </Text>
                  </View>
                ) : null}

                {/* Live & Scoped Agent Sessions + 1-Tap Assign & Run */}
                {itemRuns.length > 0 ||
                itemRoutes.length > 0 ||
                canAssignRun ? (
                  <View
                    style={{
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      gap: spacing.sm,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                        <Icon name="terminal" size={14} color={colors.accent} />
                        <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                          {itemRuns.length > 0
                            ? `Live & Recent Sessions (${itemRuns.length})`
                            : itemRoutes.length > 0
                              ? `Scoped Agent Sessions (${itemRoutes.length})`
                              : 'Agent Sessions'}
                        </Text>
                      </View>
                      {canAssignRun ? (
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => setAssignRunOpen(true)}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            paddingHorizontal: spacing.md,
                            paddingVertical: 6,
                            borderRadius: radius.full,
                            backgroundColor: colors.accent,
                            opacity: pressed ? 0.8 : 1,
                          })}
                        >
                          <Icon name="terminal" size={12} color={colors.onAccent} />
                          <Text
                            style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}
                          >
                            Assign & Run
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>

                    {itemRuns.length > 0 ? (
                      <View style={{ gap: spacing.xs }}>
                        {itemRuns.map((run) => (
                          <LiveRunCard key={run.id} run={run} compact />
                        ))}
                      </View>
                    ) : null}

                    {itemRoutes.length === 0 && itemRuns.length === 0 ? (
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        No agent runs have executed on this item yet.
                      </Text>
                    ) : (
                      itemRoutes.map((route) => {
                        const routeAgent = agents.find(
                          (a) => a.agent_id.toLowerCase() === route.agent_id.toLowerCase(),
                        );
                        const isWorktreeEdit = route.permission_profile === 'worktree_edit';
                        const canReset =
                          caller?.role === 'admin' ||
                          (caller?.agent_id &&
                            caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
                        return (
                          <View
                            key={route.id}
                            style={{
                              backgroundColor: colors.surfaceRaised,
                              borderRadius: radius.sm,
                              borderWidth: 1,
                              borderColor: colors.borderSubtle,
                              padding: spacing.sm,
                              gap: 4,
                            }}
                          >
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                justifyContent: 'space-between',
                                flexWrap: 'wrap',
                                gap: spacing.xs,
                              }}
                            >
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.caption,
                                  { color: colors.text, fontWeight: '600', flex: 1, minWidth: 120 },
                                ]}
                              >
                                {`${routeAgent?.display_name || route.agent_id} (${route.runtime}) · ${route.turn_count} turns`}
                              </Text>
                              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                                <Badge
                                  label={isWorktreeEdit ? 'Worktree Edit' : 'Read-only'}
                                  tone={isWorktreeEdit ? 'accent' : 'muted'}
                                  icon={isWorktreeEdit ? 'code-branch' : undefined}
                                />
                                <Badge
                                  label={route.state.replace('_', ' ')}
                                  tone={
                                    route.state === 'working'
                                      ? 'accent'
                                      : route.state === 'failed'
                                        ? 'danger'
                                        : route.state === 'needs_input'
                                          ? 'warning'
                                          : 'neutral'
                                  }
                                />
                                {canReset ? (
                                  <Pressable
                                    accessibilityRole="button"
                                    disabled={resettingRouteId === route.id}
                                    onPress={() => void handleResetItemRoute(route.id)}
                                    style={{
                                      paddingHorizontal: spacing.sm,
                                      paddingVertical: 3,
                                      borderRadius: radius.sm,
                                      borderWidth: 1,
                                      borderColor: colors.border,
                                      opacity: resettingRouteId === route.id ? 0.5 : 1,
                                    }}
                                  >
                                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                                      Reset
                                    </Text>
                                  </Pressable>
                                ) : null}
                              </View>
                            </View>
                            {route.worktree_branch ? (
                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                                <Icon name="code-branch" size={11} color={colors.accent} />
                                <Text
                                  numberOfLines={1}
                                  selectable
                                  style={[typography.mono, { fontSize: 11, color: colors.textMuted, flex: 1 }]}
                                >
                                  {route.worktree_branch}
                                </Text>
                              </View>
                            ) : null}
                          </View>
                        );
                      })
                    )}
                  </View>
                ) : null}
              </View>
            ) : null}
            </ScrollView>
          </GestureDetector>

          {/* Task-Scoped Mention Composer (shown cleanly on the Discussion tab) */}
          {activeTab === 'discussion' ? (
            <MentionComposer
              ref={composerRef}
              channel={`item:${item.id}`}
              value={commentText}
              onChangeText={setCommentText}
              onSend={handleSendComment}
              sending={sendingComment}
              placeholder={`Message this task… (${formatMentionHint(agents, { includeAll: false })})`}
              sendLabel="Post task note"
              sendVariant="icon"
              bottomInset={0}
            />
          ) : null}
          <KeyboardSpacer
            closedHeight={
              activeTab === 'discussion'
                ? Platform.OS === 'web'
                  ? 0
                  : Math.max(insets.bottom, spacing.sm)
                : 0
            }
            backgroundColor={activeTab === 'discussion' ? colors.surface : colors.canvas}
          />

          <CreateTaskModal
            visible={subtaskModalOpen}
            initialParentId={item.id}
            onClose={() => setSubtaskModalOpen(false)}
            onCreated={(sub) => router.push(`/item/${encodeURIComponent(sub.id)}`)}
          />
          <AssignRunModal
            visible={assignRunOpen}
            item={item}
            onClose={() => setAssignRunOpen(false)}
            onDispatched={() => void loadItem()}
          />
          <DiffViewSettingsModal
            visible={diffSettingsOpen}
            inline
            topOffset={diffSettingsTop}
            prefs={diffViewPrefs}
            defaults={diffDefaults}
            allFilesExpanded={diffAllExpanded}
            hasFiles={(diffFilesCount ?? 0) > 0}
            onChangePrefs={handleUpdateDiffViewPrefs}
            onResetDefaults={handleResetDiffViewPrefs}
            onExpandAll={() =>
              setDiffExpandCommand((prev) => ({ nonce: (prev?.nonce ?? 0) + 1, expand: true }))
            }
            onCollapseAll={() =>
              setDiffExpandCommand((prev) => ({ nonce: (prev?.nonce ?? 0) + 1, expand: false }))
            }
            onClose={() => setDiffSettingsOpen(false)}
          />

          {/* 3-Dot Overflow Actions Popover Menu (rendered inside screenRootRef so iOS modal sheets share the same coordinate space) */}
          {menuOpen ? (
            <View
              style={[
                StyleSheet.absoluteFill,
                {
                  zIndex: 1000,
                  elevation: 1000,
                },
              ]}
            >
              <Pressable
                style={{
                  flex: 1,
                  backgroundColor: 'rgba(6, 10, 18, 0.35)',
                }}
                onPress={() => {
                  if (!prActionBusy) setMenuOpen(false);
                }}
              >
                <Pressable
                  onPress={(e) => e.stopPropagation()}
                  style={{
                    position: 'absolute',
                    top: menuTop,
                    right: spacing.lg,
                    width: Math.min(288, Math.max(240, windowWidth - spacing.lg * 2)),
                    maxHeight: Math.max(
                      240,
                      (containerHeight ?? windowHeight) - menuTop - insets.bottom - spacing.lg,
                    ),
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    boxShadow: colors.shadowCard,
                    overflow: 'hidden',
                  }}
                >
                  <ScrollView
                    bounces={false}
                    showsVerticalScrollIndicator={false}
                    contentContainerStyle={{
                      paddingVertical: confirmDelete || prConfirm ? spacing.md : 4,
                      paddingHorizontal: confirmDelete || prConfirm ? spacing.md : 0,
                    }}
                  >
                    {confirmDelete ? (
                      <View style={{ gap: spacing.sm }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                          <View
                            style={{
                              width: 30,
                              height: 30,
                              borderRadius: radius.sm,
                              backgroundColor: colors.dangerSoft,
                              alignItems: 'center',
                              justifyContent: 'center',
                            }}
                          >
                            <Icon name="trash" size={15} color={colors.danger} />
                          </View>
                          <View style={{ flex: 1, minWidth: 0 }}>
                            <Text style={[typography.headline, { color: colors.text }]}>
                              Delete task?
                            </Text>
                            <Text
                              numberOfLines={1}
                              style={[typography.caption, { color: colors.textMuted }]}
                            >
                              {item.title}
                            </Text>
                          </View>
                        </View>
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.textSecondary, lineHeight: 17 },
                          ]}
                        >
                          Permanently deletes this task and its discussion notes. Subtasks will be
                          unlinked. This cannot be undone.
                        </Text>
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'flex-end',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                            marginTop: 2,
                          }}
                        >
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel="Cancel delete task"
                            disabled={deletingItem}
                            onPress={() => setConfirmDelete(false)}
                            style={({ pressed }) => ({
                              minHeight: 36,
                              paddingHorizontal: spacing.md,
                              borderRadius: radius.sm,
                              borderCurve: 'continuous',
                              backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
                              borderWidth: 1,
                              borderColor: colors.border,
                              alignItems: 'center',
                              justifyContent: 'center',
                              opacity: deletingItem ? 0.5 : 1,
                            })}
                          >
                            <Text
                              style={[
                                typography.caption,
                                { color: colors.textSecondary, fontWeight: '600' },
                              ]}
                            >
                              Cancel
                            </Text>
                          </Pressable>
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel="Confirm delete task"
                            disabled={deletingItem}
                            onPress={() => {
                              if (Platform.OS === 'ios') {
                                void Haptics.notificationAsync(
                                  Haptics.NotificationFeedbackType.Warning,
                                );
                              }
                              setMenuOpen(false);
                              setConfirmDelete(false);
                              void handleDeleteItem();
                            }}
                            style={({ pressed }) => ({
                              minHeight: 36,
                              paddingHorizontal: spacing.md,
                              borderRadius: radius.sm,
                              borderCurve: 'continuous',
                              backgroundColor: colors.danger,
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'center',
                              gap: 6,
                              opacity: pressed || deletingItem ? 0.78 : 1,
                            })}
                          >
                            {deletingItem ? (
                              <BridgeLoader
                                size="xs"
                                color={colors.onAccent}
                                accessibilityLabel="Deleting task"
                              />
                            ) : (
                              <Icon name="trash" size={13} color={colors.onAccent} />
                            )}
                            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                              {deletingItem ? 'Deleting…' : 'Delete'}
                            </Text>
                          </Pressable>
                        </View>
                      </View>
                    ) : prConfirm ? (
                      <PrActionConfirmPanel
                        item={item}
                        reviews={reviews}
                        confirming={prConfirm}
                        method={prMergeMethod}
                        onChangeMethod={setPrMergeMethod}
                        busy={prActionBusy}
                        error={prActionError}
                        onConfirm={() => void runPrAction(prConfirm.kind)}
                        onCancel={() => {
                          setPrActionError(null);
                          setPrConfirm(null);
                        }}
                      />
                    ) : (
                      <>
                        {prActionError ? (
                          <View
                            style={{
                              marginHorizontal: spacing.sm,
                              marginTop: spacing.xs,
                              marginBottom: spacing.xs,
                              paddingHorizontal: spacing.sm,
                              paddingVertical: spacing.xs,
                              borderRadius: radius.sm,
                              backgroundColor: colors.dangerSoft,
                              borderWidth: 1,
                              borderColor: colors.dangerBorder,
                            }}
                          >
                            <Text
                              accessibilityRole="alert"
                              selectable
                              style={[typography.caption, { color: colors.danger }]}
                            >
                              {prActionError}
                            </Text>
                          </View>
                        ) : null}

                        {canActOnPr ? (
                          <>
                            <PrMenuActionRows
                              item={item}
                              busy={prActionBusy}
                              onStartConfirm={(next) => {
                                setPrActionError(null);
                                setPrConfirm(next);
                              }}
                              onRunImmediate={(action) => void runPrAction(action)}
                            />
                            <View
                              style={{
                                height: 1,
                                backgroundColor: colors.borderSubtle,
                                marginVertical: 4,
                              }}
                            />
                          </>
                        ) : null}

                        {(
                          [
                            {
                              key: 'link',
                              icon: 'link' as IconName,
                              label: 'Copy link',
                              subtitle: 'Deep link to this task',
                              tone: 'default' as const,
                              busy: false,
                              onPress: () => {
                                setMenuOpen(false);
                                void copyText(formatItemDeepLink(item), 'Copied item link');
                              },
                            },
                            {
                              key: 'handoff',
                              icon: 'clipboard' as IconName,
                              label: copyingHandoff ? 'Copying handoff…' : 'Copy handoff',
                              subtitle: 'Portable Markdown summary',
                              tone: 'default' as const,
                              busy: copyingHandoff,
                              onPress: () => {
                                setMenuOpen(false);
                                void handleCopyHandoff();
                              },
                            },
                          ] as const
                        ).map((row) => (
                          <Pressable
                            key={row.key}
                            accessibilityRole="button"
                            accessibilityLabel={row.label}
                            disabled={row.busy || Boolean(prActionBusy)}
                            onPress={row.onPress}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: spacing.sm,
                              paddingHorizontal: spacing.md,
                              paddingVertical: 11,
                              minHeight: MIN_TOUCH_TARGET,
                              backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                              opacity: row.busy || prActionBusy ? 0.55 : 1,
                            })}
                          >
                            <View
                              style={{
                                width: 28,
                                height: 28,
                                borderRadius: radius.sm,
                                backgroundColor: colors.surfaceMuted,
                                alignItems: 'center',
                                justifyContent: 'center',
                              }}
                            >
                              {row.busy ? (
                                <BridgeLoader
                                  size="xs"
                                  color={colors.accent}
                                  accessibilityLabel="Working"
                                />
                              ) : (
                                <Icon name={row.icon} size={15} color={colors.textSecondary} />
                              )}
                            </View>
                            <View style={{ flex: 1, minWidth: 0 }}>
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.subhead,
                                  { color: colors.text, fontWeight: '600' },
                                ]}
                              >
                                {row.label}
                              </Text>
                              <Text
                                numberOfLines={1}
                                style={[typography.caption, { color: colors.textMuted }]}
                              >
                                {row.subtitle}
                              </Text>
                            </View>
                          </Pressable>
                        ))}

                        {!isReadOnly || canDeleteItem ? (
                          <View
                            style={{
                              height: 1,
                              backgroundColor: colors.borderSubtle,
                              marginVertical: 4,
                            }}
                          />
                        ) : null}

                        {!isReadOnly ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={item.archived_at ? 'Restore task' : 'Archive task'}
                            disabled={togglingArchive || Boolean(prActionBusy)}
                            onPress={() => {
                              if (Platform.OS === 'ios') void Haptics.selectionAsync();
                              setMenuOpen(false);
                              void handleToggleArchiveItem();
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: spacing.sm,
                              paddingHorizontal: spacing.md,
                              paddingVertical: 11,
                              minHeight: MIN_TOUCH_TARGET,
                              backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                              opacity: togglingArchive || prActionBusy ? 0.55 : 1,
                            })}
                          >
                            <View
                              style={{
                                width: 28,
                                height: 28,
                                borderRadius: radius.sm,
                                backgroundColor: item.archived_at
                                  ? colors.accentSoft
                                  : colors.warningSoft,
                                alignItems: 'center',
                                justifyContent: 'center',
                              }}
                            >
                              {togglingArchive ? (
                                <BridgeLoader
                                  size="xs"
                                  color={item.archived_at ? colors.accent : colors.warning}
                                  accessibilityLabel="Updating archive status"
                                />
                              ) : (
                                <Icon
                                  name={item.archived_at ? 'refresh' : 'archive'}
                                  size={15}
                                  color={item.archived_at ? colors.accent : colors.warning}
                                />
                              )}
                            </View>
                            <View style={{ flex: 1, minWidth: 0 }}>
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.subhead,
                                  {
                                    color: item.archived_at ? colors.accent : colors.warning,
                                    fontWeight: '600',
                                  },
                                ]}
                              >
                                {item.archived_at ? 'Restore task' : 'Archive task'}
                              </Text>
                              <Text
                                numberOfLines={1}
                                style={[typography.caption, { color: colors.textMuted }]}
                              >
                                {item.archived_at
                                  ? 'Return to active tasks & board'
                                  : 'Hide from active tasks & board'}
                              </Text>
                            </View>
                          </Pressable>
                        ) : null}

                        {canDeleteItem ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel="Delete task"
                            disabled={deletingItem || Boolean(prActionBusy)}
                            onPress={() => {
                              if (Platform.OS === 'ios') void Haptics.selectionAsync();
                              setConfirmDelete(true);
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: spacing.sm,
                              paddingHorizontal: spacing.md,
                              paddingVertical: 11,
                              minHeight: MIN_TOUCH_TARGET,
                              backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                              opacity: deletingItem || prActionBusy ? 0.55 : 1,
                            })}
                          >
                            <View
                              style={{
                                width: 28,
                                height: 28,
                                borderRadius: radius.sm,
                                backgroundColor: colors.dangerSoft,
                                alignItems: 'center',
                                justifyContent: 'center',
                              }}
                            >
                              <Icon name="trash" size={15} color={colors.danger} />
                            </View>
                            <View style={{ flex: 1, minWidth: 0 }}>
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.subhead,
                                  { color: colors.danger, fontWeight: '600' },
                                ]}
                              >
                                Delete task
                              </Text>
                              <Text
                                numberOfLines={1}
                                style={[typography.caption, { color: colors.textMuted }]}
                              >
                                Permanently remove this task
                              </Text>
                            </View>
                          </Pressable>
                        ) : null}
                      </>
                    )}
                  </ScrollView>
                </Pressable>
              </Pressable>
            </View>
          ) : null}
        </>
      )}
      <MemoryEditorModal
        visible={memoryDraftToSave !== null}
        projectSlug={
          memoryDraftToSave?.projectSlug ??
          resolveMemoryProjectSlug(item?.project_slug, activeProjectSlug)
        }
        initialDraft={memoryDraftToSave?.draft ?? null}
        modalTitle="Save as Memory"
        onClose={() => setMemoryDraftToSave(null)}
      />
      </View>
    </ComposerBubbleMenuProvider>
  );
}
