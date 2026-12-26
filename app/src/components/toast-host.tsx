import React from 'react';
import { Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export function ToastHost() {
  const { toasts } = useBridgeStore();
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();

  if (toasts.length === 0) return null;

  return (
    <View
      pointerEvents="none"
      style={{
        position: 'absolute',
        left: spacing.lg,
        right: spacing.lg,
        bottom: Math.max(insets.bottom + 72, 84),
        alignItems: 'center',
        gap: spacing.xs,
        zIndex: 999,
      }}
    >
      {toasts.map((toast) => {
        const borderColor =
          toast.tone === 'success'
            ? colors.successBorder
            : toast.tone === 'warning'
              ? colors.warningBorder
              : toast.tone === 'danger'
                ? colors.dangerBorder
                : colors.accentBorder;
        const dotColor =
          toast.tone === 'success'
            ? colors.success
            : toast.tone === 'warning'
              ? colors.warning
              : toast.tone === 'danger'
                ? colors.danger
                : colors.accent;

        return (
          <View
            key={toast.id}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              backgroundColor: colors.surfaceRaised,
              borderColor,
              borderWidth: 1,
              borderRadius: radius.full,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              boxShadow: colors.shadowCard,
              maxWidth: 420,
            }}
          >
            <View
              style={{
                width: 7,
                height: 7,
                borderRadius: 4,
                backgroundColor: dotColor,
              }}
            />
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '500' }]}>
              {toast.message}
            </Text>
          </View>
        );
      })}
    </View>
  );
}
