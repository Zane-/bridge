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
  DEFAULT_MEMORY_SETTINGS,
  formatMemoryKindLabel,
  formatSimilarityPercent,
  MEMORY_LIMITS,
  MEMORY_SKILL_MODES,
  normalizeExportFiles,
  normalizeMemoryRecallResponse,
  slugifyMemoryText,
} from '@/lib/project-memory';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  MemoryExportFile,
  MemoryImportFileInput,
  MemoryRecallResponse,
  ProjectMemorySettings,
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
                    label={`Pinned ${result.pinned_chars.toLocaleString()}/${result.pinned_budget.toLocaleString()} ch`}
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
                    result.pinned.map((mem) => (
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
                          <Badge label={formatMemoryKindLabel(mem.kind)} tone="neutral" />
                          <Badge label={`P${mem.priority}`} tone="muted" mono />
                        </View>
                        <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                          {mem.body}
                        </Text>
                      </View>
                    ))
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
  const [pinnedBudget, setPinnedBudget] = useState('4000');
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

    if (
      !Number.isFinite(pBudget) ||
      pBudget < MEMORY_LIMITS.pinnedBudgetMin ||
      pBudget > MEMORY_LIMITS.pinnedBudgetMax
    ) {
      setError(
        `Pinned budget must be between ${MEMORY_LIMITS.pinnedBudgetMin} and ${MEMORY_LIMITS.pinnedBudgetMax.toLocaleString()} chars.`,
      );
      return;
    }
    if (
      !Number.isFinite(aBudget) ||
      aBudget < MEMORY_LIMITS.ambientBudgetMin ||
      aBudget > MEMORY_LIMITS.ambientBudgetMax
    ) {
      setError(
        `Ambient budget must be between ${MEMORY_LIMITS.ambientBudgetMin} and ${MEMORY_LIMITS.ambientBudgetMax.toLocaleString()} chars.`,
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

    setSaving(true);
    try {
      const updated = await api.updateProjectMemorySettings(projectSlug, {
        require_pin_approval: requirePinApproval,
        mirror_to_disk: mirrorToDisk,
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
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  500 – 12,000 chars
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
