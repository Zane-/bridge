import React, { useEffect, useMemo, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentTelemetry, WorkItem } from '@/types/bridge';

export type AssignRunMode = 'build' | 'plan' | 'review';

const RUN_MODES: {
  key: AssignRunMode;
  label: string;
  subtitle: string;
  directive: string;
}[] = [
  {
    key: 'build',
    label: 'Build in worktree',
    subtitle: 'Claim, edit, verify, and commit on an isolated worktree branch.',
    directive:
      'Claim this work item, implement and verify the acceptance criteria in your isolated worktree branch, commit your changes, and report back with test results.',
  },
  {
    key: 'plan',
    label: 'Plan + Decision',
    subtitle: 'Inspect code, outline tradeoffs, and raise a Decision card first.',
    directive:
      'Inspect the codebase without editing yet, propose a concrete plan, and raise a Decision Needed card if there are meaningful choices before building.',
  },
  {
    key: 'review',
    label: 'Review / Triage',
    subtitle: 'Read-only audit, check current branch/PR, and post findings.',
    directive:
      'Perform a read-only inspection / review of this item and report findings, blockers, or next steps without modifying files.',
  },
];

function telemetryTone(state?: AgentTelemetry['state']): BadgeTone {
  switch (state) {
    case 'working':
      return 'accent';
    case 'listening':
      return 'success';
    case 'needs_input':
    case 'silent':
      return 'warning';
    default:
      return 'muted';
  }
}

