import * as Linking from 'expo-linking';
import React, { useMemo, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import {
  type InlineRun,
  type MarkdownBlock,
  parseInlineRuns,
  parseMarkdownBlocks,
  shortSha,
  shouldFoldBlocks,
} from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface RichTextProps {
  content: string;
  foldLong?: boolean;
  selectable?: boolean;
}

export function RichText({ content, foldLong = false, selectable = true }: RichTextProps) {
  const { colors } = useAppTheme();
  const { setQuickRef } = useBridgeStore();
  const [expanded, setExpanded] = useState(false);

  const blocks = useMemo(() => parseMarkdownBlocks(content), [content]);
  const foldable = foldLong && shouldFoldBlocks(blocks, content);
  const visibleBlocks = useMemo<MarkdownBlock[]>(() => {
    if (!foldable || expanded) return blocks;
    const first = blocks[0];
    if (!first) return [];
    if (first.kind === 'paragraph') {
      const plain = content.split(/\n\s*\n/)[0] ?? content;
      if (plain.length > 260) {
        return [{ kind: 'paragraph', runs: parseInlineRuns(`${plain.slice(0, 250).trimEnd()}…`) }];
      }
    }
    return [first];
  }, [blocks, content, expanded, foldable]);

  const renderRuns = (runs: InlineRun[], baseStyle: object, keyPrefix: string) => (
    <Text selectable={selectable} style={[typography.body, { color: colors.text }, baseStyle]}>
      {runs.map((run, idx) => {
        const key = `${keyPrefix}-${idx}`;
        switch (run.kind) {
          case 'text':
            return <Text key={key}>{run.text}</Text>;
          case 'bold':
            return (
              <Text key={key} style={{ fontWeight: '700', color: colors.text }}>
                {run.text}
              </Text>
            );
          case 'code':
            return (
              <Text
                key={key}
                style={[
                  typography.mono,
                  {
                    backgroundColor: colors.codeBg,
                    color: colors.accent,
                    fontSize: 13.5,
                  },
                ]}
              >
                {` ${run.text} `}
              </Text>
            );
          case 'mention':
            return (
              <Text
                key={key}
                style={{
                  color: colors.accent,
                  fontWeight: '600',
                  backgroundColor: colors.accentSoft,
                }}
              >
                {` ${run.handle} `}
              </Text>
            );
          case 'pr':
            return (
              <Text
                key={key}
                accessibilityRole="button"
                accessibilityLabel={`Open PR ${run.raw}`}
                onPress={() => setQuickRef({ kind: 'pr', prNumber: run.prNumber })}
                style={[
                  typography.mono,
                  {
                    color: colors.accent,
                    fontWeight: '700',
                    backgroundColor: colors.accentSoft,
                    fontSize: 13.5,
                  },
                ]}
              >
                {` ${run.raw} `}
              </Text>
            );
          case 'sha':
            return (
              <Text
                key={key}
                accessibilityRole="button"
                accessibilityLabel={`Inspect commit ${shortSha(run.sha, 8)}`}
                onPress={() => setQuickRef({ kind: 'sha', sha: run.sha })}
                style={[
                  typography.mono,
                  {
                    color: colors.textSecondary,
                    backgroundColor: colors.neutralSoft,
                    fontSize: 13,
                    fontWeight: '600',
                  },
                ]}
              >
                {` ${shortSha(run.sha, 8)} `}
              </Text>
            );
          case 'link':
            return (
              <Text
                key={key}
                accessibilityRole="link"
                onPress={() => void Linking.openURL(run.url)}
                style={{
                  color: colors.accent,
                  textDecorationLine: 'underline',
                }}
              >
                {run.label}
              </Text>
            );
        }
      })}
    </Text>
  );

  if (blocks.length === 0) return null;

  return (
    <View style={{ gap: spacing.sm, minWidth: 0, maxWidth: '100%' }}>
      {visibleBlocks.map((block, bIdx) => {
        const key = `blk-${bIdx}`;
        switch (block.kind) {
          case 'heading': {
            const fontSize = block.level === 1 ? 18 : block.level === 2 ? 17 : 16;
            return (
              <View key={key}>
                {renderRuns(
                  block.runs,
                  { fontSize, fontWeight: '700', lineHeight: fontSize + 6 },
                  key,
                )}
              </View>
            );
          }
          case 'paragraph':
            return <View key={key}>{renderRuns(block.runs, {}, key)}</View>;
          case 'quote':
            return (
              <View
                key={key}
                style={{
                  borderLeftWidth: 3,
                  borderLeftColor: colors.accentBorder,
                  paddingLeft: spacing.md,
                  paddingVertical: 2,
                }}
              >
                {renderRuns(block.runs, { color: colors.textSecondary }, key)}
              </View>
            );
          case 'list':
            return (
              <View key={key} style={{ gap: spacing.xs }}>
                {block.items.map((itemRuns, itemIdx) => (
                  <View
                    key={`${key}-li-${itemIdx}`}
                    style={{ flexDirection: 'row', gap: spacing.sm, alignItems: 'flex-start' }}
                  >
                    <Text style={[typography.body, { color: colors.textMuted }]}>•</Text>
                    <View style={{ flex: 1, minWidth: 0 }}>
                      {renderRuns(itemRuns, {}, `${key}-li-${itemIdx}`)}
                    </View>
                  </View>
                ))}
              </View>
            );
          case 'code':
            return (
              <View
                key={key}
                style={{
                  backgroundColor: colors.codeBg,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  overflow: 'hidden',
                  maxWidth: '100%',
                }}
              >
                {block.lang ? (
                  <View
                    style={{
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.xs,
                      borderBottomWidth: 1,
                      borderBottomColor: colors.borderSubtle,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {block.lang}
                    </Text>
                  </View>
                ) : null}
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator
                  contentContainerStyle={{ padding: spacing.md }}
                >
                  <Text
                    selectable={selectable}
                    style={[typography.mono, { color: colors.textSecondary }]}
                  >
                    {block.content}
                  </Text>
                </ScrollView>
              </View>
            );
          case 'table':
            return (
              <View
                key={key}
                style={{
                  borderWidth: 1,
                  borderColor: colors.border,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  overflow: 'hidden',
                  backgroundColor: colors.codeBg,
                  maxWidth: '100%',
                }}
              >
                <ScrollView horizontal showsHorizontalScrollIndicator>
                  <View>
                    <View
                      style={{
                        flexDirection: 'row',
                        backgroundColor: colors.surfaceRaised,
                        borderBottomWidth: 1,
                        borderBottomColor: colors.border,
                      }}
                    >
                      {block.headers.map((header, hIdx) => (
                        <View
                          key={`${key}-th-${hIdx}`}
                          style={{
                            minWidth: 110,
                            maxWidth: 240,
                            paddingHorizontal: spacing.md,
                            paddingVertical: spacing.sm,
                            borderRightWidth: hIdx < block.headers.length - 1 ? 1 : 0,
                            borderRightColor: colors.borderSubtle,
                          }}
                        >
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.text, fontWeight: '700' },
                            ]}
                          >
                            {header}
                          </Text>
                        </View>
                      ))}
                    </View>
                    {block.rows.map((row, rIdx) => (
                      <View
                        key={`${key}-tr-${rIdx}`}
                        style={{
                          flexDirection: 'row',
                          borderBottomWidth: rIdx < block.rows.length - 1 ? 1 : 0,
                          borderBottomColor: colors.borderSubtle,
                        }}
                      >
                        {block.headers.map((_, cIdx) => (
                          <View
                            key={`${key}-td-${rIdx}-${cIdx}`}
                            style={{
                              minWidth: 110,
                              maxWidth: 240,
                              paddingHorizontal: spacing.md,
                              paddingVertical: spacing.sm,
                              borderRightWidth: cIdx < block.headers.length - 1 ? 1 : 0,
                              borderRightColor: colors.borderSubtle,
                            }}
                          >
                            {renderRuns(
                              parseInlineRuns(row[cIdx] ?? ''),
                              { fontSize: 13.5, lineHeight: 19, color: colors.textSecondary },
                              `${key}-td-${rIdx}-${cIdx}`,
                            )}
                          </View>
                        ))}
                      </View>
                    ))}
                  </View>
                </ScrollView>
              </View>
            );
        }
      })}

      {foldable ? (
        <Pressable
          accessibilityRole="button"
          onPress={() => setExpanded((prev) => !prev)}
          style={({ pressed }) => ({
            alignSelf: 'flex-start',
            paddingVertical: spacing.xs,
            paddingHorizontal: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.neutralSoft,
            opacity: pressed ? 0.7 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
            {expanded ? 'Show less' : `Show more (${blocks.length > 1 ? `${blocks.length} sections` : 'full message'})`}
          </Text>
        </Pressable>
      ) : null}
    </View>
  );
}
