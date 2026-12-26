import { useRouter } from 'expo-router';
import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Platform,
  Pressable,
  ScrollView,
  Switch,
  Text,
  type TextStyle,
  View,
  type ViewStyle,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { classifyModel, formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ConfigSnippet } from '@/types/bridge';

const SNIPPET_TAB_LABELS: Record<string, string> = {
  'claude-code': 'Claude Code',
  antigravity: 'Antigravity',
  codex: 'Codex',
  tunnel: 'Tunnel',
};

function snippetTabLabel(snippet: ConfigSnippet): string {
  return SNIPPET_TAB_LABELS[snippet.id] ?? snippet.title;
}

const WEB_CODE_SCROLL_STYLE: ViewStyle | undefined =
  Platform.OS === 'web'
    ? ({
        overflowX: 'auto',
        scrollbarWidth: 'thin',
      } as unknown as ViewStyle)
    : undefined;

const WEB_CODE_TEXT_STYLE: TextStyle | undefined =
  Platform.OS === 'web'
    ? ({
        whiteSpace: 'pre',
      } as unknown as TextStyle)
    : undefined;

export function HubScreen() {
  const { colors, mode, toggleMode } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const {
    api,
    agents,
    projects,
    activeProject,
    activeProjectSlug,
    bridges,
    caller,
    devNoAuth,
    serverUrl,
    syncingGitHub,
    selectProject,
    syncGitHub,
    signOut,
    copyText,
    latestRelease,
    hasUnseenRelease,
    openWhatsNew,
  } = useBridgeStore();

  const [snippets, setSnippets] = useState<ConfigSnippet[]>([]);
  const [activeSnippetId, setActiveSnippetId] = useState<string>('');
  const [loadingSnippets, setLoadingSnippets] = useState(false);

  useEffect(() => {
    let active = true;
    setLoadingSnippets(true);
    void api
      .getConfigSnippets(activeProjectSlug || undefined)
      .then((res) => {
        if (!active) return;
        const list = res.snippets ?? [];
        setSnippets(list);
        if (list.length > 0) setActiveSnippetId(list[0].id);
      })
      .catch(() => {})
      .finally(() => {
        if (active) setLoadingSnippets(false);
      });
    return () => {
      active = false;
    };
  }, [api, activeProjectSlug]);

  const activeSnippet = snippets.find((s) => s.id === activeSnippetId) ?? snippets[0] ?? null;

  const sortedAgents = agents.slice().sort((a, b) => {
    if (a.online !== b.online) return a.online ? -1 : 1;
    return (a.display_name || a.agent_id).localeCompare(b.display_name || b.agent_id);
  });

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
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
            minHeight: 54,
            paddingHorizontal: spacing.lg,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
          }}
        >
          <Text style={[typography.title, { color: colors.text }]}>Hub & Settings</Text>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close Hub"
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
        </View>
      </View>

      <ScrollView
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: insets.bottom + spacing.xxl,
          gap: spacing.xl,
          maxWidth: 760,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {/* What's New Release Slideshow */}
        {latestRelease ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Open What's New slideshow for v${latestRelease.version}`}
            onPress={() => {
              router.back();
              setTimeout(() => openWhatsNew(latestRelease.version), 120);
            }}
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
              borderColor: hasUnseenRelease ? colors.accentBorder : colors.border,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
              <View
                style={{
                  width: 40,
                  height: 40,
                  borderRadius: radius.md,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="sparkles" size={18} color={colors.accent} />
              </View>
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {`What's New · v${latestRelease.version}`}
                  </Text>
                  {hasUnseenRelease ? <Badge label="NEW" tone="accent" /> : null}
                </View>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary }]}>
                  {`${latestRelease.title} · ${latestRelease.slides.length} slides`}
                </Text>
              </View>
            </View>
            <Icon name="chevron-right" size={16} color={colors.accent} />
          </Pressable>
        ) : null}

        {/* Online Agents Roster */}
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            {`Agents Roster (${agents.filter((a) => a.online).length}/${agents.length} online)`}
          </Text>
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
            }}
          >
            {sortedAgents.length === 0 ? (
              <View style={{ padding: spacing.lg }}>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No agents registered yet.
                </Text>
              </View>
            ) : (
              sortedAgents.map((agent, idx) => {
                const modelInfo = classifyModel(agent.model, agent.agent_id);
                return (
                  <View
                    key={agent.agent_id}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.md,
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.borderSubtle,
                      gap: spacing.md,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
                      <Avatar
                        name={agent.display_name || agent.agent_id}
                        agentId={agent.agent_id}
                        avatarUrl={agent.avatar_url}
                        size={40}
                        online={agent.online}
                      />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                          {agent.display_name || agent.agent_id}
                        </Text>
                        <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                          {`${modelInfo.label}${agent.environment ? ` · ${agent.environment}` : ''} · ${formatRelativeTime(agent.last_seen_at)}`}
                        </Text>
                      </View>
                    </View>
                    <Badge
                      label={agent.online ? 'Online' : 'Offline'}
                      tone={agent.online ? 'success' : 'muted'}
                    />
                  </View>
                );
              })
            )}
          </View>
        </View>

        {/* Project Switcher & Project Context */}
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            Project Context
          </Text>

          {projects.length > 1 ? (
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              contentContainerStyle={{ gap: spacing.sm, paddingRight: 20 }}
            >
              {projects.map((p) => {
                const active = p.slug === activeProjectSlug;
                return (
                  <Pressable
                    key={p.slug}
                    accessibilityRole="button"
                    onPress={() => {
                      if (!active) void selectProject(p.slug);
                    }}
                    style={{
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.full,
                      justifyContent: 'center',
                      backgroundColor: active ? colors.accentSoft : colors.surface,
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : colors.border,
                    }}
                  >
                    <Text
                      style={[
                        typography.subhead,
                        { color: active ? colors.accent : colors.textSecondary, fontWeight: '600' },
                      ]}
                    >
                      {p.name}
                    </Text>
                  </Pressable>
                );
              })}
            </ScrollView>
          ) : null}

          {activeProject ? (
            <View
              style={{
                backgroundColor: colors.surface,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.border,
                padding: spacing.lg,
                gap: spacing.md,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: spacing.sm }}>
                <View style={{ flex: 1, minWidth: 160 }}>
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {activeProject.name}
                  </Text>
                  <Text style={[typography.mono, { color: colors.textMuted, fontSize: 12 }]}>
                    {activeProject.repo || activeProject.slug}
                  </Text>
                </View>

                <Pressable
                  accessibilityRole="button"
                  disabled={syncingGitHub}
                  onPress={() => void syncGitHub()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    minHeight: 38,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.accent,
                    opacity: syncingGitHub ? 0.55 : pressed ? 0.8 : 1,
                  })}
                >
                  {syncingGitHub ? (
                    <ActivityIndicator size="small" color={colors.onAccent} />
                  ) : (
                    <Icon name="refresh" size={15} color={colors.onAccent} />
                  )}
                  <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}>
                    Sync GitHub PRs
                  </Text>
                </Pressable>
              </View>

              {activeProject.goal ? (
                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>GOAL</Text>
                  <Text selectable style={[typography.body, { color: colors.textSecondary }]}>
                    {activeProject.goal}
                  </Text>
                </View>
              ) : null}

              {activeProject.codepaths.length > 0 ? (
                <View style={{ gap: 6 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>CODEPATHS</Text>
                  <View style={{ gap: 6 }}>
                    {activeProject.codepaths.map((cp) => (
                      <Pressable
                        key={cp}
                        onPress={() => void copyText(cp, 'Copied codepath')}
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          paddingHorizontal: spacing.md,
                          paddingVertical: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.codeBg,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                        }}
                      >
                        <Text
                          selectable
                          numberOfLines={1}
                          style={[typography.mono, { color: colors.textSecondary, flex: 1 }]}
                        >
                          {cp}
                        </Text>
                        <Icon name="copy" size={14} color={colors.textMuted} />
                      </Pressable>
                    ))}
                  </View>
                </View>
              ) : null}

              {activeProject.conventions ? (
                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>CONVENTIONS</Text>
                  <Text selectable style={[typography.subhead, { color: colors.textSecondary }]}>
                    {activeProject.conventions}
                  </Text>
                </View>
              ) : null}

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Badge
                  label={
                    bridges.github.connected
                      ? `GitHub · ${bridges.github.repo || 'connected'}`
                      : 'GitHub · inactive'
                  }
                  tone={bridges.github.connected ? 'success' : 'muted'}
                  icon="code-branch"
                />
                {activeProject.discord_channel_id || bridges.discord.channel_id ? (
                  <Badge
                    label={`Discord · ${activeProject.discord_channel_id || bridges.discord.channel_id}`}
                    tone={bridges.discord.connected ? 'accent' : 'neutral'}
                    icon="hash"
                  />
                ) : null}
              </View>
            </View>
          ) : null}
        </View>

        {/* Appearance */}
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>Appearance</Text>
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.md,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md }}>
              <Icon name={mode === 'dark' ? 'moon' : 'sun'} size={18} color={colors.accent} />
              <View>
                <Text style={[typography.headline, { color: colors.text }]}>Dark Mode</Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {mode === 'dark' ? 'Obsidian starship palette' : 'Crisp light surface'}
                </Text>
              </View>
            </View>
            <Switch value={mode === 'dark'} onValueChange={toggleMode} />
          </View>
        </View>

        {/* Connect MCP Snippets */}
        <View style={{ gap: spacing.sm, minWidth: 0, width: '100%' }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>Connect MCP</Text>
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.md,
              gap: spacing.md,
              minWidth: 0,
              width: '100%',
            }}
          >
            {loadingSnippets ? (
              <ActivityIndicator color={colors.accent} />
            ) : snippets.length > 0 ? (
              <>
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  style={{ width: '100%' }}
                  contentContainerStyle={{ gap: 6, paddingRight: spacing.xs }}
                >
                  {snippets.map((s) => {
                    const selected = s.id === activeSnippet?.id;
                    return (
                      <Pressable
                        key={s.id}
                        accessibilityRole="tab"
                        accessibilityState={{ selected }}
                        onPress={() => setActiveSnippetId(s.id)}
                        style={{
                          minHeight: 34,
                          paddingHorizontal: 10,
                          borderRadius: radius.full,
                          justifyContent: 'center',
                          flexShrink: 0,
                          backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: selected ? colors.accentBorder : colors.borderSubtle,
                        }}
                      >
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.caption,
                            { color: selected ? colors.accent : colors.textSecondary, fontWeight: '600' },
                          ]}
                        >
                          {snippetTabLabel(s)}
                        </Text>
                      </Pressable>
                    );
                  })}
                </ScrollView>

                {activeSnippet ? (
                  <View style={{ gap: spacing.sm, minWidth: 0, width: '100%' }}>
                    <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                      {activeSnippet.description}
                    </Text>
                    <View
                      style={{
                        backgroundColor: colors.codeBg,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        overflow: 'hidden',
                        width: '100%',
                        minWidth: 0,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          paddingHorizontal: spacing.md,
                          paddingVertical: spacing.xs,
                          borderBottomWidth: 1,
                          borderBottomColor: colors.borderSubtle,
                          backgroundColor: colors.surfaceRaised,
                        }}
                      >
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}
                        >
                          {activeSnippet.title}
                        </Text>
                        <Text
                          style={[
                            typography.mono,
                            { color: colors.textMuted, fontSize: 11, fontWeight: '600' },
                          ]}
                        >
                          {activeSnippet.language.toUpperCase()}
                        </Text>
                      </View>
                      <ScrollView
                        horizontal
                        showsHorizontalScrollIndicator
                        persistentScrollbar
                        style={[{ width: '100%' }, WEB_CODE_SCROLL_STYLE]}
                        contentContainerStyle={{
                          padding: spacing.md,
                          paddingRight: spacing.xl,
                          flexGrow: 1,
                        }}
                      >
                        <Text
                          selectable
                          style={[
                            typography.mono,
                            {
                              color: colors.textSecondary,
                              fontSize: 12.5,
                              lineHeight: 19,
                              flexShrink: 0,
                            },
                            WEB_CODE_TEXT_STYLE,
                          ]}
                        >
                          {activeSnippet.code}
                        </Text>
                      </ScrollView>
                    </View>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => void copyText(activeSnippet.code, 'Copied MCP snippet')}
                      style={({ pressed }) => ({
                        alignSelf: 'flex-start',
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        minHeight: 38,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.md,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="copy" size={14} color={colors.accent} />
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Copy Snippet
                      </Text>
                    </Pressable>
                  </View>
                ) : null}
              </>
            ) : (
              <Text style={[typography.subhead, { color: colors.textMuted }]}>
                No MCP snippets available.
              </Text>
            )}
          </View>
        </View>

        {/* Connection & Session */}
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            Session & Server
          </Text>
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.lg,
              gap: spacing.md,
            }}
          >
            <View style={{ gap: 4 }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>HUB URL</Text>
              <Text selectable style={[typography.mono, { color: colors.text }]}>
                {serverUrl || 'Same-origin'}
              </Text>
            </View>

            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: spacing.sm }}>
              <View style={{ gap: 4 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>SIGNED IN AS</Text>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {caller?.agent_id || 'Unknown'}
                  </Text>
                  {caller?.role ? (
                    <Badge
                      label={caller.role}
                      tone={caller.role === 'admin' ? 'accent' : 'neutral'}
                      icon={caller.role === 'admin' ? 'shield' : undefined}
                    />
                  ) : null}
                </View>
              </View>

              <Badge
                label={
                  devNoAuth
                    ? 'Dev No-Auth'
                    : Platform.OS === 'web'
                      ? 'HttpOnly Cookie'
                      : 'SecureStore Token'
                }
                tone="success"
                icon="lock"
              />
            </View>

            {!devNoAuth ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  router.back();
                  void signOut();
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.sm,
                  minHeight: MIN_TOUCH_TARGET,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon name="logout" size={16} color={colors.danger} />
                <Text style={[typography.headline, { color: colors.danger }]}>Sign Out</Text>
              </Pressable>
            ) : null}
          </View>
        </View>
      </ScrollView>
    </View>
  );
}
