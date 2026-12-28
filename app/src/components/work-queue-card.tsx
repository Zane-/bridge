import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { formatDurationRemaining, formatExactTimestamp } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { WorkQueueStatus } from '@/types/bridge';

const SHIFT_HOURS = [2, 4, 8, 12];
const REFRESH_MS = 30_000;

/** Owner control for the work queue: hand ready tasks to agents until a stop time. */
export function WorkQueueCard() {
  const { colors } = useAppTheme();
  const { getWorkQueue, setWorkQueueShift, showToast } = useBridgeStore();
  const [status, setStatus] = useState<WorkQueueStatus | null>(null);
  const [saving, setSaving] = useState(false);

  const refresh = useCallback(() => {
    // A hub without the work queue, or an unreachable one, just hides the card.
    getWorkQueue()
      .then(setStatus)
      .catch(() => {});
  }, [getWorkQueue]);

  useEffect(() => {
    refresh();
    const timer = setInterval(refresh, REFRESH_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  if (!status) return null;

  const apply = async (hours: number | null) => {
    if (saving) return;
    setSaving(true);
    try {
      const stopAt = hours === null ? null : new Date(Date.now() + hours * 3_600_000).toISOString();
      setStatus(await setWorkQueueShift(stopAt));
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update the work queue', 'danger');
    } finally {
      setSaving(false);
    }
  };

  const { shift, blocked, handouts } = status;
  const handed = handouts.filter((h) => h.shift_id === shift?.id && h.state !== 'returned').length;

  const chip = (label: string, onPress: () => void) => (
    <Pressable
      key={label}
      accessibilityRole="button"
      disabled={saving}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: MIN_TOUCH_TARGET,
        justifyContent: 'center',
        paddingHorizontal: spacing.md,
        borderRadius: radius.full,
        borderWidth: 1,
        borderColor: colors.border,
        backgroundColor: colors.surfaceRaised,
        opacity: saving || pressed ? 0.6 : 1,
      })}
    >
      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>{label}</Text>
    </Pressable>
  );

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.lg,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: shift ? colors.accentBorder : colors.border,
        padding: spacing.lg,
        gap: spacing.sm,
      }}
    >
      <Text style={[typography.headline, { color: colors.text }]}>Work queue</Text>
      <Text style={[typography.caption, { color: colors.textSecondary }]}>
        {blocked ??
          (shift
            ? `Handing out ready tasks until ${formatExactTimestamp(shift.stop_at)} (${formatDurationRemaining(shift.stop_at)}). ${handed} handed out.`
            : 'Hand ready tasks to agents by priority until a stop time.')}
      </Text>
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.sm }}>
        {!blocked
          ? SHIFT_HOURS.map((hours) =>
              chip(shift ? `Stop in ${hours}h` : `Run ${hours}h`, () => void apply(hours)),
            )
          : null}
        {shift ? chip('Stop now', () => void apply(null)) : null}
      </View>
    </View>
  );
}
