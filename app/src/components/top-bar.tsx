import { Image } from 'expo-image';
import { useRouter } from 'expo-router';
import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { formatClockTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Avatar } from './avatar';
import { Icon } from './icon';
import { NotificationBellButton } from './notification-bell';
import { ProjectPickerModal } from './project-picker-modal';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

export function TopBar({ showBrand = true }: { showBrand?: boolean }) {
  const { colors } = useAppTheme();
  const {
    activeProject,
    agents,
    caller,
    connectionState,
    lastSyncedAt,
    projects,
    hasUnseenRelease,
    openWhatsNew,
  } = useBridgeStore();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const [pickerOpen, setPickerOpen] = useState(false);

  const onlineCount = agents.filter((a) => a.online).length;
  const isLive = connectionState === 'live';
  const freshnessText = isLive
    ? 'Live'
    : lastSyncedAt
      ? `Last updated ${formatClockTime(lastSyncedAt)}`
      : 'Connecting…';

  return (
    <>
      <View
        style={{
          paddingTop: insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            minHeight: 56,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          {/* Left: Brand emblem + Project switcher pill */}
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
            {showBrand ? (
              <Image
                source={BRIDGE_EMBLEM}
                style={{ width: 28, height: 28, borderRadius: 8 }}
                contentFit="cover"
              />
            ) : null}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Switch project"
              onPress={() => setPickerOpen(true)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderRadius: radius.full,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.75 : 1,
                maxWidth: 190,
              })}
            >
              <Text
                numberOfLines={1}
                style={[typography.subhead, { color: colors.text, fontWeight: '600', flexShrink: 1 }]}
              >
                {activeProject?.name || activeProject?.slug || 'Bridge'}
              </Text>
              {projects.length > 1 ? (
                <Icon name="chevron-down" size={14} color={colors.textMuted} />
              ) : null}
            </Pressable>

            {/* Honest freshness status */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.full,
                backgroundColor: isLive ? colors.successSoft : colors.warningSoft,
                borderWidth: 1,
                borderColor: isLive ? colors.successBorder : colors.warningBorder,
                flexShrink: 1,
              }}
            >
              <View
                style={{
                  width: 7,
                  height: 7,
                  borderRadius: 4,
                  backgroundColor: isLive ? colors.success : colors.warning,
                }}
              />
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  typography.tabular,
                  { color: isLive ? colors.success : colors.warning, fontWeight: '600' },
                ]}
              >
                {freshnessText}
              </Text>
            </View>
          </View>

          {/* Right: What's New Sparkle + Notification Bell + Hub & Settings Avatar Pill */}
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Open What's New release slideshow"
              onPress={() => openWhatsNew()}
              style={({ pressed }) => ({
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: hasUnseenRelease ? colors.accentSoft : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: hasUnseenRelease ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon
                name="sparkles"
                size={17}
                color={hasUnseenRelease ? colors.accent : colors.textSecondary}
              />
              {hasUnseenRelease ? (
                <View
                  style={{
                    position: 'absolute',
                    top: 9,
                    right: 9,
                    width: 8,
                    height: 8,
                    borderRadius: 4,
                    backgroundColor: colors.accent,
                    borderWidth: 1.5,
                    borderColor: colors.surface,
                  }}
                />
              ) : null}
            </Pressable>
            <NotificationBellButton />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Open Hub and Settings"
              onPress={() => router.push('/hub')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.xs,
                minHeight: MIN_TOUCH_TARGET,
                paddingLeft: spacing.sm,
                paddingRight: spacing.xs,
                borderRadius: radius.full,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Text
                style={[
                  typography.caption,
                  typography.tabular,
                  { color: colors.textSecondary, fontWeight: '600' },
                ]}
              >
                {onlineCount}
              </Text>
              <Avatar
                name={caller?.agent_id || 'Bridge'}
                agentId={caller?.agent_id}
                size={30}
                online={isLive}
                isAdmin={caller?.role === 'admin'}
              />
            </Pressable>
          </View>
        </View>
      </View>

      <ProjectPickerModal visible={pickerOpen} onClose={() => setPickerOpen(false)} />
    </>
  );
}
