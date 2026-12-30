import React, { useEffect, useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  getSubagentSnippet,
  isSubagentActiveStatus,
  resolveAgentDisplayName,
} from '@/lib/run-lifecycle';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { SubagentStatus, SubagentTask } from '@/types/bridge';

const DEFAULT_VISIBLE_SUBAGENTS = 6;

function subagentStatusMeta(status: SubagentStatus): {
  label: string;
  tone: BadgeTone;
  icon?: IconName;
} {
  switch (status) {
    case 'queued':
      return { label: 'Queued', tone: 'neutral', icon: 'clock' };
    case 'running':
      return { label: 'Running', tone: 'accent' };
    case 'completed':
      return { label: 'Done', tone: 'success', icon: 'check' };
    case 'failed':
      return { label: 'Failed', tone: 'danger', icon: 'alert' };
    case 'cancelled':
    default:
      return { label: 'Cancelled', tone: 'muted', icon: 'x-circle' };
  }
}

function subagentTimePrefix(status: SubagentStatus): string {
  switch (status) {
    case 'queued':
      return 'Queued ';
    case 'running':
      return 'Running · ';
    case 'completed':
      return 'Finished ';
    case 'failed':
      return 'Failed ';
    case 'cancelled':
      return 'Cancelled ';
  }
}

