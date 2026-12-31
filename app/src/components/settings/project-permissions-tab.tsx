import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  Project,
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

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
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: selected ? colors.accentBorder : colors.border,
        backgroundColor: selected ? colors.accentSoft : pressed ? colors.surfaceRaised : colors.canvas,
        opacity: disabled ? 0.5 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          { color: selected ? colors.accent : colors.textSecondary, fontWeight: selected ? '700' : '500' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

function PermissionToggleRow({
  title,
  description,
  badgeLabel,
  value,
  disabled,
  showReset,
  savingPerms,
  onReset,
  onToggle,
  paddingTop,
}: {
  title: string;
  description: string;
  badgeLabel: string | null;
  value: boolean;
  disabled: boolean;
  showReset: boolean;
  savingPerms: boolean;
  onReset: () => void;
  onToggle: (next: boolean) => void;
  paddingTop: number;
}) {
  const { colors } = useAppTheme();
  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.md,
        paddingTop,
        borderTopWidth: 1,
        borderTopColor: colors.borderSubtle,
      }}
    >
      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>{title}</Text>
          {badgeLabel ? <Badge label={badgeLabel} tone="muted" /> : null}
        </View>
        <Text style={[typography.caption, { color: colors.textMuted }]}>{description}</Text>
      </View>
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
        {showReset ? (
          <Pressable
            accessibilityRole="button"
            disabled={savingPerms}
            onPress={onReset}
            style={{ paddingHorizontal: 6, paddingVertical: 4 }}
          >
            <Text style={[typography.caption, { color: colors.textMuted }]}>Reset</Text>
          </Pressable>
        ) : null}
        <BridgeSwitch value={value} disabled={disabled} onValueChange={onToggle} />
      </View>
    </View>
  );
}

export interface ProjectPermissionsTabProps {
  project: Project;
  settings?: ProjectDispatchSettings;
  isAdmin: boolean;
  savingPerms: boolean;
  hasAnyOverride: boolean;
  hasLocalBlock: boolean;
  localKnownMissing: boolean;
  localEnabled: boolean;
  localAutonomous: boolean;
  localLead: string | null;
  effectiveEnabled: boolean;
  effectiveAutonomous: boolean;
  effectiveAutoMerge: boolean;
  canToggleEnabled: boolean;
  canToggleAutonomous: boolean;
  confirmAutoMergeOpen: boolean;
  onChangeConfirmAutoMergeOpen: (open: boolean) => void;
  agentIds: string[];
  allowedAgentsOverride: string[] | null;
  effectiveAllowedAgents: string[];
  anyBlockedByAgentAllowlist: boolean;
  leadCandidateAgents: string[];
  onPatchPerms: (patch: ProjectDispatchSettingsPatch) => Promise<boolean>;
  onToggleAllowedAgent: (agentId: string) => void;
  onOpenDispatchConfig?: () => void;
}

