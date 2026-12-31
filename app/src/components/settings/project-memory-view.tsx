import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import {
  BridgeFilterActiveTags,
  BridgeFilterDropdown,
  type BridgeFilterSection,
} from '@/components/bridge-filter-dropdown';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import {
  buildQuickRecallSwitchPatch,
  canApprovePinnedMemory,
  canImportMemories,
  canManageMemorySettings,
  canSwitchMemoryRecall,
  canWriteMemories,
  collectMemoryFacets,
  computePinnedBudgetMetrics,
  DEFAULT_MEMORY_SETTINGS,
  estimateMemoryItemTokens,
  extractStagedBudgetDecision,
  filterAndSortMemories,
  formatAutoCapturePolicyMeta,
  formatEmbeddingStatusDisplay,
  formatMemoryKindMeta,
  formatMemorySourceMeta,
  formatNeedsReviewReasonMeta,
  formatRecallModeMeta,
  formatRecallTelemetry,
  formatTokenCount,
  isRepoManagedMemory,
  isUnsupportedMemoriesError,
  MEMORY_RECALL_MODES,
  normalizeProjectMemoriesResponse,
  type MemoryFilterMode,
} from '@/lib/project-memory';
import { canPromoteMemoryToSkill, getPromotedSkillMeta } from '@/lib/skill-evals';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  MemoryRecallMode,
  PinnedBudgetResolutionAction,
  Project,
  ProjectMemoriesResponse,
  ProjectMemory,
} from '@/types/bridge';

import { MemoryEditorModal } from './memory-editor-modal';
import {
  MemoryPinnedOverflowModal,
  MemoryRecallTestModal,
  MemorySettingsModal,
  MemoryTransferModal,
  PromotePlaybookModal,
} from './project-memory-modals';
import { SettingsSectionCard } from './settings-primitives';

