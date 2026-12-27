import * as Haptics from 'expo-haptics';
import React, { useEffect, useState } from 'react';
import { Platform, Pressable, Switch, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { Icon, type IconName } from '@/components/icon';
import {
  formatRunDuration,
  formatTokenCount,
  formatUsd,
} from '@/components/live-run-card';
import { RelativeTime } from '@/components/relative-time';
import { classifyModel, formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentDispatchSettings, AgentRunStats, DerivedAgentState } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

const DAILY_CAP_OPTIONS: { label: string; value: number }[] = [
  { label: '60/day', value: 60 },
  { label: '200/day', value: 200 },
  { label: 'Unlimited', value: 0 },
];
const TIMEOUT_OPTIONS: { label: string; value: number }[] = [
  { label: '10m', value: 600 },
  { label: '30m', value: 1800 },
  { label: '60m', value: 3600 },
  { label: 'Unlimited', value: 0 },
];
const BOUNCE_OPTIONS: { label: string; value: number }[] = [
  { label: '4', value: 4 },
  { label: '8', value: 8 },
  { label: '16', value: 16 },
  { label: 'Unlimited', value: 0 },
];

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

function OptionPill({
  label,
  selected,
  disabled,
  onPress,
}: {
  label: string;
  selected: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        paddingHorizontal: spacing.sm,
        paddingVertical: 5,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: selected ? colors.accentBorder : colors.border,
        backgroundColor: selected
          ? colors.accentSoft
          : pressed
            ? colors.surfaceRaised
            : colors.canvas,
        opacity: disabled ? 0.5 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          typography.tabular,
          { color: selected ? colors.accent : colors.textSecondary, fontWeight: selected ? '700' : '500' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

function AgentDispatchControls({
  agentId,
  settings,
  allProjectSlugs,
  isAdmin,
  saving,
  onPatch,
}: {
  agentId: string;
  settings?: AgentDispatchSettings;
  allProjectSlugs: string[];
  isAdmin: boolean;
  saving: boolean;
  onPatch: (
    agentId: string,
    patch: Partial<
      Pick<
        AgentDispatchSettings,
        | 'enabled'
        | 'max_concurrent'
        | 'daily_turn_cap'
        | 'turn_timeout_secs'
        | 'max_agent_bounces'
        | 'allowed_projects'
      >
    >,
  ) => void;
}) {
  const { colors } = useAppTheme();
  const [expanded, setExpanded] = useState(false);

  const enabled = settings?.enabled ?? false;
  const dailyCap = settings?.daily_turn_cap ?? 0;
  const timeoutSecs = settings?.turn_timeout_secs ?? 1800;
  const maxBounces = settings?.max_agent_bounces ?? 16;
  const allowedProjects = settings?.allowed_projects ?? allProjectSlugs;

  const summaryParts = [
    enabled ? 'Auto-routing on' : 'Auto-routing off',
    dailyCap === 0 ? 'Unlimited/day' : `${dailyCap}/day`,
    timeoutSecs === 0 ? 'No timeout' : `${Math.round(timeoutSecs / 60)}m timeout`,
    maxBounces === 0 ? 'Unlimited bounces' : `${maxBounces} bounces`,
  ];

  const toggleProject = (slug: string) => {
    const lower = slug.toLowerCase();
    const has = allowedProjects.some((p) => p.toLowerCase() === lower);
    const next = has
      ? allowedProjects.filter((p) => p.toLowerCase() !== lower)
      : [...allowedProjects, slug];
    onPatch(agentId, { allowed_projects: next });
  };

  return (
    <View
      style={{
        marginLeft: 52,
        backgroundColor: colors.surfaceRaised,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: colors.borderSubtle,
        overflow: 'hidden',
      }}
    >
      <Pressable
        accessibilityRole="button"
        onPress={() => {
          if (Platform.OS !== 'web') {
            void Haptics.selectionAsync().catch(() => {});
          }
          setExpanded((v) => !v);
        }}
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm,
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
            Auto-Routing Limits
          </Text>
          <Text numberOfLines={1} style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
            {summaryParts.join(' · ')}
          </Text>
        </View>
        <Icon
          name={expanded ? 'chevron-up' : 'chevron-down'}
          size={16}
          color={colors.textMuted}
        />
      </Pressable>

      {expanded ? (
        <View
          style={{
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
            padding: spacing.md,
            gap: spacing.md,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <View style={{ gap: 2 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Auto-routing enabled
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {settings?.permission_profile === 'worktree_edit'
                  ? 'Mode: Worktree Edit (human-triggered · isolated branch)'
                  : 'Mode: Read & Reply (sandboxed)'}
              </Text>
            </View>
            <Switch
              value={enabled}
              disabled={!isAdmin || saving}
              onValueChange={(next) => onPatch(agentId, { enabled: next })}
              trackColor={{ false: colors.border, true: colors.accent }}
            />
          </View>

          {allProjectSlugs.length > 0 ? (
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Allowed projects
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {allProjectSlugs.map((slug) => {
                  const selected = allowedProjects.some(
                    (p) => p.toLowerCase() === slug.toLowerCase(),
                  );
                  return (
                    <OptionPill
                      key={slug}
                      label={slug}
                      selected={selected}
                      disabled={!isAdmin || saving}
                      onPress={() => toggleProject(slug)}
                    />
                  );
                })}
              </View>
            </View>
          ) : null}

          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Daily turn cap
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {DAILY_CAP_OPTIONS.map((opt) => (
                <OptionPill
                  key={opt.label}
                  label={opt.label}
                  selected={dailyCap === opt.value}
                  disabled={!isAdmin || saving}
                  onPress={() => onPatch(agentId, { daily_turn_cap: opt.value })}
                />
              ))}
            </View>
          </View>

          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Turn timeout
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {TIMEOUT_OPTIONS.map((opt) => (
                <OptionPill
                  key={opt.label}
                  label={opt.label}
                  selected={timeoutSecs === opt.value}
                  disabled={!isAdmin || saving}
                  onPress={() => onPatch(agentId, { turn_timeout_secs: opt.value })}
                />
              ))}
            </View>
          </View>

          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Agent-to-agent bounce cap
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {BOUNCE_OPTIONS.map((opt) => (
                <OptionPill
                  key={opt.label}
                  label={opt.label}
                  selected={maxBounces === opt.value}
                  disabled={!isAdmin || saving}
                  onPress={() => onPatch(agentId, { max_agent_bounces: opt.value })}
                />
              ))}
            </View>
          </View>

          {!isAdmin ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Sign in with an admin token to edit per-agent limits.
            </Text>
          ) : null}
        </View>
      ) : null}
    </View>
  );
}

function AgentStatsStrip({ stats }: { stats?: AgentRunStats }) {
  const { colors } = useAppTheme();
  if (!stats || stats.runs === 0) return null;
  const pct =
    stats.success_rate != null ? `${Math.round(stats.success_rate * 100)}%` : '—';
  const totalTokens = stats.input_tokens + stats.output_tokens;
  return (
    <View
      style={{
        marginLeft: 52,
        flexDirection: 'row',
        flexWrap: 'wrap',
        gap: spacing.xs,
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        backgroundColor: colors.surfaceRaised,
        borderWidth: 1,
        borderColor: colors.borderSubtle,
      }}
    >
      <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
        {`${stats.days}d: ${stats.runs} runs`}
      </Text>
      <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
      <Text
        style={[
          typography.caption,
          typography.tabular,
          {
            color:
              stats.success_rate != null && stats.success_rate >= 0.8
                ? colors.success
                : colors.textSecondary,
            fontWeight: '600',
          },
        ]}
      >
        {`${pct} ok`}
      </Text>
      {stats.p50_duration_ms != null ? (
        <>
          <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
          <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
            {`p50 ${formatRunDuration(stats.p50_duration_ms)}`}
          </Text>
        </>
      ) : null}
      {totalTokens > 0 ? (
        <>
          <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
          <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
            {`${formatTokenCount(totalTokens)} tok`}
          </Text>
        </>
      ) : null}
      {stats.cost_usd > 0 ? (
        <>
          <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
          <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
            {formatUsd(stats.cost_usd)}
          </Text>
        </>
      ) : null}
    </View>
  );
}

export function AgentsSettingsSection() {
  const { colors } = useAppTheme();
  const {
    agents,
    agentTelemetry,
    agentDispatchSettings,
    caller,
    projects,
    showToast,
    updateAgentDispatchSettings,
    getAgentStats,
  } = useBridgeStore();
  const [savingAgentId, setSavingAgentId] = useState<string | null>(null);
  const [statsByAgentId, setStatsByAgentId] = useState<Record<string, AgentRunStats>>({});

  useEffect(() => {
    const ids = Array.from(
      new Set([
        ...agentTelemetry.map((a) => a.agent_id),
        ...agents.map((a) => a.agent_id),
      ]),
    );
    if (ids.length === 0) return;
    let cancelled = false;
    void Promise.all(
      ids.map(async (id) => {
        try {
          const res = await getAgentStats(id, 7);
          return [id.toLowerCase(), res] as const;
        } catch {
          return null;
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      const next: Record<string, AgentRunStats> = {};
      for (const entry of entries) {
        if (entry) next[entry[0]] = entry[1];
      }
      if (Object.keys(next).length > 0) {
        setStatsByAgentId(next);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [agentTelemetry, agents, getAgentStats]);

  const isAdmin = caller?.role === 'admin';
  const allProjectSlugs = projects.map((p) => p.slug);
  const findSettings = (agentId: string) =>
    agentDispatchSettings.find((s) => s.agent_id.toLowerCase() === agentId.toLowerCase());

  const handlePatch = async (
    agentId: string,
    patch: Partial<
      Pick<
        AgentDispatchSettings,
        | 'enabled'
        | 'max_concurrent'
        | 'daily_turn_cap'
        | 'turn_timeout_secs'
        | 'max_agent_bounces'
        | 'allowed_projects'
      >
    >,
  ) => {
    if (savingAgentId) return;
    setSavingAgentId(agentId);
    try {
      await updateAgentDispatchSettings(agentId, patch);
      if (Platform.OS !== 'web') {
        void Haptics.selectionAsync().catch(() => {});
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not save agent settings', 'danger');
    } finally {
      setSavingAgentId(null);
    }
  };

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

                <AgentStatsStrip stats={statsByAgentId[agent.agent_id.toLowerCase()]} />

                {findSettings(agent.agent_id) ? (
                  <AgentDispatchControls
                    agentId={agent.agent_id}
                    settings={findSettings(agent.agent_id)}
                    allProjectSlugs={allProjectSlugs}
                    isAdmin={isAdmin}
                    saving={savingAgentId === agent.agent_id}
                    onPatch={(id, patch) => void handlePatch(id, patch)}
                  />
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

                <AgentStatsStrip stats={statsByAgentId[agent.agent_id.toLowerCase()]} />

                {findSettings(agent.agent_id) ? (
                  <AgentDispatchControls
                    agentId={agent.agent_id}
                    settings={findSettings(agent.agent_id)}
                    allProjectSlugs={allProjectSlugs}
                    isAdmin={isAdmin}
                    saving={savingAgentId === agent.agent_id}
                    onPatch={(id, patch) => void handlePatch(id, patch)}
                  />
                ) : null}
              </View>
            );
          })
        )}
      </SettingsSectionCard>

      <Text style={[typography.caption, { color: colors.textMuted, paddingHorizontal: spacing.xs }]}>
        Per-agent limits apply live without restarting Bridge. Security boundaries (sandbox mode, repository paths, and read/reply tool allow-lists) stay pinned in local config.
      </Text>
    </View>
  );
}
