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

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput, type BridgeTextInputRef } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { sortSelectableAgents } from '@/lib/agent-prompt-creators';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, Message } from '@/types/bridge';
import type { FlowDraft, FlowRecord, FlowStepDiffKind } from '@/types/flows';

export interface FlowCopilotPanelProps {
  visible: boolean;
  inline?: boolean;
  projectSlug: string;
  activeFlow?: FlowRecord | null;
  draft: FlowDraft | null;
  agents: AgentPresence[];
  messages: Message[];
  busy?: boolean;
  onClose: () => void;
  onStartDraft: (opts: { prompt?: string; flowId?: string; agentId?: string }) => Promise<void>;
  onSendRefinement: (prompt: string, agentId?: string) => Promise<void>;
  onDryRunDraft: () => Promise<void>;
  onPublishDraft: () => Promise<void>;
  onDiscardDraft: () => Promise<void>;
  onOpenDraftThread?: (threadId: string) => void;
}

const STARTER_PROMPTS = [
  {
    label: 'PR Security & Review Guard',
    prompt:
      'When a PR touches crates/ or app/src/, run hub verification suites, run cross-model diff review, and gate high-severity findings behind human approval.',
  },
  {
    label: 'CI Failure Self-Healer (+ Custom Block)',
    prompt:
      'When GitHub CI checks fail, triage the failing logs, synthesize a custom flaky-test detector block if needed, and open a fix proposal for review.',
  },
  {
    label: 'Weekday Release Digest',
    prompt:
      'Every weekday at 9am, gather merged PRs from the last 24 hours, summarize changes, and post a clean release digest to #general.',
  },
];

const REFINEMENT_CHIPS = [
  { label: '+ Human approval gate', prompt: 'Add a human approval gate before posting external changes.' },
  { label: 'Filter paths: crates/', prompt: 'Restrict the trigger to only fire when files in crates/ change.' },
  { label: '+ Run verify suite', prompt: 'Add a deterministic tests.run_suite step before agent review.' },
  { label: '+ Notify #reviews', prompt: 'Post a concise summary to #reviews when the flow finishes.' },
];

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function isCanvasSyncMessage(msg: Message): boolean {
  if (msg.source === 'system') return true;
  if (msg.external_ref?.startsWith('flow-draft-edit:')) return true;
  return msg.body.trim().startsWith('[Canvas Edit');
}

function isUserMessage(msg: Message, agentIds: ReadonlySet<string>): boolean {
  if (isCanvasSyncMessage(msg)) return false;
  if (msg.source === 'mcp' || msg.source === 'dispatched') return false;
  if (agentIds.has(msg.author_id.toLowerCase())) return false;
  return true;
}

function diffBadgeSpec(kind: FlowStepDiffKind): {
  label: string;
  tone: 'success' | 'warning' | 'accent';
} {
  switch (kind) {
    case 'added':
      return { label: '+ Added', tone: 'success' };
    case 'updated':
      return { label: '~ Updated', tone: 'warning' };
    case 'draft_block':
      return { label: '✦ Draft Block', tone: 'accent' };
  }
}

