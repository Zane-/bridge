import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useRef, useState } from 'react';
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
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { formatSkillModeLabel } from '@/components/settings/project-skills-view';
import {
  applyMemoryKindTemplate,
  BUILTIN_MEMORY_KINDS,
  canDeleteMemory,
  canEditMemory,
  canPinMemory,
  canWriteMemories,
  createEmptyMemoryDraft,
  estimateMemoryTokens,
  extractStagedBudgetDecision,
  formatMemoryKindMeta,
  formatRecallModeMeta,
  formatTokenCount,
  getMemoryKindTemplate,
  isRepoManagedMemory,
  MEMORY_LIMITS,
  MEMORY_RECALL_MODES,
  MEMORY_SKILL_MODES,
  memoryToDraft,
  normalizeConceptList,
  normalizeMemoryKindInput,
  normalizeTriggerList,
  parseCsvTokens,
  parseMemoryMarkdown,
  renderMemoryMarkdown,
  slugifyMemoryText,
  type MemoryDraft,
  type StagedBudgetDecisionInfo,
} from '@/lib/project-memory';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  CreateProjectMemoryInput,
  MemoryRecallMode,
  ProjectMemory,
  SkillMode,
  UpdateProjectMemoryInput,
} from '@/types/bridge';

export interface MemoryEditorModalProps {
  visible: boolean;
  projectSlug: string;
  /** Existing memory when editing; null/undefined when creating a new memory. */
  memory?: ProjectMemory | null;
  /** Optional prefilled draft (e.g. from "Save as Memory…" on a chat message). */
  initialDraft?: Partial<MemoryDraft> | null;
  /** Optional modal title override (e.g. "Save as Memory"). */
  modalTitle?: string;
  onClose: () => void;
  onSaved?: (memory: ProjectMemory) => void;
  onDeleted?: (memoryId: string) => void;
}

const PRIORITY_PRESETS: { label: string; value: number }[] = [
  { label: 'Low · 25', value: 25 },
  { label: 'Normal · 50', value: 50 },
  { label: 'High · 80', value: 80 },
  { label: 'Critical · 95', value: 95 },
];

