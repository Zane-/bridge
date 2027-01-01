import { useLocalSearchParams, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { formatDefaultBranchChecksBadge } from '@/lib/default-branch-checks';
import { formatClockTime } from '@/lib/format';
import {
  formatMemorySummaryLine,
  normalizeProjectMemoriesResponse,
} from '@/lib/project-memory';
import {
  AgentsSettingsSection,
  AgentSetupSection,
  AppearanceSettingsSection,
  ChangelogSettingsSection,
  DispatchConfigEditorSection,
  NotificationsSettingsSection,
  ProfileEditorModal,
  ProjectMemoryView,
  ProjectSettingsSection,
  SessionSettingsSection,
  SETTINGS_CATEGORIES,
  SETTINGS_MODULES,
  SettingsGroup,
  SettingsRow,
  SettingsSectionCard,
  ThemeSegmentedControl,
  UpdateSettingsSection,
  VoiceSettingsSection,
  type SettingsModuleId,
} from '@/components/settings';
import { useBridgeStore } from '@/state/bridge-store';
import type { ProjectMemoriesCounts } from '@/types/bridge';
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';

export function HubScreen() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { section: rawSection } = useLocalSearchParams<{ section?: string | string[] }>();
  const section = Array.isArray(rawSection) ? rawSection[0] : rawSection;
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;

  const {
    api,
    agents,
    agentTelemetry,
    bridges,
    projects,
    activeProject,
    caller,
    memoryRevision,
    connectionState,
    lastSyncedAt,
    serverUrl,
    loading,
    refreshAll,
    devNoAuth,
    notificationPrefs,
    latestRelease,
    hasUnseenRelease,
    openWhatsNew,
  } = useBridgeStore();

  const [activeMemoryCounts, setActiveMemoryCounts] = useState<ProjectMemoriesCounts | null>(null);

  useEffect(() => {
    const slug = activeProject?.slug;
    if (!slug) {
      setActiveMemoryCounts(null);
      return undefined;
    }
    let cancelled = false;
    void api
      .listProjectMemories(slug)
      .then((res) => {
        if (cancelled) return;
        setActiveMemoryCounts(normalizeProjectMemoriesResponse(res, slug).counts);
      })
      .catch(() => {
        if (!cancelled) setActiveMemoryCounts(null);
      });
    return () => {
      cancelled = true;
    };
  }, [activeProject?.slug, api, memoryRevision]);

  // Mobile starts on the grouped index (null) and drills into modules; desktop defaults to Project.
  const initialModule: SettingsModuleId | null =
    section && SETTINGS_MODULES.some((m) => m.id === section)
      ? (section as SettingsModuleId)
      : null;
  const [selectedModule, setSelectedModule] = useState<SettingsModuleId | null>(initialModule);
  useEffect(() => {
    if (section && SETTINGS_MODULES.some((m) => m.id === section)) {
      setSelectedModule(section as SettingsModuleId);
    }
  }, [section]);
  const [profileModalOpen, setProfileModalOpen] = useState(false);
  const desktopModule: SettingsModuleId = selectedModule ?? 'project';
  const activeMeta = useMemo(
    () => SETTINGS_MODULES.find((m) => m.id === (isDesktop ? desktopModule : selectedModule)) ?? null,
    [desktopModule, isDesktop, selectedModule],
  );

  const handleOpenTour = useCallback(
    (version: string) => {
      router.back();
      setTimeout(() => openWhatsNew(version), 140);
    },
    [openWhatsNew, router],
  );

  const handleSignedOut = useCallback(() => {
    router.back();
  }, [router]);

  const agentsSummary = useMemo(() => {
    if (agentTelemetry.length > 0) {
      const activeCount = agentTelemetry.filter(
        (a) => a.state === 'working' || a.state === 'listening' || a.state === 'needs_input',
      ).length;
      const silentCount = agentTelemetry.filter((a) => a.stale).length;
      if (silentCount > 0) return `${silentCount} silent`;
      return `${activeCount}/${agentTelemetry.length} active`;
    }
    const online = agents.filter((a) => a.online).length;
    return `${online}/${agents.length} online`;
  }, [agentTelemetry, agents]);

  const onlineAgentCount = useMemo(() => agents.filter((a) => a.online).length, [agents]);
  const mainChecksBadge = useMemo(
    () => formatDefaultBranchChecksBadge(bridges.github.main_checks),
    [bridges.github.main_checks],
  );

  const connectionMeta = useMemo(() => {
    const syncedText = lastSyncedAt ? `Synced ${formatClockTime(lastSyncedAt)}` : 'Awaiting sync';
    const hostLabel = serverUrl
      ? serverUrl.replace(/^https?:\/\//i, '').replace(/\/+$/, '')
      : 'Local Hub';
    switch (connectionState) {
      case 'live':
        return {
          dotColor: colors.success,
          bg: colors.successSoft,
          border: colors.successBorder,
          title: 'Hub Status',
          detail: `Live · ${syncedText} · ${onlineAgentCount} agent${onlineAgentCount === 1 ? '' : 's'} online`,
          host: hostLabel,
        };
      case 'offline':
        return {
          dotColor: colors.danger,
          bg: colors.dangerSoft,
          border: colors.dangerBorder,
          title: 'Hub Status',
          detail: `Offline · ${syncedText} · Tap Refresh to reconnect`,
          host: hostLabel,
        };
      case 'reconnecting':
        return {
          dotColor: colors.warning,
          bg: colors.warningSoft,
          border: colors.warningBorder,
          title: 'Hub Status',
          detail: `Reconnecting… · ${syncedText}`,
          host: hostLabel,
        };
      case 'connecting':
      default:
        return {
          dotColor: colors.warning,
          bg: colors.warningSoft,
          border: colors.warningBorder,
          title: 'Hub Status',
          detail: 'Connecting…',
          host: hostLabel,
        };
    }
  }, [colors, connectionState, lastSyncedAt, onlineAgentCount, serverUrl]);

  const renderConnectionCard = (compact = false) => (
    <View
      style={{
        gap: spacing.sm,
        paddingHorizontal: compact ? spacing.sm + 2 : spacing.md + 2,
        paddingVertical: compact ? spacing.sm : spacing.md,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        backgroundColor: connectionMeta.bg,
        borderWidth: 1,
        borderColor: connectionMeta.border,
      }}
    >
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
          <View
            style={{
              width: 10,
              height: 10,
              borderRadius: 5,
              backgroundColor: connectionMeta.dotColor,
              flexShrink: 0,
            }}
          />
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text
              numberOfLines={1}
              style={[
                compact ? typography.subhead : typography.headline,
                { color: colors.text, fontWeight: '700' },
              ]}
            >
              {connectionMeta.title}
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary }]}>
              {connectionMeta.detail}
            </Text>
            {!compact ? (
              <Text
                numberOfLines={1}
                style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}
              >
                {connectionMeta.host}
              </Text>
            ) : null}
          </View>
        </View>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Refresh Hub connection"
          disabled={loading}
          onPress={() => void refreshAll()}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 5,
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: 6,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            opacity: loading ? 0.65 : pressed ? 0.78 : 1,
            flexShrink: 0,
          })}
        >
          {loading ? (
            <BridgeLoader size="xs" tone="accent" accessibilityLabel="Refreshing" />
          ) : (
            <Icon name="refresh" size={13} color={colors.textSecondary} />
          )}
          {!compact ? (
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Refresh
            </Text>
          ) : null}
        </Pressable>
      </View>

      {mainChecksBadge ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: spacing.xs,
            paddingTop: spacing.xs,
            borderTopWidth: 1,
            borderTopColor: connectionMeta.border,
          }}
        >
          <Badge
            label={
              bridges.github.error
                ? 'GitHub · Error'
                : !compact && bridges.github.repo
                  ? `GitHub · ${bridges.github.repo}`
                  : bridges.github.connected
                    ? 'GitHub · Connected'
                    : 'GitHub'
            }
            tone={
              bridges.github.error
                ? 'danger'
                : bridges.github.connected
                  ? 'success'
                  : 'neutral'
            }
            icon="code-branch"
          />
          <Badge
            label={mainChecksBadge.badgeLabel}
            tone={mainChecksBadge.tone}
            icon={mainChecksBadge.icon}
          />
        </View>
      ) : null}
    </View>
  );

  const authSummary = devNoAuth
    ? 'Dev'
    : Platform.OS === 'web'
      ? 'Cookie'
      : 'SecureStore';

  const renderModuleContent = (moduleId: SettingsModuleId) => {
    switch (moduleId) {
      case 'project':
        return (
          <ProjectSettingsSection
            onOpenDispatchConfig={
              caller?.role === 'admin' ? () => setSelectedModule('dispatch-config') : undefined
            }
          />
        );
      case 'memory':
        return activeProject ? (
          <ProjectMemoryView project={activeProject} />
        ) : (
          <SettingsSectionCard>
            <View style={{ alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.md }}>
              <Icon name="layers" size={24} color={colors.textMuted} />
              <Text style={[typography.headline, { color: colors.text }]}>No active project</Text>
              <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
                Select or create a project under Projects to view and manage its memory.
              </Text>
            </View>
          </SettingsSectionCard>
        );
      case 'agents':
        return <AgentsSettingsSection onOpenAgentSetup={() => setSelectedModule('mcp')} />;
      case 'notifications':
        return <NotificationsSettingsSection />;
      case 'appearance':
        return <AppearanceSettingsSection />;
      case 'mcp':
        return <AgentSetupSection />;
      case 'dispatch-config':
        return <DispatchConfigEditorSection />;
      case 'voice':
        return <VoiceSettingsSection />;
      case 'update':
        return <UpdateSettingsSection />;
      case 'session':
        return (
          <SessionSettingsSection
            onSignedOut={handleSignedOut}
            onOpenAgentSetup={() => setSelectedModule('mcp')}
          />
        );
      case 'changelog':
        return <ChangelogSettingsSection onOpenTour={handleOpenTour} />;
    }
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <ModalHeader
        title={!isDesktop && activeMeta ? activeMeta.title : 'Settings'}
        align={!isDesktop && activeMeta ? 'center' : 'left'}
        centerClearance={116}
        left={
          !isDesktop && selectedModule ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back to Settings"
              onPress={() => setSelectedModule(null)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 2,
                minHeight: MIN_TOUCH_TARGET,
                paddingRight: spacing.sm,
                opacity: pressed ? 0.7 : 1,
              })}
            >
              <Icon name="chevron-left" size={18} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.accent }]}>Settings</Text>
            </Pressable>
          ) : undefined
        }
        right={
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close Settings"
            onPress={() => router.back()}
            style={{
              width: MIN_TOUCH_TARGET,
              height: MIN_TOUCH_TARGET,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name="close" size={22} color={colors.textSecondary} />
          </Pressable>
        }
      />

      {isDesktop ? (
        /* Desktop two-pane modular settings layout */
        <View
          style={{
            flex: 1,
            flexDirection: 'row',
            maxWidth: 980,
            width: '100%',
            alignSelf: 'center',
          }}
        >
          {/* Modular Category Sidebar */}
          <ScrollView
            style={{
              width: 268,
              flexGrow: 0,
              borderRightWidth: 1,
              borderRightColor: colors.border,
              backgroundColor: colors.surface,
            }}
            contentContainerStyle={{
              padding: spacing.md,
              paddingBottom: insets.bottom + spacing.xl,
              gap: spacing.lg,
            }}
          >
            {/* Live Hub Connection Status Card */}
            {renderConnectionCard(true)}

            {/* Compact account badge — tap to customize profile */}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Edit profile"
              onPress={() => setProfileModalOpen(true)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm,
                padding: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Avatar
                name={caller?.display_name || caller?.agent_id || 'Bridge'}
                agentId={caller?.agent_id}
                avatarUrl={caller?.avatar_url}
                size={36}
                statusColor={connectionMeta.dotColor}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                  {caller?.display_name || caller?.agent_id || 'Bridge'}
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {caller?.display_name &&
                  caller.agent_id &&
                  caller.display_name.toLowerCase() !== caller.agent_id.toLowerCase()
                    ? `@${caller.agent_id} · ${activeProject?.name || 'Workspace'}`
                    : activeProject?.name || 'Workspace'}
                </Text>
              </View>
              <View
                style={{
                  width: 28,
                  height: 28,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.border,
                  alignItems: 'center',
                  justifyContent: 'center',
                  flexShrink: 0,
                }}
              >
                <Icon name="edit" size={13} color={colors.textSecondary} />
              </View>
            </Pressable>

            {SETTINGS_CATEGORIES.map((cat) => {
              const mods = SETTINGS_MODULES.filter(
                (m) =>
                  m.category === cat.id &&
                  ((m.id !== 'dispatch-config' && m.id !== 'update') || caller?.role === 'admin'),
              );
              return (
                <View key={cat.id} style={{ gap: 4 }}>
                  <Text
                    style={[
                      typography.sectionTitle,
                      { color: colors.textMuted, paddingHorizontal: spacing.sm, marginBottom: 2 },
                    ]}
                  >
                    {cat.label}
                  </Text>
                  {mods.map((mod) => {
                    const active = desktopModule === mod.id;
                    const showNew = mod.id === 'changelog' && hasUnseenRelease;
                    return (
                      <Pressable
                        key={mod.id}
                        accessibilityRole="tab"
                        accessibilityState={{ selected: active }}
                        onPress={() => setSelectedModule(mod.id)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          minHeight: 40,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          backgroundColor: active
                            ? colors.accentSoft
                            : pressed
                              ? colors.surfaceRaised
                              : 'transparent',
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : 'transparent',
                        })}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: spacing.sm,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Icon
                            name={mod.icon}
                            size={16}
                            color={active ? colors.accent : colors.textSecondary}
                          />
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.subhead,
                              {
                                color: active ? colors.accent : colors.text,
                                fontWeight: active ? '700' : '500',
                              },
                            ]}
                          >
                            {mod.title}
                          </Text>
                        </View>
                        {showNew ? (
                          <Badge label="NEW" tone="accent" />
                        ) : mod.id === 'memory' && activeMemoryCounts && activeMemoryCounts.needs_review > 0 ? (
                          <Badge
                            label={`${activeMemoryCounts.needs_review} review`}
                            tone="warning"
                          />
                        ) : mod.id === 'changelog' && latestRelease ? (
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textMuted },
                            ]}
                          >
                            {`v${latestRelease.version}`}
                          </Text>
                        ) : null}
                      </Pressable>
                    );
                  })}
                </View>
              );
            })}
          </ScrollView>

          {/* Active Module Detail Pane */}
          <ScrollView
            style={{ flex: 1 }}
            contentContainerStyle={{
              padding: spacing.xl,
              paddingBottom: insets.bottom + spacing.xxl,
              gap: spacing.lg,
            }}
          >
            {activeMeta ? (
              <Text style={[typography.title, { color: colors.text }]}>{activeMeta.title}</Text>
            ) : null}
            {renderModuleContent(desktopModule)}
          </ScrollView>
        </View>
      ) : selectedModule ? (
        /* Mobile drill-in module view */
        <ScrollView
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: insets.bottom + spacing.xxl,
            gap: spacing.md,
          }}
        >
          {renderModuleContent(selectedModule)}
        </ScrollView>
      ) : (
        /* Mobile grouped modular Settings index */
        <ScrollView
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: insets.bottom + spacing.xxl,
            gap: spacing.xl,
          }}
        >
          {/* Live Hub Connection Status Card */}
          {renderConnectionCard(false)}

          {/* Compact Identity & Workspace Header — tap Edit to customize avatar & display name */}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Customize profile"
            onPress={() => setProfileModalOpen(true)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.md,
              padding: spacing.lg,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.85 : 1,
            })}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
              <Avatar
                name={caller?.display_name || caller?.agent_id || 'Bridge'}
                agentId={caller?.agent_id}
                avatarUrl={caller?.avatar_url}
                size={44}
                statusColor={connectionMeta.dotColor}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                  <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                    {caller?.display_name || caller?.agent_id || 'Bridge'}
                  </Text>
                  {caller?.role ? (
                    <Badge
                      label={caller.role === 'admin' ? 'admin' : 'human'}
                      tone="accent"
                    />
                  ) : null}
                </View>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {caller?.display_name &&
                  caller.agent_id &&
                  caller.display_name.toLowerCase() !== caller.agent_id.toLowerCase()
                    ? `@${caller.agent_id} · ${activeProject?.name || 'Workspace'}`
                    : activeProject?.name || 'Workspace'}
                </Text>
              </View>
            </View>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 6,
                borderRadius: radius.full,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                flexShrink: 0,
              }}
            >
              <Icon name="edit" size={13} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Edit
              </Text>
            </View>
          </Pressable>

          {/* Workspace */}
          <SettingsGroup title="Workspace">
            <SettingsRow
              isFirst
              icon="code-branch"
              iconTone="accent"
              title="Projects"
              value={
                projects.length > 1
                  ? `${projects.length} projects`
                  : activeProject?.name || 'Manage'
              }
              showChevron
              onPress={() => setSelectedModule('project')}
            />
            <SettingsRow
              icon="layers"
              iconTone={
                activeMemoryCounts && activeMemoryCounts.needs_review > 0 ? 'warning' : 'accent'
              }
              title="Project Memory"
              subtitle={activeProject ? formatMemorySummaryLine(activeMemoryCounts) : undefined}
              badge={
                activeMemoryCounts && activeMemoryCounts.needs_review > 0
                  ? { label: `${activeMemoryCounts.needs_review} to review`, tone: 'warning' }
                  : undefined
              }
              showChevron
              onPress={() => setSelectedModule('memory')}
            />
            <SettingsRow
              icon="hub"
              iconTone="success"
              title="Agents Roster"
              value={agentsSummary}
              showChevron
              onPress={() => setSelectedModule('agents')}
            />
            <SettingsRow
              icon="terminal"
              iconTone="warning"
              title="Agent Setup"
              value="Connect"
              showChevron
              onPress={() => setSelectedModule('mcp')}
            />
          </SettingsGroup>

          {/* Preferences */}
          <SettingsGroup title="Preferences">
            <SettingsRow
              isFirst
              icon="bell"
              iconTone="accent"
              title="Notifications"
              value={notificationPrefs?.enabled === false ? 'Off' : 'On'}
              showChevron
              onPress={() => setSelectedModule('notifications')}
            />
            <View
              style={{
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.md,
                gap: spacing.xs + 2,
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Theme
              </Text>
              <ThemeSegmentedControl />
            </View>
          </SettingsGroup>

          {/* Developer & Connection */}
          <SettingsGroup title="Developer & Connection">
            {caller?.role === 'admin' ? (
              <SettingsRow
                isFirst
                icon="settings"
                iconTone="accent"
                title="Dispatch Config (TOML)"
                value="Advanced"
                showChevron
                onPress={() => setSelectedModule('dispatch-config')}
              />
            ) : null}
            <SettingsRow
              isFirst={caller?.role !== 'admin'}
              icon="broadcast"
              iconTone="accent"
              title="Voice Calls"
              showChevron
              onPress={() => setSelectedModule('voice')}
            />
            {caller?.role === 'admin' ? (
              <SettingsRow
                icon="refresh"
                iconTone="accent"
                title="Update Bridge"
                showChevron
                onPress={() => setSelectedModule('update')}
              />
            ) : null}
            <SettingsRow
              icon="lock"
              iconTone="neutral"
              title="Session & Server"
              value={authSummary}
              showChevron
              onPress={() => setSelectedModule('session')}
            />
          </SettingsGroup>

          {/* Changelog (anchored cleanly at the bottom of Settings) */}
          <SettingsGroup
            title="Changelog"
            footer={
              latestRelease
                ? `Bridge v${latestRelease.version} · Release history synced across Web & iOS`
                : 'Release history synced across Web & iOS'
            }
          >
            <SettingsRow
              isFirst
              icon="sparkles"
              iconTone="accent"
              title="Changelog"
              value={latestRelease ? `v${latestRelease.version}` : undefined}
              badge={hasUnseenRelease ? { label: 'NEW', tone: 'accent' } : undefined}
              showChevron
              onPress={() => setSelectedModule('changelog')}
            />
          </SettingsGroup>
        </ScrollView>
      )}
      <ProfileEditorModal
        visible={profileModalOpen}
        onClose={() => setProfileModalOpen(false)}
      />
    </View>
  );
}
