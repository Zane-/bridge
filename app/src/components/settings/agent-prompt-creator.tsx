import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput, type BridgeTextInputRef } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import {
  AGENT_PROMPT_CHANNEL,
  applyPromptPreset,
  sortSelectableAgents,
  validateAgentPromptSubmission,
  type AgentPromptPreset,
} from '@/lib/agent-prompt-creators';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence } from '@/types/bridge';

function selectionHaptic() {
  if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
}

export interface CreatorTab<K extends string> {
  key: K;
  label: string;
  icon?: React.ComponentProps<typeof Icon>['name'];
}

/** Single-row segmented switcher in Chat's standard active-tab style. */
export function CreatorTabSwitcher<K extends string>({
  tabs,
  activeKey,
  onSelect,
  disabled = false,
}: {
  tabs: readonly CreatorTab<K>[];
  activeKey: K;
  onSelect: (key: K) => void;
  disabled?: boolean;
}) {
  const { colors } = useAppTheme();
  return (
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
      {tabs.map((tab) => {
        const active = tab.key === activeKey;
        return (
          <Pressable
            key={tab.key}
            accessibilityRole="tab"
            accessibilityState={{ selected: active, disabled }}
            aria-selected={active}
            disabled={disabled}
            onPress={() => {
              if (active) return;
              selectionHaptic();
              onSelect(tab.key);
            }}
            style={{
              flex: 1,
              minHeight: 34,
              flexDirection: 'row',
              gap: 5,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: active ? colors.accentSoft : 'transparent',
              borderWidth: 1,
              borderColor: active ? colors.accentBorder : 'transparent',
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: spacing.sm,
              opacity: disabled && !active ? 0.5 : 1,
            }}
          >
            {tab.icon ? (
              <Icon name={tab.icon} size={13} color={active ? colors.accent : colors.textSecondary} />
            ) : null}
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                { color: active ? colors.accent : colors.textSecondary, fontWeight: active ? '700' : '500' },
              ]}
            >
              {tab.label}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}

export interface AgentPromptCreatorProps {
  /** Project the request is posted to (`#general`); an empty slug blocks submission. */
  projectSlug: string;
  /** Short heading, e.g. "Create with an Agent". */
  title: string;
  /** One-line explanation under the heading. */
  description: string;
  /** MCP tool the agent will call, shown in the info line. */
  toolName: string;
  presets: readonly AgentPromptPreset[];
  placeholder: string;
  /** CTA suffix after `Ask @agent to …`, e.g. "Create Skill". */
  actionLabel: string;
  /** Changing this resets the request text and error (e.g. new editor or project switch). */
  resetKey?: string;
  /** Sends the request; throw to show the error inline. The parent shows the toast and closes. */
  onSubmit: (agent: AgentPresence, userPrompt: string) => Promise<void>;
  onCancel: () => void;
}

export function AgentPromptCreator({
  projectSlug,
  title,
  description,
  toolName,
  presets,
  placeholder,
  actionLabel,
  resetKey,
  onSubmit,
  onCancel,
}: AgentPromptCreatorProps) {
  const { colors } = useAppTheme();
  const { agents, humanMembersById } = useBridgeStore();
  const inputRef = useRef<BridgeTextInputRef | null>(null);
  const mountedRef = useRef(true);

  const [selectedAgentId, setSelectedAgentId] = useState('');
  const [userPrompt, setUserPrompt] = useState('');
  const [sending, setSending] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const sortedAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  useEffect(() => {
    setSelectedAgentId((prev) => {
      if (prev && sortedAgents.some((a) => a.agent_id === prev)) return prev;
      return sortedAgents[0]?.agent_id ?? '';
    });
  }, [sortedAgents]);

  useEffect(() => {
    setUserPrompt('');
    setErrorMsg(null);
    setSending(false);
  }, [resetKey, projectSlug]);

  const selectedAgent = useMemo(
    () => sortedAgents.find((a) => a.agent_id === selectedAgentId) ?? sortedAgents[0] ?? null,
    [selectedAgentId, sortedAgents],
  );

  const handlePreset = useCallback((preset: AgentPromptPreset) => {
    selectionHaptic();
    setErrorMsg(null);
    setUserPrompt((prev) => applyPromptPreset(prev, preset.prompt));
    requestAnimationFrame(() => inputRef.current?.focus());
  }, []);

  const handleSubmit = useCallback(async () => {
    if (sending) return;
    const validation = validateAgentPromptSubmission({
      agentId: selectedAgent?.agent_id,
      projectSlug,
      userPrompt,
    });
    if (validation || !selectedAgent) {
      setErrorMsg(validation ?? 'Select an agent to ask.');
      return;
    }
    setSending(true);
    setErrorMsg(null);
    try {
      await onSubmit(selectedAgent, userPrompt.trim());
      if (Platform.OS !== 'web') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      if (mountedRef.current) setUserPrompt('');
    } catch (err) {
      if (mountedRef.current) setErrorMsg(err instanceof Error ? err.message : 'Could not send agent request');
    } finally {
      if (mountedRef.current) setSending(false);
    }
  }, [onSubmit, projectSlug, selectedAgent, sending, userPrompt]);

  const noAgents = sortedAgents.length === 0;
  const canSubmit = !sending && !noAgents && Boolean(projectSlug.trim()) && Boolean(userPrompt.trim());

  return (
    <View style={{ gap: spacing.md }}>
      <View style={{ gap: 4 }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="sparkles" size={15} color={colors.accent} />
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>{title}</Text>
        </View>
        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>{description}</Text>
      </View>

      {noAgents ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.xs,
            padding: spacing.sm + 2,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            backgroundColor: colors.surfaceMuted,
          }}
        >
          <Icon name="info" size={14} color={colors.textMuted} />
          <Text style={[typography.caption, { color: colors.textMuted, flex: 1, lineHeight: 17 }]}>
            No agents are registered on this Hub yet. Connect an agent, then ask it here.
          </Text>
        </View>
      ) : (
        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Agent to ask</Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {sortedAgents.map((agent) => {
              const active = selectedAgent?.agent_id === agent.agent_id;
              return (
                <Pressable
                  key={agent.agent_id}
                  accessibilityRole="button"
                  accessibilityLabel={`Ask ${agent.display_name || agent.agent_id}${agent.online ? ' (online)' : ''}`}
                  accessibilityState={{ selected: active }}
                  disabled={sending}
                  onPress={() => {
                    setSelectedAgentId(agent.agent_id);
                    setErrorMsg(null);
                    selectionHaptic();
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    minHeight: 36,
                    paddingLeft: 6,
                    paddingRight: spacing.sm + 4,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                    backgroundColor: active ? colors.accentSoft : pressed ? colors.surfaceRaised : colors.canvas,
                    opacity: sending ? 0.5 : 1,
                  })}
                >
                  <Avatar
                    name={agent.display_name || agent.agent_id}
                    agentId={agent.agent_id}
                    avatarUrl={agent.avatar_url}
                    size={22}
                    online={agent.online}
                  />
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.caption,
                      { color: active ? colors.accent : colors.text, fontWeight: active ? '700' : '600', flexShrink: 1 },
                    ]}
                  >
                    {agent.display_name || `@${agent.agent_id}`}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>
      )}

      <View style={{ gap: spacing.xs }}>
        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Starters</Text>
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
          {presets.map((preset) => (
            <Pressable
              key={preset.label}
              accessibilityRole="button"
              accessibilityLabel={`Use starter: ${preset.label}`}
              disabled={sending || noAgents}
              onPress={() => handlePreset(preset)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 6,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                opacity: sending || noAgents ? 0.5 : 1,
              })}
            >
              <Icon name="plus" size={11} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {preset.label}
              </Text>
            </Pressable>
          ))}
        </View>
      </View>

      <View style={{ gap: spacing.xs }}>
        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
          Describe it in plain English
        </Text>
        <BridgeTextInput
          ref={inputRef}
          value={userPrompt}
          onChangeText={(text) => {
            setUserPrompt(text);
            if (errorMsg) setErrorMsg(null);
          }}
          placeholder={placeholder}
          placeholderTextColor={colors.textMuted}
          multiline
          numberOfLines={4}
          editable={!sending && !noAgents}
          style={[
            typography.body,
            {
              minHeight: 96,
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

      <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}>
        <View style={{ paddingTop: 1 }}>
          <Icon name="shield" size={13} color={colors.textMuted} />
        </View>
        <Text style={[typography.caption, { color: colors.textMuted, flex: 1, lineHeight: 17 }]}>
          {`Posts to #${AGENT_PROMPT_CHANNEL} mentioning the agent, which calls `}
          <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5 }]}>{toolName}</Text>
          {' over MCP and replies with a summary.'}
        </Text>
      </View>

      {errorMsg ? (
        <View
          style={{
            padding: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.dangerSoft,
            borderWidth: 1,
            borderColor: colors.dangerBorder,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>{errorMsg}</Text>
        </View>
      ) : null}

      <View style={{ flexDirection: 'row', justifyContent: 'flex-end', flexWrap: 'wrap', gap: spacing.sm }}>
        <Pressable
          accessibilityRole="button"
          disabled={sending}
          onPress={onCancel}
          style={({ pressed }) => ({
            minHeight: 38,
            paddingHorizontal: spacing.md,
            borderRadius: radius.sm,
            justifyContent: 'center',
            borderWidth: 1,
            borderColor: colors.border,
            backgroundColor: colors.canvas,
            opacity: sending ? 0.5 : pressed ? 0.78 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Cancel</Text>
        </Pressable>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={selectedAgent ? `Ask @${selectedAgent.agent_id} to ${actionLabel}` : 'Select an agent'}
          disabled={!canSubmit}
          onPress={() => void handleSubmit()}
          style={({ pressed }) => ({
            minHeight: 38,
            paddingHorizontal: spacing.lg,
            borderRadius: radius.sm,
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            flexShrink: 1,
            backgroundColor: colors.accent,
            opacity: !canSubmit ? 0.5 : pressed ? 0.82 : 1,
          })}
        >
          {sending ? (
            <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Sending request" />
          ) : (
            <Icon name="sparkles" size={14} color={colors.onAccent} />
          )}
          <Text numberOfLines={1} style={[typography.caption, { color: colors.onAccent, fontWeight: '700', flexShrink: 1 }]}>
            {sending
              ? `Sending to #${AGENT_PROMPT_CHANNEL}…`
              : selectedAgent
                ? `Ask @${selectedAgent.agent_id} to ${actionLabel}`
                : 'Select an Agent'}
          </Text>
        </Pressable>
      </View>
    </View>
  );
}
