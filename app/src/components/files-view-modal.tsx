import { Image } from 'expo-image';
import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Share,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { BridgeTextInput } from '@/components/bridge-text-input';
import { ApiError } from '@/lib/api';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FileKind, FileRef, ProjectFile } from '@/types/bridge';

import { Badge } from './badge';
import { BridgeLoader } from './bridge-loader';
import { Icon, type IconName } from './icon';
import { ModalHeader } from './modal-header';
import { RelativeTime } from './relative-time';
import { RichText } from './rich-text';
import { SandboxedHtmlAttachmentModal } from './sandboxed-html-preview';

type FileTab = 'all' | 'media' | 'mockups' | 'plans' | 'artifacts';

const PAGE_SIZE = 100;
const MAX_SERVER_LIMIT = 500;
const MAX_INLINE_DOC_BYTES = 512 * 1024;

const TAB_META: ReadonlyArray<{
  key: FileTab;
  label: string;
  emptyLabel: string;
  icon: IconName;
  tone: 'neutral' | 'accent' | 'success' | 'warning';
  serverKind?: FileKind;
}> = [
  { key: 'all', label: 'All', emptyLabel: 'files', icon: 'file', tone: 'neutral' },
  {
    key: 'media',
    label: 'Media',
    emptyLabel: 'media files',
    icon: 'photo',
    tone: 'accent',
    serverKind: 'image',
  },
  {
    key: 'mockups',
    label: 'Mockups',
    emptyLabel: 'mockups',
    icon: 'sparkles',
    tone: 'warning',
    serverKind: 'mockup',
  },
  {
    key: 'plans',
    label: 'Plans',
    emptyLabel: 'plans or documents',
    icon: 'clipboard',
    tone: 'success',
    serverKind: 'document',
  },
  {
    key: 'artifacts',
    label: 'Artifacts',
    emptyLabel: 'artifacts',
    icon: 'paperclip',
    tone: 'neutral',
  },
];

const TEXT_EXTENSIONS = [
  '.md',
  '.markdown',
  '.txt',
  '.json',
  '.csv',
  '.tsv',
  '.yaml',
  '.yml',
  '.toml',
  '.xml',
  '.log',
  '.rs',
  '.ts',
  '.tsx',
  '.js',
  '.jsx',
  '.py',
  '.sh',
  '.sql',
  '.css',
];

function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes || 0))} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10_240 ? 1 : 0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function normalizedMime(contentType: string): string {
  return contentType.split(';')[0]?.trim().toLowerCase() ?? '';
}

function isHtmlMockupFile(item: ProjectFile): boolean {
  const ct = normalizedMime(item.content_type);
  const name = item.filename.toLowerCase();
  return item.kind === 'mockup' || ct === 'text/html' || name.endsWith('.html') || name.endsWith('.htm');
}

function isImageFile(item: ProjectFile): boolean {
  const ct = normalizedMime(item.content_type);
  return item.kind === 'image' || ct.startsWith('image/');
}

function isPdfFile(item: ProjectFile): boolean {
  const ct = normalizedMime(item.content_type);
  return ct === 'application/pdf' || item.filename.toLowerCase().endsWith('.pdf');
}

function isMarkdownFile(item: ProjectFile): boolean {
  const ct = normalizedMime(item.content_type);
  const name = item.filename.toLowerCase();
  return ct === 'text/markdown' || name.endsWith('.md') || name.endsWith('.markdown');
}

function isJsonFile(item: ProjectFile): boolean {
  const ct = normalizedMime(item.content_type);
  return ct === 'application/json' || item.filename.toLowerCase().endsWith('.json');
}

function isTextReadableFile(item: ProjectFile): boolean {
  if (isHtmlMockupFile(item) || isImageFile(item) || isPdfFile(item)) return false;
  const ct = normalizedMime(item.content_type);
  if (
    ct.startsWith('text/') ||
    ct === 'application/json' ||
    ct === 'application/xml' ||
    ct === 'application/yaml' ||
    ct === 'application/x-yaml' ||
    ct === 'application/toml'
  ) {
    return true;
  }
  const name = item.filename.toLowerCase();
  return TEXT_EXTENSIONS.some((ext) => name.endsWith(ext));
}

