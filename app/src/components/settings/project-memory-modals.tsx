import * as DocumentPicker from 'expo-document-picker';
import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { formatSkillModeLabel } from '@/components/settings/project-skills-view';
import {
  canImportMemories,
  canManageMemorySettings,
  classifyMemoryImportOutcome,
  DEFAULT_AUTO_CAPTURE_MAX_PER_TURN,
  DEFAULT_AUTO_CAPTURE_POLICY,
  DEFAULT_MEMORY_SETTINGS,
  estimateMemoryItemTokens,
  estimateMemoryTokens,
  formatAutoCapturePolicyMeta,
  formatMemoryKindMeta,
  formatSimilarityPercent,
  formatTokenCount,
  isRepoManagedMemory,
  MEMORY_AUTO_CAPTURE_POLICIES,
  MEMORY_LIMITS,
  MEMORY_SKILL_MODES,
  normalizeAutoCaptureMaxPerTurn,
  normalizeAutoCapturePolicy,
  normalizeExportFiles,
  normalizeMemoryRecallResponse,
  rankPinnedEvictionCandidates,
  slugifyMemoryText,
} from '@/lib/project-memory';
import {
  canPromoteMemoryToSkill,
  getPromotedSkillMeta,
  suggestSkillNameFromPlaybook,
} from '@/lib/skill-evals';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  MemoryAutoCapturePolicy,
  MemoryExportFile,
  MemoryImportFileInput,
  MemoryRecallResponse,
  PinnedBudgetResolutionAction,
  ProjectMemory,
  ProjectMemorySettings,
  PromotePlaybookToSkillResponse,
  SkillMode,
} from '@/types/bridge';

function modalShellStyles(colors: ReturnType<typeof useAppTheme>['colors']) {
  return {
    container: {
      flex: 1,
      backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
      justifyContent: (Platform.OS === 'ios' ? 'flex-start' : 'center') as 'flex-start' | 'center',
      alignItems: (Platform.OS === 'ios' ? 'stretch' : 'center') as 'stretch' | 'center',
      padding: Platform.OS === 'ios' ? 0 : spacing.md,
    },
    card: {
      flex: Platform.OS === 'ios' ? 1 : undefined,
      width: '100%' as const,
      maxWidth: Platform.OS === 'ios' ? undefined : 640,
      maxHeight: Platform.OS === 'ios' ? undefined : ('92%' as const),
      backgroundColor: colors.surface,
      borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
      borderCurve: 'continuous' as const,
      borderWidth: Platform.OS === 'ios' ? 0 : 1,
      borderColor: colors.border,
      overflow: 'hidden' as const,
    },
  };
}

// ---------------------------------------------------------------------------
// 1. Interactive Live Recall Tester Modal
// ---------------------------------------------------------------------------