export function AssignRunModal({
  visible,
  item,
  onClose,
  onDispatched,
}: {
  visible: boolean;
  item: WorkItem | null;
  onClose: () => void;
  onDispatched?: (agentId: string) => void;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { agents, agentTelemetry, caller, postMessage, showToast } = useBridgeStore();

  const candidates = useMemo(() => {
    const me = caller?.agent_id?.toLowerCase();
    const filtered = agents.filter(
      (a) => !me || a.agent_id.toLowerCase() !== me,
    );
    return filtered.length > 0 ? filtered : agents;
  }, [agents, caller?.agent_id]);

  const telemetryById = useMemo(() => {
    const map = new Map<string, AgentTelemetry>();
    for (const t of agentTelemetry) {
      map.set(t.agent_id.toLowerCase(), t);
    }
    return map;
  }, [agentTelemetry]);

  const [selectedAgentId, setSelectedAgentId] = useState<string>('');
  const [mode, setMode] = useState<AssignRunMode>('build');
  const [instructions, setInstructions] = useState('');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (visible && item) {
      const preferred =
        (item.assignee_id &&
          candidates.find(
            (a) => a.agent_id.toLowerCase() === item.assignee_id?.toLowerCase(),
          )?.agent_id) ||
        candidates[0]?.agent_id ||
        '';
      setSelectedAgentId(preferred);
      setMode(item.kind === 'pr' ? 'review' : 'build');
      setInstructions('');
    }
  }, [visible, item, candidates]);

  const handleDispatch = async () => {
    if (!item || !selectedAgentId || submitting) return;
    setSubmitting(true);
    try {
      const modeSpec = RUN_MODES.find((m) => m.key === mode) ?? RUN_MODES[0];
      const openAcs = (item.acceptance_criteria ?? []).filter((ac) => !ac.done);
      const lines: string[] = [
        `[mode: ${mode}] @${selectedAgentId} Assign & Run — **${item.title}** (\`${item.priority}\`, \`${item.kind}\`)`,
        '',
        modeSpec.directive,
      ];
      if (openAcs.length > 0) {
        lines.push('', 'Open acceptance criteria:');
        for (const ac of openAcs.slice(0, 8)) {
          lines.push(`- [ ] ${ac.text}`);
        }
      }
      const trimmedNote = instructions.trim();
      if (trimmedNote) {
        lines.push('', `Operator note: ${trimmedNote}`);
      }

      await postMessage(`item:${item.id}`, lines.join('\n'), false);
      const agentName =
        candidates.find((a) => a.agent_id === selectedAgentId)?.display_name || selectedAgentId;
      showToast(`Dispatched ${agentName} (${modeSpec.label})`, 'success');
      onClose();
      onDispatched?.(selectedAgentId);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to dispatch run', 'danger');
    } finally {
      setSubmitting(false);
    }
  };

  if (!item) return null;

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
          backgroundColor: Platform.OS === 'ios' ? colors.surface : 'rgba(0,0,0,0.55)',
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'flex-end',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          paddingTop: Platform.OS === 'ios' ? 0 : insets.top + 24,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 560,
            maxHeight: Platform.OS === 'ios' ? undefined : '88%',
            backgroundColor: colors.surface,
            borderTopLeftRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderTopRightRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            paddingBottom: Math.max(insets.bottom, spacing.md),
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title="Assign & Run"
            subtitle={item.title}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Assign and Run"
                onPress={onClose}
                style={{
                  minWidth: 36,
                  minHeight: 36,
                  alignItems: 'center',
                  justifyContent: 'center',
                  borderRadius: radius.full,
                  backgroundColor: colors.surfaceRaised,
                }}
              >
                <Icon name="close" size={16} color={colors.textSecondary} />
              </Pressable>
            }
          />

          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{
              padding: spacing.lg,
              gap: spacing.lg,
            }}
          >
            {/* Agent Picker */}
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                Select Agent
              </Text>
              {candidates.length === 0 ? (
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No registered agents available to dispatch.
                </Text>
              ) : (
                <View style={{ gap: spacing.xs }}>
                  {candidates.map((agent) => {
                    const selected = selectedAgentId === agent.agent_id;
                    const tel = telemetryById.get(agent.agent_id.toLowerCase());
                    return (
                      <Pressable
                        key={agent.agent_id}
                        accessibilityRole="radio"
                        accessibilityState={{ checked: selected }}
                        onPress={() => setSelectedAgentId(agent.agent_id)}
                        style={({ pressed }) => ({
                          minHeight: 54,
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: spacing.sm,
                          paddingHorizontal: spacing.md,
                          paddingVertical: spacing.sm,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          backgroundColor: selected ? colors.accentSoft : colors.canvas,
                          borderWidth: selected ? 1.5 : 1,
                          borderColor: selected ? colors.accent : colors.border,
                          opacity: pressed ? 0.82 : 1,
                        })}
                      >
                        <Avatar
                          name={agent.display_name || agent.agent_id}
                          agentId={agent.agent_id}
                          avatarUrl={agent.avatar_url}
                          size={32}
                          online={agent.online}
                        />
                        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                          <Text
                            numberOfLines={1}
                            style={[typography.headline, { color: colors.text, fontSize: 14 }]}
                          >
                            {agent.display_name || agent.agent_id}
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, { color: colors.textMuted }]}
                          >
                            {`${agent.model || agent.agent_id}${tel ? ` · ${tel.running_runs} active · ${tel.claimed_items} claimed` : ''}`}
                          </Text>
                        </View>
                        {tel ? (
                          <Badge
                            label={tel.state.replace('_', ' ')}
                            tone={telemetryTone(tel.state)}
                          />
                        ) : null}
                      </Pressable>
                    );
                  })}
                </View>
              )}
            </View>

            {/* Execution Mode Picker */}
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                Run Mode
              </Text>
              <View style={{ gap: spacing.xs }}>
                {RUN_MODES.map((m) => {
                  const active = mode === m.key;
                  return (
                    <Pressable
                      key={m.key}
                      accessibilityRole="radio"
                      accessibilityState={{ checked: active }}
                      onPress={() => setMode(m.key)}
                      style={({ pressed }) => ({
                        minHeight: 48,
                        flexDirection: 'row',
                        alignItems: 'flex-start',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        backgroundColor: active ? colors.accentSoft : colors.canvas,
                        borderWidth: active ? 1.5 : 1,
                        borderColor: active ? colors.accent : colors.border,
                        opacity: pressed ? 0.82 : 1,
                      })}
                    >
                      <View
                        style={{
                          width: 18,
                          height: 18,
                          marginTop: 2,
                          borderRadius: 9,
                          borderWidth: 1.5,
                          borderColor: active ? colors.accent : colors.textMuted,
                          alignItems: 'center',
                          justifyContent: 'center',
                        }}
                      >
                        {active ? (
                          <View
                            style={{
                              width: 9,
                              height: 9,
                              borderRadius: 5,
                              backgroundColor: colors.accent,
                            }}
                          />
                        ) : null}
                      </View>
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text style={[typography.headline, { color: colors.text, fontSize: 14 }]}>
                          {m.label}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>
                          {m.subtitle}
                        </Text>
                      </View>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            {/* Optional Steering Note */}
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                Steering Note (Optional)
              </Text>
              <BridgeTextInput
                value={instructions}
                onChangeText={setInstructions}
                placeholder="Constraints, edge cases, or focus areas…"
                placeholderTextColor={colors.textMuted}
                multiline
                editable={!submitting}
                style={{
                  minHeight: 72,
                  maxHeight: 160,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  fontSize: 14,
                  textAlignVertical: 'top',
                }}
              />
            </View>

            {/* Dispatch CTA */}
            <Pressable
              accessibilityRole="button"
              disabled={!selectedAgentId || submitting}
              onPress={() => void handleDispatch()}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: spacing.xs,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                paddingHorizontal: spacing.lg,
                opacity: !selectedAgentId || submitting ? 0.45 : pressed ? 0.85 : 1,
              })}
            >
              {submitting ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Starting run" />
              ) : (
                <Icon name="terminal" size={15} color={colors.onAccent} />
              )}
              <Text style={[typography.headline, { color: colors.onAccent, fontSize: 14 }]}>
                {submitting ? 'Dispatching…' : 'Dispatch Scoped Run'}
              </Text>
            </Pressable>
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
