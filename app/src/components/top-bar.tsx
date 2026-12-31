import { usePathname, useRouter } from 'expo-router';
import React, { useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { useBridgeStore } from '@/state/bridge-store';
import { useOptionalVoiceAvailability } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

const TOP_BAR_CONTROL_SIZE = 38;

import { Avatar } from './avatar';
import { ChatSearchInlineBar, ChatSearchTriggerButton } from './chat-search-bar';
import { FilesViewModal } from './files-view-modal';
import { Icon } from './icon';
import { NotificationBellButton } from './notification-bell';
import { ProjectIcon } from './project-icon';
import { ProjectPickerModal } from './project-picker-modal';

export function TopBar({
  showChatSearch,
}: {
  /** Retained for caller compatibility; brand icon now lives inside the project switcher. */
  showBrand?: boolean;
  showChatSearch?: boolean;
}) {
  const { colors } = useAppTheme();
  const {
    activeProject,
    agents,
    caller,
    connectionState,
    projects,
  } = useBridgeStore();
  const voice = useOptionalVoiceAvailability();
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
  const connectionDotColor =
    connectionState === 'live'
      ? colors.success
      : connectionState === 'offline'
        ? colors.danger
        : colors.warning;
  const connectionStatusLabel =
    connectionState === 'live'
      ? 'Stream Live'
      : connectionState === 'offline'
        ? 'Offline'
        : connectionState === 'reconnecting'
          ? 'Reconnecting'
          : 'Connecting';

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
            {/* Left: Combined Project Icon + Switcher Pill + Files Index */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm,
                flex: 1,
                minWidth: 0,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Switch project (${activeProject?.name || activeProject?.slug || 'Bridge'})`}
                onPress={() => setPickerOpen(true)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 7,
                  height: TOP_BAR_CONTROL_SIZE,
                  paddingLeft: 7,
                  paddingRight: spacing.sm + 4,
                  borderRadius: radius.full,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                  flexShrink: 1,
                  maxWidth: chatSearchEnabled ? 196 : 236,
                })}
              >
                <ProjectIcon
                  slug={activeProject?.slug || 'bridge'}
                  name={activeProject?.name || 'Bridge'}
                  size={24}
                />
                <Text
                  numberOfLines={1}
                  style={[
                    typography.subhead,
                    { color: colors.text, fontWeight: '600', flexShrink: 1 },
                  ]}
                >
                  {activeProject?.name || activeProject?.slug || 'Bridge'}
                </Text>
                {projects.length > 1 ? (
                  <Icon name="chevron-down" size={14} color={colors.textMuted} />
                ) : null}
              </Pressable>

              {/* Project-level searchable Files index */}
              {activeProject?.slug ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Project files"
                  onPress={() => setFilesOpen(true)}
                  style={({ pressed }) => ({
                    width: TOP_BAR_CONTROL_SIZE,
                    height: TOP_BAR_CONTROL_SIZE,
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
            </View>

            {/* Right: Contextual Chat Search + Voice Calls (when enabled) + Notification Bell + Hub & Settings Avatar Pill (with live status dot) */}
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              {voice?.voiceEnabled ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={
                    voice.activeCall ? 'Open active voice call' : 'Open voice calls'
                  }
                  onPress={() =>
                    router.push(
                      (voice.activeCall
                        ? `/call/${encodeURIComponent(voice.activeCall.id)}`
                        : '/call') as never,
                    )
                  }
                  style={({ pressed }) => ({
                    width: TOP_BAR_CONTROL_SIZE,
                    height: TOP_BAR_CONTROL_SIZE,
                    flexShrink: 0,
                    borderRadius: radius.full,
                    backgroundColor: voice.activeCall
                      ? colors.accentSoft
                      : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: voice.activeCall
                      ? colors.accentBorder
                      : colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Icon
                    name="phone"
                    size={16}
                    color={voice.activeCall ? colors.accent : colors.textSecondary}
                  />
                </Pressable>
              ) : null}
              {chatSearchEnabled ? (
                <ChatSearchTriggerButton
                  active={searchOpen}
                  size={TOP_BAR_CONTROL_SIZE}
                  onPress={() => setSearchOpen(true)}
                />
              ) : null}
              <NotificationBellButton size={TOP_BAR_CONTROL_SIZE} />
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Open Hub and Settings (${connectionStatusLabel})`}
                hitSlop={4}
                onPress={() => router.push('/hub')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs,
                  height: TOP_BAR_CONTROL_SIZE,
                  paddingLeft: spacing.sm + 2,
                  paddingRight: 5,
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
                  name={caller?.display_name || caller?.agent_id || 'Bridge'}
                  agentId={caller?.agent_id}
                  avatarUrl={caller?.avatar_url}
                  size={26}
                  statusColor={connectionDotColor}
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