export function MemoryEditorModal({
  visible,
  projectSlug,
  memory,
  initialDraft,
  modalTitle,
  onClose,
  onSaved,
  onDeleted,
}: MemoryEditorModalProps) {
  const { colors } = useAppTheme();
  const { api, agents, caller, bumpMemoryRevision, copyText, showToast } = useBridgeStore();

  const isEdit = Boolean(memory);
  const isRepoMemory = isRepoManagedMemory(memory);
  const isAdmin = canPinMemory(caller?.role);
  const canWrite = canEditMemory(caller, memory);
  const canDelete = canDeleteMemory(caller?.role, memory);
  const isPinnedReadOnly = Boolean(memory && !isRepoMemory && memory.recall === 'pinned' && !isAdmin);
  const isOtherAuthorReadOnly = Boolean(
    memory &&
      !isRepoMemory &&
      !isPinnedReadOnly &&
      canWriteMemories(caller?.role) &&
      !canWrite,
  );
  const isReadOnlyAccount = !canWriteMemories(caller?.role);

  const [editorTab, setEditorTab] = useState<'form' | 'markdown'>('form');
  const [slug, setSlug] = useState('');
  const [title, setTitle] = useState('');
  const [recall, setRecall] = useState<MemoryRecallMode>('ambient');
  const [kindMode, setKindMode] = useState<string>('decision');
  const [customKind, setCustomKind] = useState('');
  const [conceptsText, setConceptsText] = useState('');
  const [triggersText, setTriggersText] = useState('');
  const [scopeAgents, setScopeAgents] = useState<string[]>([]);
  const [scopeModes, setScopeModes] = useState<SkillMode[]>([]);
  const [priorityText, setPriorityText] = useState('50');
  const [body, setBody] = useState('');
  const [rawMarkdown, setRawMarkdown] = useState('');
  const [metaRecord, setMetaRecord] = useState<Record<string, unknown>>({});
  const [linksList, setLinksList] = useState<MemoryDraft['links']>([]);

  const [formError, setFormError] = useState<string | null>(null);
  const [stagedDecision, setStagedDecision] = useState<StagedBudgetDecisionInfo | null>(null);
  const [parseWarnings, setParseWarnings] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);

  const applyDraftToForm = (draft: MemoryDraft) => {
    setSlug(draft.slug);
    setTitle(draft.title);
    setRecall(draft.recall);
    const lowerKind = draft.kind.trim().toLowerCase();
    if ((BUILTIN_MEMORY_KINDS as readonly string[]).includes(lowerKind)) {
      setKindMode(lowerKind);
      setCustomKind('');
    } else {
      setKindMode('custom');
      setCustomKind(lowerKind.startsWith('custom:') ? draft.kind.slice('custom:'.length) : draft.kind);
    }
    setConceptsText(draft.concepts.join(', '));
    setTriggersText(draft.triggers.join(', '));
    setScopeAgents([...draft.scope.agents]);
    setScopeModes([...draft.scope.modes]);
    setPriorityText(String(draft.priority));
    setBody(draft.body);
    setMetaRecord({ ...(draft.meta ?? {}) });
    setLinksList(draft.links.map((l) => ({ ...l })));
  };

  useEffect(() => {
    if (!visible) return;
    const baseDraft = memory
      ? memoryToDraft(memory)
      : createEmptyMemoryDraft(initialDraft ?? {});
    if (!isAdmin && !memory && baseDraft.recall === 'pinned') {
      baseDraft.recall = 'ambient';
    }
    applyDraftToForm(baseDraft);
    setRawMarkdown(renderMemoryMarkdown(baseDraft));
    setEditorTab('form');
    setFormError(null);
    setStagedDecision(null);
    setParseWarnings([]);
    setSaving(false);
    setConfirmDelete(false);
    setDeleting(false);
  }, [visible, memory, initialDraft, isAdmin]);

  const sortedAgentIds = useMemo(() => {
    const ids = new Set<string>();
    for (const a of agents) {
      if (a.agent_id?.trim()) ids.add(a.agent_id.trim());
    }
    for (const scoped of scopeAgents) {
      if (scoped.trim()) ids.add(scoped.trim());
    }
    return Array.from(ids).sort((a, b) => a.localeCompare(b));
  }, [agents, scopeAgents]);

  const effectiveKind = useMemo(() => {
    if (kindMode === 'custom') {
      return normalizeMemoryKindInput(customKind ? `custom:${customKind}` : 'decision');
    }
    return normalizeMemoryKindInput(kindMode);
  }, [customKind, kindMode]);

  const parsedConcepts = useMemo(
    () => normalizeConceptList(parseCsvTokens(conceptsText)),
    [conceptsText],
  );
  const parsedTriggers = useMemo(
    () => normalizeTriggerList(parseCsvTokens(triggersText)),
    [triggersText],
  );

  const parsedPriority = useMemo(() => {
    const n = Number(priorityText.trim());
    if (!Number.isFinite(n)) return null;
    const rounded = Math.round(n);
    if (rounded < 0 || rounded > 100) return null;
    return rounded;
  }, [priorityText]);

  const buildCurrentDraft = (): MemoryDraft =>
    createEmptyMemoryDraft({
      slug: slug.trim() || slugifyMemoryText(title),
      title: title.trim(),
      body,
      recall,
      kind: effectiveKind,
      concepts: parsedConcepts,
      triggers: parsedTriggers,
      scope: { agents: scopeAgents, modes: scopeModes },
      priority: parsedPriority ?? 50,
      confidence: memory?.confidence ?? 'confirmed',
      links: linksList,
      meta: metaRecord,
    });

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const handleSwitchTab = (next: 'form' | 'markdown') => {
    if (next === editorTab) return;
    triggerHaptic();
    setFormError(null);
    setParseWarnings([]);

    if (next === 'markdown') {
      setRawMarkdown(renderMemoryMarkdown(buildCurrentDraft()));
      setEditorTab('markdown');
      return;
    }

    const parsed = parseMemoryMarkdown(rawMarkdown, buildCurrentDraft());
    if (parsed.error) {
      setFormError(parsed.error);
      return;
    }
    if (!isAdmin && parsed.draft.recall === 'pinned' && memory?.recall !== 'pinned') {
      parsed.draft.recall = 'ambient';
      parsed.warnings.push('Only admins can pin memories; switched recall mode to ambient.');
    }
    applyDraftToForm(parsed.draft);
    setParseWarnings(parsed.warnings);
    setEditorTab('form');
  };

  const toggleScopeAgent = (agentId: string) => {
    triggerHaptic();
    const lower = agentId.toLowerCase();
    setScopeAgents((prev) =>
      prev.some((a) => a.toLowerCase() === lower)
        ? prev.filter((a) => a.toLowerCase() !== lower)
        : [...prev, agentId],
    );
  };

  const toggleScopeMode = (mode: SkillMode) => {
    triggerHaptic();
    setScopeModes((prev) =>
      prev.includes(mode) ? prev.filter((m) => m !== mode) : [...prev, mode],
    );
  };

  const handleSave = async () => {
    if (saving || deleting || !canWrite || stagedDecision) return;
    setFormError(null);
    setStagedDecision(null);
    setParseWarnings([]);

    const targetProjectSlug = (projectSlug || memory?.project_slug || '').trim();
    if (!targetProjectSlug) {
      setFormError('No project selected — open a project before saving this memory.');
      return;
    }

    let draft: MemoryDraft;
    if (editorTab === 'markdown') {
      const parsed = parseMemoryMarkdown(rawMarkdown, buildCurrentDraft());
      if (parsed.error) {
        setFormError(parsed.error);
        return;
      }
      draft = parsed.draft;
    } else {
      if (parsedPriority === null) {
        setFormError('Priority must be a whole number from 0 to 100.');
        return;
      }
      draft = buildCurrentDraft();
    }

    const cleanTitle = draft.title.trim();
    const cleanBody = draft.body.trim();
    if (!cleanTitle) {
      setFormError('Title is required.');
      return;
    }
    if (Array.from(cleanTitle).length > MEMORY_LIMITS.titleMax) {
      setFormError(`Title must be at most ${MEMORY_LIMITS.titleMax} characters.`);
      return;
    }
    if (!cleanBody && !isRepoMemory) {
      setFormError('Memory body is required.');
      return;
    }
    if (Array.from(cleanBody).length > MEMORY_LIMITS.bodyMax) {
      setFormError(`Body must be at most ${MEMORY_LIMITS.bodyMax.toLocaleString()} characters.`);
      return;
    }
    if (draft.recall === 'pinned' && !isAdmin && memory?.recall !== 'pinned') {
      setFormError('Only admins can pin memories. Choose Ambient, Indexed, or Hidden.');
      return;
    }

    const cleanSlug = draft.slug.trim() ? slugifyMemoryText(draft.slug) : slugifyMemoryText(cleanTitle);

    setSaving(true);
    try {
      let saved: ProjectMemory;
      if (memory) {
        const patch: UpdateProjectMemoryInput = isRepoMemory
          ? {
              recall: draft.recall,
              priority: draft.priority,
            }
          : {
              slug: cleanSlug || undefined,
              title: cleanTitle,
              body: cleanBody,
              recall: draft.recall,
              kind: normalizeMemoryKindInput(draft.kind),
              concepts: normalizeConceptList(draft.concepts),
              triggers: normalizeTriggerList(draft.triggers),
              scope: draft.scope,
              priority: draft.priority,
              links: draft.links,
              meta: draft.meta,
            };
        saved = await api.updateProjectMemory(memory.id, patch);
        const staged = extractStagedBudgetDecision(saved);
        if (staged) {
          bumpMemoryRevision();
          setStagedDecision(staged);
          scrollRef.current?.scrollTo({ y: 0, animated: true });
          showToast('Pinned budget full — Needs You Decision Card raised', 'warning');
          if (staged.memory) onSaved?.(staged.memory);
          return;
        }
        showToast(`Updated memory "${saved.title}"`, 'success');
      } else {
        const input: CreateProjectMemoryInput = {
          slug: cleanSlug || undefined,
          title: cleanTitle,
          body: cleanBody,
          recall: draft.recall,
          kind: normalizeMemoryKindInput(draft.kind),
          concepts: normalizeConceptList(draft.concepts),
          triggers: normalizeTriggerList(draft.triggers),
          scope: draft.scope,
          priority: draft.priority,
          confidence: 'confirmed',
          links: draft.links,
          meta: draft.meta,
        };
        saved = await api.createProjectMemory(targetProjectSlug, input);
        const staged = extractStagedBudgetDecision(saved);
        if (staged) {
          bumpMemoryRevision();
          setStagedDecision(staged);
          scrollRef.current?.scrollTo({ y: 0, animated: true });
          showToast('Pinned budget full — Needs You Decision Card raised', 'warning');
          if (staged.memory) onSaved?.(staged.memory);
          return;
        }
        showToast(`Saved memory "${saved.title}"`, 'success');
      }
      bumpMemoryRevision();
      onSaved?.(saved);
      onClose();
    } catch (err) {
      const staged = extractStagedBudgetDecision(err);
      if (staged) {
        bumpMemoryRevision();
        setStagedDecision(staged);
        scrollRef.current?.scrollTo({ y: 0, animated: true });
        showToast('Pinned budget full — Needs You Decision Card raised', 'warning');
        if (staged.memory) onSaved?.(staged.memory);
      } else {
        setFormError(err instanceof Error ? err.message : 'Failed to save memory');
        scrollRef.current?.scrollTo({ y: 0, animated: true });
      }
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!canDelete || !memory || deleting || saving) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setDeleting(true);
    try {
      await api.deleteProjectMemory(memory.id);
      bumpMemoryRevision();
      showToast(`Deleted memory "${memory.title}"`, 'success');
      onDeleted?.(memory.id);
      onClose();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to delete memory');
    } finally {
      setDeleting(false);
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

  const labelStyle = [
    typography.caption,
    { color: colors.textMuted, fontWeight: '700' as const, letterSpacing: 0.4 },
  ];

  const headerTitle =
    modalTitle || (isEdit ? (canWrite ? 'Edit Memory' : 'View Memory') : 'New Memory');
  const bodyLength = Array.from(body).length;
  const bodyEstTokens = estimateMemoryTokens(title.trim().length + bodyLength);
  const availableKindTemplate = getMemoryKindTemplate(effectiveKind);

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
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.md,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 640,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.surface,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title={headerTitle}
            centerClearance={96}
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel memory editor"
                disabled={saving || deleting}
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: saving || deleting ? 0.5 : pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              canWrite && !stagedDecision ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={isEdit ? 'Save memory changes' : 'Create memory'}
                  disabled={saving || deleting}
                  onPress={() => void handleSave()}
                  style={({ pressed }) => ({
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    backgroundColor: colors.accent,
                    opacity: saving || deleting ? 0.55 : pressed ? 0.8 : 1,
                  })}
                >
                  {saving ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving memory" />
                  ) : (
                    <Icon name="check" size={13} color={colors.onAccent} />
                  )}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    {isEdit ? 'Save' : 'Create'}
                  </Text>
                </Pressable>
              ) : (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close memory viewer"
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
              )
            }
          />

          {/* Dual-Mode Segmented Tab Switcher (Form | Markdown + YAML) */}
          <View
            style={{
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              backgroundColor: colors.surface,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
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
                flex: 1,
                minWidth: 200,
              }}
            >
              {(['form', 'markdown'] as const).map((tab) => {
                const active = editorTab === tab;
                return (
                  <Pressable
                    key={tab}
                    accessibilityRole="tab"
                    accessibilityState={{ selected: active }}
                    onPress={() => handleSwitchTab(tab)}
                    style={({ pressed }) => ({
                      flex: 1,
                      minHeight: 34,
                      borderRadius: radius.sm,
                      borderCurve: 'continuous',
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      backgroundColor: active ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : 'transparent',
                      opacity: pressed && !active ? 0.72 : 1,
                    })}
                  >
                    <Icon
                      name={tab === 'form' ? 'layers' : 'file'}
                      size={13}
                      color={active ? colors.accent : colors.textSecondary}
                    />
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '600',
                        },
                      ]}
                    >
                      {tab === 'form' ? 'Form' : 'Markdown + YAML'}
                    </Text>
                  </Pressable>
                );
              })}
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Copy Markdown source"
              onPress={() => {
                const md =
                  editorTab === 'markdown' ? rawMarkdown : renderMemoryMarkdown(buildCurrentDraft());
                void copyText(md, 'Copied memory Markdown');
              }}
              style={({ pressed }) => ({
                minHeight: 34,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.canvas,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="copy" size={13} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Copy .md
              </Text>
            </Pressable>
          </View>

          <ScrollView
            ref={scrollRef}
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {isPinnedReadOnly ? (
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
                <Icon name="lock" size={15} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
                  Pinned memories are admin-managed. Sign in as an admin to edit, unpin, or delete this rule.
                </Text>
              </View>
            ) : null}

            {isOtherAuthorReadOnly ? (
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
                <Icon name="lock" size={15} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
                  {`Only ${memory?.author_id ? `@${memory.author_id}` : 'the original author'} or a hub admin can edit this memory.`}
                </Text>
              </View>
            ) : null}

            {isReadOnlyAccount && !isRepoMemory ? (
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
                <Icon name="lock" size={15} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
                  Read-only accounts can inspect memories but cannot create or edit them.
                </Text>
              </View>
            ) : null}

            {isRepoMemory ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: isAdmin ? colors.accentSoft : colors.warningSoft,
                  borderWidth: 1,
                  borderColor: isAdmin ? colors.accentBorder : colors.warningBorder,
                }}
              >
                <Icon
                  name={isAdmin ? 'code-branch' : 'lock'}
                  size={15}
                  color={isAdmin ? colors.accent : colors.warning}
                />
                <Text
                  style={[
                    typography.caption,
                    { color: isAdmin ? colors.accent : colors.warning, flex: 1, lineHeight: 17 },
                  ]}
                >
                  {isAdmin
                    ? `Loaded from repository file${memory?.repo_path ? ` (${memory.repo_path})` : ''}. Edit recall mode or priority override here, or update the file in the default branch to change its text.`
                    : `Loaded from repository file${memory?.repo_path ? ` (${memory.repo_path})` : ''}. Only hub admins can override recall mode or priority; update the file in the default branch to change its text.`}
                </Text>
              </View>
            ) : null}

            {stagedDecision ? (
              <View
                style={{
                  gap: spacing.xs + 2,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                  <Icon name="alert" size={15} color={colors.warning} />
                  <Text style={[typography.subhead, { color: colors.warning, fontWeight: '700', flex: 1 }]}>
                    Pinned budget full — Needs You Decision Card raised
                  </Text>
                  {stagedDecision.approvalId ? (
                    <Badge label={`Card ${stagedDecision.approvalId.slice(0, 8)}`} tone="warning" mono />
                  ) : null}
                </View>
                <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                  {stagedDecision.message}
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                  Resolve from the Needs You feed or tap Resolve Overflow… in Project Memory to evict, compact, keep ambient, or discard.
                </Text>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close editor and review staged decision"
                  onPress={onClose}
                  style={({ pressed }) => ({
                    alignSelf: 'flex-start',
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    justifyContent: 'center',
                    backgroundColor: colors.accent,
                    opacity: pressed ? 0.82 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Close &amp; Review
                  </Text>
                </Pressable>
              </View>
            ) : null}

            {formError ? (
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
                  {formError}
                </Text>
              </View>
            ) : null}

            {parseWarnings.length > 0 ? (
              <View
                style={{
                  gap: 4,
                  padding: spacing.sm + 2,
                  borderRadius: radius.md,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                {parseWarnings.map((w, idx) => (
                  <Text
                    key={`${idx}-${w}`}
                    style={[typography.caption, { color: colors.warning, lineHeight: 17 }]}
                  >
                    {`• ${w}`}
                  </Text>
                ))}
              </View>
            ) : null}

            {editorTab === 'markdown' ? (
              <View style={{ gap: spacing.xs }}>
                <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                  Open-knowledge format (`schema: bridge-memory/v1`). Edit YAML frontmatter and Markdown body directly; switch back to Form anytime to validate and preview structured fields.
                </Text>
                <BridgeTextInput
                  value={rawMarkdown}
                  onChangeText={setRawMarkdown}
                  editable={canWrite && !isRepoMemory && !saving}
                  multiline
                  autoCapitalize="none"
                  autoCorrect={false}
                  placeholder="---\nschema: bridge-memory/v1\ntitle: ...\nrecall: ambient\nkind: decision\n---\n\nWrite clear, durable guidance here..."
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.mono,
                    inputStyle,
                    {
                      minHeight: 320,
                      fontSize: 12.5,
                      lineHeight: 19,
                      textAlignVertical: 'top',
                    },
                  ]}
                />
              </View>
            ) : (
              <>
                {/* Title + Slug */}
                <View style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={labelStyle}>TITLE</Text>
                    <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                      {`${Array.from(title).length}/${MEMORY_LIMITS.titleMax}`}
                    </Text>
                  </View>
                  <BridgeTextInput
                    value={title}
                    onChangeText={setTitle}
                    editable={canWrite && !isRepoMemory && !saving}
                    placeholder="e.g. Isolate release build outputs per target"
                    placeholderTextColor={colors.textMuted}
                    maxLength={MEMORY_LIMITS.titleMax}
                    style={[typography.body, inputStyle]}
                  />
                  <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                    {`slug: ${slug.trim() || slugifyMemoryText(title) || 'auto-generated'}`}
                  </Text>
                </View>

                {/* Recall Mode Selector */}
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
                    <Text style={labelStyle}>RECALL MODE</Text>
                    {!isAdmin ? (
                      <Badge label="Pinning is admin-only" tone="warning" icon="lock" />
                    ) : null}
                  </View>
                  <View style={{ gap: 6 }}>
                    {MEMORY_RECALL_MODES.map((modeOption) => {
                      const meta = formatRecallModeMeta(modeOption);
                      const selected = recall === modeOption;
                      const pinLocked =
                        modeOption === 'pinned' && !isAdmin && memory?.recall !== 'pinned';
                      const disabled = !canWrite || saving || pinLocked;
                      return (
                        <Pressable
                          key={modeOption}
                          accessibilityRole="radio"
                          accessibilityState={{ selected, disabled }}
                          disabled={disabled}
                          onPress={() => {
                            triggerHaptic();
                            setRecall(modeOption);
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
                            opacity: pinLocked ? 0.5 : 1,
                          })}
                        >
                          <Icon
                            name={pinLocked ? 'lock' : meta.icon}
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
                              {pinLocked
                                ? 'Admin-only — save as Ambient and ask an admin to pin.'
                                : meta.description}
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
                </View>

                {/* Kind Picker + Custom Kind */}
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>KIND</Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {BUILTIN_MEMORY_KINDS.map((k) => {
                      const active = kindMode === k;
                      const kindMeta = formatMemoryKindMeta(k);
                      return (
                        <Pressable
                          key={k}
                          accessibilityRole="button"
                          accessibilityState={{ selected: active }}
                          disabled={!canWrite || isRepoMemory || saving}
                          onPress={() => {
                            triggerHaptic();
                            setKindMode(k);
                            if (getMemoryKindTemplate(k)) {
                              setBody((prev) => applyMemoryKindTemplate(prev, k, 'prefill'));
                            }
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            paddingHorizontal: spacing.sm + 4,
                            paddingVertical: 6,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : colors.canvas,
                            opacity: !canWrite || isRepoMemory ? 0.55 : 1,
                          })}
                        >
                          <Icon
                            name={kindMeta.icon}
                            size={12}
                            color={active ? colors.accent : colors.textSecondary}
                          />
                          <Text
                            style={[
                              typography.caption,
                              {
                                color: active ? colors.accent : colors.textSecondary,
                                fontWeight: active ? '700' : '600',
                              },
                            ]}
                          >
                            {kindMeta.label}
                          </Text>
                        </Pressable>
                      );
                    })}
                    <Pressable
                      accessibilityRole="button"
                      accessibilityState={{ selected: kindMode === 'custom' }}
                      disabled={!canWrite || isRepoMemory || saving}
                      onPress={() => {
                        triggerHaptic();
                        setKindMode('custom');
                      }}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm + 4,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: kindMode === 'custom' ? colors.accentBorder : colors.border,
                        backgroundColor:
                          kindMode === 'custom'
                            ? colors.accentSoft
                            : pressed
                              ? colors.surfaceRaised
                              : colors.canvas,
                        opacity: !canWrite || isRepoMemory ? 0.55 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: kindMode === 'custom' ? colors.accent : colors.textSecondary,
                            fontWeight: kindMode === 'custom' ? '700' : '600',
                          },
                        ]}
                      >
                        Custom…
                      </Text>
                    </Pressable>
                  </View>
                  {kindMode === 'custom' ? (
                    <BridgeTextInput
                      value={customKind}
                      onChangeText={setCustomKind}
                      editable={canWrite && !isRepoMemory && !saving}
                      autoCapitalize="none"
                      autoCorrect={false}
                      placeholder="e.g. runbook or release-notes (saved as custom:<slug>)"
                      placeholderTextColor={colors.textMuted}
                      style={[typography.mono, inputStyle]}
                    />
                  ) : null}
                </View>

                {/* Concepts & Triggers */}
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>CONCEPTS (COMMA-SEPARATED TAGS)</Text>
                  <BridgeTextInput
                    value={conceptsText}
                    onChangeText={setConceptsText}
                    editable={canWrite && !isRepoMemory && !saving}
                    autoCapitalize="none"
                    autoCorrect={false}
                    placeholder="e.g. builds, ios, database, api-contract"
                    placeholderTextColor={colors.textMuted}
                    style={[typography.mono, inputStyle]}
                  />
                  {parsedConcepts.length > 0 ? (
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                      {parsedConcepts.map((c) => (
                        <Badge key={c} label={`#${c}`} tone="neutral" mono />
                      ))}
                    </View>
                  ) : null}
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>TRIGGERS (KEYWORDS OR PATHS FOR RECALL BOOST)</Text>
                  <BridgeTextInput
                    value={triggersText}
                    onChangeText={setTriggersText}
                    editable={canWrite && !isRepoMemory && !saving}
                    autoCapitalize="none"
                    autoCorrect={false}
                    placeholder="e.g. xcodebuild, migrations, dispatch.toml"
                    placeholderTextColor={colors.textMuted}
                    style={[typography.mono, inputStyle]}
                  />
                </View>

                {/* Agent Scope & Turn Mode Scope */}
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>AGENT SCOPE</Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Leave as All agents, or restrict recall to specific agent handles.
                  </Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    <Pressable
                      accessibilityRole="button"
                      disabled={!canWrite || isRepoMemory || saving}
                      onPress={() => {
                        triggerHaptic();
                        setScopeAgents([]);
                      }}
                      style={{
                        paddingHorizontal: spacing.sm + 4,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: scopeAgents.length === 0 ? colors.accentBorder : colors.border,
                        backgroundColor:
                          scopeAgents.length === 0 ? colors.accentSoft : colors.canvas,
                        opacity: !canWrite || isRepoMemory ? 0.55 : 1,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: scopeAgents.length === 0 ? colors.accent : colors.textSecondary,
                            fontWeight: scopeAgents.length === 0 ? '700' : '600',
                          },
                        ]}
                      >
                        All agents
                      </Text>
                    </Pressable>
                    {sortedAgentIds.map((agentId) => {
                      const active = scopeAgents.some(
                        (a) => a.toLowerCase() === agentId.toLowerCase(),
                      );
                      return (
                        <Pressable
                          key={agentId}
                          accessibilityRole="button"
                          disabled={!canWrite || isRepoMemory || saving}
                          onPress={() => toggleScopeAgent(agentId)}
                          style={{
                            paddingHorizontal: spacing.sm + 4,
                            paddingVertical: 6,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active ? colors.accentSoft : colors.canvas,
                            opacity: !canWrite || isRepoMemory ? 0.55 : 1,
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
                            {`@${agentId}`}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </View>
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>TURN MODE SCOPE</Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    <Pressable
                      accessibilityRole="button"
                      disabled={!canWrite || isRepoMemory || saving}
                      onPress={() => {
                        triggerHaptic();
                        setScopeModes([]);
                      }}
                      style={{
                        paddingHorizontal: spacing.sm + 4,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: scopeModes.length === 0 ? colors.accentBorder : colors.border,
                        backgroundColor:
                          scopeModes.length === 0 ? colors.accentSoft : colors.canvas,
                        opacity: !canWrite || isRepoMemory ? 0.55 : 1,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: scopeModes.length === 0 ? colors.accent : colors.textSecondary,
                            fontWeight: scopeModes.length === 0 ? '700' : '600',
                          },
                        ]}
                      >
                        All modes
                      </Text>
                    </Pressable>
                    {MEMORY_SKILL_MODES.map((m) => {
                      const active = scopeModes.includes(m);
                      return (
                        <Pressable
                          key={m}
                          accessibilityRole="button"
                          disabled={!canWrite || isRepoMemory || saving}
                          onPress={() => toggleScopeMode(m)}
                          style={{
                            paddingHorizontal: spacing.sm + 4,
                            paddingVertical: 6,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active ? colors.accentSoft : colors.canvas,
                            opacity: !canWrite || isRepoMemory ? 0.55 : 1,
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

                {/* Priority */}
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>PRIORITY (0–100)</Text>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <BridgeTextInput
                      value={priorityText}
                      onChangeText={setPriorityText}
                      editable={canWrite && !saving}
                      keyboardType="number-pad"
                      maxLength={3}
                      style={[
                        typography.mono,
                        inputStyle,
                        { width: 76, textAlign: 'center' },
                      ]}
                    />
                    {PRIORITY_PRESETS.map((preset) => {
                      const active = parsedPriority === preset.value;
                      return (
                        <Pressable
                          key={preset.value}
                          accessibilityRole="button"
                          disabled={!canWrite || saving}
                          onPress={() => {
                            triggerHaptic();
                            setPriorityText(String(preset.value));
                          }}
                          style={{
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 6,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active ? colors.accentSoft : colors.canvas,
                            opacity: !canWrite ? 0.55 : 1,
                          }}
                        >
                          <Text
                            style={[
                              typography.caption,
                              {
                                color: active ? colors.accent : colors.textSecondary,
                                fontWeight: active ? '700' : '500',
                              },
                            ]}
                          >
                            {preset.label}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </View>
                </View>

                {/* Body */}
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
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <Text style={labelStyle}>BODY (MARKDOWN)</Text>
                      {availableKindTemplate && canWrite && !isRepoMemory && !saving ? (
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel={`Insert ${formatMemoryKindMeta(effectiveKind).label} template`}
                          onPress={() => {
                            triggerHaptic();
                            setBody((prev) => applyMemoryKindTemplate(prev, effectiveKind, 'insert'));
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 3,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: colors.accentBorder,
                            backgroundColor: colors.accentSoft,
                            opacity: pressed ? 0.78 : 1,
                          })}
                        >
                          <Icon name="sparkles" size={11} color={colors.accent} />
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                            Insert template
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        {
                          color:
                            bodyLength > MEMORY_LIMITS.bodyMax ? colors.danger : colors.textMuted,
                        },
                      ]}
                    >
                      {`${formatTokenCount(bodyEstTokens)} · ${bodyLength.toLocaleString()} / ${MEMORY_LIMITS.bodyMax.toLocaleString()}`}
                    </Text>
                  </View>
                  <BridgeTextInput
                    value={body}
                    onChangeText={setBody}
                    editable={canWrite && !isRepoMemory && !saving}
                    multiline
                    placeholder="Capture durable project facts, rules, gotchas, or architectural decisions…"
                    placeholderTextColor={colors.textMuted}
                    style={[
                      typography.body,
                      inputStyle,
                      { minHeight: 150, textAlignVertical: 'top' },
                    ]}
                  />
                </View>

                {/* Delete section */}
                {canDelete ? (
                  <View
                    style={{
                      marginTop: spacing.xs,
                      paddingTop: spacing.md,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                      gap: spacing.xs,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      disabled={deleting || saving}
                      onPress={() => void handleDelete()}
                      style={({ pressed }) => ({
                        minHeight: 40,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.md,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 6,
                        backgroundColor: confirmDelete ? colors.danger : colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: deleting || saving ? 0.5 : pressed ? 0.8 : 1,
                      })}
                    >
                      {deleting ? (
                        <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Deleting memory" />
                      ) : (
                        <Icon
                          name="trash"
                          size={14}
                          color={confirmDelete ? colors.onAccent : colors.danger}
                        />
                      )}
                      <Text
                        style={[
                          typography.subhead,
                          {
                            color: confirmDelete ? colors.onAccent : colors.danger,
                            fontWeight: '700',
                          },
                        ]}
                      >
                        {confirmDelete ? 'Tap again to permanently delete' : 'Delete Memory'}
                      </Text>
                    </Pressable>
                    {confirmDelete ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setConfirmDelete(false)}
                        style={{ alignSelf: 'center', paddingVertical: 4 }}
                      >
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          Cancel delete
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                ) : null}
              </>
            )}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