export function SubagentsStrip() {
  const { colors } = useAppTheme();
  const {
    activeProject,
    agents,
    humanMembersById,
    caller,
    subagents,
    openRunInspector,
    cancelSubagent,
    showToast,
  } = useBridgeStore();
  const [cancellingIds, setCancellingIds] = useState<Record<string, boolean>>({});
  const [expanded, setExpanded] = useState(false);

  useEffect(() => {
    setExpanded(false);
  }, [activeProject?.slug]);

  const projectSubagents = useMemo(() => {
    const slug = activeProject?.slug;
    return subagents.filter((sub) => !slug || sub.project_slug === slug);
  }, [activeProject?.slug, subagents]);

  const activeCount = useMemo(
    () => projectSubagents.filter((sub) => isSubagentActiveStatus(sub.status)).length,
    [projectSubagents],
  );

  // Zero clutter when unused for the active project.
  if (projectSubagents.length === 0) return null;

  const isAdmin = caller?.role === 'admin';
  const collapsedLimit = Math.max(DEFAULT_VISIBLE_SUBAGENTS, activeCount);
  const hasHiddenRows = projectSubagents.length > collapsedLimit;
  const visibleSubagents =
    expanded || !hasHiddenRows ? projectSubagents : projectSubagents.slice(0, collapsedLimit);

  const findAgent = (agentId: string) =>
    agents.find((a) => a.agent_id.toLowerCase() === agentId.trim().toLowerCase());

  const handleCancel = async (sub: SubagentTask) => {
    if (!isAdmin || cancellingIds[sub.id]) return;
    setCancellingIds((prev) => ({ ...prev, [sub.id]: true }));
    try {
      await cancelSubagent(sub.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel subagent', 'danger');
    } finally {
      setCancellingIds((prev) => {
        const next = { ...prev };
        delete next[sub.id];
        return next;
      });
    }
  };

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: activeCount > 0 ? colors.accentBorder : colors.border,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      {/* Header Row */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Icon
            name="code-branch"
            size={14}
            color={activeCount > 0 ? colors.accent : colors.textMuted}
          />
          <Text
            style={[
              typography.sectionTitle,
              { color: activeCount > 0 ? colors.text : colors.textMuted },
            ]}
          >
            Subagents
          </Text>
        </View>

        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: spacing.xs,
            flexShrink: 1,
          }}
        >
          <Badge
            label={
              activeCount > 0
                ? `${activeCount} active`
                : `${projectSubagents.length} recent`
            }
            tone={activeCount > 0 ? 'accent' : 'neutral'}
          />
          {activeCount > 0 && projectSubagents.length > activeCount ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {`${projectSubagents.length} total`}
            </Text>
          ) : null}
        </View>
      </View>

      {/* Subagent Rows */}
      <View style={{ gap: spacing.xs + 2 }}>
        {visibleSubagents.map((sub) => {
          const parentDisplay = resolveAgentDisplayName(
            sub.parent_agent_id,
            agents,
            humanMembersById,
          );
          const targetDisplay = resolveAgentDisplayName(
            sub.target_agent_id,
            agents,
            humanMembersById,
          );
          const targetAgent = findAgent(sub.target_agent_id);
          const isActive = isSubagentActiveStatus(sub.status);
          const isRunning = sub.status === 'running';
          const statusMeta = subagentStatusMeta(sub.status);
          const snippet = getSubagentSnippet(sub);
          const canCancel = isAdmin && isActive;
          const isCancelling = Boolean(cancellingIds[sub.id]);
          const inspectable = Boolean(sub.child_run_id);
          const roleLabel = sub.role?.trim() || null;
          const modelLabel = sub.model_override?.trim()
            ? sub.effort?.trim()
              ? `${sub.model_override.trim()} · ${sub.effort.trim()}`
              : sub.model_override.trim()
            : null;
          const branchLabel = sub.branch?.trim() || null;
          const timestampIso = sub.finished_at || sub.updated_at || sub.created_at;

          const rowContent = (
            <>
              {/* Lineage Header + Pills + Status + Admin Cancel */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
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
                    gap: spacing.xs,
                    flex: 1,
                    minWidth: 170,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      flexShrink: 1,
                      maxWidth: '100%',
                    }}
                  >
                    <Avatar
                      name={targetDisplay}
                      agentId={sub.target_agent_id}
                      avatarUrl={targetAgent?.avatar_url}
                      size={22}
                      online={isActive}
                    />
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.subhead,
                        { color: colors.text, fontWeight: '600', flexShrink: 1 },
                      ]}
                    >
                      {`${parentDisplay} → ${targetDisplay}`}
                    </Text>
                  </View>

                  {roleLabel ? <Badge label={roleLabel} tone="neutral" /> : null}

                  <Badge
                    label={sub.worktree_mode === 'isolated' ? 'Worktree' : 'Read-only'}
                    tone={sub.worktree_mode === 'isolated' ? 'neutral' : 'muted'}
                  />

                  {modelLabel ? (
                    <Badge
                      label={modelLabel}
                      tone="muted"
                      mono
                      style={{ maxWidth: 200, flexShrink: 1 }}
                    />
                  ) : null}
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                    flexShrink: 0,
                  }}
                >
                  {isRunning ? (
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 3,
                        borderRadius: radius.full,
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                      }}
                    >
                      <BridgeLoader size={11} tone="accent" accessibilityLabel="Subagent running" />
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.accent, fontWeight: '700', fontSize: 12, lineHeight: 16 },
                        ]}
                      >
                        {statusMeta.label}
                      </Text>
                    </View>
                  ) : (
                    <Badge
                      label={statusMeta.label}
                      tone={statusMeta.tone}
                      icon={statusMeta.icon}
                    />
                  )}

                  {canCancel ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Cancel subagent ${parentDisplay} to ${targetDisplay}`}
                      disabled={isCancelling}
                      hitSlop={6}
                      onPress={(e) => {
                        e.stopPropagation?.();
                        void handleCancel(sub);
                      }}
                      style={({ pressed }) => ({
                        minHeight: 28,
                        minWidth: 56,
                        paddingHorizontal: spacing.sm,
                        borderRadius: radius.sm,
                        justifyContent: 'center',
                        alignItems: 'center',
                        backgroundColor: colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: isCancelling ? 0.65 : pressed ? 0.78 : 1,
                      })}
                    >
                      {isCancelling ? (
                        <BridgeLoader
                          size={12}
                          tone="danger"
                          accessibilityLabel="Cancelling subagent"
                        />
                      ) : (
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.danger, fontWeight: '700' },
                          ]}
                        >
                          Cancel
                        </Text>
                      )}
                    </Pressable>
                  ) : null}

                  {inspectable ? (
                    <Icon name="chevron-right" size={14} color={colors.textMuted} />
                  ) : null}
                </View>
              </View>

              {/* Task / Result / Error Snippet */}
              {snippet.text ? (
                <Text
                  numberOfLines={2}
                  style={[
                    typography.caption,
                    {
                      color: snippet.isError ? colors.danger : colors.textSecondary,
                      lineHeight: 17,
                    },
                  ]}
                >
                  {snippet.text}
                </Text>
              ) : null}

              {/* Branch + Timestamp + Inspect Hint */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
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
                    gap: spacing.xs,
                    flex: 1,
                    minWidth: 120,
                  }}
                >
                  {branchLabel ? (
                    <Badge
                      label={branchLabel}
                      tone="muted"
                      icon="code-branch"
                      mono
                      style={{ maxWidth: 240, flexShrink: 1 }}
                    />
                  ) : null}
                  {timestampIso ? (
                    <RelativeTime
                      iso={timestampIso}
                      prefix={subagentTimePrefix(sub.status)}
                      style={[
                        typography.caption,
                        typography.tabular,
                        { color: colors.textMuted, fontSize: 11 },
                      ]}
                    />
                  ) : null}
                </View>

                {inspectable ? (
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.accent, fontWeight: '600', fontSize: 11 },
                    ]}
                  >
                    Inspect run
                  </Text>
                ) : sub.status === 'queued' ? (
                  <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                    Waiting for runner
                  </Text>
                ) : null}
              </View>
            </>
          );

          const cardStyle = {
            backgroundColor: colors.surfaceRaised,
            borderRadius: radius.sm,
            borderCurve: 'continuous' as const,
            borderWidth: 1,
            borderColor: isRunning
              ? colors.accentBorder
              : sub.status === 'failed'
                ? colors.dangerBorder
                : colors.borderSubtle,
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: spacing.sm,
            gap: spacing.xs + 2,
          };

          if (inspectable && sub.child_run_id) {
            const runId = sub.child_run_id;
            return (
              <Pressable
                key={sub.id}
                accessibilityRole="button"
                accessibilityLabel={`Inspect subagent ${parentDisplay} to ${targetDisplay}`}
                onPress={() => openRunInspector(runId)}
                style={({ pressed }) => [cardStyle, { opacity: pressed ? 0.82 : 1 }]}
              >
                {rowContent}
              </Pressable>
            );
          }

          return (
            <View key={sub.id} style={cardStyle}>
              {rowContent}
            </View>
          );
        })}
      </View>

      {hasHiddenRows ? (
        <Pressable
          accessibilityRole="button"
          onPress={() => setExpanded((prev) => !prev)}
          style={({ pressed }) => ({
            alignSelf: 'flex-start',
            paddingHorizontal: spacing.sm,
            paddingVertical: 4,
            borderRadius: radius.full,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            opacity: pressed ? 0.78 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            {expanded
              ? 'Show fewer'
              : `Show ${projectSubagents.length - collapsedLimit} more`}
          </Text>
        </Pressable>
      ) : null}
    </View>
  );
}