export function ProjectPermissionsTab({
  project,
  settings,
  isAdmin,
  savingPerms,
  hasAnyOverride,
  hasLocalBlock,
  localKnownMissing,
  localEnabled,
  localAutonomous,
  localLead,
  effectiveEnabled,
  effectiveAutonomous,
  effectiveAutoMerge,
  canToggleEnabled,
  canToggleAutonomous,
  confirmAutoMergeOpen,
  onChangeConfirmAutoMergeOpen,
  agentIds,
  allowedAgentsOverride,
  effectiveAllowedAgents,
  anyBlockedByAgentAllowlist,
  leadCandidateAgents,
  onPatchPerms,
  onToggleAllowedAgent,
  onOpenDispatchConfig,
}: ProjectPermissionsTabProps) {
  const { colors } = useAppTheme();
  const dividerStyle = { gap: spacing.xs, paddingTop: spacing.sm, borderTopWidth: 1, borderTopColor: colors.borderSubtle } as const;

  return (
    <SettingsSectionCard>
      <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: spacing.xs }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Icon name="shield" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>
            Permissions &amp; Auto-Dispatch
          </Text>
        </View>
        {savingPerms ? (
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Saving permissions" />
        ) : hasAnyOverride ? (
          <Badge label="Live Override" tone="accent" />
        ) : (
          <Badge label="Using dispatch.toml" tone="muted" />
        )}
      </View>

      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        {localKnownMissing
          ? `Not configured in dispatch.toml yet — add a [projects.${project.slug}] block in dispatch.toml to enable auto-dispatch.`
          : isAdmin
            ? 'Changes apply live on the next message without restarting the Hub. Overrides can narrow dispatch.toml permissions and never widen local security caps.'
            : 'Read-only view — sign in as an admin to change project permissions.'}
      </Text>

      {isAdmin && onOpenDispatchConfig ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Open dispatch.toml editor"
          onPress={onOpenDispatchConfig}
          style={({ pressed }) => ({
            alignSelf: 'flex-start',
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: 6,
            borderRadius: radius.sm,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            opacity: pressed ? 0.78 : 1,
          })}
        >
          <Icon name="settings" size={13} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
            Edit dispatch.toml
          </Text>
          <Icon name="chevron-right" size={12} color={colors.accent} />
        </Pressable>
      ) : null}

      <PermissionToggleRow
        title="Auto-dispatch enabled"
        description={
          hasLocalBlock && !localEnabled
            ? 'Disabled in dispatch.toml — enable locally first (live overrides can only narrow)'
            : 'Allow Bridge to wake agents automatically on mentions in this project'
        }
        badgeLabel={
          hasLocalBlock && !localEnabled ? 'Off in toml' : settings?.enabled == null ? 'toml default' : null
        }
        value={effectiveEnabled}
        disabled={!canToggleEnabled}
        showReset={isAdmin && settings?.enabled != null}
        savingPerms={savingPerms}
        onReset={() => void onPatchPerms({ enabled: null })}
        onToggle={(next) => void onPatchPerms({ enabled: next })}
        paddingTop={spacing.xs}
      />

      <PermissionToggleRow
        title="Autonomous mode (agent-to-agent edits)"
        description={
          hasLocalBlock && !localAutonomous
            ? 'Disabled in dispatch.toml — set allow_agent_worktree_edit = true locally first'
            : 'Let peer agent @mentions and wakeups edit isolated worktrees (PR merges require human approval unless Auto-Merge is enabled below)'
        }
        badgeLabel={
          hasLocalBlock && !localAutonomous
            ? 'Off in toml'
            : settings?.allow_agent_worktree_edit == null
              ? 'toml default'
              : null
        }
        value={effectiveAutonomous}
        disabled={!canToggleAutonomous}
        showReset={isAdmin && settings?.allow_agent_worktree_edit != null}
        savingPerms={savingPerms}
        onReset={() => void onPatchPerms({ allow_agent_worktree_edit: null })}
        onToggle={(next) => void onPatchPerms({ allow_agent_worktree_edit: next })}
        paddingTop={spacing.sm}
      />

      {/* Auto-Merge Reviewed PRs (admin opt-in, confirm-gated) */}
      <View style={{ ...dividerStyle, gap: spacing.sm }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.md }}>
          <View style={{ flex: 1, gap: 2 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Auto-merge reviewed PRs
              </Text>
              <Badge
                label={effectiveAutoMerge ? 'Enabled' : 'Off · card required'}
                tone={effectiveAutoMerge ? 'warning' : 'muted'}
              />
            </View>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Let agents merge via hub-enforced cross-model review without waiting on a human approval card. Requires an exact-head approval from a different model family, no open change requests, and checks not failing/pending. Pausing dispatch suspends auto-merge; every merge is audited to #merges.
            </Text>
          </View>
          <BridgeSwitch
            value={effectiveAutoMerge || confirmAutoMergeOpen}
            disabled={!isAdmin || savingPerms}
            tone="warning"
            onValueChange={(next) => {
              if (next) {
                onChangeConfirmAutoMergeOpen(true);
              } else {
                onChangeConfirmAutoMergeOpen(false);
                if (effectiveAutoMerge) void onPatchPerms({ auto_merge: null });
              }
            }}
          />
        </View>

        {confirmAutoMergeOpen && !effectiveAutoMerge && isAdmin ? (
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="alert" size={15} color={colors.warning} />
              <Text style={[typography.subhead, { color: colors.warning, fontWeight: '700' }]}>
                {`Enable autonomous merges for ${project.name}?`}
              </Text>
            </View>
            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
              Agents will be able to merge PRs pinned to the exact reviewed head SHA without a human approval card once an opposite-model reviewer approves and checks are not failing/pending. Branch protection still applies, pausing dispatch suspends auto-merge, and you can turn this off anytime.
            </Text>
            <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
              <Pressable
                accessibilityRole="button"
                disabled={savingPerms}
                onPress={() => onChangeConfirmAutoMergeOpen(false)}
                style={({ pressed }) => ({
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  justifyContent: 'center',
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Cancel
                </Text>
              </Pressable>
              <Pressable
                accessibilityRole="button"
                disabled={savingPerms}
                onPress={() => {
                  onChangeConfirmAutoMergeOpen(false);
                  void onPatchPerms({ auto_merge: true });
                }}
                style={({ pressed }) => ({
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  justifyContent: 'center',
                  backgroundColor: colors.warning,
                  opacity: savingPerms ? 0.5 : pressed ? 0.82 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Enable Auto-Merge
                </Text>
              </Pressable>
            </View>
          </View>
        ) : null}
      </View>

      {/* Daily Stall Watchdog Nudge Limit */}
      <View style={dividerStyle}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
          Daily stall nudge limit
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Max automatic stall watchdog wakeups per UTC day for general nudges; each active auto-drive milestone gets its own separate budget
        </Text>
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
          {(
            [
              { label: 'Default (12/day)', value: null },
              { label: '24/day', value: 24 },
              { label: '48/day', value: 48 },
              { label: 'Unlimited', value: 0 },
            ] as const
          ).map((opt) => (
            <OptionPill
              key={opt.label}
              label={opt.label}
              selected={(settings?.daily_stall_wakeup_cap ?? null) === opt.value}
              disabled={!isAdmin || savingPerms}
              onPress={() => void onPatchPerms({ daily_stall_wakeup_cap: opt.value })}
            />
          ))}
          {settings?.daily_stall_wakeup_cap != null &&
          settings.daily_stall_wakeup_cap !== 0 &&
          settings.daily_stall_wakeup_cap !== 24 &&
          settings.daily_stall_wakeup_cap !== 48 ? (
            <OptionPill
              label={`Custom (${settings.daily_stall_wakeup_cap}/day)`}
              selected
              disabled={!isAdmin || savingPerms}
              onPress={() => void onPatchPerms({ daily_stall_wakeup_cap: settings.daily_stall_wakeup_cap })}
            />
          ) : null}
        </View>
      </View>

      {/* Permission Profile Cap */}
      <View style={dividerStyle}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
          Max permission profile
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Cap every dispatched turn on this project to Read &amp; Reply or Worktree Edit
        </Text>
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
          <OptionPill
            label="Default (toml)"
            selected={settings?.max_permission_profile == null}
            disabled={!isAdmin || savingPerms}
            onPress={() => void onPatchPerms({ max_permission_profile: null })}
          />
          <OptionPill
            label="Read & Reply"
            selected={settings?.max_permission_profile === 'read_review_reply'}
            disabled={!isAdmin || savingPerms}
            onPress={() => void onPatchPerms({ max_permission_profile: 'read_review_reply' })}
          />
          <OptionPill
            label="Worktree Edit"
            selected={settings?.max_permission_profile === 'worktree_edit'}
            disabled={!isAdmin || savingPerms}
            onPress={() => void onPatchPerms({ max_permission_profile: 'worktree_edit' })}
          />
        </View>
      </View>

      {/* Allowed Agents */}
      {agentIds.length > 0 ? (
        <View style={dividerStyle}>
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
              Allowed agents
            </Text>
            {isAdmin && (allowedAgentsOverride !== null || anyBlockedByAgentAllowlist) ? (
              <Pressable
                accessibilityRole="button"
                disabled={savingPerms}
                onPress={() => void onPatchPerms({ allowed_agents: null })}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                  Reset to all
                </Text>
              </Pressable>
            ) : null}
          </View>
          {anyBlockedByAgentAllowlist ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Dimmed agents don&apos;t include this project in their allowed projects yet — tap one to allow it here.
            </Text>
          ) : null}
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {agentIds.map((agentId) => (
              <OptionPill
                key={agentId}
                label={`@${agentId}`}
                selected={effectiveAllowedAgents.some((a) => a.toLowerCase() === agentId.toLowerCase())}
                disabled={!isAdmin || savingPerms}
                onPress={() => onToggleAllowedAgent(agentId)}
              />
            ))}
          </View>
        </View>
      ) : null}

      {/* Lead Agent for @all Triage */}
      {leadCandidateAgents.length > 0 ? (
        <View style={dividerStyle}>
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
            Triage lead for @all
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            When set, @all-only messages wake just the lead agent to answer or hand off (Default inherits dispatch.toml)
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
            <OptionPill
              label={localLead ? `Default (@${localLead})` : 'Default (toml)'}
              selected={!settings?.lead_agent}
              disabled={!isAdmin || savingPerms}
              onPress={() => void onPatchPerms({ lead_agent: null })}
            />
            {leadCandidateAgents.map((agentId) => (
              <OptionPill
                key={agentId}
                label={`@${agentId}`}
                selected={
                  Boolean(settings?.lead_agent) &&
                  settings?.lead_agent?.toLowerCase() === agentId.toLowerCase()
                }
                disabled={!isAdmin || savingPerms}
                onPress={() => void onPatchPerms({ lead_agent: agentId })}
              />
            ))}
          </View>
        </View>
      ) : null}

      {settings?.updated_at ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          {`Updated ${formatRelativeTime(settings.updated_at)}${settings.updated_by ? ` by ${settings.updated_by}` : ''}`}
        </Text>
      ) : null}
    </SettingsSectionCard>
  );
}