export function FlowCopilotPanel({
  visible,
  inline = false,
  projectSlug,
  activeFlow = null,
  draft,
  agents,
  messages,
  busy = false,
  onClose,
  onStartDraft,
  onSendRefinement,
  onDryRunDraft,
  onPublishDraft,
  onDiscardDraft,
  onOpenDraftThread,
}: FlowCopilotPanelProps) {
  const { colors } = useAppTheme();
  const { humanMembersById } = useBridgeStore();
  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const inputRef = useRef<BridgeTextInputRef | null>(null);

  const [promptInput, setPromptInput] = useState('');
  const [selectedAgentId, setSelectedAgentId] = useState<string>('');
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const selectableAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  const agentIdSet = useMemo(
    () => new Set(selectableAgents.map((a) => a.agent_id.toLowerCase())),
    [selectableAgents],
  );

  useEffect(() => {
    if (draft?.assigned_agent_id) {
      setSelectedAgentId(draft.assigned_agent_id);
      return;
    }
    setSelectedAgentId((prev) => {
      if (prev && selectableAgents.some((a) => a.agent_id === prev)) return prev;
      return selectableAgents[0]?.agent_id ?? '';
    });
  }, [draft?.assigned_agent_id, selectableAgents]);

  // Filter messages to this draft's linked thread if present.
  const threadMessages = useMemo(() => {
    if (!draft) return [];
    if (!draft.thread_id) return messages;
    const expectedChannel = `thread:${draft.thread_id}`;
    const matching = messages.filter(
      (m) => m.channel === expectedChannel || m.channel === draft.thread_id,
    );
    return matching.length > 0 ? matching : messages;
  }, [draft, messages]);

  useEffect(() => {
    if (threadMessages.length > 0) {
      const id = setTimeout(() => {
        scrollRef.current?.scrollToEnd({ animated: true });
      }, 60);
      return () => clearTimeout(id);
    }
  }, [threadMessages.length, draft?.revision]);

  const activeAgent = useMemo(
    () => selectableAgents.find((a) => a.agent_id === selectedAgentId) ?? selectableAgents[0] ?? null,
    [selectableAgents, selectedAgentId],
  );

  const diffEntries = useMemo(() => {
    const lp = draft?.last_patch as
      | (Record<string, unknown> & { diff_step_ids?: Record<string, FlowStepDiffKind> })
      | null
      | undefined;
    if (!lp) return [] as Array<[string, FlowStepDiffKind]>;
    const map: Record<string, FlowStepDiffKind> = { ...(lp.diff_step_ids ?? {}) };
    if (Array.isArray(lp.added_steps)) {
      for (const id of lp.added_steps) {
        if (typeof id === 'string') map[id] = 'added';
      }
    }
    if (Array.isArray(lp.updated_steps)) {
      for (const id of lp.updated_steps) {
        if (typeof id === 'string' && !map[id]) map[id] = 'updated';
      }
    }
    if (Array.isArray(lp.synthesized_blocks)) {
      for (const id of lp.synthesized_blocks) {
        if (typeof id === 'string') map[id] = 'draft_block';
      }
    }
    return Object.entries(map) as Array<[string, FlowStepDiffKind]>;
  }, [draft?.last_patch]);

  const lastPatchSummary = useMemo(() => {
    const lp = draft?.last_patch as Record<string, unknown> | null | undefined;
    if (!lp) return '';
    if (typeof lp.summary === 'string' && lp.summary) return lp.summary;
    if (typeof lp.summary_line === 'string' && lp.summary_line) return lp.summary_line;
    return '';
  }, [draft?.last_patch]);

  const isLastPatchFromCanvas = useMemo(() => {
    const lp = draft?.last_patch as Record<string, unknown> | null | undefined;
    return lp?.source === 'canvas' || lp?.actor_kind === 'human';
  }, [draft?.last_patch]);

  const showSyntheticSyncBanner = useMemo(() => {
    if (!draft || !isLastPatchFromCanvas) return false;
    const revMarker = `rev ${draft.revision}`;
    const altMarker = `r${draft.revision}`;
    return !threadMessages.some(
      (m) => isCanvasSyncMessage(m) && (m.body.includes(revMarker) || m.body.includes(altMarker)),
    );
  }, [draft, isLastPatchFromCanvas, threadMessages]);

  const handleSubmit = useCallback(
    async (explicitPrompt?: string) => {
      const text = (explicitPrompt ?? promptInput).trim();
      if (!text || submitting || busy) return;
      setSubmitting(true);
      setErrorMsg(null);
      try {
        if (!draft) {
          await onStartDraft({
            prompt: text,
            flowId: activeFlow?.id,
            agentId: activeAgent?.agent_id,
          });
        } else {
          await onSendRefinement(text, activeAgent?.agent_id);
        }
        setPromptInput('');
      } catch (err) {
        setErrorMsg(err instanceof Error ? err.message : 'Failed to send prompt to Flow Co-pilot.');
      } finally {
        setSubmitting(false);
      }
    },
    [activeAgent?.agent_id, activeFlow?.id, busy, draft, onSendRefinement, onStartDraft, promptInput, submitting],
  );

  const handleStartRefineCurrent = useCallback(async () => {
    if (!activeFlow || submitting || busy) return;
    selectionHaptic();
    setSubmitting(true);
    setErrorMsg(null);
    try {
      await onStartDraft({
        flowId: activeFlow.id,
        agentId: activeAgent?.agent_id,
      });
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not open draft session.');
    } finally {
      setSubmitting(false);
    }
  }, [activeAgent?.agent_id, activeFlow, busy, onStartDraft, submitting]);

  const isBusy = busy || submitting;

  const renderAgentSelector = () => {
    if (selectableAgents.length === 0) {
      return (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            padding: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.surfaceMuted,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
          }}
        >
          <Icon name="info" size={13} color={colors.textMuted} />
          <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
            No agents online yet — drafts will queue until an agent connects.
          </Text>
        </View>
      );
    }

    return (
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={{ gap: 6, alignItems: 'center' }}
      >
        {selectableAgents.map((ag) => {
          const selected = activeAgent?.agent_id === ag.agent_id;
          return (
            <Pressable
              key={ag.agent_id}
              accessibilityRole="button"
              accessibilityState={{ selected }}
              disabled={isBusy}
              onPress={() => {
                selectionHaptic();
                setSelectedAgentId(ag.agent_id);
              }}
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingLeft: 5,
                paddingRight: 9,
                paddingVertical: 4,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: selected ? colors.accentBorder : colors.border,
                backgroundColor: selected ? colors.accentSoft : colors.canvas,
              }}
            >
              <Avatar
                name={ag.display_name || ag.agent_id}
                agentId={ag.agent_id}
                avatarUrl={ag.avatar_url}
                size={18}
                online={ag.online}
              />
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  {
                    fontSize: 11.5,
                    color: selected ? colors.accent : colors.textSecondary,
                    fontWeight: selected ? '700' : '600',
                  },
                ]}
              >
                {ag.display_name || `@${ag.agent_id}`}
              </Text>
            </Pressable>
          );
        })}
      </ScrollView>
    );
  };

  const renderPanelBody = () => {
    if (!draft) {
      return (
        <ScrollView
          style={{ flex: 1 }}
          contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
          keyboardShouldPersistTaps="handled"
        >
          {/* Intro Card */}
          <View
            style={{
              padding: spacing.md,
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              backgroundColor: colors.accentSoft,
              gap: spacing.sm,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="sparkles" size={16} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
                Conversational Flow Co-pilot
              </Text>
            </View>
            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
              Describe a workflow in plain English — an agent drafts typed triggers, steps, and
              custom YAML+MD blocks live on the canvas. Switch between chatting and dragging cards
              manually with automatic revision sync.
            </Text>
            {activeFlow ? (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={isBusy}
                  onPress={() => void handleStartRefineCurrent()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: isBusy ? 0.6 : pressed ? 0.85 : 1,
                  })}
                >
                  {isBusy ? (
                    <BridgeLoader size="xs" color={colors.onAccent} />
                  ) : (
                    <Icon name="sparkles" size={13} color={colors.onAccent} />
                  )}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Refine &ldquo;{activeFlow.name}&rdquo;
                  </Text>
                </Pressable>
              </View>
            ) : null}
          </View>

          {/* Agent Picker */}
          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
              Authoring Agent ({projectSlug})
            </Text>
            {renderAgentSelector()}
          </View>

          {/* Starter Prompts */}
          <View style={{ gap: spacing.xs + 2 }}>
            <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
              One-Tap Starters
            </Text>
            <View style={{ gap: spacing.xs + 2 }}>
              {STARTER_PROMPTS.map((starter) => (
                <Pressable
                  key={starter.label}
                  accessibilityRole="button"
                  disabled={isBusy}
                  onPress={() => {
                    selectionHaptic();
                    void handleSubmit(starter.prompt);
                  }}
                  style={({ pressed }) => ({
                    padding: spacing.sm + 4,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                    gap: 3,
                    opacity: isBusy ? 0.6 : 1,
                  })}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                    <Icon name="sparkles" size={12} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                      {starter.label}
                    </Text>
                  </View>
                  <Text
                    numberOfLines={2}
                    style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}
                  >
                    {starter.prompt}
                  </Text>
                </Pressable>
              ))}
            </View>
          </View>

          {/* Natural-Language Draft Composer */}
          <View style={{ gap: spacing.xs + 2 }}>
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
              Describe your Flow
            </Text>
            <BridgeTextInput
              ref={inputRef}
              value={promptInput}
              onChangeText={(txt) => {
                setPromptInput(txt);
                if (errorMsg) setErrorMsg(null);
              }}
              placeholder="e.g. When a PR opens, run tests, review the diff with an opposite model, and request approval on high findings…"
              placeholderTextColor={colors.textMuted}
              multiline
              numberOfLines={4}
              editable={!isBusy}
              style={[
                typography.subhead,
                {
                  minHeight: 92,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  textAlignVertical: 'top',
                },
              ]}
            />
            {errorMsg ? (
              <Text style={[typography.caption, { color: colors.danger }]}>{errorMsg}</Text>
            ) : null}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Draft Flow with Agent"
              disabled={isBusy || !promptInput.trim()}
              onPress={() => void handleSubmit()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 6,
                minHeight: MIN_TOUCH_TARGET - 4,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: isBusy || !promptInput.trim() ? 0.5 : pressed ? 0.84 : 1,
              })}
            >
              {isBusy ? (
                <BridgeLoader size="xs" color={colors.onAccent} />
              ) : (
                <Icon name="sparkles" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                {isBusy
                  ? 'Drafting Flow…'
                  : activeAgent
                    ? `Draft with ${activeAgent.display_name || `@${activeAgent.agent_id}`}`
                    : 'Draft Flow with Agent'}
              </Text>
            </Pressable>
          </View>
        </ScrollView>
      );
    }

    // Active Draft Session UI
    return (
      <View style={{ flex: 1 }}>
        {/* Draft Control Header */}
        <View
          style={{
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm + 2,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            backgroundColor: colors.surfaceMuted,
            gap: spacing.xs + 2,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: 6,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: 5,
                flex: 1,
                minWidth: 0,
              }}
            >
              <Badge label={`Draft · rev ${draft.revision}`} tone="accent" icon="sparkles" />
              {draft.draft_blocks.length > 0 ? (
                <Badge
                  label={`✦ ${draft.draft_blocks.length} draft block${draft.draft_blocks.length === 1 ? '' : 's'}`}
                  tone="warning"
                />
              ) : null}
            </View>
            {draft.thread_id && onOpenDraftThread ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => onOpenDraftThread(draft.thread_id!)}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  paddingHorizontal: 8,
                  paddingVertical: 4,
                  borderRadius: radius.xs,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                }}
              >
                <Icon name="external-link" size={11} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontSize: 11, fontWeight: '600' }]}>
                  Thread
                </Text>
              </Pressable>
            ) : null}
          </View>

          {renderAgentSelector()}

          {/* Latest Step Diff Badges */}
          {diffEntries.length > 0 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5, alignItems: 'center' }}>
              {diffEntries.slice(0, 6).map(([stepKey, diffKind]) => {
                const spec = diffBadgeSpec(diffKind);
                return (
                  <Badge
                    key={`${stepKey}-${diffKind}`}
                    label={`${spec.label} ${stepKey}`}
                    tone={spec.tone}
                    mono
                  />
                );
              })}
            </View>
          ) : null}

          {/* Draft Lifecycle Buttons */}
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onDryRunDraft()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 30,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                opacity: isBusy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Icon name="shield" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                Dry Run Draft
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onPublishDraft()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 30,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: isBusy ? 0.5 : pressed ? 0.84 : 1,
              })}
            >
              <Icon name="check-circle" size={12} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 11.5 }]}>
                Publish Flow
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onDiscardDraft()}
              style={({ pressed }) => ({
                minHeight: 30,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                backgroundColor: colors.dangerSoft,
                justifyContent: 'center',
                opacity: isBusy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700', fontSize: 11.5 }]}>
                Discard
              </Text>
            </Pressable>
          </View>
        </View>

        {/* Live Linked Thread Messages Feed */}
        <ScrollView
          ref={scrollRef}
          style={{ flex: 1, backgroundColor: colors.canvas }}
          contentContainerStyle={{ padding: spacing.md, gap: spacing.sm + 2 }}
          keyboardShouldPersistTaps="handled"
        >
          {threadMessages.length === 0 ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                backgroundColor: colors.surface,
                gap: 4,
              }}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                Draft session active · rev {draft.revision}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                Send a refinement below or edit cards manually on the canvas — manual edits sync
                into this thread automatically so the agent stays in lockstep.
              </Text>
            </View>
          ) : (
            threadMessages.map((msg) => {
              if (isCanvasSyncMessage(msg)) {
                return (
                  <View
                    key={msg.seq}
                    style={{
                      alignSelf: 'center',
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      paddingHorizontal: spacing.sm + 4,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      backgroundColor: colors.surfaceMuted,
                      maxWidth: '94%',
                    }}
                  >
                    <Icon name="refresh" size={11} color={colors.accent} />
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.textSecondary, fontSize: 11, flexShrink: 1 },
                      ]}
                    >
                      {msg.body}
                    </Text>
                  </View>
                );
              }

              const fromUser = isUserMessage(msg, agentIdSet);
              return (
                <View
                  key={msg.seq}
                  style={{
                    alignSelf: fromUser ? 'flex-end' : 'flex-start',
                    maxWidth: '90%',
                    padding: spacing.sm + 4,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: fromUser ? colors.accentBorder : colors.border,
                    backgroundColor: fromUser ? colors.accentSoft : colors.surface,
                    gap: 4,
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
                      style={[
                        typography.caption,
                        {
                          color: fromUser ? colors.accent : colors.text,
                          fontWeight: '700',
                          fontSize: 11.5,
                        },
                      ]}
                    >
                      {fromUser ? 'You' : msg.author_display || `@${msg.author_id}`}
                    </Text>
                    <RelativeTime
                      iso={msg.created_at}
                      style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}
                    />
                  </View>
                  <Text
                    style={[
                      typography.subhead,
                      { color: colors.text, fontSize: 13, lineHeight: 19 },
                    ]}
                  >
                    {msg.body}
                  </Text>
                </View>
              );
            })
          )}

          {showSyntheticSyncBanner ? (
            <View
              style={{
                alignSelf: 'center',
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.sm + 4,
                paddingVertical: 5,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                maxWidth: '94%',
              }}
            >
              <Icon name="refresh" size={11} color={colors.accent} />
              <Text
                style={[
                  typography.caption,
                  { color: colors.accent, fontSize: 11, fontWeight: '600', flexShrink: 1 },
                ]}
              >
                {`Synced manual edit · rev ${draft.revision}${lastPatchSummary ? ` — ${lastPatchSummary}` : ''}`}
              </Text>
            </View>
          ) : null}
        </ScrollView>

        {/* Refinement Chips + Follow-up Composer */}
        <View
          style={{
            borderTopWidth: 1,
            borderTopColor: colors.border,
            backgroundColor: colors.surface,
            padding: spacing.sm + 2,
            gap: spacing.xs + 2,
          }}
        >
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{ gap: 6 }}
          >
            {REFINEMENT_CHIPS.map((chip) => (
              <Pressable
                key={chip.label}
                accessibilityRole="button"
                disabled={isBusy}
                onPress={() => {
                  selectionHaptic();
                  void handleSubmit(chip.prompt);
                }}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                  opacity: isBusy ? 0.5 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontSize: 11 }]}>
                  {chip.label}
                </Text>
              </Pressable>
            ))}
          </ScrollView>

          {errorMsg ? (
            <Text style={[typography.caption, { color: colors.danger, fontSize: 11.5 }]}>
              {errorMsg}
            </Text>
          ) : null}

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
            <BridgeTextInput
              ref={inputRef}
              value={promptInput}
              onChangeText={(txt) => {
                setPromptInput(txt);
                if (errorMsg) setErrorMsg(null);
              }}
              onSubmitEditing={() => void handleSubmit()}
              returnKeyType="send"
              editable={!isBusy}
              placeholder="Refine this draft (e.g. add approval gate)…"
              placeholderTextColor={colors.textMuted}
              style={{
                flex: 1,
                minHeight: 40,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.canvas,
                color: colors.text,
                fontSize: 13.5,
              }}
            />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Send refinement prompt"
              disabled={isBusy || !promptInput.trim()}
              onPress={() => void handleSubmit()}
              style={({ pressed }) => ({
                width: 40,
                height: 40,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: isBusy || !promptInput.trim() ? 0.45 : pressed ? 0.84 : 1,
              })}
            >
              {isBusy ? (
                <BridgeLoader size="xs" color={colors.onAccent} />
              ) : (
                <Icon name="send" size={16} color={colors.onAccent} />
              )}
            </Pressable>
          </View>
        </View>
      </View>
    );
  };

  if (inline) {
    return <View style={{ flex: 1, backgroundColor: colors.surface }}>{renderPanelBody()}</View>;
  }

  return (
    <Modal
      visible={visible}
      transparent
      animationType="slide"
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Minimize Flow Co-pilot"
          onPress={onClose}
          style={{ flex: 1 }}
        />
        <View
          style={{
            height: '82%',
            backgroundColor: colors.surface,
            borderTopLeftRadius: radius.lg,
            borderTopRightRadius: radius.lg,
            borderTopWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <View style={{ alignItems: 'center', paddingTop: spacing.sm }}>
            <View
              style={{
                width: 38,
                height: 4,
                borderRadius: 2,
                backgroundColor: colors.neutralBorder,
              }}
            />
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
              gap: spacing.sm,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
              <Icon name="sparkles" size={16} color={colors.accent} />
              <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                Flow Co-pilot
              </Text>
              {draft ? (
                <Badge label={`rev ${draft.revision}`} tone="accent" mono />
              ) : null}
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Minimize to Canvas"
              onPress={onClose}
              style={({ pressed }) => ({
                minHeight: 34,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                Minimize
              </Text>
            </Pressable>
          </View>

          <View style={{ flex: 1 }}>{renderPanelBody()}</View>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