export function ProjectMemoryView({
  project,
  onBack,
}: {
  project: Project;
  onBack?: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, memoryRevision, bumpMemoryRevision, showToast } = useBridgeStore();

  const isAdmin = canManageMemorySettings(caller?.role);
  const canApprove = canApprovePinnedMemory(caller?.role);
  const canImport = canImportMemories(caller?.role);
  const canWrite = canWriteMemories(caller?.role);

  const [data, setData] = useState<ProjectMemoriesResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [unsupportedHub, setUnsupportedHub] = useState(false);
  const [warningsOpen, setWarningsOpen] = useState(false);

  const [query, setQuery] = useState('');
  const [modeFilter, setModeFilter] = useState<MemoryFilterMode>('all');
  const [kindFilter, setKindFilter] = useState<string>('all');
  const [conceptFilter, setConceptFilter] = useState<string>('all');

  const [editorOpen, setEditorOpen] = useState(false);
  const [editingMemory, setEditingMemory] = useState<ProjectMemory | null>(null);
  const [recallTestOpen, setRecallTestOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [transferOpen, setTransferOpen] = useState(false);
  const [overflowTarget, setOverflowTarget] = useState<ProjectMemory | null>(null);
  const [promoteTarget, setPromoteTarget] = useState<ProjectMemory | null>(null);

  const [reindexing, setReindexing] = useState(false);
  const [mutatingId, setMutatingId] = useState<string | null>(null);
  const loadSeqRef = useRef(0);
  const activeProjectSlugRef = useRef(project.slug);
  activeProjectSlugRef.current = project.slug;

  const loadMemories = useCallback(
    async (silent = false) => {
      const requestSlug = project.slug;
      if (activeProjectSlugRef.current !== requestSlug) return;
      const seq = loadSeqRef.current + 1;
      loadSeqRef.current = seq;
      if (!silent) setLoading(true);
      setLoadError(null);
      setUnsupportedHub(false);
      try {
        const raw = await api.listProjectMemories(requestSlug);
        if (loadSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
        setData(normalizeProjectMemoriesResponse(raw, requestSlug));
      } catch (err) {
        if (loadSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
        if (isUnsupportedMemoriesError(err)) {
          setUnsupportedHub(true);
          setData(null);
        } else {
          setLoadError(err instanceof Error ? err.message : 'Failed to load project memories');
        }
      } finally {
        if (loadSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
          setLoading(false);
        }
      }
    },
    [api, project.slug],
  );

  useEffect(() => {
    loadSeqRef.current += 1;
    setData(null);
    setLoadError(null);
    setUnsupportedHub(false);
    setQuery('');
    setModeFilter('all');
    setKindFilter('all');
    setConceptFilter('all');
    setWarningsOpen(false);
    setReindexing(false);
    setMutatingId(null);
    setEditorOpen(false);
    setEditingMemory(null);
    setRecallTestOpen(false);
    setSettingsOpen(false);
    setTransferOpen(false);
    setOverflowTarget(null);
    setPromoteTarget(null);
  }, [project.slug]);

  useEffect(() => {
    void loadMemories(false);
  }, [loadMemories]);

  // Auto-refresh cleanly when SSE memory_updated / memory_deleted bumps memoryRevision
  const prevRevisionRef = useRef(memoryRevision);
  useEffect(() => {
    if (prevRevisionRef.current === memoryRevision) return;
    prevRevisionRef.current = memoryRevision;
    void loadMemories(true);
  }, [memoryRevision, loadMemories]);

  const memories = useMemo(() => data?.memories ?? [], [data]);
  const facets = useMemo(() => collectMemoryFacets(memories), [memories]);

  const filteredMemories = useMemo(
    () =>
      filterAndSortMemories(memories, {
        mode: modeFilter,
        kind: kindFilter,
        concept: conceptFilter,
        query,
      }),
    [memories, modeFilter, kindFilter, conceptFilter, query],
  );

  const needsReviewMemories = useMemo(
    () => memories.filter((m) => m.confidence === 'needs_review'),
    [memories],
  );

  const activePinnedMemories = useMemo(
    () => memories.filter((m) => m.recall === 'pinned' && m.confidence !== 'needs_review'),
    [memories],
  );

  const budgetMetrics = useMemo(
    () =>
      computePinnedBudgetMetrics(
        data?.pinned_chars_used ?? 0,
        data?.settings.pinned_char_budget ?? DEFAULT_MEMORY_SETTINGS.pinned_char_budget,
        {
          pinnedTokenCount: data?.pinned_token_count,
          pinnedTokenBudget: data?.pinned_token_budget,
        },
      ),
    [
      data?.pinned_chars_used,
      data?.pinned_token_budget,
      data?.pinned_token_count,
      data?.settings.pinned_char_budget,
    ],
  );

  const autoCaptureMeta = useMemo(
    () => formatAutoCapturePolicyMeta(data?.settings.auto_capture_policy),
    [data?.settings.auto_capture_policy],
  );

  const embeddingDisplay = useMemo(
    () => formatEmbeddingStatusDisplay(data?.embedding_status),
    [data?.embedding_status],
  );

  const filterSections = useMemo<BridgeFilterSection[]>(() => {
    const sections: BridgeFilterSection[] = [
      {
        id: 'mode',
        label: 'Recall Mode',
        selected: [modeFilter],
        defaultValue: ['all'],
        options: [
          { id: 'all', label: 'All memories', count: facets.modes.all, icon: 'layers', tone: 'neutral' },
          { id: 'pinned', label: 'Pinned', count: facets.modes.pinned, icon: 'pin', tone: 'accent' },
          { id: 'ambient', label: 'Ambient', count: facets.modes.ambient, icon: 'sparkles', tone: 'success' },
          { id: 'indexed', label: 'Indexed', count: facets.modes.indexed, icon: 'layers', tone: 'neutral' },
          { id: 'hidden', label: 'Hidden', count: facets.modes.hidden, icon: 'archive', tone: 'neutral' },
          {
            id: 'needs_review',
            label: 'Needs Review',
            count: facets.modes.needs_review,
            icon: 'alert',
            tone: 'warning',
          },
        ],
        onChange: (next) => setModeFilter((next[0] as MemoryFilterMode) || 'all'),
      },
      {
        id: 'kind',
        label: 'Kind',
        selected: [kindFilter],
        defaultValue: ['all'],
        options: [
          { id: 'all', label: 'All kinds', count: memories.length },
          ...facets.kinds.map((k) => {
            const km = formatMemoryKindMeta(k.id);
            return {
              id: k.id,
              label: k.label,
              count: k.count,
              icon: km.icon,
              tone: km.tone === 'muted' ? ('neutral' as const) : km.tone,
            };
          }),
        ],
        onChange: (next) => setKindFilter(next[0] || 'all'),
      },
    ];
    if (facets.concepts.length > 0) {
      sections.push({
        id: 'concept',
        label: 'Concept',
        selected: [conceptFilter],
        defaultValue: ['all'],
        options: [
          { id: 'all', label: 'All concepts', count: memories.length },
          ...facets.concepts.map((c) => ({ id: c.id, label: c.label, count: c.count })),
        ],
        onChange: (next) => setConceptFilter(next[0] || 'all'),
      });
    }
    return sections;
  }, [conceptFilter, facets, kindFilter, memories.length, modeFilter]);

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const handleQuickRecallSwitch = async (memory: ProjectMemory, nextMode: MemoryRecallMode) => {
    if (mutatingId) return;
    if (!canSwitchMemoryRecall(caller, memory, nextMode)) {
      if (nextMode === 'pinned' && canSwitchMemoryRecall(caller, memory)) {
        showToast('Only admins can pin memories', 'warning');
      }
      return;
    }
    const needsReviewConfirm =
      canApprove && !isRepoManagedMemory(memory) && memory.confidence === 'needs_review';
    if (memory.recall === nextMode && !needsReviewConfirm) return;
    const requestSlug = project.slug;
    triggerHaptic();
    setMutatingId(memory.id);
    try {
      const patch = buildQuickRecallSwitchPatch(memory, nextMode, canApprove);
      const saved = await api.updateProjectMemory(memory.id, patch);
      const staged = extractStagedBudgetDecision(saved);
      bumpMemoryRevision();
      if (activeProjectSlugRef.current !== requestSlug) return;
      if (staged) {
        showToast('Pinned budget full — Needs You Decision Card raised', 'warning');
      }
      await loadMemories(true);
    } catch (err) {
      if (activeProjectSlugRef.current === requestSlug) {
        const staged = extractStagedBudgetDecision(err);
        if (staged) {
          bumpMemoryRevision();
          showToast('Pinned budget full — Needs You Decision Card raised', 'warning');
          await loadMemories(true);
        } else {
          showToast(err instanceof Error ? err.message : 'Failed to update recall mode', 'danger');
        }
      }
    } finally {
      if (activeProjectSlugRef.current === requestSlug) {
        setMutatingId(null);
      }
    }
  };

  const handleReviewDecision = async (
    memory: ProjectMemory,
    action: 'approve_pin' | 'approve_ambient' | 'keep_ambient' | 'dismiss',
  ) => {
    if (!canApprove || mutatingId) return;
    const requestSlug = project.slug;
    triggerHaptic();
    setMutatingId(memory.id);
    try {
      if (action === 'approve_pin') {
        const saved = await api.updateProjectMemory(memory.id, {
          approve_pin: true,
          recall: 'pinned',
          confidence: 'confirmed',
        });
        const staged = extractStagedBudgetDecision(saved);
        if (activeProjectSlugRef.current === requestSlug) {
          showToast(
            staged
              ? 'Pinned budget full — use Resolve Overflow… or the Needs You Decision Card'
              : `Approved & pinned "${memory.title}"`,
            staged ? 'warning' : 'success',
          );
        }
      } else if (action === 'approve_ambient') {
        await api.updateProjectMemory(memory.id, {
          recall: 'ambient',
          confidence: 'confirmed',
        });
        if (activeProjectSlugRef.current === requestSlug) {
          showToast(`Approved "${memory.title}"`, 'success');
        }
      } else if (action === 'keep_ambient') {
        await api.updateProjectMemory(memory.id, {
          approve_pin: false,
          recall: 'ambient',
          confidence: 'confirmed',
        });
        if (activeProjectSlugRef.current === requestSlug) {
          showToast(`Kept "${memory.title}" as Ambient`, 'info');
        }
      } else {
        await api.updateProjectMemory(memory.id, {
          approve_pin: false,
          recall: 'hidden',
          confidence: 'confirmed',
        });
        if (activeProjectSlugRef.current === requestSlug) {
          showToast(`Dismissed "${memory.title}"`, 'info');
        }
      }
      bumpMemoryRevision();
      if (activeProjectSlugRef.current !== requestSlug) return;
      await loadMemories(true);
    } catch (err) {
      if (activeProjectSlugRef.current === requestSlug) {
        const staged = extractStagedBudgetDecision(err);
        if (staged) {
          bumpMemoryRevision();
          showToast(
            'Pinned budget full — use Resolve Overflow… or the Needs You Decision Card',
            'warning',
          );
          await loadMemories(true);
        } else {
          showToast(err instanceof Error ? err.message : 'Failed to update review status', 'danger');
        }
      }
    } finally {
      if (activeProjectSlugRef.current === requestSlug) {
        setMutatingId(null);
      }
    }
  };

  const handleOverflowQuickResolve = async (
    memory: ProjectMemory,
    action: Extract<PinnedBudgetResolutionAction, 'keep_ambient' | 'discard'>,
  ) => {
    if (!canApprove || mutatingId) return;
    const requestSlug = project.slug;
    triggerHaptic();
    setMutatingId(memory.id);
    try {
      const res = await api.resolvePinnedBudgetOverflow(requestSlug, {
        memory_id: memory.id,
        action,
      });
      bumpMemoryRevision();
      if (activeProjectSlugRef.current !== requestSlug) return;
      const fallback =
        action === 'keep_ambient'
          ? `Kept "${memory.title}" as Ambient`
          : `Discarded "${memory.title}"`;
      showToast(res?.note?.trim() || fallback, action === 'discard' ? 'info' : 'success');
      await loadMemories(true);
    } catch (err) {
      if (activeProjectSlugRef.current === requestSlug) {
        showToast(err instanceof Error ? err.message : 'Failed to resolve overflow', 'danger');
      }
    } finally {
      if (activeProjectSlugRef.current === requestSlug) {
        setMutatingId(null);
      }
    }
  };

  const handleReindex = async () => {
    if (!isAdmin || reindexing) return;
    const requestSlug = project.slug;
    triggerHaptic();
    setReindexing(true);
    try {
      const res = await api.reindexProjectMemories(requestSlug);
      bumpMemoryRevision();
      if (activeProjectSlugRef.current !== requestSlug) return;
      const count = res.embedded ?? res.embedding_status?.embedded_count;
      showToast(
        count != null ? `Re-indexed ${count} project memories` : 'Memory re-index complete',
        'success',
      );
      await loadMemories(true);
    } catch (err) {
      if (activeProjectSlugRef.current === requestSlug) {
        showToast(err instanceof Error ? err.message : 'Re-index failed', 'danger');
      }
    } finally {
      if (activeProjectSlugRef.current === requestSlug) {
        setReindexing(false);
      }
    }
  };

  const openNewMemory = () => {
    if (!canWrite) return;
    triggerHaptic();
    setEditingMemory(null);
    setEditorOpen(true);
  };

  const openEditMemory = (mem: ProjectMemory) => {
    triggerHaptic();
    setEditingMemory(mem);
    setEditorOpen(true);
  };

  const warnings = data?.warnings ?? [];
  const budgetBarWidthPct = `${Math.min(100, Math.max(0, budgetMetrics.percent))}%` as const;
  const budgetColor =
    budgetMetrics.level === 'overflow'
      ? colors.danger
      : budgetMetrics.level === 'warning'
        ? colors.warning
        : colors.accent;

  return (
    <View style={{ gap: spacing.md }}>
      {/* Top Navigation / Action Row */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        {onBack ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Back to ${project.name}`}
            onPress={onBack}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: MIN_TOUCH_TARGET,
              paddingRight: spacing.md,
              opacity: pressed ? 0.7 : 1,
            })}
          >
            <Icon name="chevron-left" size={18} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.accent }]}>{project.name}</Text>
          </Pressable>
        ) : (
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Icon name="layers" size={16} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>{project.name}</Text>
            <Badge label="Project Memory" tone="accent" />
          </View>
        )}

        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh memories"
            disabled={loading}
            onPress={() => void loadMemories(false)}
            style={({ pressed }) => ({
              minHeight: 34,
              paddingHorizontal: spacing.sm + 2,
              borderRadius: radius.sm,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surface,
              opacity: loading ? 0.55 : pressed ? 0.78 : 1,
            })}
          >
            {loading ? (
              <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refreshing memories" />
            ) : (
              <Icon name="refresh" size={13} color={colors.textSecondary} />
            )}
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Refresh
            </Text>
          </Pressable>

          {canWrite && !unsupportedHub ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="New memory"
              onPress={openNewMemory}
              style={({ pressed }) => ({
                minHeight: 34,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                backgroundColor: colors.accent,
                opacity: pressed ? 0.82 : 1,
              })}
            >
              <Icon name="plus" size={14} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                New
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>

      {/* Older hub fallback notice */}
      {unsupportedHub ? (
        <SettingsSectionCard>
          <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
            <Icon name="info" size={16} color={colors.warning} />
            <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
              <Text style={[typography.headline, { color: colors.text }]}>
                Project Memory requires a newer Hub
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                This Bridge Hub returned 404 for the project memories API. Upgrade the Hub server to enable pinned rules, hybrid semantic recall, and open-knowledge .md sync.
              </Text>
            </View>
          </View>
        </SettingsSectionCard>
      ) : null}

      {!unsupportedHub ? (
        <>
          {/* Health & Budget Header Card */}
          <SettingsSectionCard>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap', flex: 1, minWidth: 160 }}>
                <Icon name="sparkles" size={16} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.text }]}>Project Memory</Text>
                {data?.repo_ref ? (
                  <Badge
                    label={
                      data.repo_commit_sha
                        ? `${data.repo_ref} · ${data.repo_commit_sha.slice(0, 7)}`
                        : data.repo_ref
                    }
                    tone="neutral"
                    icon="code-branch"
                  />
                ) : null}
              </View>

              {/* Embedding Provider Health Pill + Admin Re-index */}
              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                <Badge
                  label={embeddingDisplay.label}
                  tone={embeddingDisplay.tone}
                  icon={embeddingDisplay.icon}
                />
                {isAdmin ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Re-index project memories"
                    disabled={reindexing}
                    onPress={() => void handleReindex()}
                    style={({ pressed }) => ({
                      minHeight: 28,
                      paddingHorizontal: spacing.sm,
                      borderRadius: radius.full,
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      opacity: reindexing ? 0.55 : pressed ? 0.78 : 1,
                    })}
                  >
                    {reindexing ? (
                      <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Re-indexing memories" />
                    ) : (
                      <Icon name="refresh" size={11} color={colors.textSecondary} />
                    )}
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600', fontSize: 11.5 }]}>
                      Re-index
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </View>

            {/* Mode Breakdown Strip */}
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {MEMORY_RECALL_MODES.map((m) => {
                const meta = formatRecallModeMeta(m);
                const count = data?.counts?.[m] ?? facets.modes[m];
                const active = modeFilter === m;
                return (
                  <Pressable
                    key={m}
                    accessibilityRole="button"
                    onPress={() => setModeFilter(active ? 'all' : m)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : colors.border,
                      backgroundColor: active
                        ? colors.accentSoft
                        : pressed
                          ? colors.surfaceRaised
                          : colors.canvas,
                    })}
                  >
                    <Icon
                      name={meta.icon}
                      size={12}
                      color={active ? colors.accent : colors.textSecondary}
                    />
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '600',
                        },
                      ]}
                    >
                      {`${meta.label} · ${count}`}
                    </Text>
                  </Pressable>
                );
              })}
            </View>

            {/* Pinned Token Budget Meter */}
            <View style={{ gap: 5 }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Pinned token budget
                  </Text>
                  <Badge
                    label={`Auto-capture · ${autoCaptureMeta.shortLabel}`}
                    tone={autoCaptureMeta.tone}
                    icon={autoCaptureMeta.icon}
                  />
                </View>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      color:
                        budgetMetrics.level === 'overflow'
                          ? colors.danger
                          : budgetMetrics.level === 'warning'
                            ? colors.warning
                            : colors.text,
                      fontWeight: '700',
                    },
                  ]}
                >
                  {budgetMetrics.tokenLabel}
                </Text>
              </View>
              <View
                style={{
                  height: 7,
                  borderRadius: radius.full,
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                  overflow: 'hidden',
                }}
              >
                <View
                  style={{
                    height: '100%',
                    width: budgetBarWidthPct,
                    backgroundColor: budgetColor,
                    borderRadius: radius.full,
                  }}
                />
              </View>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted, fontSize: 11.5 }]}>
                  {budgetMetrics.charLabel}
                </Text>
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted, fontSize: 11.5 }]}>
                  {budgetMetrics.compactTokenLabel}
                </Text>
              </View>
              {budgetMetrics.level === 'overflow' ? (
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    gap: 6,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                  }}
                >
                  <Icon name="alert" size={13} color={colors.danger} />
                  <Text style={[typography.caption, { color: colors.danger, flex: 1, lineHeight: 16 }]}>
                    Pinned memories exceed the token budget — evict or compact pinned items, or move lower-priority rules to Ambient.
                  </Text>
                </View>
              ) : budgetMetrics.level === 'warning' ? (
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    gap: 6,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.warningSoft,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                  }}
                >
                  <Icon name="alert" size={13} color={colors.warning} />
                  <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 16 }]}>
                    Approaching the pinned token cap ({budgetMetrics.percent}%) — new pinned rules that exceed the budget will raise a Needs You Decision Card.
                  </Text>
                </View>
              ) : null}
            </View>

            {/* Action Toolbar: Test Recall, Settings (admin), Export / Import .md */}
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Test Memory Recall"
                onPress={() => {
                  triggerHaptic();
                  setRecallTestOpen(true);
                }}
                style={({ pressed }) => ({
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 4,
                  borderRadius: radius.sm,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.accentSoft,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon name="search" size={13} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Test Recall
                </Text>
              </Pressable>

              {isAdmin ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Open Memory Settings"
                  onPress={() => {
                    triggerHaptic();
                    setSettingsOpen(true);
                  }}
                  style={({ pressed }) => ({
                    minHeight: 34,
                    paddingHorizontal: spacing.sm + 4,
                    borderRadius: radius.sm,
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Icon name="settings" size={13} color={colors.textSecondary} />
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    Settings
                  </Text>
                </Pressable>
              ) : null}

              <Pressable
                accessibilityRole="button"
                accessibilityLabel={
                  canImport ? 'Export or Import Markdown memories' : 'Export Markdown memories'
                }
                onPress={() => {
                  triggerHaptic();
                  setTransferOpen(true);
                }}
                style={({ pressed }) => ({
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 4,
                  borderRadius: radius.sm,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon name="file" size={13} color={colors.textSecondary} />
                <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                  {canImport ? 'Export / Import .md' : 'Export .md'}
                </Text>
              </Pressable>
            </View>
          </SettingsSectionCard>

          {/* Needs Review Quick-Approve Strip (Admin Governance for Agent-Proposed Pinned Rules) */}
          {needsReviewMemories.length > 0 ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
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
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 160 }}>
                  <Icon name="alert" size={15} color={colors.warning} />
                  <Text style={[typography.subhead, { color: colors.warning, fontWeight: '700' }]}>
                    {`${needsReviewMemories.length} ${needsReviewMemories.length === 1 ? 'memory needs' : 'memories need'} review`}
                  </Text>
                </View>
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  {canApprove
                    ? 'Resolve budget blocks, auto-captures, and pin requests'
                    : 'Waiting on an admin to review'}
                </Text>
              </View>

              {needsReviewMemories.map((mem) => {
                const busy = mutatingId === mem.id;
                const reviewMeta = formatNeedsReviewReasonMeta(mem);
                const kindMeta = formatMemoryKindMeta(mem.kind);
                const estTokens = estimateMemoryItemTokens(mem);
                return (
                  <View
                    key={mem.id}
                    style={{
                      padding: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor:
                        reviewMeta.reason === 'pinned_budget_blocked'
                          ? colors.dangerBorder
                          : colors.border,
                      gap: spacing.xs,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {mem.title}
                      </Text>
                      <Badge
                        label={reviewMeta.badgeLabel}
                        tone={reviewMeta.tone}
                        icon={reviewMeta.icon}
                      />
                      <Badge label={kindMeta.label} tone={kindMeta.tone} icon={kindMeta.icon} />
                      {reviewMeta.reason === 'pinned_budget_blocked' ? (
                        <Badge label={formatTokenCount(estTokens)} tone="muted" mono />
                      ) : null}
                      {mem.author_id ? (
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`by @${mem.author_id}`}
                        </Text>
                      ) : null}
                    </View>
                    <Text
                      style={[
                        typography.caption,
                        {
                          color:
                            reviewMeta.reason === 'pinned_budget_blocked'
                              ? colors.danger
                              : reviewMeta.reason === 'auto_captured'
                                ? colors.accent
                                : colors.warning,
                          fontWeight: '600',
                        },
                      ]}
                    >
                      {reviewMeta.label}
                    </Text>
                    <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                      {mem.body}
                    </Text>
                    {canApprove ? (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, paddingTop: 2 }}>
                        {reviewMeta.reason === 'pinned_budget_blocked' ? (
                          <>
                            <Pressable
                              accessibilityRole="button"
                              accessibilityLabel={`Resolve overflow for ${mem.title}`}
                              disabled={busy}
                              onPress={() => {
                                triggerHaptic();
                                setOverflowTarget(mem);
                              }}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                backgroundColor: colors.danger,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Icon name="pin" size={12} color={colors.onAccent} />
                              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                Resolve Overflow…
                              </Text>
                            </Pressable>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleOverflowQuickResolve(mem, 'keep_ambient')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                justifyContent: 'center',
                                borderWidth: 1,
                                borderColor: colors.successBorder,
                                backgroundColor: colors.successSoft,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                                Keep Ambient
                              </Text>
                            </Pressable>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleOverflowQuickResolve(mem, 'discard')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                justifyContent: 'center',
                                borderWidth: 1,
                                borderColor: colors.border,
                                backgroundColor: colors.canvas,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                Discard
                              </Text>
                            </Pressable>
                          </>
                        ) : reviewMeta.reason === 'auto_captured' ? (
                          <>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleReviewDecision(mem, 'approve_ambient')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                backgroundColor: colors.accent,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Icon name="check" size={12} color={colors.onAccent} />
                              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                Approve
                              </Text>
                            </Pressable>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleReviewDecision(mem, 'dismiss')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                justifyContent: 'center',
                                borderWidth: 1,
                                borderColor: colors.border,
                                backgroundColor: colors.canvas,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                Dismiss
                              </Text>
                            </Pressable>
                          </>
                        ) : (
                          <>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleReviewDecision(mem, 'approve_pin')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                backgroundColor: colors.accent,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Icon name="pin" size={12} color={colors.onAccent} />
                              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                Approve &amp; Pin
                              </Text>
                            </Pressable>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleReviewDecision(mem, 'keep_ambient')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                justifyContent: 'center',
                                borderWidth: 1,
                                borderColor: colors.successBorder,
                                backgroundColor: colors.successSoft,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                                Keep Ambient
                              </Text>
                            </Pressable>
                            <Pressable
                              accessibilityRole="button"
                              disabled={busy}
                              onPress={() => void handleReviewDecision(mem, 'dismiss')}
                              style={({ pressed }) => ({
                                minHeight: 32,
                                paddingHorizontal: spacing.sm + 4,
                                borderRadius: radius.sm,
                                justifyContent: 'center',
                                borderWidth: 1,
                                borderColor: colors.border,
                                backgroundColor: colors.canvas,
                                opacity: busy ? 0.5 : pressed ? 0.82 : 1,
                              })}
                            >
                              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                Dismiss
                              </Text>
                            </Pressable>
                          </>
                        )}
                      </View>
                    ) : null}
                  </View>
                );
              })}
            </View>
          ) : null}

          {/* Non-fatal Repo Errors & Warnings */}
          {data?.repo_error ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'flex-start',
                gap: spacing.xs,
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <Icon name="alert" size={15} color={colors.warning} />
              <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
                {`Default-branch repo memories unavailable: ${data.repo_error}`}
              </Text>
            </View>
          ) : null}

          {warnings.length > 0 ? (
            <SettingsSectionCard>
              <Pressable
                accessibilityRole="button"
                onPress={() => setWarningsOpen((v) => !v)}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                  <Icon name="alert" size={14} color={colors.warning} />
                  <Text style={[typography.subhead, { color: colors.warning, fontWeight: '600' }]}>
                    {`${warnings.length} memory ${warnings.length === 1 ? 'warning' : 'warnings'}`}
                  </Text>
                </View>
                <Icon
                  name={warningsOpen ? 'chevron-up' : 'chevron-down'}
                  size={15}
                  color={colors.warning}
                />
              </Pressable>
              {warningsOpen ? (
                <View style={{ gap: 4 }}>
                  {warnings.map((w, idx) => (
                    <Text
                      key={`${idx}-${w}`}
                      selectable
                      style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5, lineHeight: 16 }]}
                    >
                      {`• ${w}`}
                    </Text>
                  ))}
                </View>
              ) : null}
            </SettingsSectionCard>
          ) : null}

          {/* Standardized Search + BridgeFilterDropdown Bar */}
          <SettingsSectionCard>
            <View style={{ gap: spacing.sm }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs + 2,
                  backgroundColor: colors.canvas,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: query.trim() ? colors.accentBorder : colors.border,
                  paddingLeft: spacing.md,
                  paddingRight: spacing.xs + 2,
                  minHeight: 38,
                }}
              >
                <Icon name="search" size={15} color={colors.textMuted} />
                <BridgeTextInput
                  value={query}
                  onChangeText={setQuery}
                  placeholder="Search title, body, concepts, or triggers…"
                  placeholderTextColor={colors.textMuted}
                  autoCorrect={false}
                  autoCapitalize="none"
                  returnKeyType="search"
                  style={{
                    flex: 1,
                    alignSelf: 'stretch',
                    color: colors.text,
                    fontSize: 14,
                    paddingVertical: 0,
                    minWidth: 0,
                  }}
                />
                {query.length > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Clear memory search"
                    onPress={() => setQuery('')}
                    hitSlop={8}
                    style={{
                      width: 24,
                      height: 24,
                      borderRadius: radius.full,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: colors.neutralSoft,
                    }}
                  >
                    <Icon name="close" size={12} color={colors.textSecondary} />
                  </Pressable>
                ) : null}
              </View>

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <BridgeFilterDropdown sections={filterSections} align="left" compact />
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    { color: colors.textMuted },
                  ]}
                >
                  {filteredMemories.length === memories.length
                    ? `${memories.length} ${memories.length === 1 ? 'memory' : 'memories'}`
                    : `${filteredMemories.length} of ${memories.length}`}
                </Text>
              </View>

              <BridgeFilterActiveTags sections={filterSections} />
            </View>
          </SettingsSectionCard>

          {/* Load Error / Loading / Empty / Cards */}
          {loadError ? (
            <SettingsSectionCard>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.subhead, { color: colors.danger, flex: 1 }]}>
                  {loadError}
                </Text>
              </View>
            </SettingsSectionCard>
          ) : loading && !data ? (
            <View style={{ paddingVertical: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
              <BridgeLoader size="md" tone="accent" accessibilityLabel="Loading project memories" />
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Loading project memories…
              </Text>
            </View>
          ) : filteredMemories.length === 0 ? (
            <SettingsSectionCard>
              <View style={{ alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.md }}>
                <Icon name="layers" size={24} color={colors.textMuted} />
                <Text style={[typography.headline, { color: colors.text }]}>
                  {memories.length === 0 ? 'No project memories yet' : 'No memories match filters'}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textMuted, textAlign: 'center', maxWidth: 340, lineHeight: 17 },
                  ]}
                >
                  {memories.length === 0
                    ? 'Save project rules, architecture decisions, and gotchas here—or use "Save as Memory…" from any chat message.'
                    : 'Try clearing search or filter selections to see all project memories.'}
                </Text>
              </View>
            </SettingsSectionCard>
          ) : (
            <View style={{ gap: spacing.sm }}>
              {filteredMemories.map((mem) => {
                const modeMeta = formatRecallModeMeta(mem.recall);
                const sourceMeta = formatMemorySourceMeta(mem.source);
                const kindMeta = formatMemoryKindMeta(mem.kind);
                const reviewMeta =
                  mem.confidence === 'needs_review' ? formatNeedsReviewReasonMeta(mem) : null;
                const busy = mutatingId === mem.id;
                const telemetry = formatRecallTelemetry(
                  mem.recall_count,
                  mem.last_recalled_at,
                  formatRelativeTime,
                );
                const itemTokens = estimateMemoryItemTokens(mem);
                const promotedMeta = getPromotedSkillMeta(mem);
                const canPromote = canPromoteMemoryToSkill(mem, caller);

                return (
                  <Pressable
                    key={mem.id}
                    accessibilityRole="button"
                    accessibilityLabel={`Open memory ${mem.title}`}
                    onPress={() => openEditMemory(mem)}
                    style={({ pressed }) => ({
                      backgroundColor: colors.surface,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor:
                        reviewMeta?.reason === 'pinned_budget_blocked'
                          ? colors.dangerBorder
                          : mem.confidence === 'needs_review'
                            ? colors.warningBorder
                            : mem.recall === 'pinned'
                              ? colors.accentBorder
                              : colors.border,
                      padding: spacing.md,
                      gap: spacing.xs + 2,
                      opacity: pressed ? 0.88 : mem.recall === 'hidden' ? 0.72 : 1,
                    })}
                  >
                    {/* Card Header: Title + Kind + Source + Confidence */}
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'flex-start',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 6,
                          flex: 1,
                          minWidth: 160,
                        }}
                      >
                        <Text
                          style={[
                            typography.headline,
                            { color: colors.text, fontSize: 15, flexShrink: 1 },
                          ]}
                        >
                          {mem.title}
                        </Text>
                        <Badge label={kindMeta.label} tone={kindMeta.tone} icon={kindMeta.icon} />
                        <Badge label={sourceMeta.label} tone={sourceMeta.tone} icon={sourceMeta.icon} />
                        {reviewMeta ? (
                          <Badge
                            label={reviewMeta.badgeLabel}
                            tone={reviewMeta.tone}
                            icon={reviewMeta.icon}
                          />
                        ) : null}
                        {promotedMeta.promoted ? (
                          <Badge label="Promoted" tone="success" icon="sparkles" />
                        ) : null}
                      </View>
                      <Icon name="chevron-right" size={15} color={colors.textMuted} />
                    </View>

                    {/* Body Preview */}
                    <Text
                      numberOfLines={3}
                      style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}
                    >
                      {mem.body}
                    </Text>

                    {/* Concepts + Agent Scope + Turn Modes */}
                    {(mem.concepts.length > 0 ||
                      mem.scope.agents.length > 0 ||
                      mem.scope.modes.length > 0 ||
                      mem.repo_path) ? (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                        {mem.scope.agents.length > 0 ? (
                          <Badge
                            label={
                              mem.scope.agents.length === 1
                                ? `@${mem.scope.agents[0]}`
                                : `${mem.scope.agents.length} agents`
                            }
                            tone="accent"
                            icon="user"
                          />
                        ) : null}
                        {mem.concepts.slice(0, 6).map((c) => (
                          <Badge key={c} label={`#${c}`} tone="muted" mono />
                        ))}
                        {mem.concepts.length > 6 ? (
                          <Badge label={`+${mem.concepts.length - 6}`} tone="muted" />
                        ) : null}
                      </View>
                    ) : null}

                    {mem.repo_path ? (
                      <Text
                        numberOfLines={1}
                        style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}
                      >
                        {mem.repo_path}
                      </Text>
                    ) : null}

                    {/* Footer: Recall Telemetry + 1-Tap Recall Mode Switcher */}
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                        paddingTop: spacing.xs,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.textMuted, fontSize: 11.5 },
                          ]}
                        >
                          {telemetry}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
                          {`· P${mem.priority}`}
                        </Text>
                        {mem.recall === 'pinned' || reviewMeta?.reason === 'pinned_budget_blocked' ? (
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textMuted, fontSize: 11.5 },
                            ]}
                          >
                            {`· ${formatTokenCount(itemTokens)}`}
                          </Text>
                        ) : null}
                        {mem.embedded ? (
                          <Text style={[typography.caption, { color: colors.success, fontSize: 11 }]}>
                            · indexed
                          </Text>
                        ) : null}
                      </View>

                      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                        {canPromote ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={
                              promotedMeta.promoted
                                ? `Re-preview promoted skill for ${mem.title}`
                                : `Promote ${mem.title} to skill`
                            }
                            onPress={(e) => {
                              e.stopPropagation?.();
                              triggerHaptic();
                              setPromoteTarget(mem);
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 4,
                              paddingHorizontal: 8,
                              paddingVertical: 4,
                              borderRadius: radius.sm,
                              borderWidth: 1,
                              borderColor: promotedMeta.promoted ? colors.successBorder : colors.accentBorder,
                              backgroundColor: promotedMeta.promoted ? colors.successSoft : colors.accentSoft,
                              opacity: pressed ? 0.78 : 1,
                            })}
                          >
                            <Icon
                              name="sparkles"
                              size={11}
                              color={promotedMeta.promoted ? colors.success : colors.accent}
                            />
                            <Text
                              style={[
                                typography.caption,
                                {
                                  fontSize: 11,
                                  color: promotedMeta.promoted ? colors.success : colors.accent,
                                  fontWeight: '700',
                                },
                              ]}
                            >
                              {promotedMeta.promoted ? 'Promoted · Preview' : 'Promote to Skill'}
                            </Text>
                          </Pressable>
                        ) : null}

                        {canSwitchMemoryRecall(caller, mem) ? (
                        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 4 }}>
                          {MEMORY_RECALL_MODES.map((targetMode) => {
                            const active = mem.recall === targetMode;
                            const modeDisabled =
                              !canSwitchMemoryRecall(caller, mem, targetMode) && !active;
                            const meta = formatRecallModeMeta(targetMode);
                            return (
                              <Pressable
                                key={targetMode}
                                accessibilityRole="button"
                                accessibilityLabel={`Set ${mem.title} to ${meta.label}`}
                                disabled={busy || modeDisabled}
                                onPress={(e) => {
                                  e.stopPropagation?.();
                                  void handleQuickRecallSwitch(mem, targetMode);
                                }}
                                style={({ pressed }) => ({
                                  paddingHorizontal: 7,
                                  paddingVertical: 3,
                                  borderRadius: radius.sm,
                                  borderWidth: 1,
                                  borderColor: active ? colors.accentBorder : colors.borderSubtle,
                                  backgroundColor: active
                                    ? colors.accentSoft
                                    : pressed
                                      ? colors.surfaceRaised
                                      : colors.canvas,
                                  opacity: modeDisabled ? 0.35 : busy ? 0.5 : 1,
                                })}
                              >
                                <Text
                                  style={[
                                    typography.caption,
                                    {
                                      fontSize: 11,
                                      color: active ? colors.accent : colors.textSecondary,
                                      fontWeight: active ? '700' : '500',
                                    },
                                  ]}
                                >
                                  {meta.shortLabel}
                                </Text>
                              </Pressable>
                            );
                          })}
                        </View>
                      ) : (
                        <Badge label={modeMeta.label} tone={modeMeta.tone} icon={modeMeta.icon} />
                      )}
                      </View>
                    </View>
                  </Pressable>
                );
              })}
            </View>
          )}
        </>
      ) : null}

      {/* Dual-Mode Editor Modal */}
      <MemoryEditorModal
        visible={editorOpen}
        projectSlug={project.slug}
        memory={editingMemory}
        onClose={() => {
          setEditorOpen(false);
          setEditingMemory(null);
        }}
        onSaved={() => void loadMemories(true)}
        onDeleted={() => void loadMemories(true)}
      />

      {/* Live Recall Tester Modal */}
      <MemoryRecallTestModal
        visible={recallTestOpen}
        projectSlug={project.slug}
        onClose={() => setRecallTestOpen(false)}
      />

      {/* Admin Memory Settings Modal */}
      <MemorySettingsModal
        visible={settingsOpen}
        projectSlug={project.slug}
        settings={data?.settings ?? null}
        onClose={() => setSettingsOpen(false)}
        onSaved={() => void loadMemories(true)}
      />

      {/* Export / Import .md Modal */}
      <MemoryTransferModal
        visible={transferOpen}
        projectSlug={project.slug}
        onClose={() => setTransferOpen(false)}
        onImported={() => void loadMemories(true)}
      />

      {/* Pinned Budget Overflow Resolution Modal */}
      <MemoryPinnedOverflowModal
        visible={overflowTarget !== null}
        projectSlug={project.slug}
        stagedMemory={overflowTarget}
        pinnedMemories={activePinnedMemories}
        pinnedTokensUsed={budgetMetrics.tokensUsed}
        pinnedTokenBudget={budgetMetrics.tokenBudget}
        onClose={() => setOverflowTarget(null)}
        onResolved={() => void loadMemories(true)}
      />

      {/* Playbook -> Skill + Eval Promotion Modal */}
      <PromotePlaybookModal
        visible={promoteTarget !== null}
        projectSlug={project.slug}
        memory={promoteTarget}
        onClose={() => setPromoteTarget(null)}
        onPromoted={() => void loadMemories(true)}
      />
    </View>
  );
}
