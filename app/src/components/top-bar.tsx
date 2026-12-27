import { Image } from 'expo-image';
import { usePathname, useRouter } from 'expo-router';
import React, { useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { formatClockTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Avatar } from './avatar';
import { ChatSearchInlineBar, ChatSearchTriggerButton } from './chat-search-bar';
import { FilesViewModal } from './files-view-modal';
import { Icon } from './icon';
import { NotificationBellButton } from './notification-bell';
import { ProjectPickerModal } from './project-picker-modal';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

export function TopBar({
  showBrand = true,
  showChatSearch,
}: {
  showBrand?: boolean;
  showChatSearch?: boolean;
}) {
  const { colors } = useAppTheme();
  const {
    activeProject,
    agents,
    caller,
    connectionState,
    lastSyncedAt,
    projects,
  } = useBridgeStore();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const pathname = usePathname();
  const [pickerOpen, setPickerOpen] = useState(false);
  const [filesOpen, setFilesOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);

  const chatSearchEnabled =
    showChatSearch ?? (pathname === '/chat' || pathname.startsWith('/chat/'));

  useEffect(() => {
    if (!chatSearchEnabled && searchOpen) {
      setSearchOpen(false);
    }
  }, [chatSearchEnabled, searchOpen]);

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
          position: 'relative',
          zIndex: 50,
        }}
      >
        {chatSearchEnabled && searchOpen ? (
          <ChatSearchInlineBar
            topInset={insets.top}
            onClose={() => setSearchOpen(false)}
          />
        ) : (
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
                  flexShrink: 1,
                  maxWidth: chatSearchEnabled ? 132 : 168,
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

              {/* Project-level searchable Files index (right of project switcher) */}
              {activeProject?.slug ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Project files"
                  onPress={() => setFilesOpen(true)}
                  style={({ pressed }) => ({
                    width: 36,
                    height: 36,
                    flexShrink: 0,
                    borderRadius: radius.full,
                    backgroundColor:
                      filesOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: filesOpen || pressed ? colors.accentBorder : colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon
                    name="file"
                    size={16}
                    color={filesOpen ? colors.accent : colors.textSecondary}
                  />
                </Pressable>
              ) : null}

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

            {/* Right: Contextual Chat Search + Notification Bell + Hub & Settings Avatar Pill */}
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              {chatSearchEnabled ? (
                <ChatSearchTriggerButton
                  active={searchOpen}
                  onPress={() => setSearchOpen(true)}
                />
              ) : null}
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
        )}
      </View>

      <ProjectPickerModal visible={pickerOpen} onClose={() => setPickerOpen(false)} />
      {activeProject?.slug ? (
        <FilesViewModal
          visible={filesOpen}
          onClose={() => setFilesOpen(false)}
          projectSlug={activeProject.slug}
          title={`${activeProject.name || activeProject.slug} Files`}
          subtitle="Searchable index of mockups, plans, media, and artifacts"
        />
      ) : null}
    </>
  );
}