export function MemoryRecallTestModal({
  visible,
  projectSlug,
  onClose,
}: {
  visible: boolean;
  projectSlug: string;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, agents, copyText } = useBridgeStore();
  const shell = modalShellStyles(colors);

  const [query, setQuery] = useState('');
  const [selectedAgent, setSelectedAgent] = useState<string>('');
  const [selectedMode, setSelectedMode] = useState<SkillMode | ''>('');
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<MemoryRecallResponse | null>(null);
  const [showPrompt, setShowPrompt] = useState(false);
  const reqSeqRef = useRef(0);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  useEffect(() => {
    reqSeqRef.current += 1;
    setRunning(false);
    setError(null);
    setResult(null);
    setShowPrompt(false);
  }, [projectSlug]);

  useEffect(() => {
    if (!visible) {
      reqSeqRef.current += 1;
      setRunning(false);
      return;
    }
    setError(null);
  }, [visible]);

  const sortedAgents = useMemo(
    () =>
      agents
        .map((a) => a.agent_id)
        .filter(Boolean)
        .sort((a, b) => a.localeCompare(b)),
    [agents],
  );

  const handleRunTest = async () => {
    const trimmed = query.trim();
    const requestSlug = projectSlug;
    if (!trimmed || !requestSlug.trim() || running) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    setRunning(true);
    setError(null);
    try {
      const raw = await api.testProjectMemoryRecall(requestSlug, {
        query: trimmed,
        agent_id: selectedAgent || null,
        mode: selectedMode || null,
      });
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setResult(normalizeMemoryRecallResponse(raw, requestSlug));
    } catch (err) {
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setError(err instanceof Error ? err.message : 'Recall test failed');
    } finally {
      if (reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
        setRunning(false);
      }
    }
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={shell.container}
      >
        <View style={shell.card}>
          <ModalHeader
            title="Test Memory Recall"
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Recall Tester"
                onPress={onClose}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                  Done
                </Text>
              </Pressable>
            }
          />

          <ScrollView
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Enter a sample prompt or task description to preview the exact pinned rules, hybrid-recalled ambient hits, score breakdown, and rendered prompt block.
            </Text>

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                SAMPLE QUERY
              </Text>
              <BridgeTextInput
                value={query}
                onChangeText={setQuery}
                multiline
                placeholder="e.g. Run release builds and verify database migrations before merging"
                placeholderTextColor={colors.textMuted}
                style={[
                  typography.body,
                  {
                    minHeight: 74,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    color: colors.text,
                    textAlignVertical: 'top',
                  },
                ]}
              />
            </View>

            {/* Optional Agent & Mode Scope */}
            {sortedAgents.length > 0 ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  SIMULATE AGENT (OPTIONAL)
                </Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => setSelectedAgent('')}
                    style={{
                      paddingHorizontal: spacing.sm + 3,
                      paddingVertical: 6,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: !selectedAgent ? colors.accentBorder : colors.border,
                      backgroundColor: !selectedAgent ? colors.accentSoft : colors.canvas,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: !selectedAgent ? colors.accent : colors.textSecondary,
                          fontWeight: !selectedAgent ? '700' : '600',
                        },
                      ]}
                    >
                      Any agent
                    </Text>
                  </Pressable>
                  {sortedAgents.map((aid) => {
                    const active = selectedAgent === aid;
                    return (
                      <Pressable
                        key={aid}
                        accessibilityRole="button"
                        onPress={() => setSelectedAgent(active ? '' : aid)}
                        style={{
                          paddingHorizontal: spacing.sm + 3,
                          paddingVertical: 6,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                          backgroundColor: active ? colors.accentSoft : colors.canvas,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: active ? colors.accent : colors.textSecondary,
                              fontWeight: active ? '700' : '600',
                            },
                          ]}
                        >
                          {`@${aid}`}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>
            ) : null}

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                TURN MODE (OPTIONAL)
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setSelectedMode('')}
                  style={{
                    paddingHorizontal: spacing.sm + 3,
                    paddingVertical: 6,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: !selectedMode ? colors.accentBorder : colors.border,
                    backgroundColor: !selectedMode ? colors.accentSoft : colors.canvas,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: !selectedMode ? colors.accent : colors.textSecondary,
                        fontWeight: !selectedMode ? '700' : '600',
                      },
                    ]}
                  >
                    Any mode
                  </Text>
                </Pressable>
                {MEMORY_SKILL_MODES.map((m) => {
                  const active = selectedMode === m;
                  return (
                    <Pressable
                      key={m}
                      accessibilityRole="button"
                      onPress={() => setSelectedMode(active ? '' : m)}
                      style={{
                        paddingHorizontal: spacing.sm + 3,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.canvas,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {formatSkillModeLabel(m)}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Run memory recall test"
              disabled={!query.trim() || running}
              onPress={() => void handleRunTest()}
              style={({ pressed }) => ({
                minHeight: 40,
                borderRadius: radius.md,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 6,
                backgroundColor: colors.accent,
                opacity: !query.trim() || running ? 0.5 : pressed ? 0.82 : 1,
              })}
            >
              {running ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Running recall test" />
              ) : (
                <Icon name="search" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                {running ? 'Running Recall…' : 'Run Recall Test'}
              </Text>
            </Pressable>

            {error ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>{error}</Text>
              </View>
            ) : null}

            {result ? (
              <View style={{ gap: spacing.md }}>
                {/* Retrieval diagnostics summary */}
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  <Badge
                    label={
                      result.retrieval_mode === 'hybrid'
                        ? `Hybrid · ${result.embedding_provider}${result.embedding_model ? `/${result.embedding_model}` : ''}`
                        : 'Lexical fallback'
                    }
                    tone={result.retrieval_mode === 'hybrid' ? 'success' : 'warning'}
                    icon={result.retrieval_mode === 'hybrid' ? 'check' : 'alert'}
                  />
                  <Badge
                    label={`Pinned ${formatTokenCount(
                      result.pinned_token_count ?? estimateMemoryTokens(result.pinned_chars),
                      result.pinned_token_budget ?? estimateMemoryTokens(result.pinned_budget),
                    )} (${result.pinned_chars.toLocaleString()} ch)`}
                    tone={result.pinned_dropped > 0 ? 'warning' : 'accent'}
                    icon="pin"
                  />
                  <Badge
                    label={`Ambient ${result.ambient_chars.toLocaleString()}/${result.ambient_budget.toLocaleString()} ch`}
                    tone="success"
                    icon="sparkles"
                  />
                  {result.pinned_dropped > 0 ? (
                    <Badge
                      label={`${result.pinned_dropped} pinned dropped`}
                      tone="danger"
                      icon="alert"
                    />
                  ) : null}
                </View>

                {/* [PINNED MEMORIES] */}
                <View
                  style={{
                    gap: spacing.xs,
                    padding: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.canvas,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    {`[PINNED MEMORIES] (${result.pinned.length})`}
                  </Text>
                  {result.pinned.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No pinned memories matched this agent/mode scope.
                    </Text>
                  ) : (
                    result.pinned.map((mem) => {
                      const kindMeta = formatMemoryKindMeta(mem.kind);
                      return (
                        <View
                          key={mem.id}
                          style={{
                            paddingTop: spacing.xs,
                            borderTopWidth: 1,
                            borderTopColor: colors.borderSubtle,
                            gap: 3,
                          }}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                            <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                              {mem.title}
                            </Text>
                            <Badge label={kindMeta.label} tone={kindMeta.tone} icon={kindMeta.icon} />
                            <Badge label={`P${mem.priority}`} tone="muted" mono />
                          </View>
                          <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                            {mem.body}
                          </Text>
                        </View>
                      );
                    })
                  )}
                </View>

                {/* [RECALLED MEMORIES] */}
                <View
                  style={{
                    gap: spacing.xs,
                    padding: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.canvas,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                    {`[RECALLED MEMORIES] (${result.ambient.length})`}
                  </Text>
                  {result.ambient.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No ambient memories exceeded the minimum similarity threshold for this query.
                    </Text>
                  ) : (
                    result.ambient.map((hit) => (
                      <View
                        key={hit.memory.id}
                        style={{
                          paddingTop: spacing.xs + 2,
                          borderTopWidth: 1,
                          borderTopColor: colors.borderSubtle,
                          gap: 5,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                            {hit.memory.title}
                          </Text>
                          <Badge
                            label={`Score ${formatSimilarityPercent(hit.score)}`}
                            tone="success"
                            mono
                          />
                          {hit.vector_score != null ? (
                            <Badge
                              label={`Cosine ${hit.vector_score.toFixed(2)}`}
                              tone="accent"
                              mono
                            />
                          ) : null}
                          {hit.lexical_score != null ? (
                            <Badge
                              label={`BM25 ${hit.lexical_score.toFixed(2)}`}
                              tone="neutral"
                              mono
                            />
                          ) : null}
                          {hit.trigger_boost > 0 ? (
                            <Badge
                              label={`Trigger +${hit.trigger_boost.toFixed(2)}`}
                              tone="warning"
                              mono
                            />
                          ) : null}
                        </View>
                        {hit.reason ? (
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            {hit.reason}
                          </Text>
                        ) : null}
                        <Text numberOfLines={3} style={[typography.caption, { color: colors.textSecondary }]}>
                          {hit.memory.body}
                        </Text>
                      </View>
                    ))
                  )}
                </View>

                {result.indexed_concepts.length > 0 ? (
                  <View style={{ gap: 6 }}>
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      {`INDEXED CONCEPTS (${result.indexed_count})`}
                    </Text>
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                      {result.indexed_concepts.map((c) => (
                        <Badge key={c} label={`#${c}`} tone="muted" mono />
                      ))}
                    </View>
                  </View>
                ) : null}

                {/* Exact Prompt Preview */}
                <View style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => setShowPrompt((v) => !v)}
                      style={{ flexDirection: 'row', alignItems: 'center', gap: 5, paddingVertical: 4 }}
                    >
                      <Icon
                        name={showPrompt ? 'chevron-up' : 'chevron-down'}
                        size={14}
                        color={colors.accent}
                      />
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        {showPrompt ? 'Hide Prompt Preview' : 'Show Exact Prompt Preview'}
                      </Text>
                    </Pressable>
                    {result.prompt_section ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() =>
                          void copyText(result.prompt_section, 'Copied rendered memory prompt')
                        }
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.canvas,
                        }}
                      >
                        <Icon name="copy" size={12} color={colors.textSecondary} />
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                          Copy Prompt
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {showPrompt ? (
                    <View
                      style={{
                        padding: spacing.md,
                        borderRadius: radius.sm,
                        backgroundColor: colors.codeBg,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                      }}
                    >
                      <Text
                        selectable
                        style={[typography.mono, { color: colors.text, fontSize: 11.5, lineHeight: 17 }]}
                      >
                        {result.prompt_section || '(Empty memory prompt section)'}
                      </Text>
                    </View>
                  ) : null}
                </View>
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// 2. Admin-Only Memory Settings Modal
// ---------------------------------------------------------------------------

const PROVIDER_OPTIONS: { id: string; label: string }[] = [
  { id: '', label: 'Hub Default' },
  { id: 'ollama', label: 'Ollama' },
  { id: 'openai', label: 'OpenAI' },
  { id: 'none', label: 'Lexical Only' },
];

export function MemorySettingsModal({
  visible,
  projectSlug,
  settings,
  onClose,
  onSaved,
}: {
  visible: boolean;
  projectSlug: string;
  settings: ProjectMemorySettings | null;
  onClose: () => void;
  onSaved?: (next: ProjectMemorySettings) => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, bumpMemoryRevision, showToast } = useBridgeStore();
  const isAdmin = canManageMemorySettings(caller?.role);
  const shell = modalShellStyles(colors);

  const [requirePinApproval, setRequirePinApproval] = useState(true);
  const [mirrorToDisk, setMirrorToDisk] = useState(false);
  const [autoCapturePolicy, setAutoCapturePolicy] = useState<MemoryAutoCapturePolicy>(
    DEFAULT_AUTO_CAPTURE_POLICY,
  );
  const [autoCaptureMaxPerTurn, setAutoCaptureMaxPerTurn] = useState<number>(
    DEFAULT_AUTO_CAPTURE_MAX_PER_TURN,
  );
  const [pinnedBudget, setPinnedBudget] = useState(String(DEFAULT_MEMORY_SETTINGS.pinned_char_budget));
  const [ambientBudget, setAmbientBudget] = useState('4000');
  const [ambientTopK, setAmbientTopK] = useState('5');
  const [minSimPct, setMinSimPct] = useState('35');
  const [provider, setProvider] = useState('');
  const [model, setModel] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!visible) return;
    const s = settings ?? {
      ...DEFAULT_MEMORY_SETTINGS,
      project_slug: projectSlug,
      updated_at: '',
    };
    setRequirePinApproval(s.require_pin_approval);
    setMirrorToDisk(s.mirror_to_disk);
    setAutoCapturePolicy(normalizeAutoCapturePolicy(s.auto_capture_policy));
    setAutoCaptureMaxPerTurn(normalizeAutoCaptureMaxPerTurn(s.auto_capture_max_per_turn));
    setPinnedBudget(String(s.pinned_char_budget));
    setAmbientBudget(String(s.ambient_char_budget));
    setAmbientTopK(String(s.ambient_top_k));
    setMinSimPct(String(Math.round(s.min_similarity_bps / 100)));
    setProvider(s.embedding_provider ?? '');
    setModel(s.embedding_model ?? '');
    setError(null);
    setSaving(false);
  }, [visible, settings, projectSlug]);

  const handleSave = async () => {
    if (!isAdmin || saving) return;
    if (!projectSlug.trim()) {
      setError('Select a project before saving memory settings.');
      return;
    }
    setError(null);

    const pBudget = Math.round(Number(pinnedBudget.trim()));
    const aBudget = Math.round(Number(ambientBudget.trim()));
    const topK = Math.round(Number(ambientTopK.trim()));
    const simPct = Number(minSimPct.trim());
    const simBps = Math.round(simPct * 100);
    const maxCaptures = Math.round(autoCaptureMaxPerTurn);

    if (
      !Number.isFinite(pBudget) ||
      pBudget < MEMORY_LIMITS.pinnedBudgetMin ||
      pBudget > MEMORY_LIMITS.pinnedBudgetMax
    ) {
      setError(
        `Pinned budget must be between ${MEMORY_LIMITS.pinnedBudgetMin.toLocaleString()} and ${MEMORY_LIMITS.pinnedBudgetMax.toLocaleString()} chars (≈ ${estimateMemoryTokens(MEMORY_LIMITS.pinnedBudgetMax).toLocaleString()} tokens).`,
      );
      return;
    }
    if (
      !Number.isFinite(aBudget) ||
      aBudget < MEMORY_LIMITS.ambientBudgetMin ||
      aBudget > MEMORY_LIMITS.ambientBudgetMax
    ) {
      setError(
        `Ambient budget must be between ${MEMORY_LIMITS.ambientBudgetMin.toLocaleString()} and ${MEMORY_LIMITS.ambientBudgetMax.toLocaleString()} chars.`,
      );
      return;
    }
    if (
      !Number.isFinite(topK) ||
      topK < MEMORY_LIMITS.topKMin ||
      topK > MEMORY_LIMITS.topKMax
    ) {
      setError(`Ambient top-K must be between ${MEMORY_LIMITS.topKMin} and ${MEMORY_LIMITS.topKMax}.`);
      return;
    }
    if (
      !Number.isFinite(simBps) ||
      simBps < MEMORY_LIMITS.minSimBpsMin ||
      simBps > MEMORY_LIMITS.minSimBpsMax
    ) {
      setError('Minimum similarity must be between 10% and 95%.');
      return;
    }
    if (
      !Number.isFinite(maxCaptures) ||
      maxCaptures < MEMORY_LIMITS.autoCaptureMaxPerTurnMin ||
      maxCaptures > MEMORY_LIMITS.autoCaptureMaxPerTurnMax
    ) {
      setError(
        `Max auto-captures per turn must be between ${MEMORY_LIMITS.autoCaptureMaxPerTurnMin} and ${MEMORY_LIMITS.autoCaptureMaxPerTurnMax}.`,
      );
      return;
    }

    setSaving(true);
    try {
      const updated = await api.updateProjectMemorySettings(projectSlug, {
        require_pin_approval: requirePinApproval,
        mirror_to_disk: mirrorToDisk,
        auto_capture_policy: autoCapturePolicy,
        auto_capture_max_per_turn: maxCaptures,
        pinned_char_budget: pBudget,
        ambient_char_budget: aBudget,
        ambient_top_k: topK,
        min_similarity_bps: simBps,
        embedding_provider: provider.trim() ? provider.trim() : null,
        embedding_model: model.trim() ? model.trim() : null,
      });
      bumpMemoryRevision();
      showToast('Updated project memory settings', 'success');
      onSaved?.(updated);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to save memory settings');
    } finally {
      setSaving(false);
    }
  };

  const parsedPinnedChars = Math.round(Number(pinnedBudget.trim()));
  const hasValidPinnedChars =
    pinnedBudget.trim().length > 0 &&
    Number.isFinite(parsedPinnedChars) &&
    parsedPinnedChars >= MEMORY_LIMITS.pinnedBudgetMin &&
    parsedPinnedChars <= MEMORY_LIMITS.pinnedBudgetMax;
  const pinnedBudgetHint = hasValidPinnedChars
    ? `${parsedPinnedChars.toLocaleString()} chars ≈ ${estimateMemoryTokens(parsedPinnedChars).toLocaleString()} tokens (max ${MEMORY_LIMITS.pinnedBudgetMax.toLocaleString()} chars ≈ ${estimateMemoryTokens(MEMORY_LIMITS.pinnedBudgetMax).toLocaleString()} tokens)`
    : `${MEMORY_LIMITS.pinnedBudgetMin.toLocaleString()} – ${MEMORY_LIMITS.pinnedBudgetMax.toLocaleString()} chars (max ≈ ${estimateMemoryTokens(MEMORY_LIMITS.pinnedBudgetMax).toLocaleString()} tokens)`;

  const inputStyle = {
    minHeight: 40,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={shell.container}
      >
        <View style={shell.card}>
          <ModalHeader
            title="Memory Settings"
            centerClearance={96}
            left={
              <Pressable
                accessibilityRole="button"
                disabled={saving}
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingRight: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              isAdmin ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Save memory settings"
                  disabled={saving}
                  onPress={() => void handleSave()}
                  style={({ pressed }) => ({
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    backgroundColor: colors.accent,
                    opacity: saving ? 0.55 : pressed ? 0.8 : 1,
                  })}
                >
                  {saving ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving settings" />
                  ) : (
                    <Icon name="check" size={13} color={colors.onAccent} />
                  )}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Save
                  </Text>
                </Pressable>
              ) : null
            }
          />

          <ScrollView
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {!isAdmin ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.warning }]}>
                  Only hub admins can modify project memory settings.
                </Text>
              </View>
            ) : null}

            {error ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>{error}</Text>
              </View>
            ) : null}

            {/* Governance Switches */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.md,
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.canvas,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Require approval for agent-pinned memories
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                  When ON, autonomous agents proposing a pinned rule save it as ambient with Needs Review until an admin approves.
                </Text>
              </View>
              <BridgeSwitch
                accessibilityLabel="Require approval for agent-pinned memories"
                value={requirePinApproval}
                disabled={!isAdmin || saving}
                onValueChange={setRequirePinApproval}
              />
            </View>

            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.md,
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.canvas,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Mirror to disk (.md)
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                  Write open-knowledge Markdown + YAML files to the hub data directory on every change for easy backup or git sync.
                </Text>
              </View>
              <BridgeSwitch
                accessibilityLabel="Mirror to disk (.md)"
                value={mirrorToDisk}
                disabled={!isAdmin || saving}
                onValueChange={setMirrorToDisk}
              />
            </View>

            {/* Auto-Capture Policy Selector */}
            <View style={{ gap: 6 }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  AUTO-CAPTURE POLICY
                </Text>
                <Badge label="Pinned always requires approval" tone="neutral" icon="shield" />
              </View>
              <View style={{ gap: 6 }}>
                {MEMORY_AUTO_CAPTURE_POLICIES.map((policyOption) => {
                  const meta = formatAutoCapturePolicyMeta(policyOption);
                  const selected = autoCapturePolicy === policyOption;
                  return (
                    <Pressable
                      key={policyOption}
                      accessibilityRole="radio"
                      accessibilityState={{ selected, disabled: !isAdmin || saving }}
                      disabled={!isAdmin || saving}
                      onPress={() => {
                        if (Platform.OS !== 'web') {
                          void Haptics.selectionAsync().catch(() => {});
                        }
                        setAutoCapturePolicy(policyOption);
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm + 1,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        borderWidth: 1,
                        borderColor: selected ? colors.accentBorder : colors.border,
                        backgroundColor: selected
                          ? colors.accentSoft
                          : pressed
                            ? colors.surfaceRaised
                            : colors.canvas,
                        opacity: !isAdmin ? 0.55 : 1,
                      })}
                    >
                      <Icon
                        name={meta.icon}
                        size={15}
                        color={selected ? colors.accent : colors.textSecondary}
                      />
                      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                        <Text
                          style={[
                            typography.subhead,
                            {
                              color: selected ? colors.accent : colors.text,
                              fontWeight: selected ? '700' : '600',
                            },
                          ]}
                        >
                          {meta.label}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                          {meta.description}
                        </Text>
                      </View>
                      <View
                        style={{
                          width: 18,
                          height: 18,
                          borderRadius: 9,
                          borderWidth: 1.5,
                          borderColor: selected ? colors.accent : colors.border,
                          alignItems: 'center',
                          justifyContent: 'center',
                        }}
                      >
                        {selected ? (
                          <View
                            style={{
                              width: 8,
                              height: 8,
                              borderRadius: 4,
                              backgroundColor: colors.accent,
                            }}
                          />
                        ) : null}
                      </View>
                    </Pressable>
                  );
                })}
              </View>
              <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                Auto-capture only targets ambient memories — pinned memories always require human approval and obey the pinned token budget.
              </Text>
            </View>

            {/* Max Auto-Captures Per Turn (1..5) */}
            <View style={{ gap: 6, opacity: autoCapturePolicy === 'disabled' ? 0.55 : 1 }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  MAX AUTO-CAPTURES / TURN
                </Text>
                <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
                  {`${autoCaptureMaxPerTurn} per turn (1–5)`}
                </Text>
              </View>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {[1, 2, 3, 4, 5].map((count) => {
                  const active = autoCaptureMaxPerTurn === count;
                  return (
                    <Pressable
                      key={count}
                      accessibilityRole="button"
                      accessibilityLabel={`Max ${count} auto-captures per turn`}
                      accessibilityState={{ selected: active }}
                      disabled={!isAdmin || saving || autoCapturePolicy === 'disabled'}
                      onPress={() => {
                        if (Platform.OS !== 'web') {
                          void Haptics.selectionAsync().catch(() => {});
                        }
                        setAutoCaptureMaxPerTurn(count);
                      }}
                      style={{
                        minWidth: 44,
                        minHeight: 36,
                        paddingHorizontal: spacing.sm + 4,
                        borderRadius: radius.sm,
                        alignItems: 'center',
                        justifyContent: 'center',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.canvas,
                      }}
                    >
                      <Text
                        style={[
                          typography.mono,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {String(count)}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            {/* Budgets & Thresholds */}
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
              <View style={{ flex: 1, minWidth: 150, gap: 5 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  PINNED CHAR BUDGET
                </Text>
                <BridgeTextInput
                  value={pinnedBudget}
                  onChangeText={setPinnedBudget}
                  editable={isAdmin && !saving}
                  keyboardType="number-pad"
                  style={[typography.mono, inputStyle]}
                />
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted, fontSize: 11, lineHeight: 15 }]}>
                  {pinnedBudgetHint}
                </Text>
              </View>
              <View style={{ flex: 1, minWidth: 150, gap: 5 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  AMBIENT CHAR BUDGET
                </Text>
                <BridgeTextInput
                  value={ambientBudget}
                  onChangeText={setAmbientBudget}
                  editable={isAdmin && !saving}
                  keyboardType="number-pad"
                  style={[typography.mono, inputStyle]}
                />
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  500 – 12,000 chars
                </Text>
              </View>
            </View>

            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
              <View style={{ flex: 1, minWidth: 150, gap: 5 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  AMBIENT TOP-K
                </Text>
                <BridgeTextInput
                  value={ambientTopK}
                  onChangeText={setAmbientTopK}
                  editable={isAdmin && !saving}
                  keyboardType="number-pad"
                  style={[typography.mono, inputStyle]}
                />
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  1 – 20 hits per turn
                </Text>
              </View>
              <View style={{ flex: 1, minWidth: 150, gap: 5 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  MIN SIMILARITY (%)
                </Text>
                <BridgeTextInput
                  value={minSimPct}
                  onChangeText={setMinSimPct}
                  editable={isAdmin && !saving}
                  keyboardType="number-pad"
                  style={[typography.mono, inputStyle]}
                />
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  {`10 – 95% (${Math.round((Number(minSimPct) || 0) * 100)} bps)`}
                </Text>
              </View>
            </View>

            {/* Optional Embedding Provider / Model Override */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                EMBEDDING PROVIDER OVERRIDE (OPTIONAL)
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {PROVIDER_OPTIONS.map((opt) => {
                  const active = provider.toLowerCase() === opt.id;
                  return (
                    <Pressable
                      key={opt.id || 'default'}
                      accessibilityRole="button"
                      disabled={!isAdmin || saving}
                      onPress={() => setProvider(opt.id)}
                      style={{
                        paddingHorizontal: spacing.sm + 4,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.canvas,
                        opacity: !isAdmin ? 0.55 : 1,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            <View style={{ gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                EMBEDDING MODEL OVERRIDE (OPTIONAL)
              </Text>
              <BridgeTextInput
                value={model}
                onChangeText={setModel}
                editable={isAdmin && !saving}
                autoCapitalize="none"
                autoCorrect={false}
                placeholder="Leave blank for hub default (e.g. nomic-embed-text)"
                placeholderTextColor={colors.textMuted}
                style={[typography.mono, inputStyle]}
              />
            </View>
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// 3. Open-Knowledge Export / Import (.md) Modal
// ---------------------------------------------------------------------------

export function MemoryTransferModal({
  visible,
  projectSlug,
  onClose,
  onImported,
}: {
  visible: boolean;
  projectSlug: string;
  onClose: () => void;
  onImported?: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, bumpMemoryRevision, copyText, showToast } = useBridgeStore();
  const canImport = canImportMemories(caller?.role);
  const shell = modalShellStyles(colors);

  const [tab, setTab] = useState<'export' | 'import'>('export');
  const [exportFiles, setExportFiles] = useState<MemoryExportFile[]>([]);
  const [loadingExport, setLoadingExport] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);

  const [importFilename, setImportFilename] = useState('memory.md');
  const [importContent, setImportContent] = useState('');
  const [pickedFiles, setPickedFiles] = useState<MemoryImportFileInput[]>([]);
  const [overwrite, setOverwrite] = useState(false);
  const [importing, setImporting] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [importSummary, setImportSummary] = useState<string | null>(null);

  const reqSeqRef = useRef(0);
  const importSeqRef = useRef(0);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  useEffect(() => {
    reqSeqRef.current += 1;
    importSeqRef.current += 1;
    setTab('export');
    setExportFiles([]);
    setLoadingExport(false);
    setExportError(null);
    setImportFilename('memory.md');
    setImportContent('');
    setPickedFiles([]);
    setOverwrite(false);
    setImporting(false);
    setImportError(null);
    setImportSummary(null);
  }, [projectSlug]);

  useEffect(() => {
    if (!canImport && tab !== 'export') {
      setTab('export');
    }
  }, [canImport, tab]);

  const loadExport = useCallback(async () => {
    const requestSlug = projectSlug;
    if (!requestSlug.trim() || activeProjectSlugRef.current !== requestSlug) return;
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    setLoadingExport(true);
    setExportError(null);
    try {
      const raw = await api.exportProjectMemories(requestSlug);
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setExportFiles(normalizeExportFiles(raw));
    } catch (err) {
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setExportError(err instanceof Error ? err.message : 'Failed to export memories');
    } finally {
      if (reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
        setLoadingExport(false);
      }
    }
  }, [api, projectSlug]);

  useEffect(() => {
    if (!visible) {
      reqSeqRef.current += 1;
      importSeqRef.current += 1;
      setLoadingExport(false);
      setImporting(false);
      return;
    }
    setTab('export');
    setImportError(null);
    setImportSummary(null);
    setPickedFiles([]);
    void loadExport();
  }, [visible, loadExport]);

  const combinedBundle = useMemo(
    () =>
      exportFiles
        .map((f) => `<!-- file: ${f.path} -->\n${(f.content ?? f.markdown ?? '').trim()}`)
        .join('\n\n'),
    [exportFiles],
  );

  const handlePickMarkdownFiles = async () => {
    setImportError(null);
    try {
      const res = await DocumentPicker.getDocumentAsync({
        type: ['text/markdown', 'text/plain', '*/*'],
        multiple: true,
        copyToCacheDirectory: true,
      });
      if (res.canceled || !res.assets?.length) return;
      const loaded: MemoryImportFileInput[] = [];
      for (const asset of res.assets) {
        if (!asset.uri) continue;
        const response = await fetch(asset.uri);
        const text = await response.text();
        if (text.trim()) {
          loaded.push({
            path: asset.name || `${slugifyMemoryText(projectSlug)}-memory.md`,
            content: text,
          });
        }
      }
      if (loaded.length === 1 && !importContent.trim()) {
        setImportFilename(loaded[0]!.path);
        setImportContent(loaded[0]!.content);
        setPickedFiles([]);
      } else if (loaded.length > 0) {
        setPickedFiles(loaded);
      }
    } catch (err) {
      setImportError(err instanceof Error ? err.message : 'Unable to read selected file');
    }
  };

  const handleImport = async () => {
    if (!canImport || importing) return;
    const requestSlug = projectSlug;
    if (!requestSlug.trim()) {
      setImportError('Select a project before importing memories.');
      return;
    }
    setImportError(null);
    setImportSummary(null);

    const filesToSend: MemoryImportFileInput[] = [...pickedFiles];
    if (importContent.trim()) {
      filesToSend.push({
        path: importFilename.trim() || 'imported-memory.md',
        content: importContent,
      });
    }
    if (filesToSend.length === 0) {
      setImportError('Paste Markdown + YAML content or select one or more .md files first.');
      return;
    }

    const seq = importSeqRef.current + 1;
    importSeqRef.current = seq;
    setImporting(true);
    try {
      const res = await api.importProjectMemories(requestSlug, {
        files: filesToSend,
        overwrite,
      });
      if (importSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      const outcome = classifyMemoryImportOutcome(res);
      setImportError(outcome.errorText);
      setImportSummary(outcome.summary);
      if (outcome.clearInputs) {
        setImportContent('');
        setPickedFiles([]);
      }
      showToast(outcome.toastMessage, outcome.toastTone);
      if (outcome.shouldRefresh) {
        bumpMemoryRevision();
        onImported?.();
        void loadExport();
      }
    } catch (err) {
      if (importSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setImportError(err instanceof Error ? err.message : 'Import failed');
    } finally {
      if (importSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
        setImporting(false);
      }
    }
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={shell.container}
      >
        <View style={shell.card}>
          <ModalHeader
            title={canImport ? 'Export & Import .md' : 'Export .md'}
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingLeft: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                  Done
                </Text>
              </Pressable>
            }
          />

          {canImport ? (
            <View
              style={{
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.sm,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
              }}
            >
              <View
                accessibilityRole="tablist"
                style={{
                  flexDirection: 'row',
                  backgroundColor: colors.canvas,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  padding: 3,
                  gap: 3,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                {(['export', 'import'] as const).map((t) => {
                  const active = tab === t;
                  return (
                    <Pressable
                      key={t}
                      accessibilityRole="tab"
                      accessibilityState={{ selected: active }}
                      onPress={() => setTab(t)}
                      style={{
                        flex: 1,
                        minHeight: 34,
                        borderRadius: radius.sm,
                        alignItems: 'center',
                        justifyContent: 'center',
                        backgroundColor: active ? colors.accentSoft : 'transparent',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : 'transparent',
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {t === 'export' ? `Export (${exportFiles.length})` : 'Import .md'}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>
          ) : null}

          <ScrollView
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {tab === 'export' || !canImport ? (
              <>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.sm,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textMuted, flex: 1, minWidth: 160 }]}>
                    Portable `bridge-memory/v1` Markdown files with YAML frontmatter.
                  </Text>
                  <Pressable
                    accessibilityRole="button"
                    disabled={exportFiles.length === 0}
                    onPress={() => void copyText(combinedBundle, 'Copied all memories as Markdown')}
                    style={({ pressed }) => ({
                      minHeight: 34,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      backgroundColor: colors.accent,
                      opacity: exportFiles.length === 0 ? 0.45 : pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="copy" size={13} color={colors.onAccent} />
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      Copy All
                    </Text>
                  </Pressable>
                </View>

                {loadingExport ? (
                  <View style={{ paddingVertical: spacing.lg, alignItems: 'center' }}>
                    <BridgeLoader size="sm" tone="accent" accessibilityLabel="Exporting memories" />
                  </View>
                ) : exportError ? (
                  <Text style={[typography.caption, { color: colors.danger }]}>{exportError}</Text>
                ) : exportFiles.length === 0 ? (
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    No memories to export yet.
                  </Text>
                ) : (
                  exportFiles.map((file) => {
                    const body = file.content ?? file.markdown ?? '';
                    const fileLabel = file.path || file.filename || 'memory.md';
                    return (
                      <View
                        key={fileLabel}
                        style={{
                          padding: spacing.md,
                          borderRadius: radius.md,
                          backgroundColor: colors.canvas,
                          borderWidth: 1,
                          borderColor: colors.border,
                          gap: spacing.xs,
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
                          <Text
                            numberOfLines={1}
                            style={[typography.mono, { color: colors.text, fontWeight: '700', flex: 1 }]}
                          >
                            {fileLabel}
                          </Text>
                          <Pressable
                            accessibilityRole="button"
                            onPress={() => void copyText(body, `Copied ${fileLabel}`)}
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 4,
                              paddingHorizontal: spacing.sm,
                              paddingVertical: 4,
                              borderRadius: radius.sm,
                              borderWidth: 1,
                              borderColor: colors.border,
                              backgroundColor: colors.surface,
                            }}
                          >
                            <Icon name="copy" size={12} color={colors.textSecondary} />
                            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                              Copy
                            </Text>
                          </Pressable>
                        </View>
                        <Text
                          numberOfLines={6}
                          selectable
                          style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5, lineHeight: 16 }]}
                        >
                          {body}
                        </Text>
                      </View>
                    );
                  })
                )}
              </>
            ) : (
              <>
                {!canImport ? (
                  <Text style={[typography.caption, { color: colors.warning }]}>
                    Only hub admins can import project memories.
                  </Text>
                ) : (
                  <>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.sm,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, flex: 1, minWidth: 160 }]}>
                        Select `.md` files or paste a `bridge-memory/v1` Markdown document below.
                      </Text>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => void handlePickMarkdownFiles()}
                        style={({ pressed }) => ({
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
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
                        <Icon name="file" size={13} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          Pick .md Files
                        </Text>
                      </Pressable>
                    </View>

                    {pickedFiles.length > 0 ? (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                        {pickedFiles.map((f) => (
                          <Badge key={f.path} label={f.path} tone="accent" icon="file" />
                        ))}
                      </View>
                    ) : null}

                    <View style={{ gap: 5 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        FILENAME
                      </Text>
                      <BridgeTextInput
                        value={importFilename}
                        onChangeText={setImportFilename}
                        autoCapitalize="none"
                        autoCorrect={false}
                        placeholder="memory-slug.md"
                        placeholderTextColor={colors.textMuted}
                        style={[
                          typography.mono,
                          {
                            minHeight: 38,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: colors.border,
                            backgroundColor: colors.canvas,
                            color: colors.text,
                          },
                        ]}
                      />
                    </View>

                    <View style={{ gap: 5 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        MARKDOWN + YAML CONTENT
                      </Text>
                      <BridgeTextInput
                        value={importContent}
                        onChangeText={setImportContent}
                        multiline
                        autoCapitalize="none"
                        autoCorrect={false}
                        placeholder={'---\nschema: bridge-memory/v1\ntitle: Keep API responses backward compatible\nrecall: ambient\nkind: decision\n---\n\nDocument the durable rule here.'}
                        placeholderTextColor={colors.textMuted}
                        style={[
                          typography.mono,
                          {
                            minHeight: 190,
                            paddingHorizontal: spacing.md,
                            paddingVertical: spacing.sm,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: colors.border,
                            backgroundColor: colors.canvas,
                            color: colors.text,
                            fontSize: 12,
                            lineHeight: 18,
                            textAlignVertical: 'top',
                          },
                        ]}
                      />
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.md,
                        padding: spacing.sm + 2,
                        borderRadius: radius.sm,
                        backgroundColor: colors.canvas,
                        borderWidth: 1,
                        borderColor: colors.border,
                      }}
                    >
                      <View style={{ flex: 1, minWidth: 0 }}>
                        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                          Overwrite existing slugs
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          Replace matching project memories instead of skipping duplicates.
                        </Text>
                      </View>
                      <BridgeSwitch
                        accessibilityLabel="Overwrite existing slugs"
                        value={overwrite}
                        disabled={importing}
                        onValueChange={setOverwrite}
                      />
                    </View>

                    {importError ? (
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'flex-start',
                          gap: spacing.xs,
                          padding: spacing.md,
                          borderRadius: radius.md,
                          backgroundColor: colors.dangerSoft,
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                        }}
                      >
                        <Icon name="alert" size={15} color={colors.danger} />
                        <Text style={[typography.caption, { color: colors.danger, flex: 1, lineHeight: 17 }]}>
                          {importError}
                        </Text>
                      </View>
                    ) : null}
                    {importSummary ? (
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: importError ? colors.warning : colors.success,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        {importSummary}
                      </Text>
                    ) : null}

                    <Pressable
                      accessibilityRole="button"
                      disabled={importing || (!importContent.trim() && pickedFiles.length === 0)}
                      onPress={() => void handleImport()}
                      style={({ pressed }) => ({
                        minHeight: 40,
                        borderRadius: radius.md,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 6,
                        backgroundColor: colors.accent,
                        opacity:
                          importing || (!importContent.trim() && pickedFiles.length === 0)
                            ? 0.45
                            : pressed
                              ? 0.82
                              : 1,
                      })}
                    >
                      {importing ? (
                        <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Importing memories" />
                      ) : (
                        <Icon name="plus" size={14} color={colors.onAccent} />
                      )}
                      <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                        {importing ? 'Importing…' : 'Import Memories'}
                      </Text>
                    </Pressable>
                  </>
                )}
              </>
            )}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

// ---------------------------------------------------------------------------
// 4. Admin-Only Pinned Budget Overflow Resolution Modal
// ---------------------------------------------------------------------------

export function MemoryPinnedOverflowModal({
  visible,
  projectSlug,
  stagedMemory,
  pinnedMemories,
  pinnedTokensUsed,
  pinnedTokenBudget,
  onClose,
  onResolved,
}: {
  visible: boolean;
  projectSlug: string;
  stagedMemory: ProjectMemory | null;
  pinnedMemories: ProjectMemory[];
  pinnedTokensUsed: number;
  pinnedTokenBudget: number;
  onClose: () => void;
  onResolved?: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, bumpMemoryRevision, showToast } = useBridgeStore();
  const isAdmin = canManageMemorySettings(caller?.role);
  const shell = modalShellStyles(colors);

  const [selectedEvictIds, setSelectedEvictIds] = useState<string[]>([]);
  const [submittingAction, setSubmittingAction] = useState<PinnedBudgetResolutionAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  const reqSeqRef = useRef(0);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  useEffect(() => {
    reqSeqRef.current += 1;
    if (!visible) return;
    setSelectedEvictIds([]);
    setSubmittingAction(null);
    setError(null);
  }, [visible, stagedMemory?.id, projectSlug]);

  const candidates = useMemo(
    () => rankPinnedEvictionCandidates(pinnedMemories, stagedMemory?.id),
    [pinnedMemories, stagedMemory?.id],
  );

  const proposedTokens = useMemo(
    () => estimateMemoryItemTokens(stagedMemory),
    [stagedMemory],
  );

  const freedTokens = useMemo(() => {
    const selectedSet = new Set(selectedEvictIds);
    return candidates
      .filter((m) => selectedSet.has(m.id))
      .reduce((sum, m) => sum + estimateMemoryItemTokens(m), 0);
  }, [candidates, selectedEvictIds]);

  const projectedTokens = Math.max(0, pinnedTokensUsed - freedTokens) + proposedTokens;
  const projectedOverflow = Math.max(0, projectedTokens - pinnedTokenBudget);
  const projectedFits = projectedOverflow === 0;

  const approvalId =
    typeof stagedMemory?.meta?.pinned_budget_approval_id === 'string' &&
    stagedMemory.meta.pinned_budget_approval_id.trim()
      ? stagedMemory.meta.pinned_budget_approval_id.trim()
      : null;

  const toggleEvictCandidate = (id: string) => {
    if (submittingAction) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setSelectedEvictIds((prev) =>
      prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id],
    );
  };

  const handleResolve = async (action: PinnedBudgetResolutionAction) => {
    if (!isAdmin || !stagedMemory || submittingAction) return;
    const requestSlug = projectSlug;
    if (!requestSlug.trim()) {
      setError('Select a project before resolving pinned budget overflow.');
      return;
    }
    if (action === 'evict' && selectedEvictIds.length === 0) {
      setError('Select at least one pinned memory to evict before pinning.');
      return;
    }
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    setError(null);
    setSubmittingAction(action);
    try {
      const res = await api.resolvePinnedBudgetOverflow(requestSlug, {
        memory_id: stagedMemory.id,
        action,
        ...(action === 'evict' ? { evict_memory_ids: selectedEvictIds } : {}),
      });
      bumpMemoryRevision();
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      const fallbackToast =
        action === 'evict'
          ? `Evicted ${selectedEvictIds.length} & pinned "${stagedMemory.title}"`
          : action === 'compact'
            ? `Compacted pinned memories & resolved "${stagedMemory.title}"`
            : action === 'keep_ambient'
              ? `Kept "${stagedMemory.title}" as Ambient`
              : `Discarded "${stagedMemory.title}"`;
      showToast(res?.note?.trim() || fallbackToast, action === 'discard' ? 'info' : 'success');
      onResolved?.();
      onClose();
    } catch (err) {
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      setError(err instanceof Error ? err.message : 'Failed to resolve pinned budget overflow');
    } finally {
      if (reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
        setSubmittingAction(null);
      }
    }
  };

  const stagedKindMeta = formatMemoryKindMeta(stagedMemory?.kind);

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={shell.container}
      >
        <View style={shell.card}>
          <ModalHeader
            title="Resolve Pinned Budget"
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close overflow resolver"
                disabled={submittingAction !== null}
                onPress={onClose}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: submittingAction !== null ? 0.5 : 1,
                }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                  Done
                </Text>
              </Pressable>
            }
          />

          <ScrollView
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {!isAdmin ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.warning }]}>
                  Only hub admins can resolve pinned budget overflows.
                </Text>
              </View>
            ) : null}

            {error ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, flex: 1, lineHeight: 17 }]}>
                  {error}
                </Text>
              </View>
            ) : null}

            {stagedMemory ? (
              <>
                {/* Proposed Memory Summary */}
                <View
                  style={{
                    padding: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.canvas,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    gap: spacing.xs,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                    <Badge label="Budget Full" tone="danger" icon="alert" />
                    <Badge
                      label={stagedKindMeta.label}
                      tone={stagedKindMeta.tone}
                      icon={stagedKindMeta.icon}
                    />
                    <Badge label={formatTokenCount(proposedTokens)} tone="accent" mono />
                    {approvalId ? (
                      <Badge label={`Card ${approvalId.slice(0, 8)}`} tone="muted" mono />
                    ) : null}
                  </View>
                  <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
                    {stagedMemory.title}
                  </Text>
                  <Text
                    numberOfLines={3}
                    style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}
                  >
                    {stagedMemory.body}
                  </Text>
                </View>

                {/* Live Projected Budget Preview */}
                <View
                  style={{
                    padding: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: projectedFits ? colors.successSoft : colors.warningSoft,
                    borderWidth: 1,
                    borderColor: projectedFits ? colors.successBorder : colors.warningBorder,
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
                      style={[
                        typography.caption,
                        {
                          color: projectedFits ? colors.success : colors.warning,
                          fontWeight: '700',
                        },
                      ]}
                    >
                      {projectedFits ? 'Projected budget fits' : 'Over pinned token budget'}
                    </Text>
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        {
                          color: projectedFits ? colors.success : colors.warning,
                          fontWeight: '700',
                        },
                      ]}
                    >
                      {`~${projectedTokens.toLocaleString()} / ${pinnedTokenBudget.toLocaleString()} tokens`}
                    </Text>
                  </View>
                  <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}>
                    {projectedFits
                      ? `Freeing ${formatTokenCount(freedTokens)} makes room to pin this memory cleanly.`
                      : `Exceeds budget by ~${projectedOverflow.toLocaleString()} tokens. Select pinned memories below to evict, compact pinned rules, keep ambient, or discard.`}
                  </Text>
                </View>

                {/* Current Pinned Memories Eviction Picker */}
                <View style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      {`CURRENT PINNED MEMORIES (${candidates.length})`}
                    </Text>
                    {selectedEvictIds.length > 0 ? (
                      <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontWeight: '700' }]}>
                        {`${selectedEvictIds.length} selected · frees ${formatTokenCount(freedTokens)}`}
                      </Text>
                    ) : null}
                  </View>

                  {candidates.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No active pinned memories available to evict. Choose Compact, Keep Ambient, or Discard below.
                    </Text>
                  ) : (
                    <View style={{ gap: 6 }}>
                      {candidates.map((item) => {
                        const isRepo = isRepoManagedMemory(item);
                        const checked = selectedEvictIds.includes(item.id);
                        const itemTokens = estimateMemoryItemTokens(item);
                        const itemKindMeta = formatMemoryKindMeta(item.kind);
                        return (
                          <Pressable
                            key={item.id}
                            accessibilityRole="checkbox"
                            accessibilityState={{ checked, disabled: isRepo || !isAdmin || submittingAction !== null }}
                            disabled={isRepo || !isAdmin || submittingAction !== null}
                            onPress={() => toggleEvictCandidate(item.id)}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'flex-start',
                              gap: spacing.sm,
                              padding: spacing.sm + 2,
                              borderRadius: radius.md,
                              borderCurve: 'continuous',
                              borderWidth: 1,
                              borderColor: checked ? colors.accentBorder : colors.border,
                              backgroundColor: checked
                                ? colors.accentSoft
                                : pressed
                                  ? colors.surfaceRaised
                                  : colors.canvas,
                              opacity: isRepo ? 0.55 : 1,
                            })}
                          >
                            <View
                              style={{
                                width: 20,
                                height: 20,
                                borderRadius: 5,
                                marginTop: 1,
                                borderWidth: 1.5,
                                borderColor: checked ? colors.accent : colors.border,
                                backgroundColor: checked ? colors.accent : colors.surface,
                                alignItems: 'center',
                                justifyContent: 'center',
                              }}
                            >
                              {isRepo ? (
                                <Icon name="lock" size={11} color={colors.textMuted} />
                              ) : checked ? (
                                <Icon name="check" size={12} color={colors.onAccent} />
                              ) : null}
                            </View>
                            <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                                <Text
                                  style={[
                                    typography.subhead,
                                    { color: colors.text, fontWeight: '600', flexShrink: 1 },
                                  ]}
                                >
                                  {item.title}
                                </Text>
                                <Badge label={formatTokenCount(itemTokens)} tone="neutral" mono />
                                <Badge label={`P${item.priority}`} tone="muted" mono />
                                <Badge label={itemKindMeta.label} tone={itemKindMeta.tone} icon={itemKindMeta.icon} />
                                {isRepo ? <Badge label="Repo · Locked" tone="muted" icon="lock" /> : null}
                              </View>
                              <Text
                                numberOfLines={2}
                                style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}
                              >
                                {item.body}
                              </Text>
                            </View>
                          </Pressable>
                        );
                      })}
                    </View>
                  )}
                </View>

                {/* Resolution Action Buttons */}
                <View style={{ gap: spacing.xs + 2, paddingTop: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Evict selected memories and pin proposed memory"
                    disabled={!isAdmin || submittingAction !== null || selectedEvictIds.length === 0}
                    onPress={() => void handleResolve('evict')}
                    style={({ pressed }) => ({
                      minHeight: 42,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.md,
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      backgroundColor: colors.accent,
                      opacity:
                        !isAdmin || submittingAction !== null || selectedEvictIds.length === 0
                          ? 0.45
                          : pressed
                            ? 0.82
                            : 1,
                    })}
                  >
                    {submittingAction === 'evict' ? (
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Evicting and pinning" />
                    ) : (
                      <Icon name="pin" size={14} color={colors.onAccent} />
                    )}
                    <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                      {selectedEvictIds.length > 0
                        ? `Evict ${selectedEvictIds.length} & Pin`
                        : 'Evict Selected & Pin'}
                    </Text>
                  </Pressable>

                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Compact pinned memories to fit"
                      disabled={!isAdmin || submittingAction !== null}
                      onPress={() => void handleResolve('compact')}
                      style={({ pressed }) => ({
                        flex: 1,
                        minWidth: 110,
                        minHeight: 38,
                        paddingHorizontal: spacing.sm + 4,
                        borderRadius: radius.md,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 5,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        backgroundColor: colors.accentSoft,
                        opacity: !isAdmin || submittingAction !== null ? 0.5 : pressed ? 0.8 : 1,
                      })}
                    >
                      {submittingAction === 'compact' ? (
                        <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Compacting pinned memories" />
                      ) : (
                        <Icon name="layers" size={13} color={colors.accent} />
                      )}
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        Compact
                      </Text>
                    </Pressable>

                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Keep proposed memory as Ambient"
                      disabled={!isAdmin || submittingAction !== null}
                      onPress={() => void handleResolve('keep_ambient')}
                      style={({ pressed }) => ({
                        flex: 1,
                        minWidth: 110,
                        minHeight: 38,
                        paddingHorizontal: spacing.sm + 4,
                        borderRadius: radius.md,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 5,
                        borderWidth: 1,
                        borderColor: colors.successBorder,
                        backgroundColor: colors.successSoft,
                        opacity: !isAdmin || submittingAction !== null ? 0.5 : pressed ? 0.8 : 1,
                      })}
                    >
                      {submittingAction === 'keep_ambient' ? (
                        <BridgeLoader size="xs" color={colors.success} accessibilityLabel="Keeping as ambient" />
                      ) : (
                        <Icon name="sparkles" size={13} color={colors.success} />
                      )}
                      <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                        Keep Ambient
                      </Text>
                    </Pressable>

                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Discard proposed memory"
                      disabled={!isAdmin || submittingAction !== null}
                      onPress={() => void handleResolve('discard')}
                      style={({ pressed }) => ({
                        flex: 1,
                        minWidth: 100,
                        minHeight: 38,
                        paddingHorizontal: spacing.sm + 4,
                        borderRadius: radius.md,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 5,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        backgroundColor: colors.dangerSoft,
                        opacity: !isAdmin || submittingAction !== null ? 0.5 : pressed ? 0.8 : 1,
                      })}
                    >
                      {submittingAction === 'discard' ? (
                        <BridgeLoader size="xs" color={colors.danger} accessibilityLabel="Discarding memory" />
                      ) : (
                        <Icon name="trash" size={13} color={colors.danger} />
                      )}
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                        Discard
                      </Text>
                    </Pressable>
                  </View>
                </View>
              </>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

function isModalAbortError(err: unknown): boolean {
  return err instanceof Error && (err.name === 'AbortError' || /aborted/i.test(err.message));
}

export function PromotePlaybookModal({
  visible,
  projectSlug,
  memory,
  onClose,
  onPromoted,
}: {
  visible: boolean;
  projectSlug: string;
  memory: ProjectMemory | null;
  onClose: () => void;
  onPromoted?: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, bumpMemoryRevision, copyText, showToast } = useBridgeStore();
  const shell = modalShellStyles(colors);
  const canPromote = canPromoteMemoryToSkill(memory, caller);
  const promotedMeta = getPromotedSkillMeta(memory);

  const [skillName, setSkillName] = useState('');
  const [loadingPreview, setLoadingPreview] = useState(false);
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<PromotePlaybookToSkillResponse | null>(null);

  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;
  const activeMemoryIdRef = useRef(memory?.id ?? null);
  activeMemoryIdRef.current = memory?.id ?? null;

  const cancelInFlight = useCallback(() => {
    reqSeqRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    setLoadingPreview(false);
    setCreating(false);
  }, []);

  const fetchPreview = useCallback(
    async (nameOverride?: string) => {
      const target = memory;
      const requestSlug = projectSlug;
      if (!target || !requestSlug.trim()) return;
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      const seq = reqSeqRef.current + 1;
      reqSeqRef.current = seq;
      const targetId = target.id;
      const isCurrent = () =>
        reqSeqRef.current === seq &&
        activeProjectSlugRef.current === requestSlug &&
        activeMemoryIdRef.current === targetId &&
        !controller.signal.aborted;

      const trimmedName = (nameOverride ?? skillName).trim();
      setLoadingPreview(true);
      setError(null);
      try {
        const res = await api.promotePlaybookToSkill(
          requestSlug,
          targetId,
          {
            mode: 'preview',
            ...(trimmedName ? { skill_name: trimmedName } : {}),
          },
          { signal: controller.signal },
        );
        if (!isCurrent()) return;
        setPreview(res);
      } catch (err) {
        if (!isCurrent() || isModalAbortError(err)) return;
        setError(err instanceof Error ? err.message : 'Failed to generate skill preview');
      } finally {
        if (reqSeqRef.current === seq) {
          if (abortRef.current === controller) abortRef.current = null;
          if (activeProjectSlugRef.current === requestSlug && activeMemoryIdRef.current === targetId) {
            setLoadingPreview(false);
          }
        }
      }
    },
    [api, memory, projectSlug, skillName],
  );

  useEffect(() => {
    cancelInFlight();
    setPreview(null);
    setError(null);
    const suggested = suggestSkillNameFromPlaybook(memory);
    setSkillName(suggested);
  }, [projectSlug, memory?.id, cancelInFlight]);

  useEffect(() => {
    if (!visible || !memory) {
      cancelInFlight();
      return;
    }
    const suggested = suggestSkillNameFromPlaybook(memory);
    void fetchPreview(suggested);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible, memory?.id, projectSlug]);

  useEffect(() => () => abortRef.current?.abort(), []);

  const handleCreateSkill = async () => {
    if (!memory || !canPromote || creating) return;
    const requestSlug = projectSlug;
    const targetId = memory.id;
    if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    const isCurrent = () =>
      reqSeqRef.current === seq &&
      activeProjectSlugRef.current === requestSlug &&
      activeMemoryIdRef.current === targetId &&
      !controller.signal.aborted;

    const trimmedName = skillName.trim();
    setCreating(true);
    setError(null);
    try {
      const res = await api.promotePlaybookToSkill(
        requestSlug,
        targetId,
        {
          mode: 'create_admin_skill',
          ...(trimmedName ? { skill_name: trimmedName } : {}),
        },
        { signal: controller.signal },
      );
      if (!isCurrent()) return;
      setPreview(res);
      bumpMemoryRevision();
      showToast(
        `Activated triggered skill "${res.skill?.name || trimmedName || memory.title}" (${res.eval_count} starter evals)`,
        'success',
      );
      onPromoted?.();
      onClose();
    } catch (err) {
      if (!isCurrent() || isModalAbortError(err)) return;
      setError(err instanceof Error ? err.message : 'Failed to create triggered skill');
    } finally {
      if (reqSeqRef.current === seq) {
        if (abortRef.current === controller) abortRef.current = null;
        if (activeProjectSlugRef.current === requestSlug && activeMemoryIdRef.current === targetId) {
          setCreating(false);
        }
      }
    }
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView behavior={Platform.OS === 'ios' ? 'padding' : undefined} style={shell.container}>
        <View style={shell.card}>
          <ModalHeader
            title="Promote Playbook to Skill"
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Promote Playbook modal"
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingLeft: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>Done</Text>
              </Pressable>
            }
          />

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }} keyboardShouldPersistTaps="handled">
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Converts this playbook memory into a <Text style={typography.mono}>bridge-skill/v2</Text> triggered skill
              with extracted YAML triggers and starter evals. Copy the Markdown to open a PR, or activate it right now as
              a project skill.
            </Text>

            {memory ? (
              <View
                style={{
                  padding: spacing.sm + 2,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  gap: 6,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                    {memory.title}
                  </Text>
                  <Badge label="Playbook" tone="accent" icon="file" />
                  {promotedMeta.promoted ? (
                    <Badge label="Already Promoted" tone="success" icon="sparkles" />
                  ) : null}
                </View>
                {promotedMeta.skillPath ? (
                  <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11.5 }]}>
                    {promotedMeta.skillPath}
                  </Text>
                ) : null}
              </View>
            ) : null}

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                SKILL NAME (OPTIONAL)
              </Text>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <BridgeTextInput
                  value={skillName}
                  onChangeText={setSkillName}
                  placeholder="e.g. sqlite-busy-recovery"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  style={[
                    typography.mono,
                    {
                      flex: 1,
                      minWidth: 0,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                      fontSize: 13,
                    },
                  ]}
                />
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Refresh skill preview"
                  disabled={loadingPreview || creating}
                  onPress={() => void fetchPreview()}
                  style={({ pressed }) => ({
                    minHeight: 38,
                    paddingHorizontal: spacing.sm + 4,
                    borderRadius: radius.sm,
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    opacity: loadingPreview || creating ? 0.5 : pressed ? 0.8 : 1,
                  })}
                >
                  {loadingPreview ? (
                    <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refreshing preview" />
                  ) : (
                    <Icon name="refresh" size={13} color={colors.textSecondary} />
                  )}
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Preview
                  </Text>
                </Pressable>
              </View>
            </View>

            {error ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, flex: 1, lineHeight: 17 }]}>
                  {error}
                </Text>
              </View>
            ) : null}

            {loadingPreview && !preview ? (
              <View style={{ paddingVertical: spacing.xl, alignItems: 'center' }}>
                <BridgeLoader size="md" framed label="Generating SKILL.md v2 preview…" />
              </View>
            ) : null}

            {preview ? (
              <View style={{ gap: spacing.sm }}>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  <Badge label={preview.suggested_repo_path} tone="neutral" icon="file" mono />
                  <Badge
                    label={`${preview.eval_count} starter ${preview.eval_count === 1 ? 'eval' : 'evals'}`}
                    tone={preview.eval_count > 0 ? 'success' : 'muted'}
                    icon="check-circle"
                  />
                </View>

                <View
                  style={{
                    padding: spacing.sm + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.codeBg,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                  }}
                >
                  <Text selectable style={[typography.mono, { color: colors.text, fontSize: 11.5, lineHeight: 17 }]}>
                    {preview.markdown}
                  </Text>
                </View>

                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Copy generated SKILL.md Markdown"
                    onPress={() => void copyText(preview.markdown, 'Copied SKILL.md')}
                    style={({ pressed }) => ({
                      flex: 1,
                      minWidth: 140,
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="copy" size={13} color={colors.textSecondary} />
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                      Copy SKILL.md
                    </Text>
                  </Pressable>

                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Create triggered skill from playbook"
                    disabled={!canPromote || creating || loadingPreview}
                    onPress={() => void handleCreateSkill()}
                    style={({ pressed }) => ({
                      flex: 1,
                      minWidth: 175,
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      backgroundColor: colors.accent,
                      opacity: !canPromote || creating || loadingPreview ? 0.5 : pressed ? 0.82 : 1,
                    })}
                  >
                    {creating ? (
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Creating triggered skill" />
                    ) : (
                      <Icon name="sparkles" size={14} color={colors.onAccent} />
                    )}
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      {creating ? 'Creating…' : 'Create Triggered Skill'}
                    </Text>
                  </Pressable>
                </View>
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
