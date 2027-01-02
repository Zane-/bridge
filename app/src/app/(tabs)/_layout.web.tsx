import { Image } from 'expo-image';
import { Slot, usePathname, useRouter } from 'expo-router';
import React, { useEffect, useState } from 'react';
import { Platform, Pressable, Text, useWindowDimensions, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import {
  ChatSearchPaletteModal,
  ChatSearchTriggerButton,
} from '@/components/chat-search-bar';
import { FilesViewModal } from '@/components/files-view-modal';
import { Icon, type IconName } from '@/components/icon';
import { NotificationBellButton } from '@/components/notification-bell';
import { ProjectIcon } from '@/components/project-icon';
import { ProjectPickerModal } from '@/components/project-picker-modal';
import { TopBar } from '@/components/top-bar';
import { formatClockTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { useNeedsYouCounts } from '@/state/use-needs-you-counts';
import { useVoiceAvailability } from '@/state/voice-store';
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

type PrimaryHref = '/' | '/chat' | '/reviews' | '/board' | '/flows';

type PrimaryTabKey = 'now' | 'chat' | 'reviews' | 'board' | 'flows';

const PRIMARY_TABS: { key: PrimaryTabKey; href: PrimaryHref; label: string; icon: IconName }[] = [
  { key: 'now', href: '/', label: 'Activity', icon: 'now' },
  { key: 'chat', href: '/chat', label: 'Chat', icon: 'chat' },
  { key: 'reviews', href: '/reviews', label: 'Reviews', icon: 'reviews' },
  { key: 'board', href: '/board', label: 'Work', icon: 'board' },
  { key: 'flows', href: '/flows', label: 'Flows', icon: 'flows' },
];

function isTabActive(pathname: string, href: PrimaryHref): boolean {
  const normalized = pathname.replace(/\/+$/, '') || '/';
  if (href === '/') {
    return normalized === '/' || normalized === '/index';
  }
  return normalized === href || normalized.startsWith(`${href}/`);
}

interface NavTabButtonProps {
  icon: IconName;
  label: string;
  badgeCount?: number;
  /** What the badge counts, for screen readers (e.g. `unread`). */
  badgeNoun?: string;
  variant: 'rail' | 'bottom';
  isActive: boolean;
  onPress: () => void;
}

function NavTabButton({
  icon,
  label,
  badgeCount = 0,
  badgeNoun = 'waiting on you',
  variant,
  isActive,
  onPress,
}: NavTabButtonProps) {
  const { colors } = useAppTheme();
  const accessibilityLabel = badgeCount > 0 ? `${label}, ${badgeCount} ${badgeNoun}` : label;

  if (variant === 'rail') {
    return (
      <Pressable
        accessibilityRole="tab"
        accessibilityState={{ selected: isActive }}
        accessibilityLabel={accessibilityLabel}
        onPress={onPress}
        style={({ pressed }) => ({
          width: '100%',
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          minHeight: MIN_TOUCH_TARGET,
          paddingHorizontal: spacing.md,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          backgroundColor: isActive ? colors.accentSoft : 'transparent',
          borderWidth: 1,
          borderColor: isActive ? colors.accentBorder : 'transparent',
          opacity: pressed ? 0.78 : 1,
        })}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1 }}>
          <Icon
            name={icon}
            size={19}
            color={isActive ? colors.accent : colors.textSecondary}
            filled={isActive}
          />
          <Text
            numberOfLines={1}
            style={[
              typography.headline,
              {
                color: isActive ? colors.text : colors.textSecondary,
                fontWeight: isActive ? '600' : '500',
              },
            ]}
          >
            {label}
          </Text>
        </View>
        {badgeCount > 0 ? (
          <View
            style={{
              minWidth: 20,
              height: 20,
              borderRadius: 10,
              backgroundColor: colors.accent,
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: 6,
            }}
          >
            <Text
              style={[
                typography.caption,
                typography.tabular,
                { color: colors.onAccent, fontSize: 11, fontWeight: '700' },
              ]}
            >
              {badgeCount > 99 ? '99+' : badgeCount}
            </Text>
          </View>
        ) : null}
      </Pressable>
    );
  }

  return (
    <Pressable
      accessibilityRole="tab"
      accessibilityState={{ selected: isActive }}
      accessibilityLabel={accessibilityLabel}
      onPress={onPress}
      style={({ pressed }) => ({
        flex: 1,
        minHeight: 54,
        alignItems: 'center',
        justifyContent: 'center',
        gap: 3,
        paddingVertical: 6,
        opacity: pressed ? 0.72 : 1,
        position: 'relative',
      })}
    >
      <View style={{ position: 'relative' }}>
        <Icon
          name={icon}
          size={21}
          color={isActive ? colors.accent : colors.textMuted}
          filled={isActive}
        />
        {badgeCount > 0 ? (
          <View
            style={{
              position: 'absolute',
              top: -5,
              right: -12,
              minWidth: 17,
              height: 17,
              borderRadius: 9,
              backgroundColor: colors.accent,
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: 4,
            }}
          >
            <Text
              style={[
                typography.tabular,
                { color: colors.onAccent, fontSize: 10, fontWeight: '700' },
              ]}
            >
              {badgeCount > 99 ? '99+' : badgeCount}
            </Text>
          </View>
        ) : null}
      </View>
      <Text
        numberOfLines={1}
        style={[
          typography.caption,
          {
            color: isActive ? colors.accent : colors.textMuted,
            fontWeight: isActive ? '600' : '500',
            fontSize: 11,
          },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

export default function WebTabLayout() {
  const { colors, mode, toggleMode } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const pathname = usePathname();
  const {
    activeProject,
    projects,
    agents,
    caller,
    connectionState,
    lastSyncedAt,
    totalUnread,
    flowsNeedsYouCount,
  } = useBridgeStore();
  const { voiceEnabled, activeCall } = useVoiceAvailability();
  const needsYou = useNeedsYouCounts();
  const badgeCounts: Record<PrimaryTabKey, number> = {
    now: needsYou.activity,
    chat: totalUnread,
    reviews: needsYou.reviews,
    board: 0,
    flows: flowsNeedsYouCount,
  };
  const [pickerOpen, setPickerOpen] = useState(false);
  const [filesOpen, setFilesOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);

  const isChatTab = isTabActive(pathname, '/chat');

  useEffect(() => {
    if (!isChatTab && searchOpen) {
      setSearchOpen(false);
    }
  }, [isChatTab, searchOpen]);

  // Desktop Web Cmd+K / Ctrl+K shortcut while on Chat
  useEffect(() => {
    if (Platform.OS !== 'web' || !isDesktop || !isChatTab) return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setSearchOpen((prev) => !prev);
      } else if (event.key === 'Escape' && searchOpen) {
        setSearchOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [isChatTab, isDesktop, searchOpen]);

  const isLive = connectionState === 'live';
  const onlineAgents = agents.filter((a) => a.online);
  const freshnessText = isLive
    ? 'Live'
    : lastSyncedAt
      ? `Last updated ${formatClockTime(lastSyncedAt)}`
      : 'Connecting…';

  const navigateTab = (href: PrimaryHref) => {
    if (!isTabActive(pathname, href)) {
      router.replace(href);
    }
  };

  return (
    <View
      style={{
        flex: 1,
        flexDirection: isDesktop ? 'row' : 'column',
        backgroundColor: colors.canvas,
        minHeight: 0,
        height: '100%',
        width: '100%',
      }}
    >
      {/* Mobile Top Bar (< 900px) */}
      {!isDesktop ? <TopBar showChatSearch={isChatTab} /> : null}

      {/* Desktop Left Navigation Rail (>= 900px) */}
      {isDesktop ? (
        <View
          style={{
            width: 276,
            flexShrink: 0,
            backgroundColor: colors.surface,
            borderRightWidth: 1,
            borderRightColor: colors.border,
            padding: spacing.lg,
            justifyContent: 'space-between',
            gap: spacing.lg,
          }}
        >
          <View style={{ gap: spacing.lg, width: '100%' }}>
            {/* Brand + Honest Freshness */}
            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.xs }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                <Image
                  source={BRIDGE_EMBLEM}
                  style={{ width: 32, height: 32, borderRadius: 9 }}
                  contentFit="cover"
                />
                <Text style={[typography.title, { color: colors.text }]}>Bridge</Text>
              </View>

              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 3,
                    borderRadius: radius.full,
                    backgroundColor: isLive ? colors.successSoft : colors.warningSoft,
                    borderWidth: 1,
                    borderColor: isLive ? colors.successBorder : colors.warningBorder,
                  }}
                >
                  <View
                    style={{
                      width: 6,
                      height: 6,
                      borderRadius: 3,
                      backgroundColor: isLive ? colors.success : colors.warning,
                    }}
                  />
                  <Text
                    style={[
                      typography.caption,
                      typography.tabular,
                      { color: isLive ? colors.success : colors.warning, fontSize: 11 },
                    ]}
                  >
                    {freshnessText}
                  </Text>
                </View>
                {isChatTab ? (
                  <ChatSearchTriggerButton
                    compact
                    active={searchOpen}
                    onPress={() => setSearchOpen(true)}
                  />
                ) : null}
                <NotificationBellButton />
              </View>
            </View>

            {/* Project Switcher + Project Files index */}
            <View
              style={{
                width: '100%',
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.xs,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Switch project"
                onPress={() => setPickerOpen(true)}
                style={({ pressed }) => ({
                  flex: 1,
                  minWidth: 0,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.78 : 1,
                  gap: spacing.sm,
                })}
              >
                <ProjectIcon
                  slug={activeProject?.slug || 'bridge'}
                  name={activeProject?.name || 'Bridge'}
                  size={28}
                />
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text numberOfLines={1} style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    {activeProject?.name || activeProject?.slug || 'Select Project'}
                  </Text>
                  {activeProject?.repo ? (
                    <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                      {activeProject.repo}
                    </Text>
                  ) : null}
                </View>
                {projects.length > 1 ? (
                  <Icon name="chevron-down" size={15} color={colors.textMuted} />
                ) : null}
              </Pressable>

              {activeProject?.slug ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Project files"
                  onPress={() => setFilesOpen(true)}
                  style={({ pressed }) => ({
                    width: MIN_TOUCH_TARGET,
                    height: MIN_TOUCH_TARGET,
                    flexShrink: 0,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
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
                    size={17}
                    color={filesOpen ? colors.accent : colors.textSecondary}
                  />
                </Pressable>
              ) : null}
            </View>

            {/* 4 Primary Nav Tabs — explicitly stacked vertically at 100% rail width */}
            <View
              accessibilityRole="tablist"
              style={{
                flexDirection: 'column',
                width: '100%',
                gap: spacing.xs,
              }}
            >
              {PRIMARY_TABS.map((tab) => (
                <NavTabButton
                  key={tab.key}
                  icon={tab.icon}
                  label={tab.label}
                  badgeCount={badgeCounts[tab.key]}
                  badgeNoun={tab.key === 'chat' ? 'unread' : undefined}
                  variant="rail"
                  isActive={isTabActive(pathname, tab.href)}
                  onPress={() => navigateTab(tab.href)}
                />
              ))}
            </View>

            {/* Compact Online Agents Rail Preview */}
            <View
              style={{
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
                paddingTop: spacing.md,
                gap: spacing.sm,
                width: '100%',
              }}
            >
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                {`Online (${onlineAgents.length})`}
              </Text>
              {onlineAgents.length === 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  No agents online
                </Text>
              ) : (
                onlineAgents.slice(0, 5).map((a) => (
                  <View key={a.agent_id} style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                    <Avatar
                      name={a.display_name || a.agent_id}
                      agentId={a.agent_id}
                      avatarUrl={a.avatar_url}
                      size={26}
                      online={a.online}
                    />
                    <Text numberOfLines={1} style={[typography.subhead, { color: colors.textSecondary, flex: 1 }]}>
                      {a.display_name || a.agent_id}
                    </Text>
                  </View>
                ))
              )}
            </View>
          </View>

          {/* Bottom Rail Controls: Voice Calls (when enabled) + Theme + Hub/Settings */}
          <View style={{ gap: spacing.xs, width: '100%' }}>
            {voiceEnabled ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={activeCall ? 'Open active voice call' : 'Open voice calls'}
                onPress={() =>
                  router.push(
                    (activeCall
                      ? `/call/${encodeURIComponent(activeCall.id)}`
                      : '/call') as never,
                  )
                }
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  minHeight: 40,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: activeCall ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: activeCall ? colors.accentBorder : 'transparent',
                  opacity: pressed ? 0.72 : 1,
                })}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md }}>
                  <Icon
                    name="phone"
                    size={17}
                    color={activeCall ? colors.accent : colors.textSecondary}
                  />
                  <Text
                    style={[
                      typography.subhead,
                      {
                        color: activeCall ? colors.accent : colors.textSecondary,
                        fontWeight: activeCall ? '600' : '400',
                      },
                    ]}
                  >
                    {activeCall ? 'Active Call' : 'Voice Calls'}
                  </Text>
                </View>
                {activeCall ? (
                  <View
                    style={{
                      width: 8,
                      height: 8,
                      borderRadius: 4,
                      backgroundColor: colors.success,
                    }}
                  />
                ) : null}
              </Pressable>
            ) : null}

            <Pressable
              accessibilityRole="button"
              onPress={toggleMode}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.md,
                minHeight: 40,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                opacity: pressed ? 0.72 : 1,
              })}
            >
              <Icon name={mode === 'dark' ? 'sun' : 'moon'} size={17} color={colors.textSecondary} />
              <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                {mode === 'dark' ? 'Light Mode' : 'Dark Mode'}
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Open Hub and Settings"
              onPress={() => router.push('/hub')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm,
                minHeight: 48,
                paddingHorizontal: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Avatar
                name={caller?.display_name || caller?.agent_id || 'Hub'}
                agentId={caller?.agent_id}
                avatarUrl={caller?.avatar_url}
                size={30}
                online={isLive}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text numberOfLines={1} style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  {caller?.display_name || caller?.agent_id || 'Hub & Settings'}
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  Hub & Settings
                </Text>
              </View>
              <Icon name="chevron-right" size={15} color={colors.textMuted} />
            </Pressable>
          </View>
        </View>
      ) : null}

      {/* Active Route Content */}
      <View style={{ flex: 1, minWidth: 0, minHeight: 0 }}>
        <Slot />
      </View>

      {/* Mobile Bottom Tab Bar (< 900px) — 4 crisp tabs */}
      {!isDesktop ? (
        <View
          accessibilityRole="tablist"
          style={{
            flexDirection: 'row',
            width: '100%',
            backgroundColor: colors.tabBarBg,
            borderTopWidth: 1,
            borderTopColor: colors.border,
            paddingBottom: Math.max(insets.bottom, 4),
          }}
        >
          {PRIMARY_TABS.map((tab) => (
            <NavTabButton
              key={tab.key}
              icon={tab.icon}
              label={tab.label}
              badgeCount={badgeCounts[tab.key]}
              badgeNoun={tab.key === 'chat' ? 'unread' : undefined}
              variant="bottom"
              isActive={isTabActive(pathname, tab.href)}
              onPress={() => navigateTab(tab.href)}
            />
          ))}
        </View>
      ) : null}

      <ProjectPickerModal visible={pickerOpen} onClose={() => setPickerOpen(false)} />
      <ChatSearchPaletteModal visible={searchOpen} onClose={() => setSearchOpen(false)} />
      {activeProject?.slug ? (
        <FilesViewModal
          visible={filesOpen}
          onClose={() => setFilesOpen(false)}
          projectSlug={activeProject.slug}
          title="Project Files"
          subtitle={activeProject.name || activeProject.slug}
        />
      ) : null}
    </View>
  );
}
