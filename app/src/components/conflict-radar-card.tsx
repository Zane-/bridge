import React, { useMemo } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { formatRunScope } from '@/components/live-run-card';
import { detectRunFileOverlaps } from '@/lib/conflict-radar';
import { useAllRunEvents, useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { DispatchRun } from '@/types/bridge';

export function ConflictRadarCard({ activeRuns }: { activeRuns: DispatchRun[] }) {
  const { colors } = useAppTheme();
  const { agents, openRunInspector } = useBridgeStore();
  const runEventsByRunId = useAllRunEvents();

  const overlaps = useMemo(
    () => detectRunFileOverlaps(activeRuns, runEventsByRunId),
    [activeRuns, runEventsByRunId],
  );

  if (overlaps.length === 0) return null;

  const hasWriteConflict = overlaps.some((o) => o.severity === 'write_conflict');

  const agentLabel = (agentId: string) =>
    agents.find((a) => a.agent_id.toLowerCase() === agentId.toLowerCase())?.display_name ||
    agentId;

  return (
    <View
      style={{
        backgroundColor: hasWriteConflict ? colors.dangerSoft : colors.warningSoft,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: hasWriteConflict ? colors.dangerBorder : colors.warningBorder,
        padding: spacing.md,
        gap: spacing.sm,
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
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Icon
            name="alert"
            size={15}
            color={hasWriteConflict ? colors.danger : colors.warning}
          />
          <Text
            style={[
              typography.sectionTitle,
              { color: hasWriteConflict ? colors.danger : colors.warning },
            ]}
          >
            File-Overlap Radar
          </Text>
        </View>
        <Badge
          label={`${overlaps.length} ${overlaps.length === 1 ? 'file' : 'files'} overlapping`}
          tone={hasWriteConflict ? 'danger' : 'warning'}
        />
      </View>

      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
        Multiple active agent sessions are touching the same files. Tap any session pill below to inspect or steer before merge conflicts build up.
      </Text>

      <View style={{ gap: spacing.xs }}>
        {overlaps.slice(0, 6).map((alert) => {
          const isWriteConflict = alert.severity === 'write_conflict';
          return (
            <View
              key={alert.path}
              style={{
                backgroundColor: colors.surface,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: isWriteConflict ? colors.dangerBorder : colors.warningBorder,
                padding: spacing.sm,
                gap: 6,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.xs,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5, flex: 1, minWidth: 0 }}>
                  <Icon name="file" size={12} color={colors.textMuted} />
                  <Text
                    numberOfLines={1}
                    selectable
                    style={[typography.mono, { color: colors.text, fontSize: 12, flex: 1 }]}
                  >
                    {alert.path}
                  </Text>
                </View>
                <Badge
                  label={isWriteConflict ? 'Write / Write' : 'Read / Write'}
                  tone={isWriteConflict ? 'danger' : 'warning'}
                />
              </View>

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {alert.touches.map((touch) => (
                  <Pressable
                    key={`${alert.path}:${touch.runId}`}
                    accessibilityRole="button"
                    onPress={() => openRunInspector(touch.runId)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 4,
                      borderRadius: radius.full,
                      backgroundColor:
                        touch.mode === 'write' ? colors.accentSoft : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor:
                        touch.mode === 'write' ? colors.accentBorder : colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: touch.mode === 'write' ? colors.accent : colors.textSecondary,
                          fontWeight: '700',
                        },
                      ]}
                    >
                      {`${agentLabel(touch.agentId)} · ${touch.mode}`}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                      {formatRunScope(touch.scopeKey)}
                    </Text>
                  </Pressable>
                ))}
              </View>
            </View>
          );
        })}
        {overlaps.length > 6 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`+${overlaps.length - 6} more overlapping files`}
          </Text>
        ) : null}
      </View>
    </View>
  );
}