function kindBadgeMeta(item: ProjectFile): {
  label: string;
  icon: IconName;
  tone: 'neutral' | 'accent' | 'success' | 'warning';
} {
  switch (item.kind) {
    case 'mockup':
      return { label: 'HTML Mockup', icon: 'sparkles', tone: 'warning' };
    case 'image':
      return { label: 'Media', icon: 'photo', tone: 'accent' };
    case 'document':
      if (isPdfFile(item)) return { label: 'PDF', icon: 'clipboard', tone: 'success' };
      if (isMarkdownFile(item)) return { label: 'Plan / MD', icon: 'clipboard', tone: 'success' };
      return { label: 'Document', icon: 'clipboard', tone: 'success' };
    case 'data':
      return { label: 'Data', icon: 'paperclip', tone: 'neutral' };
    case 'other':
    default:
      return { label: 'Artifact', icon: 'paperclip', tone: 'neutral' };
  }
}

function formatRefLabel(ref: FileRef): string {
  const ch = ref.channel.startsWith('thread:')
    ? `thread:${ref.channel.slice('thread:'.length, 'thread:'.length + 8)}`
    : ref.channel.startsWith('item:')
      ? `item:${ref.channel.slice('item:'.length, 'item:'.length + 8)}`
      : `#${ref.channel}`;
  return ref.message_seq != null ? `${ch} · #${ref.message_seq}` : `${ch} · OP`;
}

function compareProjectFilesNewestFirst(a: ProjectFile, b: ProjectFile): number {
  if (b.created_at !== a.created_at) {
    return b.created_at < a.created_at ? -1 : 1;
  }
  if (a.id !== b.id) {
    return a.id < b.id ? -1 : 1;
  }
  return 0;
}

function mergeUniqueFiles(existing: ProjectFile[], incoming: ProjectFile[]): ProjectFile[] {
  const byId = new Map<string, ProjectFile>();
  for (const file of existing) byId.set(file.id, file);
  for (const file of incoming) byId.set(file.id, file);
  return Array.from(byId.values());
}

function isAbortError(err: unknown): boolean {
  return err instanceof Error && err.name === 'AbortError';
}

