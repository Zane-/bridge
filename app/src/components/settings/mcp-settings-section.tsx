import React, { useEffect, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  type TextStyle,
  View,
  type ViewStyle,
} from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ConfigSnippet } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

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

export function McpSettingsSection() {
  const { colors } = useAppTheme();
  const { api, activeProjectSlug, copyText } = useBridgeStore();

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

  return (
    <View style={{ gap: spacing.md, minWidth: 0, width: '100%' }}>
      <SettingsSectionCard>
        {loadingSnippets ? (
          <View style={{ paddingVertical: spacing.md, alignItems: 'center' }}>
            <BridgeLoader size="md" accessibilityLabel="Loading MCP config" />
          </View>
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
      </SettingsSectionCard>
    </View>
  );
}
