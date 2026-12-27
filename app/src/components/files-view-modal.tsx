import { Image } from 'expo-image';
import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { BridgeTextInput } from '@/components/bridge-text-input';

import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AttachmentCategory,
  AttachmentReference,
  IndexedAttachment,
} from '@/types/bridge';

import { Badge } from './badge';
import { BridgeLoader } from './bridge-loader';
import { Icon, type IconName } from './icon';
import { ModalHeader } from './modal-header';
import { RelativeTime } from './relative-time';
import { SandboxedHtmlAttachmentModal } from './sandboxed-html-preview';

type CategoryFilter = 'all' | AttachmentCategory;

const CATEGORY_META: ReadonlyArray<{
  key: CategoryFilter;
  label: string;
  icon: IconName;
  tone: 'neutral' | 'accent' | 'success' | 'warning';
}> = [
  { key: 'all', label: 'All', icon: 'file', tone: 'neutral' },
  { key: 'media', label: 'Media', icon: 'photo', tone: 'accent' },
  { key: 'mockup', label: 'Mockups', icon: 'sparkles', tone: 'warning' },
  { key: 'plan', label: 'Plans', icon: 'clipboard', tone: 'success' },
  { key: 'artifact', label: 'Artifacts', icon: 'paperclip', tone: 'neutral' },
];

function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes || 0))} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10_240 ? 1 : 0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function isHtmlMockupFile(item: IndexedAttachment): boolean {
  const ct = item.content_type.toLowerCase();
  const name = item.filename.toLowerCase();
  return ct === 'text/html' || name.endsWith('.html') || name.endsWith('.htm');
}

function categoryMeta(category: AttachmentCategory) {
  return CATEGORY_META.find((c) => c.key === category) ?? CATEGORY_META[4]!;
}

function formatRefLabel(ref: AttachmentReference): string {
  const ch = ref.channel.startsWith('thread:')
    ? `thread:${ref.channel.slice('thread:'.length, 'thread:'.length + 8)}`
    : ref.channel.startsWith('item:')
      ? `item:${ref.channel.slice('item:'.length, 'item:'.length + 8)}`
      : `#${ref.channel}`;
  return ref.message_seq != null ? `${ch} · #${ref.message_seq}` : `${ch} · OP`;
}

export interface FilesViewModalProps {
  visible: boolean;
  onClose: () => void;
  projectSlug: string;
  /** Optional channel scope (e.g. `thread:<id>`); omit for project-wide searchable index. */
  channel?: string;
  title: string;
  subtitle?: string;
}