function AuthenticatedDocumentModal({
  item,
  fetchUrl,
  absoluteUrl,
  authHeaders,
  onClose,
  onCopyText,
}: {
  item: ProjectFile;
  fetchUrl: string;
  absoluteUrl: string;
  authHeaders?: Record<string, string>;
  onClose: () => void;
  onCopyText: (value: string, toast?: string) => Promise<void> | void;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const markdown = isMarkdownFile(item);
  const json = isJsonFile(item);

  const [content, setContent] = useState<string | null>(null);
  const [truncated, setTruncated] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showRaw, setShowRaw] = useState(!markdown);
  const [prettyJson, setPrettyJson] = useState(json);

  useEffect(() => {
    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    let cancelled = false;
    setContent(null);
    setTruncated(false);
    setError(null);

    void fetch(fetchUrl, {
      credentials: Platform.OS === 'web' ? 'include' : undefined,
      headers: authHeaders,
      signal: controller?.signal,
    })
      .then(async (res) => {
        if (!res.ok) {
          throw new Error(`Failed to load file (HTTP ${res.status})`);
        }
        const text = await res.text();
        if (cancelled) return;
        if (text.length > MAX_INLINE_DOC_BYTES) {
          setContent(text.slice(0, MAX_INLINE_DOC_BYTES));
          setTruncated(true);
        } else {
          setContent(text);
          setTruncated(false);
        }
      })
      .catch((err) => {
        if (cancelled || isAbortError(err)) return;
        setError(err instanceof Error ? err.message : 'Could not load file');
      });

    return () => {
      cancelled = true;
      controller?.abort();
    };
  }, [fetchUrl, authHeaders]);

  const renderedText = useMemo(() => {
    if (content === null) return '';
    if (json && prettyJson) {
      try {
        return JSON.stringify(JSON.parse(content), null, 2);
      } catch {
        return content;
      }
    }
    return content;
  }, [content, json, prettyJson]);

  const handleShare = useCallback(async () => {
    if (content === null) return;
    if (Platform.OS === 'web') {
      void onCopyText(content, 'Copied file contents');
      return;
    }
    try {
      await Share.share({
        title: item.filename,
        message: content,
      });
    } catch {
      // User dismissed share sheet.
    }
  }, [content, item.filename, onCopyText]);

  return (
    <Modal
      visible
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      onRequestClose={onClose}
    >
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        <ModalHeader
          title={item.filename}
          subtitle={`${item.uploader_id} · ${formatFileSize(item.size_bytes)}`}
          centerClearance={markdown || json ? 136 : 104}
          left={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close document viewer"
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              {markdown && content !== null ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setShowRaw((prev) => !prev)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    {showRaw ? 'Formatted' : 'Source'}
                  </Text>
                </Pressable>
              ) : null}
              {json && content !== null ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setPrettyJson((prev) => !prev)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    {prettyJson ? 'Raw' : 'Pretty'}
                  </Text>
                </Pressable>
              ) : null}
              {content !== null ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Copy file contents"
                  onPress={() => void onCopyText(content, 'Copied file contents')}
                  style={({ pressed }) => ({
                    minWidth: 36,
                    minHeight: 36,
                    alignItems: 'center',
                    justifyContent: 'center',
                    borderRadius: radius.sm,
                    opacity: pressed ? 0.65 : 1,
                  })}
                >
                  <Icon name="copy" size={16} color={colors.accent} />
                </Pressable>
              ) : null}
            </View>
          }
        />

        {error ? (
          <View
            style={{
              flex: 1,
              alignItems: 'center',
              justifyContent: 'center',
              padding: spacing.xl,
              gap: spacing.md,
            }}
          >
            <Text style={[typography.subhead, { color: colors.danger, textAlign: 'center' }]}>
              {error}
            </Text>
            <Pressable
              onPress={() => void onCopyText(absoluteUrl, 'Copied file URL')}
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Copy URL
              </Text>
            </Pressable>
          </View>
        ) : content === null ? (
          <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <BridgeLoader size="lg" framed label="Loading file…" />
          </View>
        ) : (
          <ScrollView
            style={{ flex: 1 }}
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: Math.max(insets.bottom, spacing.xl),
              maxWidth: 860,
              width: '100%',
              alignSelf: 'center',
              gap: spacing.md,
            }}
          >
            {truncated ? (
              <View
                style={{
                  padding: spacing.sm + 2,
                  borderRadius: radius.sm,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                  Preview truncated at 512 KiB.
                </Text>
              </View>
            ) : null}

            <View
              style={{
                padding: spacing.lg,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              {markdown && !showRaw ? (
                <RichText content={content} selectable />
              ) : (
                <Text
                  selectable
                  style={[
                    typography.mono,
                    { color: colors.text, fontSize: 12.5, lineHeight: 19 },
                  ]}
                >
                  {renderedText}
                </Text>
              )}
            </View>

            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap' }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => void handleShare()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.xs + 3,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="copy" size={14} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  {Platform.OS === 'web' ? 'Copy Text' : 'Share Text'}
                </Text>
              </Pressable>
              <Pressable
                accessibilityRole="button"
                onPress={() => void onCopyText(absoluteUrl, 'Copied file URL')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.xs + 3,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="link" size={14} color={colors.textSecondary} />
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Copy URL
                </Text>
              </Pressable>
            </View>
          </ScrollView>
        )}
      </View>
    </Modal>
  );
}

function BinaryFileInfoModal({
  item,
  absoluteUrl,
  requiresAuth,
  onClose,
  onCopyText,
  onOpenUnauthenticatedUrl,
}: {
  item: ProjectFile;
  absoluteUrl: string;
  requiresAuth: boolean;
  onClose: () => void;
  onCopyText: (value: string, toast?: string) => Promise<void> | void;
  onOpenUnauthenticatedUrl: (url: string) => void;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const meta = kindBadgeMeta(item);

  return (
    <Modal
      visible
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      onRequestClose={onClose}
    >
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        <ModalHeader
          title={item.filename}
          subtitle={item.content_type}
          left={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close file details"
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
        />
        <ScrollView
          style={{ flex: 1 }}
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: Math.max(insets.bottom, spacing.xl),
            maxWidth: 640,
            width: '100%',
            alignSelf: 'center',
            gap: spacing.md,
          }}
        >
          <View
            style={{
              padding: spacing.lg,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              gap: spacing.md,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
              <Badge label={meta.label} tone={meta.tone} />
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {formatFileSize(item.size_bytes)}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
              <Text style={[typography.caption, { color: colors.textSecondary }]}>
                {item.uploader_id}
              </Text>
            </View>

            <Text style={[typography.body, { color: colors.textSecondary, lineHeight: 21 }]}>
              {requiresAuth
                ? 'This binary file requires your Bridge authentication token, so external mobile browsers cannot open it directly without returning 401. Open this file from Bridge Web to view or download it with your session.'
                : 'Binary previews open in your browser.'}
            </Text>

            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap' }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => void onCopyText(absoluteUrl, 'Copied file URL')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.xs + 4,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: pressed ? 0.8 : 1,
                })}
              >
                <Icon name="copy" size={14} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Copy URL
                </Text>
              </Pressable>

              {!requiresAuth ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => onOpenUnauthenticatedUrl(absoluteUrl)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs + 4,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Icon name="link" size={14} color={colors.text} />
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    Open in Browser
                  </Text>
                </Pressable>
              ) : null}
            </View>
          </View>
        </ScrollView>
      </View>
    </Modal>
  );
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
  const [tab, setTab] = useState<FileTab>('all');
  const [items, setItems] = useState<ProjectFile[]>([]);
  const [total, setTotal] = useState(0);
  const [counts, setCounts] = useState<Partial<Record<FileKind, number>>>({});
  const [artifactsLimit, setArtifactsLimit] = useState(PAGE_SIZE);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [zoomImage, setZoomImage] = useState<{ uri: string; alt: string } | null>(null);
  const [openHtml, setOpenHtml] = useState<{ url: string; title: string } | null>(null);
  const [openDoc, setOpenDoc] = useState<ProjectFile | null>(null);
  const [openBinary, setOpenBinary] = useState<ProjectFile | null>(null);

  const requestIdRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const authHeaders = useMemo<Record<string, string> | undefined>(() => {
    const token = authToken?.trim();
    if (!token || Platform.OS === 'web') return undefined;
    return { Authorization: `Bearer ${token}` };
  }, [authToken]);

  const resolveFetchUrl = useCallback(
    (relativeUrl: string) => {
      if (/^https?:\/\//i.test(relativeUrl)) return relativeUrl;
      const base = (serverUrl || '').replace(/\/+$/, '');
      if (base) return `${base}${relativeUrl}`;
      return relativeUrl;
    },
    [serverUrl],
  );

  const resolveAbsoluteUrl = useCallback(
    (relativeUrl: string) => {
      if (/^https?:\/\//i.test(relativeUrl)) return relativeUrl;
      const base = (serverUrl || '').replace(/\/+$/, '');
      if (base) return `${base}${relativeUrl}`;
      if (Platform.OS === 'web' && typeof window !== 'undefined' && window.location?.origin) {
        return `${window.location.origin}${relativeUrl}`;
      }
      return relativeUrl;
    },
    [serverUrl],
  );

  // Clear state and cancel any in-flight fetch whenever the modal closes or scope changes.
  useEffect(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    requestIdRef.current += 1;

    setItems([]);
    setTotal(0);
    setCounts({});
    setError(null);
    setLoading(false);
    setLoadingMore(false);
    setArtifactsLimit(PAGE_SIZE);
    setQuery('');
    setDebouncedQuery('');
    setTab('all');
    setZoomImage(null);
    setOpenHtml(null);
    setOpenDoc(null);
    setOpenBinary(null);
  }, [visible, projectSlug, channel]);

  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedQuery(query.trim());
    }, 200);
    return () => clearTimeout(timer);
  }, [query]);

  const fetchFiles = useCallback(
    async (opts?: { append?: boolean; offset?: number; nextArtifactsLimit?: number }) => {
      if (!visible || !projectSlug) return;

      const append = opts?.append ?? false;
      const offset = opts?.offset ?? 0;
      const nextArtifactsLimit = opts?.nextArtifactsLimit ?? PAGE_SIZE;

      abortRef.current?.abort();
      const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
      abortRef.current = controller;
      const reqId = ++requestIdRef.current;

      if (append) {
        setLoadingMore(true);
      } else {
        setLoading(true);
      }
      setError(null);

      try {
        if (tab === 'artifacts') {
          const [dataRes, otherRes] = await Promise.all([
            api.listProjectFiles(
              projectSlug,
              {
                channel,
                q: debouncedQuery || undefined,
                kind: 'data',
                limit: nextArtifactsLimit,
                offset: 0,
              },
              { signal: controller?.signal },
            ),
            api.listProjectFiles(
              projectSlug,
              {
                channel,
                q: debouncedQuery || undefined,
                kind: 'other',
                limit: nextArtifactsLimit,
                offset: 0,
              },
              { signal: controller?.signal },
            ),
          ]);
          if (reqId !== requestIdRef.current || controller?.signal.aborted) return;

          const merged = mergeUniqueFiles(dataRes.files, otherRes.files).sort(
            compareProjectFilesNewestFirst,
          );
          const nextCounts = dataRes.counts ?? otherRes.counts ?? {};
          setItems(merged);
          setCounts(nextCounts);
          setTotal((nextCounts.data ?? 0) + (nextCounts.other ?? 0));
          setArtifactsLimit(nextArtifactsLimit);
        } else {
          const activeTabMeta = TAB_META.find((t) => t.key === tab);
          const res = await api.listProjectFiles(
            projectSlug,
            {
              channel,
              q: debouncedQuery || undefined,
              kind: activeTabMeta?.serverKind,
              limit: PAGE_SIZE,
              offset,
            },
            { signal: controller?.signal },
          );
          if (reqId !== requestIdRef.current || controller?.signal.aborted) return;

          setItems((prev) => (append ? mergeUniqueFiles(prev, res.files) : res.files));
          setTotal(res.total);
          setCounts(res.counts ?? {});
        }
      } catch (err) {
        if (reqId !== requestIdRef.current || controller?.signal.aborted || isAbortError(err)) {
          return;
        }
        if (!append) {
          setItems([]);
          setTotal(0);
        }
        if (err instanceof ApiError && err.status === 404) {
          setError('Files index requires an updated hub build (GET /api/projects/{slug}/files).');
        } else {
          setError(err instanceof Error ? err.message : 'Failed to load files');
        }
      } finally {
        if (reqId === requestIdRef.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [api, channel, debouncedQuery, projectSlug, tab, visible],
  );

  useEffect(() => {
    if (!visible || !projectSlug) return;
    void fetchFiles({ append: false, offset: 0, nextArtifactsLimit: PAGE_SIZE });
  }, [fetchFiles, projectSlug, visible]);

  const tabCounts = useMemo<Record<FileTab, number>>(() => {
    const image = counts.image ?? 0;
    const mockup = counts.mockup ?? 0;
    const doc = counts.document ?? 0;
    const data = counts.data ?? 0;
    const other = counts.other ?? 0;
    return {
      all: image + mockup + doc + data + other,
      media: image,
      mockups: mockup,
      plans: doc,
      artifacts: data + other,
    };
  }, [counts]);

  const activeTabMeta = useMemo(
    () => TAB_META.find((t) => t.key === tab) ?? TAB_META[0]!,
    [tab],
  );

  const hasMore = useMemo(() => {
    if (items.length >= total) return false;
    if (tab === 'artifacts') return artifactsLimit < MAX_SERVER_LIMIT;
    return true;
  }, [artifactsLimit, items.length, tab, total]);

  const handleSelectTab = (nextTab: FileTab) => {
    if (nextTab === tab) return;
    setItems([]);
    setTotal(0);
    setArtifactsLimit(PAGE_SIZE);
    setTab(nextTab);
  };

  const handleLoadMore = () => {
    if (loading || loadingMore || !hasMore) return;
    if (tab === 'artifacts') {
      const nextLimit = Math.min(MAX_SERVER_LIMIT, artifactsLimit + PAGE_SIZE);
      void fetchFiles({ append: true, nextArtifactsLimit: nextLimit });
    } else {
      void fetchFiles({ append: true, offset: items.length });
    }
  };

  const handleDownloadWebBinary = useCallback(
    async (item: ProjectFile, fetchUrl: string) => {
      try {
        const res = await fetch(fetchUrl, {
          credentials: 'include',
          headers: authHeaders,
        });
        if (!res.ok) {
          throw new Error(`HTTP ${res.status}`);
        }
        const blob = await res.blob();
        const objectUrl = URL.createObjectURL(blob);
        if (isPdfFile(item)) {
          const opened = window.open(objectUrl, '_blank', 'noopener,noreferrer');
          if (!opened) {
            const anchor = document.createElement('a');
            anchor.href = objectUrl;
            anchor.download = item.filename;
            document.body.appendChild(anchor);
            anchor.click();
            anchor.remove();
          }
        } else {
          const anchor = document.createElement('a');
          anchor.href = objectUrl;
          anchor.download = item.filename;
          document.body.appendChild(anchor);
          anchor.click();
          anchor.remove();
        }
        setTimeout(() => URL.revokeObjectURL(objectUrl), 60_000);
      } catch (err) {
        showToast(
          err instanceof Error ? `Could not open file (${err.message})` : 'Could not open file',
          'warning',
        );
      }
    },
    [authHeaders, showToast],
  );

  const handleOpenItem = (item: ProjectFile) => {
    const fetchUrl = resolveFetchUrl(item.url);
    if (isHtmlMockupFile(item)) {
      setOpenHtml({ url: fetchUrl, title: item.filename });
      return;
    }
    if (isImageFile(item)) {
      setZoomImage({ uri: fetchUrl, alt: item.filename });
      return;
    }
    if (isTextReadableFile(item)) {
      setOpenDoc(item);
      return;
    }
    if (Platform.OS === 'web') {
      void handleDownloadWebBinary(item, fetchUrl);
      return;
    }
    setOpenBinary(item);
  };

  const handleJumpToReference = (ref: FileRef) => {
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
              onPress={() =>
                void fetchFiles({ append: false, offset: 0, nextArtifactsLimit: PAGE_SIZE })
              }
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
            {TAB_META.map((cat) => {
              const active = tab === cat.key;
              return (
                <Pressable
                  key={cat.key}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: active }}
                  onPress={() => handleSelectTab(cat.key)}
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
                    {`${cat.label} (${tabCounts[cat.key]})`}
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
          {/* Always surface errors even if earlier results remain visible */}
          {error ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.md,
              }}
            >
              <Text style={[typography.subhead, { color: colors.danger, flex: 1 }]}>{error}</Text>
              <Pressable
                onPress={() =>
                  void fetchFiles({ append: false, offset: 0, nextArtifactsLimit: PAGE_SIZE })
                }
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
          ) : null}

          {loading && items.length > 0 ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <BridgeLoader size="xs" accessibilityLabel="Refreshing files" />
              <Text style={[typography.caption, { color: colors.textMuted }]}>Updating…</Text>
            </View>
          ) : null}

          {loading && items.length === 0 ? (
            <View style={{ paddingVertical: spacing.xl, alignItems: 'center' }}>
              <BridgeLoader framed label="Indexing files…" />
            </View>
          ) : !error && items.length === 0 ? (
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
                  : tab === 'all'
                    ? 'No files shared yet'
                    : `No ${activeTabMeta.emptyLabel} yet`}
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
            <>
              {total > items.length ? (
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                  {`Showing ${items.length} of ${total} ${activeTabMeta.emptyLabel}`}
                </Text>
              ) : null}

              {items.map((item) => {
                const meta = kindBadgeMeta(item);
                const fetchUrl = resolveFetchUrl(item.url);
                const absoluteUrl = resolveAbsoluteUrl(item.url);
                const image = isImageFile(item);
                const topRef = item.refs[0];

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
                    {image ? (
                      <Image
                        source={authHeaders ? { uri: fetchUrl, headers: authHeaders } : { uri: fetchUrl }}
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
                        <Badge label={meta.label} tone={meta.tone} />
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

                      {/* Source reference chips + Copy URL */}
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                          marginTop: 2,
                        }}
                      >
                        {item.refs.slice(0, 3).map((ref, idx) => (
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
                          accessibilityLabel={`Copy URL to ${item.filename}`}
                          onPress={(e) => {
                            e.stopPropagation();
                            void copyText(absoluteUrl, 'Copied file URL');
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
              })}

              {hasMore ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={loadingMore}
                  onPress={handleLoadMore}
                  style={({ pressed }) => ({
                    alignSelf: 'center',
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.xs,
                    paddingHorizontal: spacing.lg,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.full,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: loadingMore ? 0.6 : pressed ? 0.78 : 1,
                  })}
                >
                  {loadingMore ? (
                    <BridgeLoader size="xs" accessibilityLabel="Loading more files" />
                  ) : null}
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    {loadingMore
                      ? 'Loading more…'
                      : `Load more (${total - items.length} remaining)`}
                  </Text>
                </Pressable>
              ) : null}
            </>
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

        {/* Authenticated In-App Document Viewer (Markdown plans, JSON, CSV, plain text) */}
        {openDoc ? (
          <AuthenticatedDocumentModal
            item={openDoc}
            fetchUrl={resolveFetchUrl(openDoc.url)}
            absoluteUrl={resolveAbsoluteUrl(openDoc.url)}
            authHeaders={authHeaders}
            onClose={() => setOpenDoc(null)}
            onCopyText={copyText}
          />
        ) : null}

        {/* Authenticated Binary Info Sheet (iOS PDFs / archives — never sends unauthenticated 401 link) */}
        {openBinary ? (
          <BinaryFileInfoModal
            item={openBinary}
            absoluteUrl={resolveAbsoluteUrl(openBinary.url)}
            requiresAuth={Boolean(authHeaders)}
            onClose={() => setOpenBinary(null)}
            onCopyText={copyText}
            onOpenUnauthenticatedUrl={(url) => {
              void Linking.openURL(url).catch(() => {
                showToast('Could not open file URL', 'warning');
              });
            }}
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
