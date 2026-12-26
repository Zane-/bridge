import React from 'react';
import { Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import type { IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { classifyModel, formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { spacing, typography, useAppTheme } from '@/theme';
import type { DerivedAgentState } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

function telemetryBadge(state: DerivedAgentState): {
  label: string;
  tone: BadgeTone;
  icon: IconName;
  onlineDot: boolean;
} {
  switch (state) {
    case 'working':
      return { label: 'Working', tone: 'accent', icon: 'now', onlineDot: true };
    case 'needs_input':
      return { label: 'Needs input', tone: 'warning', icon: 'alert', onlineDot: true };
    case 'silent':
      return { label: 'No signal', tone: 'warning', icon: 'alert', onlineDot: false };
    case 'listening':
      return { label: 'Listening', tone: 'success', icon: 'clock', onlineDot: true };
    case 'idle':
      return { label: 'Idle', tone: 'neutral', icon: 'clock', onlineDot: false };
    case 'offline':
    default:
      return { label: 'Offline', tone: 'muted', icon: 'clock', onlineDot: false };
  }
}

export function AgentsSettingsSection() {
  const { colors } = useAppTheme();
  const { agents, agentTelemetry } = useBridgeStore();

  const hasTelemetry = agentTelemetry.length > 0;
  const sortedAgents = agents.slice().sort((a, b) => {
    if (a.online !== b.online) return a.online ? -1 : 1;
    return (a.display_name || a.agent_id).localeCompare(b.display_name || b.agent_id);
  });

  return (
    <View style={{ gap: spacing.md }}>
      <SettingsSectionCard padded={false}>
        {hasTelemetry ? (
          agentTelemetry.map((agent, idx) => {
            const meta = telemetryBadge(agent.state);
            const modelInfo = classifyModel(agent.model, agent.agent_id);
            const pills: { label: string; tone: BadgeTone }[] = [];
            if (agent.review_queue_count > 0) {
              pills.push({
                label: `${agent.review_queue_count} review${agent.review_queue_count === 1 ? '' : 's'} owed`,
                tone: 'warning',
              });
            }
            if (agent.running_runs > 0) {
              pills.push({ label: `${agent.running_runs} run`, tone: 'accent' });
            }
            if (agent.claimed_items > 0) {
              pills.push({ label: `${agent.claimed_items} claimed`, tone: 'neutral' });
            }
            if (agent.held_locks > 0) {
              pills.push({ label: `${agent.held_locks} lock`, tone: 'neutral' });
            }
            return (
              <View
                key={agent.agent_id}
                style={{
                  paddingHorizontal: spacing.lg,
                  paddingVertical: spacing.md,
                  borderTopWidth: idx === 0 ? 0 : 1,
                  borderTopColor: colors.borderSubtle,
                  gap: spacing.sm,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.md,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.md,
                      flex: 1,
                      minWidth: 0,
                    }}
                  >
                    <Avatar
                      name={agent.display_name || agent.agent_id}
                      agentId={agent.agent_id}
                      avatarUrl={agent.avatar_url}
                      size={40}
                      online={meta.onlineDot}
                    />
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                        {agent.display_name || agent.agent_id}
                      </Text>
                      <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                        {`${modelInfo.label}${agent.environment ? ` · ${agent.environment}` : ''}`}
                      </Text>
                    </View>
                  </View>
                  <Badge label={meta.label} tone={meta.tone} icon={meta.icon} />
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                    paddingLeft: 52,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      { color: agent.stale ? colors.warning : colors.textSecondary, flexShrink: 1 },
                    ]}
                  >
                    {agent.reason}
                  </Text>
                  {agent.last_event_at ? (
                    <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                      {agent.last_event_kind ? `${agent.last_event_kind} · ` : ''}
                      <RelativeTime iso={agent.last_event_at} />
                    </Text>
                  ) : null}
                </View>

                {pills.length > 0 ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                      paddingLeft: 52,
                    }}
                  >
                    {pills.map((pill) => (
                      <Badge key={pill.label} label={pill.label} tone={pill.tone} />
                    ))}
                  </View>
                ) : null}
              </View>
            );
          })
        ) : sortedAgents.length === 0 ? (
          <View style={{ padding: spacing.lg }}>
            <Text style={[typography.subhead, { color: colors.textMuted }]}>
              No agents registered yet.
            </Text>
          </View>
        ) : (
          sortedAgents.map((agent, idx) => {
            const modelInfo = classifyModel(agent.model, agent.agent_id);
            return (
              <View
                key={agent.agent_id}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  paddingHorizontal: spacing.lg,
                  paddingVertical: spacing.md,
                  borderTopWidth: idx === 0 ? 0 : 1,
                  borderTopColor: colors.borderSubtle,
                  gap: spacing.md,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.md,
                    flex: 1,
                    minWidth: 0,
                  }}
                >
                  <Avatar
                    name={agent.display_name || agent.agent_id}
                    agentId={agent.agent_id}
                    avatarUrl={agent.avatar_url}
                    size={40}
                    online={agent.online}
                  />
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                      {agent.display_name || agent.agent_id}
                    </Text>
                    <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                      {`${modelInfo.label}${agent.environment ? ` · ${agent.environment}` : ''} · ${formatRelativeTime(agent.last_seen_at)}`}
                    </Text>
                  </View>
                </View>
                <Badge
                  label={agent.online ? 'Online' : 'Offline'}
                  tone={agent.online ? 'success' : 'muted'}
                />
              </View>
            );
          })
        )}
      </SettingsSectionCard>

      <Text style={[typography.caption, { color: colors.textMuted, paddingHorizontal: spacing.xs }]}>
        Agent states are computed server-side from timestamped runs, waiters, typing, locks, and messages—never self-reported strings.
      </Text>
    </View>
  );
}