export function FilesViewModal({
  visible,
  onClose,
  projectSlug,
  channel,
  title,
  subtitle,
}: FilesViewModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const { api, serverUrl, authToken, setActiveChannel, copyText, showToast } =
    useBridgeStore();

  const [query, setQuery] = useState('');
  const [debouncedQuery, setDebouncedQuery] = useState('');
  const [category, setCategory] = useState<CategoryFilter>('all');
  const [items, setItems] = useState<IndexedAttachment[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [zoomImage, setZoomImage] = useState<{ uri: string; alt: string } | null>(null);
  const [openHtml, setOpenHtml] = useState<{ url: string; title: string } | null>(null);

  const authHeaders = useMemo<Record<string, string> | undefined>(() => {
    const token = authToken?.trim();
    if (!token || Platform.OS === 'web') return undefined;
    return { Authorization: `Bearer ${token}` };
  }, [authToken]);

  const resolveUrl = useCallback(
    (relativeUrl: string) => {
      if (/^https?:\/\//i.test(relativeUrl)) return relativeUrl;
      const base = (serverUrl || '').replace(/\/+$/, '');
      if (base) return `${base}${relativeUrl}`;
      return relativeUrl;
    },
    [serverUrl],
  );

  // Reset filters when opening a different scope.
  useEffect(() => {
    if (!visible) return;
    setQuery('');
    setDebouncedQuery('');
    setCategory('all');
    setZoomImage(null);
    setOpenHtml(null);
  }, [visible, projectSlug, channel]);

  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedQuery(query.trim());
    }, 200);
    return () => clearTimeout(timer);
  }, [query]);

  const fetchFiles = useCallback(async () => {
    if (!visible || !projectSlug) return;
    setLoading(true);
    setError(null);
    try {
      const rows = await api.listAttachments({
        project: projectSlug,
        channel,
        q: debouncedQuery || undefined,
        limit: 150,
      });
      setItems(rows);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load files');
    } finally {
      setLoading(false);
    }
  }, [api, channel, debouncedQuery, projectSlug, visible]);

  useEffect(() => {
    void fetchFiles();
  }, [fetchFiles]);

  const counts = useMemo(() => {
    const map: Record<CategoryFilter, number> = {
      all: items.length,
      media: 0,
      mockup: 0,
      plan: 0,
      artifact: 0,
    };
    for (const item of items) {
      map[item.category] = (map[item.category] || 0) + 1;
    }
    return map;
  }, [items]);

  const filteredItems = useMemo(
    () => (category === 'all' ? items : items.filter((item) => item.category === category)),
    [category, items],
  );

  const handleOpenItem = (item: IndexedAttachment) => {
    const fullUrl = resolveUrl(item.url);
    if (isHtmlMockupFile(item)) {
      setOpenHtml({ url: fullUrl, title: item.filename });
      return;
    }
    if (item.is_image) {
      setZoomImage({ uri: fullUrl, alt: item.filename });
      return;
    }
    void Linking.openURL(fullUrl).catch(() => {
      showToast('Could not open file URL', 'warning');
    });
  };

  const handleJumpToReference = (ref: AttachmentReference) => {
    onClose();
    if (ref.channel.startsWith('thread:')) {
      const tid = ref.channel.slice('thread:'.length);
      router.push(
        ref.message_seq != null
          ? (`/thread/${encodeURIComponent(tid)}?seq=${ref.message_seq}` as never)
          : (`/thread/${encodeURIComponent(tid)}` as never),
      );
      return;
    }
    if (ref.channel.startsWith('item:')) {
      const id = ref.channel.slice('item:'.length);
      router.push(`/item/${encodeURIComponent(id)}` as never);
      return;
    }
    setActiveChannel(ref.channel);
    router.push(
      ref.message_seq != null
        ? (`/chat?channel=${encodeURIComponent(ref.channel)}&seq=${ref.message_seq}` as never)
        : ('/chat' as never),
    );
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      onRequestClose={onClose}
    >
      <View
        style={{
          flex: 1,
          backgroundColor: colors.canvas,
        }}
      >
        <ModalHeader
          title={title}
          subtitle={subtitle}
          left={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close files view"
              onPress={onClose}
              style={({ pressed }) => ({
                minWidth: MIN_TOUCH_TARGET,
                minHeight: MIN_TOUCH_TARGET,
                justifyContent: 'center',
                paddingRight: spacing.sm,
                opacity: pressed ? 0.65 : 1,
              })}
            >
              <Text style={[typography.headline, { color: colors.accent }]}>Done</Text>
            </Pressable>
          }
          right={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Refresh files"
              onPress={() => void fetchFiles()}
              style={({ pressed }) => ({
                minWidth: MIN_TOUCH_TARGET,
                minHeight: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: pressed ? 0.65 : 1,
              })}
            >
              <Icon name="refresh" size={18} color={colors.accent} />
            </Pressable>
          }
        />

        {/* Search bar + category tabs */}
        <View
          style={{
            backgroundColor: colors.surface,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              backgroundColor: colors.canvas,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              paddingHorizontal: spacing.md,
              minHeight: 40,
            }}
          >
            <Icon name="search" size={15} color={colors.textMuted} />
            <BridgeTextInput
              value={query}
              onChangeText={setQuery}
              placeholder={
                channel
                  ? 'Filter thread files, mockups, or notes…'
                  : 'Search project files, mockups, uploaders, notes…'
              }
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              clearButtonMode="while-editing"
              style={[
                typography.body,
                {
                  flex: 1,
                  color: colors.text,
                  fontSize: 14,
                  paddingVertical: Platform.OS === 'web' ? 8 : 6,
                },
              ]}
            />
            {query.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Clear search"
                onPress={() => setQuery('')}
                style={{ padding: 4 }}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}
          </View>

          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{ gap: spacing.xs, paddingBottom: 2 }}
          >
            {CATEGORY_META.map((cat) => {
              const active = category === cat.key;
              return (
                <Pressable
                  key={cat.key}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: active }}
                  onPress={() => setCategory(cat.key)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    paddingHorizontal: spacing.md,
                    paddingVertical: 6,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                    borderColor: active ? colors.accentBorder : colors.border,
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Icon
                    name={cat.icon}
                    size={13}
                    color={active ? colors.accent : colors.textSecondary}
                  />
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: active ? colors.accent : colors.textSecondary,
                        fontWeight: active ? '700' : '600',
                      },
                    ]}
                  >
                    {`${cat.label} (${counts[cat.key]})`}
                  </Text>
                </Pressable>
              );
            })}
          </ScrollView>
        </View>

        {/* Body */}
        <ScrollView
          style={{ flex: 1 }}
          contentContainerStyle={{
            padding: spacing.lg,
            gap: spacing.md,
            paddingBottom: Math.max(insets.bottom, spacing.xl),
            maxWidth: 920,
            width: '100%',
            alignSelf: 'center',
          }}
        >
          {loading && items.length === 0 ? (
            <View style={{ paddingVertical: spacing.xl, alignItems: 'center' }}>
              <BridgeLoader framed label="Indexing files…" />
            </View>
          ) : error && items.length === 0 ? (
            <View
              style={{
                padding: spacing.xl,
                borderRadius: radius.md,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                alignItems: 'center',
                gap: spacing.sm,
              }}
            >
              <Text style={[typography.subhead, { color: colors.danger }]}>{error}</Text>
              <Pressable
                onPress={() => void fetchFiles()}
                style={{
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                }}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Retry
                </Text>
              </Pressable>
            </View>
          ) : filteredItems.length === 0 ? (
            <View
              style={{
                padding: spacing.xl,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                alignItems: 'center',
                gap: spacing.xs,
              }}
            >
              <Icon name="file" size={24} color={colors.textMuted} />
              <Text style={[typography.headline, { color: colors.text }]}>
                {debouncedQuery
                  ? 'No matching files'
                  : category === 'all'
                    ? 'No files shared yet'
                    : `No ${category} files yet`}
              </Text>
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, textAlign: 'center', lineHeight: 18 },
                ]}
              >
                {channel
                  ? 'Screenshots, HTML mockups, plans, and artifacts shared in this thread appear here automatically.'
                  : 'Every mockup, plan, screenshot, and artifact uploaded across this project is indexed here.'}
              </Text>
            </View>
          ) : (
            filteredItems.map((item) => {
              const meta = categoryMeta(item.category);
              const fullUrl = resolveUrl(item.url);
              const isHtml = isHtmlMockupFile(item);
              const topRef = item.references[0];

              return (
                <Pressable
                  key={item.id}
                  accessibilityRole="button"
                  accessibilityLabel={`Open ${item.filename}`}
                  onPress={() => handleOpenItem(item)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    gap: spacing.md,
                    padding: spacing.md,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                    alignItems: 'flex-start',
                  })}
                >
                  {/* Thumbnail or Icon badge */}
                  {item.is_image ? (
                    <Image
                      source={authHeaders ? { uri: fullUrl, headers: authHeaders } : { uri: fullUrl }}
                      contentFit="cover"
                      style={{
                        width: 72,
                        height: 72,
                        borderRadius: radius.sm,
                        backgroundColor: colors.surfaceMuted,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                      }}
                    />
                  ) : (
                    <View
                      style={{
                        width: 56,
                        height: 56,
                        borderRadius: radius.sm,
                        borderCurve: 'continuous',
                        backgroundColor:
                          meta.tone === 'warning'
                            ? colors.warningSoft
                            : meta.tone === 'success'
                              ? colors.successSoft
                              : meta.tone === 'accent'
                                ? colors.accentSoft
                                : colors.surfaceMuted,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      <Icon
                        name={meta.icon}
                        size={22}
                        color={
                          meta.tone === 'warning'
                            ? colors.warning
                            : meta.tone === 'success'
                              ? colors.success
                              : meta.tone === 'accent'
                                ? colors.accent
                                : colors.textSecondary
                        }
                      />
                    </View>
                  )}

                  {/* Details */}
                  <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[typography.subhead, { color: colors.text, fontWeight: '700', flex: 1 }]}
                      >
                        {item.filename}
                      </Text>
                      <Badge
                        label={isHtml ? 'HTML Mockup' : meta.label}
                        tone={meta.tone}
                      />
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 6,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textSecondary }]}>
                        {item.uploader_id}
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textMuted },
                        ]}
                      >
                        {formatFileSize(item.size_bytes)}
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
                      <RelativeTime
                        iso={item.created_at}
                        style={[typography.caption, { color: colors.textMuted }]}
                      />
                    </View>

                    {topRef?.snippet ? (
                      <Text
                        numberOfLines={2}
                        style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}
                      >
                        {topRef.snippet}
                      </Text>
                    ) : null}

                    {/* Source reference chips + Copy link */}
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                        marginTop: 2,
                      }}
                    >
                      {item.references.slice(0, 3).map((ref, idx) => (
                        <Pressable
                          key={`${ref.channel}-${ref.message_seq ?? 'op'}-${idx}`}
                          accessibilityRole="button"
                          onPress={(e) => {
                            e.stopPropagation();
                            handleJumpToReference(ref);
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: 8,
                            paddingVertical: 3,
                            borderRadius: radius.full,
                            backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
                            borderWidth: 1,
                            borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
                          })}
                        >
                          <Icon name="link" size={11} color={colors.accent} />
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.accent, fontWeight: '600', fontSize: 11 },
                            ]}
                          >
                            {formatRefLabel(ref)}
                          </Text>
                        </Pressable>
                      ))}

                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Copy link to ${item.filename}`}
                        onPress={(e) => {
                          e.stopPropagation();
                          void copyText(item.url, 'Copied file link');
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 3,
                          paddingHorizontal: 8,
                          paddingVertical: 3,
                          borderRadius: radius.full,
                          backgroundColor: colors.canvas,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                          opacity: pressed ? 0.7 : 1,
                        })}
                      >
                        <Icon name="copy" size={11} color={colors.textMuted} />
                        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                          Copy URL
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                </Pressable>
              );
            })
          )}
        </ScrollView>

        {/* Fullscreen Sandboxed HTML Mockup Viewer */}
        {openHtml ? (
          <SandboxedHtmlAttachmentModal
            url={openHtml.url}
            title={openHtml.title}
            authHeaders={authHeaders}
            onClose={() => setOpenHtml(null)}
          />
        ) : null}

        {/* Fullscreen Image Lightbox */}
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
                    authHeaders
                      ? { uri: zoomImage.uri, headers: authHeaders }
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
    </Modal>
  );
}
