import { Image } from 'expo-image';
import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useCallback, useMemo, useState } from 'react';
import { Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { CopyIconButton } from '@/components/copy-button';
import { Icon } from '@/components/icon';
import { SandboxedHtmlPreview } from '@/components/sandboxed-html-preview';
import { useSelectText } from '@/components/select-text-modal';
import type { BridgeLinkTarget } from '@/lib/bridge-links';
import {
  type InlineRun,
  type MarkdownBlock,
  parseFoldedPreviewBlocks,
  parseInlineRuns,
  parseMarkdownBlocks,
  shortSha,
  shouldFoldBlocks,
} from '@/lib/format';
import {
  isHtmlAttachmentLabel,
  isHtmlPreviewFenceLang,
  looksLikePreviewableHtml,
} from '@/lib/sandbox-html';
import { useBridgeMedia } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface RichTextProps {
  content: string;
  foldLong?: boolean;
  selectable?: boolean;
  /** Optional stable key (e.g. `msg:<seq>`) to remember Show-more expansion across list virtualization unmounts. */
  persistKey?: string;
}

const MAX_EXPANDED_KEYS = 200;
const expandedRichTextKeys = new Set<string>();

function rememberExpandedKey(key: string, expanded: boolean): void {
  if (expanded) {
    expandedRichTextKeys.add(key);
    if (expandedRichTextKeys.size > MAX_EXPANDED_KEYS) {
      const oldest = expandedRichTextKeys.values().next().value;
      if (oldest !== undefined) expandedRichTextKeys.delete(oldest);
    }
  } else {
    expandedRichTextKeys.delete(key);
  }
}

export const RichText = React.memo(function RichText({
  content,
  foldLong = false,
  selectable = true,
  persistKey,
}: RichTextProps) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { openSelectText } = useSelectText();
  const webSelectable = Platform.OS === 'web' && selectable;
  const nativeLongPressSelect = Platform.OS !== 'web' && selectable;
  const {
    setQuickRef,
    openFileAttachment,
    serverUrl,
    authToken,
    resolveBridgeTarget,
    setActiveChannel,
    showToast,
  } = useBridgeMedia();
  const [expanded, setExpanded] = useState(() =>
    Boolean(persistKey && expandedRichTextKeys.has(persistKey)),
  );
  const toggleExpanded = useCallback(() => {
    setExpanded((prev) => {
      const next = !prev;
      if (persistKey) rememberExpandedKey(persistKey, next);
      return next;
    });
  }, [persistKey]);

  const handleOpenBridgeLink = useCallback(
    (target: BridgeLinkTarget) => {
      const resolved = resolveBridgeTarget(target);
      switch (resolved.kind) {
        case 'route':
          router.push(resolved.href as never);
          break;
        case 'channel':
          setActiveChannel(resolved.channel);
          if (resolved.seq !== undefined) {
            router.push(
              `/chat?channel=${encodeURIComponent(resolved.channel)}&seq=${resolved.seq}` as never,
            );
          } else {
            router.push('/chat');
          }
          break;
        case 'quick_ref':
          setQuickRef(resolved.target);
          break;
        case 'not_found':
          showToast(resolved.message, 'warning');
          break;
      }
    },
    [resolveBridgeTarget, router, setActiveChannel, setQuickRef, showToast],
  );
  const [zoomImage, setZoomImage] = useState<{ uri: string; alt: string } | null>(null);
  const [previewedCodeIndices, setPreviewedCodeIndices] = useState<Record<number, boolean>>({});

  const useFastFolded = foldLong && !expanded;
  const { blocks, foldable } = useMemo(() => {
    if (useFastFolded) {
      return parseFoldedPreviewBlocks(content);
    }
    const parsed = parseMarkdownBlocks(content);
    const hasEmbed = parsed.some(
      (b) => b.kind === 'image' || (b.kind === 'code' && isHtmlPreviewFenceLang(b.lang)),
    );
    return {
      blocks: parsed,
      foldable: foldLong && !hasEmbed && shouldFoldBlocks(parsed, content),
    };
  }, [content, foldLong, useFastFolded]);

  const handleLongPress = useCallback(() => {
    openSelectText(content);
  }, [content, openSelectText]);

  const visibleBlocks = useMemo<MarkdownBlock[]>(() => {
    if (!foldable || expanded) return blocks;
    const first = blocks[0];
    if (!first) return [];
    if (first.kind === 'paragraph') {
      const plainLen = first.runs.reduce((acc, r) => {
        if ('text' in r) return acc + r.text.length;
        if ('label' in r) return acc + r.label.length;
        if ('handle' in r) return acc + r.handle.length;
        if ('raw' in r) return acc + r.raw.length;
        if ('sha' in r) return acc + 8;
        return acc;
      }, 0);
      if (plainLen > 260) {
        let remaining = 250;
        const truncated: InlineRun[] = [];
        for (const run of first.runs) {
          if (remaining <= 0) break;
          if (run.kind === 'text') {
            if (run.text.length <= remaining) {
              truncated.push(run);
              remaining -= run.text.length;
            } else {
              truncated.push({ kind: 'text', text: `${run.text.slice(0, remaining).trimEnd()}…` });
              remaining = 0;
            }
          } else {
            truncated.push(run);
            remaining -= 10;
          }
        }
        return [{ kind: 'paragraph', runs: truncated }];
      }
    }
    return [first];
  }, [blocks, expanded, foldable]);

  const trimmedServerUrl = useMemo(() => serverUrl.trim().replace(/\/+$/, ''), [serverUrl]);

  const resolveMediaUrl = (url: string): string => {
    if (url.startsWith('/')) {
      return trimmedServerUrl ? `${trimmedServerUrl}${url}` : url;
    }
    return url;
  };

  const mediaHeaders = useMemo(
    () =>
      Platform.OS !== 'web' && authToken ? { Authorization: `Bearer ${authToken}` } : undefined,
    [authToken],
  );

  const renderRuns = (runs: InlineRun[], baseStyle: object, keyPrefix: string) => (
    <Text selectable={webSelectable} style={[typography.body, { color: colors.text }, baseStyle]}>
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
          case 'italic':
            return (
              <Text key={key} style={{ fontStyle: 'italic' }}>
                {run.text}
              </Text>
            );
          case 'strike':
            return (
              <Text
                key={key}
                style={{ textDecorationLine: 'line-through', color: colors.textMuted }}
              >
                {run.text}
              </Text>
            );
          case 'code': {
            const trimmedCode = run.text.trim();
            if (!trimmedCode) return null;
            const codeChipStyle = [
              typography.mono,
              {
                backgroundColor: colors.codeBg,
                color: colors.accent,
                fontSize: 13.5,
                ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
              },
            ];
            // iOS NSLayoutManager stretches NSBackgroundColorAttributeName across the remaining
            // line width whenever a breakable ASCII space with a backgroundColor lands at a line
            // wrap boundary. Use non-breaking spaces (\u00A0) for chip padding (and short code
            // spans), and leave internal wrap spaces uncolored for long multi-word code snippets.
            if (!trimmedCode.includes(' ')) {
              return (
                <Text key={key} style={codeChipStyle}>
                  {`\u00A0${trimmedCode}\u00A0`}
                </Text>
              );
            }
            if (trimmedCode.length <= 24) {
              return (
                <Text key={key} style={codeChipStyle}>
                  {`\u00A0${trimmedCode.replace(/ /g, '\u00A0')}\u00A0`}
                </Text>
              );
            }
            const codeParts = trimmedCode.split(/( +)/);
            return (
              <Text key={key}>
                {codeParts.map((part, pIdx) => {
                  if (!part) return null;
                  if (/^ +$/.test(part)) {
                    return (
                      <Text
                        key={`${key}-sp-${pIdx}`}
                        style={[typography.mono, { fontSize: 13.5, backgroundColor: 'transparent' }]}
                      >
                        {part}
                      </Text>
                    );
                  }
                  const lead = pIdx === 0 ? '\u00A0' : '';
                  const trail = pIdx === codeParts.length - 1 ? '\u00A0' : '';
                  return (
                    <Text key={`${key}-tk-${pIdx}`} style={codeChipStyle}>
                      {`${lead}${part}${trail}`}
                    </Text>
                  );
                })}
              </Text>
            );
          }
          case 'mention':
            return (
              <Text
                key={key}
                style={{
                  color: colors.accent,
                  fontWeight: '600',
                  backgroundColor: colors.accentSoft,
                  ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
                }}
              >
                {`\u00A0${run.handle.trim()}\u00A0`}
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
                    ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
                  },
                ]}
              >
                {`\u00A0${run.raw.trim()}\u00A0`}
              </Text>
            );
          case 'sha':
            return (
              <Text
                key={key}
                accessibilityRole="button"
                accessibilityLabel={`Inspect reference ${shortSha(run.sha, 8)}`}
                onPress={() => setQuickRef({ kind: 'sha', sha: run.sha })}
                style={[
                  typography.mono,
                  {
                    color: colors.textSecondary,
                    backgroundColor: colors.neutralSoft,
                    fontSize: 13,
                    fontWeight: '600',
                    ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
                  },
                ]}
              >
                {`\u00A0${shortSha(run.sha, 8)}\u00A0`}
              </Text>
            );
          case 'bridge_link': {
            const safeBridgeLabel = run.label.trim().replace(/ /g, '\u00A0');
            return (
              <Text
                key={key}
                accessibilityRole="link"
                accessibilityLabel={`Open Bridge link ${run.label}`}
                onPress={() => handleOpenBridgeLink(run.target)}
                style={{
                  color: colors.accent,
                  fontWeight: '600',
                  backgroundColor: colors.accentSoft,
                  ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
                }}
              >
                {`\u00A0↗\u00A0${safeBridgeLabel}\u00A0`}
              </Text>
            );
          }
          case 'attachment': {
            const fullUrl = resolveMediaUrl(run.url);
            const isHtmlMockup = isHtmlAttachmentLabel(run.label);
            const safeLabel = run.label.trim().replace(/ /g, '\u00A0');
            const attachmentIdMatch = run.url.match(/\/api\/attachments\/([^/?#]+)/i);
            const attachmentId = attachmentIdMatch?.[1] ?? run.url;
            return (
              <Text
                key={key}
                accessibilityRole="button"
                accessibilityLabel={`Open attachment ${run.label} in Files`}
                onPress={() => {
                  openFileAttachment({
                    id: attachmentId,
                    url: fullUrl,
                    filename: run.label.trim() || attachmentId,
                  });
                }}
                style={{
                  color: colors.accent,
                  fontWeight: '600',
                  backgroundColor: colors.accentSoft,
                  ...(Platform.OS === 'web' ? { borderRadius: 4 } : null),
                }}
              >
                {isHtmlMockup
                  ? `\u00A0✦\u00A0Preview\u00A0${safeLabel}\u00A0`
                  : `\u00A0📎\u00A0${safeLabel}\u00A0`}
              </Text>
            );
          }
          case 'link': {
            const attachmentIdMatch = run.url.match(/\/api\/attachments\/([^/?#]+)/i);
            return (
              <Text
                key={key}
                accessibilityRole={attachmentIdMatch ? 'button' : 'link'}
                onPress={() => {
                  if (attachmentIdMatch) {
                    openFileAttachment({
                      id: attachmentIdMatch[1]!,
                      url: resolveMediaUrl(run.url),
                      filename: run.label.trim() || attachmentIdMatch[1]!,
                    });
                  } else {
                    void Linking.openURL(run.url);
                  }
                }}
                style={{
                  color: colors.accent,
                  textDecorationLine: 'underline',
                }}
              >
                {run.label}
              </Text>
            );
          }
        }
      })}
    </Text>
  );

  if (blocks.length === 0) return null;

  const contentBody = (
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
          case 'image': {
            const uri = resolveMediaUrl(block.url);
            return (
              <Pressable
                key={key}
                accessibilityRole="button"
                accessibilityLabel={`View image ${block.alt}`}
                onPress={() => setZoomImage({ uri, alt: block.alt })}
                style={({ pressed }) => ({
                  alignSelf: 'flex-start',
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  overflow: 'hidden',
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surfaceMuted,
                  opacity: pressed ? 0.85 : 1,
                  maxWidth: '100%',
                })}
              >
                <Image
                  source={mediaHeaders ? { uri, headers: mediaHeaders } : { uri }}
                  contentFit="cover"
                  style={{ width: 260, height: 185, maxWidth: '100%' }}
                />
                {block.alt && block.alt !== 'Image' ? (
                  <View
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 5,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                    }}
                  >
                    <Icon name="photo" size={12} color={colors.textMuted} />
                    <Text
                      numberOfLines={1}
                      style={[typography.caption, { color: colors.textSecondary, maxWidth: 220 }]}
                    >
                      {block.alt}
                    </Text>
                  </View>
                ) : null}
              </Pressable>
            );
          }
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
          case 'code': {
            const alwaysPreview = isHtmlPreviewFenceLang(block.lang);
            const canOptInPreview = !alwaysPreview && looksLikePreviewableHtml(block.lang, block.content);
            if (alwaysPreview || previewedCodeIndices[bIdx]) {
              return (
                <SandboxedHtmlPreview
                  key={key}
                  html={block.content}
                  title={block.lang || 'HTML Preview'}
                  onCollapseToCode={
                    alwaysPreview
                      ? undefined
                      : () =>
                          setPreviewedCodeIndices((prev) => ({
                            ...prev,
                            [bIdx]: false,
                          }))
                  }
                />
              );
            }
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
                <View
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs,
                    borderBottomWidth: 1,
                    borderBottomColor: colors.borderSubtle,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.xs,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {block.lang || 'code'}
                  </Text>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                    {canOptInPreview ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() =>
                          setPreviewedCodeIndices((prev) => ({
                            ...prev,
                            [bIdx]: true,
                          }))
                        }
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 2,
                          borderRadius: radius.xs,
                          backgroundColor: colors.accentSoft,
                        }}
                      >
                        <Icon name="sparkles" size={11} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          Preview Sandboxed
                        </Text>
                      </Pressable>
                    ) : null}
                    <CopyIconButton text={block.content} label="Copy code block" />
                  </View>
                </View>
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator
                  contentContainerStyle={{ padding: spacing.md }}
                >
                  {nativeLongPressSelect ? (
                    <Pressable
                      delayLongPress={320}
                      onLongPress={() =>
                        openSelectText(block.content, {
                          title: block.lang ? `Select ${block.lang}` : 'Select Code',
                          isCode: true,
                        })
                      }
                    >
                      <Text selectable={false} style={[typography.mono, { color: colors.textSecondary }]}>
                        {block.content}
                      </Text>
                    </Pressable>
                  ) : (
                    <Text
                      selectable={webSelectable}
                      style={[typography.mono, { color: colors.textSecondary }]}
                    >
                      {block.content}
                    </Text>
                  )}
                </ScrollView>
              </View>
            );
          }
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
          onPress={toggleExpanded}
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
            {expanded ? 'Show less' : 'Show more'}
          </Text>
        </Pressable>
      ) : null}

      {/* Fullscreen Image Lightbox — mounted strictly on demand so list cells never allocate hidden native Modals */}
      {zoomImage ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={() => setZoomImage(null)}
        >
          <Pressable
            onPress={() => setZoomImage(null)}
            style={{
              flex: 1,
              backgroundColor: 'rgba(6, 10, 18, 0.92)',
              justifyContent: 'center',
              alignItems: 'center',
              padding: spacing.lg,
            }}
          >
            <View style={{ width: '100%', maxWidth: 960, alignItems: 'center', gap: spacing.md }}>
              <Image
                source={
                  mediaHeaders
                    ? { uri: zoomImage.uri, headers: mediaHeaders }
                    : { uri: zoomImage.uri }
                }
                contentFit="contain"
                style={{ width: '100%', height: 480, borderRadius: radius.md }}
              />
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md }}>
                <Text style={[typography.subhead, { color: '#ffffff' }]}>{zoomImage.alt}</Text>
                <Pressable
                  onPress={() => setZoomImage(null)}
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: 6,
                    borderRadius: radius.full,
                    backgroundColor: 'rgba(255,255,255,0.16)',
                  }}
                >
                  <Text style={[typography.caption, { color: '#ffffff', fontWeight: '600' }]}>
                    Close
                  </Text>
                </Pressable>
              </View>
            </View>
          </Pressable>
        </Modal>
      ) : null}
    </View>
  );

  if (nativeLongPressSelect) {
    return (
      <Pressable
        delayLongPress={320}
        onLongPress={handleLongPress}
      >
        {contentBody}
      </Pressable>
    );
  }

  return contentBody;
});
