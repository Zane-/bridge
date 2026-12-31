import * as Haptics from 'expo-haptics';
import React, { useEffect, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { BuildLeaseWaitReason, BuildPriority } from '@/types/bridge';

function priorityMeta(priority: BuildPriority): { label: string; tone: BadgeTone } {
  switch (priority) {
    case 'high':
      return { label: 'High', tone: 'accent' };
    case 'low':
      return { label: 'Low', tone: 'muted' };
    case 'normal':
    default:
      return { label: 'Normal', tone: 'neutral' };
  }
}

function waitReasonMeta(reason: BuildLeaseWaitReason): {
  label: string;
  tone: BadgeTone;
  icon: 'alert' | 'clock';
} {
  if (reason === 'host_load_high') {
    return { label: 'High CPU load', tone: 'warning', icon: 'alert' };
  }
  return { label: 'Pool full', tone: 'neutral', icon: 'clock' };
}

function formatNiceLevel(niceLevel: number): string {
  return niceLevel >= 0 ? `nice +${niceLevel}` : `nice ${niceLevel}`;
}

function formatElapsedDuration(iso: string, nowMs: number): string {
  const startedMs = Date.parse(iso);
  if (!Number.isFinite(startedMs)) return '';
  const diffSecs = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  if (diffSecs < 60) return `${diffSecs}s`;
  const hrs = Math.floor(diffSecs / 3600);
  const mins = Math.floor((diffSecs % 3600) / 60);
  const secs = diffSecs % 60;
  if (hrs > 0) return `${hrs}h ${String(mins).padStart(2, '0')}m`;
  return `${mins}m ${String(secs).padStart(2, '0')}s`;
}

export function BuildPoolCard() {
  const { colors } = useAppTheme();
  const { buildLeases, caller, releaseBuildLease, showToast } = useBridgeStore();
  const [releasingId, setReleasingId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const activeCount = buildLeases?.active.length ?? 0;
  const queuedCount = buildLeases?.queued.length ?? 0;
  const isBusy = activeCount > 0 || queuedCount > 0;

  // Tick elapsed durations only while builds are running or queued (zero idle timers).
  useEffect(() => {
    if (!isBusy) return undefined;
    setNowMs(Date.now());
    const timer = setInterval(() => {
      setNowMs(Date.now());
    }, 5_000);
    return () => clearInterval(timer);
  }, [isBusy]);

  if (!buildLeases) return null;

  const { host, active, queued, used_units, pool_capacity } = buildLeases;
  const isAdmin = caller?.role === 'admin';
  const loadShedding = host.load_shedding;

  const capacityTone: BadgeTone =
    used_units === 0
      ? 'muted'
      : loadShedding || used_units >= pool_capacity
        ? 'warning'
        : 'accent';

  const fillRatio =
    pool_capacity > 0 ? Math.min(1, Math.max(0, used_units / pool_capacity)) : 0;

  const handleRelease = async (id: string) => {
    if (!isAdmin || releasingId !== null) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setReleasingId(id);
    try {
      await releaseBuildLease(id);
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'Failed to release build lease',
        'danger',
      );
    } finally {
      setReleasingId(null);
    }
  };

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: loadShedding
          ? colors.warningBorder
          : isBusy
            ? colors.accentBorder
            : colors.border,
        paddingHorizontal: spacing.md,
        paddingVertical: isBusy ? spacing.md : spacing.sm + 2,
        gap: spacing.sm,
      }}
    >
      {/* Header Summary Row (sole row when idle) */}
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
            name="layers"
            size={14}
            color={loadShedding ? colors.warning : isBusy ? colors.accent : colors.textMuted}
          />
          <Text
            style={[
              typography.sectionTitle,
              { color: loadShedding ? colors.warning : isBusy ? colors.text : colors.textMuted },
            ]}
          >
            Build Pool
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
          <Badge label={`${used_units}/${pool_capacity} units`} tone={capacityTone} mono />
          <Badge
            label={`Load ${Number.isFinite(host.load_1m) ? host.load_1m.toFixed(1) : '0.0'}`}
            tone={loadShedding ? 'warning' : 'neutral'}
            mono
          />
          {loadShedding ? (
            <Badge label="CPU throttling" tone="warning" icon="alert" />
          ) : null}
        </View>
      </View>

      {/* Active & Queued Details (hidden completely when idle) */}
      {isBusy ? (
        <>
          <View
            style={{
              height: 3,
              borderRadius: radius.full,
              backgroundColor: colors.surfaceMuted,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                width: `${Math.round(fillRatio * 100)}%`,
                height: '100%',
                borderRadius: radius.full,
                backgroundColor:
                  loadShedding || used_units >= pool_capacity ? colors.warning : colors.accent,
              }}
            />
          </View>

          {active.length > 0 ? (
            <View style={{ gap: spacing.xs }}>
              {active.map((lease) => {
                const prio = priorityMeta(lease.priority);
                const elapsed = formatElapsedDuration(lease.acquired_at, nowMs);
                const isReleasing = releasingId === lease.id;
                return (
                  <View
                    key={lease.id}
                    style={{
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.sm,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: spacing.sm,
                      gap: 4,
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
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                          flex: 1,
                          minWidth: 160,
                        }}
                      >
                        <View
                          style={{
                            width: 7,
                            height: 7,
                            borderRadius: radius.full,
                            backgroundColor: colors.success,
                          }}
                        />
                        <Badge label={lease.project_slug} tone="neutral" mono />
                        <Badge label={prio.label} tone={prio.tone} />
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.subhead,
                            { color: colors.text, fontWeight: '600', flexShrink: 1 },
                          ]}
                        >
                          {lease.label}
                        </Text>
                      </View>

                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                        <Text
                          style={[
                            typography.mono,
                            typography.tabular,
                            { color: colors.textSecondary, fontSize: 11 },
                          ]}
                        >
                          {`${lease.units}u · ${formatNiceLevel(lease.nice_level)}`}
                        </Text>
                        {isAdmin ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Release build lease ${lease.label}`}
                            disabled={releasingId !== null}
                            hitSlop={6}
                            onPress={() => void handleRelease(lease.id)}
                            style={({ pressed }) => ({
                              width: 24,
                              height: 24,
                              borderRadius: radius.xs,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: pressed ? colors.dangerSoft : 'transparent',
                              opacity: releasingId !== null && !isReleasing ? 0.45 : 1,
                            })}
                          >
                            {isReleasing ? (
                              <BridgeLoader
                                size="xs"
                                color={colors.danger}
                                accessibilityLabel="Releasing build lease"
                              />
                            ) : (
                              <Icon name="close" size={12} color={colors.textMuted} />
                            )}
                          </Pressable>
                        ) : null}
                      </View>
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textMuted, flexShrink: 1 }]}
                      >
                        {lease.holder}
                      </Text>
                      {elapsed ? (
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.textMuted, fontSize: 11 },
                          ]}
                        >
                          {elapsed}
                        </Text>
                      ) : null}
                    </View>
                  </View>
                );
              })}
            </View>
          ) : null}

          {queued.length > 0 ? (
            <View style={{ gap: spacing.xs }}>
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, fontWeight: '600', paddingTop: active.length > 0 ? 2 : 0 },
                ]}
              >
                {`Queued (${queued.length})`}
              </Text>
              {queued.map((waiter) => {
                const effectivePrio = priorityMeta(waiter.effective_priority);
                const aged = waiter.effective_priority !== waiter.priority;
                const reason = waitReasonMeta(waiter.wait_reason);
                const waited = formatElapsedDuration(waiter.enqueued_at, nowMs);
                const isReleasing = releasingId === waiter.id;
                return (
                  <View
                    key={waiter.id}
                    style={{
                      backgroundColor: colors.canvas,
                      borderRadius: radius.sm,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor:
                        waiter.wait_reason === 'host_load_high'
                          ? colors.warningBorder
                          : colors.borderSubtle,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: spacing.sm,
                      gap: 4,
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
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                          flex: 1,
                          minWidth: 160,
                        }}
                      >
                        <Text
                          style={[
                            typography.mono,
                            typography.tabular,
                            { color: colors.textMuted, fontSize: 12, fontWeight: '700' },
                          ]}
                        >
                          {`#${waiter.position}`}
                        </Text>
                        <Badge label={waiter.project_slug} tone="neutral" mono />
                        <Badge
                          label={aged ? `${effectivePrio.label} ↑` : effectivePrio.label}
                          tone={effectivePrio.tone}
                        />
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.subhead,
                            { color: colors.text, fontWeight: '500', flexShrink: 1 },
                          ]}
                        >
                          {waiter.label}
                        </Text>
                      </View>

                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                        <Badge label={reason.label} tone={reason.tone} icon={reason.icon} />
                        {isAdmin ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Cancel queued build ${waiter.label}`}
                            disabled={releasingId !== null}
                            hitSlop={6}
                            onPress={() => void handleRelease(waiter.id)}
                            style={({ pressed }) => ({
                              width: 24,
                              height: 24,
                              borderRadius: radius.xs,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: pressed ? colors.dangerSoft : 'transparent',
                              opacity: releasingId !== null && !isReleasing ? 0.45 : 1,
                            })}
                          >
                            {isReleasing ? (
                              <BridgeLoader
                                size="xs"
                                color={colors.danger}
                                accessibilityLabel="Cancelling queued build"
                              />
                            ) : (
                              <Icon name="close" size={12} color={colors.textMuted} />
                            )}
                          </Pressable>
                        ) : null}
                      </View>
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textMuted, flexShrink: 1 }]}
                      >
                        {`${waiter.holder} · ${waiter.units}u`}
                      </Text>
                      {waited ? (
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.textMuted, fontSize: 11 },
                          ]}
                        >
                          {`waiting ${waited}`}
                        </Text>
                      ) : null}
                    </View>
                  </View>
                );
              })}
            </View>
          ) : null}
        </>
      ) : null}
    </View>
  );
}
