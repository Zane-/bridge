import { Directory, File, Paths } from 'expo-file-system';
import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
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

import {
  formatFileRefLabel,
  isPdfFile,
  sanitizeCacheSegment,
  sanitizeDownloadFilename,
} from '@/lib/project-files';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FileKind, FileRef, ProjectFile } from '@/types/bridge';

import { Badge } from './badge';
import type { BridgeFilterSection } from './bridge-filter-dropdown';
import { BridgeLoader } from './bridge-loader';
import { Icon, type IconName } from './icon';
import { ListFilterHeader } from './list-filter-header';
import { ModalHeader } from './modal-header';
import { RelativeTime } from './relative-time';
import { RichText } from './rich-text';
import { SandboxedHtmlAttachmentModal } from './sandboxed-html-preview';

type KindFilter = 'all' | FileKind;

const PAGE_SIZE = 50;
const MAX_TEXT_PREVIEW_CHARS = 512 * 1024;

const KIND_META: ReadonlyArray<{
  key: KindFilter;
  label: string;
  emptyLabel: string;
  icon: IconName;
  tone: 'neutral' | 'accent' | 'success' | 'warning';
}> = [
  { key: 'all', label: 'All', emptyLabel: 'files', icon: 'file', tone: 'neutral' },
  { key: 'mockup', label: 'Mockups', emptyLabel: 'mockups', icon: 'sparkles', tone: 'warning' },
  { key: 'image', label: 'Images', emptyLabel: 'images', icon: 'photo', tone: 'accent' },
  {
    key: 'document',
    label: 'Plans & Docs',
    emptyLabel: 'plans or documents',
    icon: 'clipboard',
    tone: 'success',
  },
  { key: 'data', label: 'Data', emptyLabel: 'data files', icon: 'terminal', tone: 'neutral' },
  { key: 'other', label: 'Other', emptyLabel: 'other files', icon: 'paperclip', tone: 'neutral' },
];

const TEXT_PREVIEW_EXTENSIONS = [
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
  '.sql',
  '.sh',
  '.py',
  '.rs',
  '.ts',
  '.tsx',
  '.js',
  '.jsx',
  '.css',
  '.diff',
  '.patch',
];

function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes || 0))} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10_240 ? 1 : 0)} KB`;
  if (bytes < 1024 * 1024 * 1024) {
    const mb = bytes / (1024 * 1024);
    return `${Number.isInteger(mb) ? mb : mb.toFixed(1)} MB`;
  }
  const gb = bytes / (1024 * 1024 * 1024);
  return `${Number.isInteger(gb) ? gb : gb.toFixed(gb < 10 ? 2 : 1)} GB`;
}

function isImageFile(item: ProjectFile): boolean {
  return item.kind === 'image' || item.content_type.toLowerCase().startsWith('image/');
}

function isHtmlMockupFile(item: ProjectFile): boolean {
  const ct = item.content_type.toLowerCase();
  const name = item.filename.toLowerCase();
  return item.kind === 'mockup' || ct === 'text/html' || name.endsWith('.html') || name.endsWith('.htm');
}

function isMarkdownFile(item: ProjectFile): boolean {
  const ct = item.content_type.toLowerCase();
  const name = item.filename.toLowerCase();
  return ct === 'text/markdown' || name.endsWith('.md') || name.endsWith('.markdown');
}

function isTextPreviewableFile(item: ProjectFile): boolean {
  if (isHtmlMockupFile(item) || isImageFile(item)) return false;
  const ct = item.content_type.toLowerCase();
  if (
    ct.startsWith('text/') ||
    ct === 'application/json' ||
    ct === 'application/xml' ||
    ct === 'application/x-yaml' ||
    ct === 'application/toml'
  ) {
    return true;
  }
  const name = item.filename.toLowerCase();
  return TEXT_PREVIEW_EXTENSIONS.some((ext) => name.endsWith(ext));
}

function kindMeta(kind: KindFilter) {
  return KIND_META.find((c) => c.key === kind) ?? KIND_META[KIND_META.length - 1]!;
}

function isAbortError(err: unknown): boolean {
  return err instanceof Error && err.name === 'AbortError';
}

function triggerWebBlobDownload(blobUrl: string, filename: string): void {
  const anchor = document.createElement('a');
  anchor.href = blobUrl;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
}

interface AuthenticatedFileModalProps {
  item: ProjectFile;
  url: string;
  authHeaders?: Record<string, string>;
  initialWebBlobUrl?: string | null;
  popupBlocked?: boolean;
  onCopyText: (text: string, label?: string) => Promise<void>;
  onToast: (message: string, tone?: 'info' | 'success' | 'warning' | 'danger') => void;
  onClose: () => void;
}

function AuthenticatedFileModal({
  item,
  url,
  authHeaders,
  initialWebBlobUrl = null,
  popupBlocked = false,
  onCopyText,
  onToast,
  onClose,
}: AuthenticatedFileModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const textPreviewable = isTextPreviewableFile(item);
  const markdown = isMarkdownFile(item);
  const pdf = isPdfFile(item);

  const [content, setContent] = useState<string | null>(null);
  const [truncated, setTruncated] = useState(false);
  const [loading, setLoading] = useState(textPreviewable);
  const [error, setError] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<'formatted' | 'raw'>(markdown ? 'formatted' : 'raw');
  const [downloading, setDownloading] = useState(false);
  const [localFileUri, setLocalFileUri] = useState<string | null>(null);
  const [nativeError, setNativeError] = useState<string | null>(null);
  const downloadAbortRef = useRef<AbortController | null>(null);

  // Revoke any pre-fetched web blob URL shortly after closing so newly opened tabs can read it.
  useEffect(() => {
    if (Platform.OS !== 'web' || !initialWebBlobUrl) return undefined;
    return () => {
      setTimeout(() => URL.revokeObjectURL(initialWebBlobUrl), 60_000);
    };
  }, [initialWebBlobUrl]);

  useEffect(() => {
    downloadAbortRef.current?.abort();
    downloadAbortRef.current = null;
    setLocalFileUri(null);
    setNativeError(null);
    setDownloading(false);
    return () => {
      downloadAbortRef.current?.abort();
      downloadAbortRef.current = null;
    };
  }, [item.id, url]);

  const loadContent = useCallback(
    async (signal?: AbortSignal) => {
      if (!textPreviewable) return;
      setLoading(true);
      setError(null);
      try {
        const res = await fetch(url, {
          credentials: Platform.OS === 'web' ? 'include' : undefined,
          headers: authHeaders,
          signal,
        });
        if (!res.ok) {
          throw new Error(`Failed to load file (HTTP ${res.status})`);
        }
        const raw = await res.text();
        if (signal?.aborted) return;
        if (raw.length > MAX_TEXT_PREVIEW_CHARS) {
          setContent(raw.slice(0, MAX_TEXT_PREVIEW_CHARS));
          setTruncated(true);
        } else {
          setContent(raw);
          setTruncated(false);
        }
      } catch (err) {
        if (signal?.aborted) return;
        setError(
          isAbortError(err)
            ? 'Request timed out'
            : err instanceof Error
              ? err.message
              : 'Could not load file',
        );
      } finally {
        if (!signal?.aborted) setLoading(false);
      }
    },
    [authHeaders, textPreviewable, url],
  );

  useEffect(() => {
    setViewMode(markdown ? 'formatted' : 'raw');
    setContent(null);
    setTruncated(false);
    setError(null);
    if (!textPreviewable) {
      setLoading(false);
      return undefined;
    }
    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    void loadContent(controller?.signal);
    return () => controller?.abort();
  }, [loadContent, markdown, textPreviewable]);

  const handleShareText = async () => {
    if (!content) return;
    try {
      await Share.share({
        title: item.filename,
        message: content,
      });
    } catch {
      onToast('Could not open share sheet', 'warning');
    }
  };

  const handleWebDownload = async () => {
    if (Platform.OS !== 'web' || downloading) return;
    if (initialWebBlobUrl) {
      triggerWebBlobDownload(initialWebBlobUrl, item.filename);
      return;
    }
    setDownloading(true);
    try {
      const res = await fetch(url, {
        credentials: 'include',
        headers: authHeaders,
      });
      if (!res.ok) {
        throw new Error(`Download failed (HTTP ${res.status})`);
      }
      const blob = await res.blob();
      const blobUrl = URL.createObjectURL(blob);
      triggerWebBlobDownload(blobUrl, item.filename);
      setTimeout(() => URL.revokeObjectURL(blobUrl), 60_000);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Could not download file', 'warning');
    } finally {
      setDownloading(false);
    }
  };

  const handleWebOpenPdf = () => {
    if (Platform.OS !== 'web' || !initialWebBlobUrl) return;
    const opened = window.open(initialWebBlobUrl, '_blank');
    if (opened) {
      opened.opener = null;
    } else {
      onToast('Popup blocked by browser — use Download instead', 'warning');
    }
  };

  const handleNativeOpenOrShare = async () => {
    if (Platform.OS === 'web' || downloading) return;
    setNativeError(null);

    const openLocalFile = async (file: File) => {
      if (Platform.OS === 'ios') {
        await Share.share({
          url: file.uri,
          title: item.filename,
        });
      } else {
        await file.preview({
          title: item.filename,
          mimeType: item.content_type || undefined,
        });
      }
    };

    if (localFileUri) {
      try {
        await openLocalFile(new File(localFileUri));
      } catch (err) {
        setNativeError(err instanceof Error ? err.message : 'Could not open file');
      }
      return;
    }

    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    downloadAbortRef.current = controller;
    setDownloading(true);
    let downloaded: File | null = null;
    try {
      const safeId = sanitizeCacheSegment(item.id);
      const safeName = sanitizeDownloadFilename(item.filename);
      const destDir = new Directory(Paths.cache, 'bridge-files', safeId);
      destDir.create({ intermediates: true, idempotent: true });
      const destFile = new File(destDir, safeName);
      downloaded = await File.downloadFileAsync(url, destFile, {
        headers: authHeaders,
        idempotent: true,
        signal: controller?.signal,
      });
      if (controller?.signal.aborted) return;
      setLocalFileUri(downloaded.uri);
    } catch (err) {
      if (controller?.signal.aborted || isAbortError(err)) return;
      setNativeError(err instanceof Error ? err.message : 'Could not download file');
      return;
    } finally {
      if (downloadAbortRef.current === controller) {
        downloadAbortRef.current = null;
        setDownloading(false);
      }
    }

    if (downloaded) {
      try {
        await openLocalFile(downloaded);
      } catch (err) {
        setNativeError(err instanceof Error ? err.message : 'Could not open file');
      }
    }
  };

  return (
    <Modal
      visible
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        <ModalHeader
          title={item.filename}
          subtitle={`${item.content_type} · ${formatFileSize(item.size_bytes)}`}
          left={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close file preview"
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
            markdown && content ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={viewMode === 'formatted' ? 'Show raw source' : 'Show formatted'}
                onPress={() => setViewMode((m) => (m === 'formatted' ? 'raw' : 'formatted'))}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.72 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  {viewMode === 'formatted' ? 'Raw' : 'Formatted'}
                </Text>
              </Pressable>
            ) : null
          }
        />

        {/* Secondary action bar */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: spacing.xs,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
            backgroundColor: colors.surface,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
          }}
        >
          {content !== null ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Copy file text"
              onPress={() => void onCopyText(content, 'Copied file content')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderRadius: radius.full,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.72 : 1,
              })}
            >
              <Icon name="copy" size={12} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Copy text
              </Text>
            </Pressable>
          ) : null}

          {Platform.OS !== 'web' && content !== null ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Share file text"
              onPress={() => void handleShareText()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderRadius: radius.full,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: pressed ? 0.72 : 1,
              })}
            >
              <Icon name="external-link" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                Share
              </Text>
            </Pressable>
          ) : null}

          {Platform.OS === 'web' ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Download ${item.filename}`}
              disabled={downloading}
              onPress={() => void handleWebDownload()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderRadius: radius.full,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: downloading || pressed ? 0.65 : 1,
              })}
            >
              <Icon name="external-link" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                {downloading ? 'Downloading…' : 'Download'}
              </Text>
            </Pressable>
          ) : null}

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Copy file URL"
            onPress={() => void onCopyText(url, 'Copied file URL')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              paddingHorizontal: spacing.md,
              paddingVertical: 6,
              borderRadius: radius.full,
              backgroundColor: colors.canvas,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              opacity: pressed ? 0.72 : 1,
            })}
          >
            <Icon name="link" size={12} color={colors.textMuted} />
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Copy URL
            </Text>
          </Pressable>
        </View>

        <ScrollView
          style={{ flex: 1 }}
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: Math.max(insets.bottom, spacing.xl),
            maxWidth: 920,
            width: '100%',
            alignSelf: 'center',
            gap: spacing.md,
          }}
        >
          {!textPreviewable ? (
            <View
              style={{
                padding: spacing.xl,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                gap: spacing.sm,
                alignItems: 'center',
              }}
            >
              <Icon name="file" size={26} color={colors.textSecondary} />
              <Text style={[typography.headline, { color: colors.text, textAlign: 'center' }]}>
                {item.filename}
              </Text>
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, textAlign: 'center', lineHeight: 18 },
                ]}
              >
                {`${item.content_type} · ${formatFileSize(item.size_bytes)} · uploaded by ${item.uploader_id}`}
              </Text>
              <Text
                style={[
                  typography.subhead,
                  { color: colors.textSecondary, textAlign: 'center', lineHeight: 20 },
                ]}
              >
                {Platform.OS === 'web'
                  ? popupBlocked && pdf
                    ? 'Your browser blocked the new tab while loading this PDF. Use Open PDF or Download below.'
                    : 'This file cannot be previewed inline. Download it to view or save a copy.'
                  : Platform.OS === 'ios'
                    ? 'Download this attachment with your Bridge credentials to preview it in Quick Look, Save to Files, or share it.'
                    : 'Download this attachment with your Bridge credentials to open it with another app.'}
              </Text>

              {Platform.OS === 'web' && pdf && initialWebBlobUrl ? (
                <View
                  style={{
                    flexDirection: 'row',
                    flexWrap: 'wrap',
                    justifyContent: 'center',
                    gap: spacing.sm,
                    marginTop: spacing.xs,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Open ${item.filename}`}
                    onPress={handleWebOpenPdf}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: MIN_TOUCH_TARGET,
                      paddingHorizontal: spacing.lg,
                      borderRadius: radius.full,
                      backgroundColor: colors.accent,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="external-link" size={14} color={colors.onAccent} />
                    <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                      Open PDF
                    </Text>
                  </Pressable>
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Download ${item.filename}`}
                    onPress={() => void handleWebDownload()}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: MIN_TOUCH_TARGET,
                      paddingHorizontal: spacing.lg,
                      borderRadius: radius.full,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="file" size={14} color={colors.accent} />
                    <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                      Download
                    </Text>
                  </Pressable>
                </View>
              ) : null}

              {Platform.OS !== 'web' ? (
                <View style={{ alignItems: 'center', gap: spacing.xs, marginTop: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={
                      Platform.OS === 'ios'
                        ? localFileUri
                          ? `Share ${item.filename}`
                          : `Download and share ${item.filename}`
                        : localFileUri
                          ? `Open ${item.filename}`
                          : `Download and open ${item.filename}`
                    }
                    disabled={downloading}
                    onPress={() => void handleNativeOpenOrShare()}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.xs,
                      minHeight: MIN_TOUCH_TARGET,
                      paddingHorizontal: spacing.lg,
                      borderRadius: radius.full,
                      backgroundColor: colors.accent,
                      opacity: downloading || pressed ? 0.72 : 1,
                    })}
                  >
                    {downloading ? (
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Downloading file" />
                    ) : (
                      <Icon name="external-link" size={14} color={colors.onAccent} />
                    )}
                    <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                      {downloading
                        ? 'Downloading…'
                        : Platform.OS === 'ios'
                          ? localFileUri
                            ? 'Share File'
                            : 'Download & Share'
                          : localFileUri
                            ? 'Open File'
                            : 'Download & Open'}
                    </Text>
                  </Pressable>
                  {nativeError ? (
                    <Text
                      selectable
                      style={[
                        typography.caption,
                        { color: colors.danger, textAlign: 'center' },
                      ]}
                    >
                      {nativeError}
                    </Text>
                  ) : null}
                </View>
              ) : null}
            </View>
          ) : loading ? (
            <View style={{ paddingVertical: spacing.xl, alignItems: 'center' }}>
              <BridgeLoader framed label="Loading file…" />
            </View>
          ) : error ? (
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
              <Text style={[typography.subhead, { color: colors.danger, textAlign: 'center' }]}>
                {error}
              </Text>
              <Pressable
                accessibilityRole="button"
                onPress={() => void loadContent()}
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
          ) : content !== null ? (
            <>
              {truncated ? (
                <View
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.sm,
                    backgroundColor: colors.warningSoft,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                    Preview truncated to the first 512 KB for readability.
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
                {markdown && viewMode === 'formatted' ? (
                  <RichText content={content} foldLong={false} selectable />
                ) : (
                  <Text
                    selectable
                    style={[
                      typography.mono,
                      { color: colors.text, fontSize: 13, lineHeight: 20 },
                    ]}
                  >
                    {content}
                  </Text>
                )}
              </View>
            </>
          ) : null}
        </ScrollView>
      </View>
    </Modal>
  );
}

function inferContentTypeFromFilename(filename: string): string {
  const lower = filename.toLowerCase();
  if (lower.endsWith('.md') || lower.endsWith('.markdown')) return 'text/markdown';
  if (lower.endsWith('.html') || lower.endsWith('.htm')) return 'text/html';
  if (lower.endsWith('.png')) return 'image/png';
  if (lower.endsWith('.jpg') || lower.endsWith('.jpeg')) return 'image/jpeg';
  if (lower.endsWith('.gif')) return 'image/gif';
  if (lower.endsWith('.webp')) return 'image/webp';
  if (lower.endsWith('.pdf')) return 'application/pdf';
  if (lower.endsWith('.json')) return 'application/json';
  if (lower.endsWith('.csv')) return 'text/csv';
  if (lower.endsWith('.toml')) return 'application/toml';
  if (lower.endsWith('.yaml') || lower.endsWith('.yml')) return 'application/x-yaml';
  if (lower.endsWith('.xml')) return 'application/xml';
  if (TEXT_PREVIEW_EXTENSIONS.some((ext) => lower.endsWith(ext))) return 'text/plain';
  return 'application/octet-stream';
}

function inferKindFromContentType(contentType: string, filename: string): FileKind {
  const ct = contentType.toLowerCase();
  const lower = filename.toLowerCase();
  if (ct === 'text/html' || lower.endsWith('.html') || lower.endsWith('.htm')) return 'mockup';
  if (ct.startsWith('image/')) return 'image';
  if (ct === 'text/markdown' || ct === 'application/pdf' || lower.endsWith('.md') || lower.endsWith('.txt')) {
    return 'document';
  }
  if (
    ct === 'application/json' ||
    ct === 'text/csv' ||
    ct === 'application/toml' ||
    ct === 'application/x-yaml'
  ) {
    return 'data';
  }
  return 'other';
}

export interface FilesViewModalProps {
  visible: boolean;
  onClose: () => void;
  projectSlug: string;
  /** Optional channel scope (e.g. `thread:<id>`); omit for project-wide searchable index. */
  channel?: string;
  title: string;
  subtitle?: string;
  /** Optional attachment tapped from chat — opens its authenticated preview inside Files Explorer immediately. */
  initialAttachment?: { id: string; url: string; filename: string } | null;
}

export function FilesViewModal({
  visible,
  onClose,
  projectSlug,
  channel,
  title,
  subtitle,
  initialAttachment = null,
}: FilesViewModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const { api, caller, serverUrl, authToken, setActiveChannel, copyText, showToast } =
    useBridgeStore();

  const canWrite = caller?.role !== 'read_only';
  const canDeleteFile = useCallback(
    (item: ProjectFile) =>
      caller?.role === 'admin' ||
      (Boolean(caller?.agent_id) &&
        caller!.agent_id.toLowerCase() === item.uploader_id.toLowerCase()),
    [caller],
  );

  const scopeKey = `${projectSlug}\0${channel ?? ''}`;

  const [scopeFilters, setScopeFilters] = useState<{
    scopeKey: string;
    query: string;
    debouncedQuery: string;
    kind: KindFilter;
    archived: boolean;
  }>({
    scopeKey,
    query: '',
    debouncedQuery: '',
    kind: 'all',
    archived: false,
  });

  const query = scopeFilters.scopeKey === scopeKey ? scopeFilters.query : '';
  const debouncedQuery = scopeFilters.scopeKey === scopeKey ? scopeFilters.debouncedQuery : '';
  const kind: KindFilter = scopeFilters.scopeKey === scopeKey ? scopeFilters.kind : 'all';
  const showArchived = scopeFilters.scopeKey === scopeKey ? scopeFilters.archived : false;

  const [items, setItems] = useState<ProjectFile[]>([]);
  const [total, setTotal] = useState(0);
  const [archivedTotal, setArchivedTotal] = useState(0);
  const [serverCounts, setServerCounts] = useState<Partial<Record<FileKind, number>>>({});
  const [storage, setStorage] = useState<import('@/types/bridge').AttachmentStorageUsage | null>(
    null,
  );
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null);
  const [zoomImage, setZoomImage] = useState<{ uri: string; alt: string } | null>(null);
  const [openHtml, setOpenHtml] = useState<{ url: string; title: string } | null>(null);
  const [openFile, setOpenFile] = useState<{
    item: ProjectFile;
    url: string;
    initialWebBlobUrl?: string | null;
    popupBlocked?: boolean;
  } | null>(null);
  const [openingBinaryId, setOpeningBinaryId] = useState<string | null>(null);
  const [actionItem, setActionItem] = useState<ProjectFile | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [mutatingAction, setMutatingAction] = useState<'archive' | 'delete' | null>(null);
  const [modalPresented, setModalPresented] = useState(Platform.OS === 'web');

  const requestSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const visibleRef = useRef(visible);
  const scopeKeyRef = useRef(scopeKey);
  visibleRef.current = visible;
  scopeKeyRef.current = scopeKey;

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
      if (Platform.OS === 'web' && typeof window !== 'undefined' && window.location?.origin) {
        return `${window.location.origin}${relativeUrl}`;
      }
      return relativeUrl;
    },
    [serverUrl],
  );

  // Reset scope state, cancel in-flight requests, and clear stale files whenever the modal
  // closes or switches to a different project/channel scope.
  useEffect(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    requestSeqRef.current += 1;

    setScopeFilters({
      scopeKey,
      query: '',
      debouncedQuery: '',
      kind: 'all',
      archived: false,
    });
    setItems([]);
    setTotal(0);
    setArchivedTotal(0);
    setServerCounts({});
    setStorage(null);
    setError(null);
    setLoadMoreError(null);
    setLoading(false);
    setLoadingMore(false);
    setZoomImage(null);
    setOpenHtml(null);
    setOpenFile(null);
    setOpeningBinaryId(null);
    setActionItem(null);
    setConfirmDelete(false);
    setMutatingAction(null);
    if (!visible) {
      setModalPresented(Platform.OS === 'web');
    }

    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
      requestSeqRef.current += 1;
    };
  }, [visible, scopeKey]);

  // Debounce search text within the active scope.
  useEffect(() => {
    if (!visible) return undefined;
    const timer = setTimeout(() => {
      const trimmed = query.trim();
      setScopeFilters((prev) => {
        if (prev.scopeKey !== scopeKey || prev.debouncedQuery === trimmed) return prev;
        return { ...prev, debouncedQuery: trimmed };
      });
    }, 200);
    return () => clearTimeout(timer);
  }, [query, scopeKey, visible]);

  const fetchFiles = useCallback(
    async (opts?: { offset?: number; append?: boolean; clearBeforeFetch?: boolean }) => {
      if (!visible || !projectSlug) return;
      const offset = opts?.offset ?? 0;
      const append = Boolean(opts?.append);
      const clearBeforeFetch = Boolean(opts?.clearBeforeFetch);

      abortRef.current?.abort();
      const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
      abortRef.current = controller;
      const seq = requestSeqRef.current + 1;
      requestSeqRef.current = seq;

      if (clearBeforeFetch && !append) {
        setItems([]);
        setTotal(0);
      }
      if (append) {
        setLoadingMore(true);
        setLoadMoreError(null);
      } else {
        setLoading(true);
        setError(null);
        setLoadMoreError(null);
      }

      try {
        const res = await api.listProjectFiles(projectSlug, {
          channel,
          q: debouncedQuery || undefined,
          kind: showArchived || kind === 'all' ? undefined : kind,
          archived: showArchived,
          limit: PAGE_SIZE,
          offset,
          signal: controller?.signal,
        });
        if (seq !== requestSeqRef.current) return;

        setTotal(res.total);
        setArchivedTotal(res.archived_total ?? 0);
        setServerCounts(res.counts ?? {});
        if (res.storage) {
          setStorage(res.storage);
        }
        if (!append) {
          setOpenFile((prev) => {
            if (!prev) return prev;
            const matched = res.files.find((f) => f.id === prev.item.id);
            return matched ? { ...prev, item: matched } : prev;
          });
        }
        if (append) {
          setItems((prev) => {
            const seen = new Set(prev.map((row) => row.id));
            const next = [...prev];
            for (const row of res.files) {
              if (!seen.has(row.id)) {
                seen.add(row.id);
                next.push(row);
              }
            }
            return next;
          });
        } else {
          setItems(res.files);
        }
      } catch (err) {
        if (seq !== requestSeqRef.current || controller?.signal.aborted) return;
        const message = isAbortError(err)
          ? 'Request timed out'
          : err instanceof Error
            ? err.message
            : 'Failed to load files';
        if (append) {
          setLoadMoreError(message);
        } else {
          setError(message);
        }
      } finally {
        if (seq === requestSeqRef.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [api, channel, debouncedQuery, kind, projectSlug, showArchived, visible],
  );

  // Trigger a clean server-side fetch whenever scope, kind tab, or debounced search changes.
  useEffect(() => {
    if (!visible || !projectSlug) return;
    void fetchFiles({ offset: 0, append: false, clearBeforeFetch: true });
  }, [fetchFiles, projectSlug, visible]);

  const tabCounts = useMemo<Record<KindFilter, number>>(() => {
    const mockup = serverCounts.mockup ?? 0;
    const image = serverCounts.image ?? 0;
    const document = serverCounts.document ?? 0;
    const data = serverCounts.data ?? 0;
    const other = serverCounts.other ?? 0;
    return {
      all: mockup + image + document + data + other,
      mockup,
      image,
      document,
      data,
      other,
    };
  }, [serverCounts]);

  const remainingCount = Math.max(0, total - items.length);

  const handleOpenWebBinary = async (item: ProjectFile, fullUrl: string) => {
    const isPdf = isPdfFile(item);
    const startedScope = scopeKey;
    // Pre-open a blank tab synchronously during user activation so async auth fetch cannot trip popup blockers.
    let popup: Window | null = null;
    let popupWasBlocked = false;
    if (isPdf) {
      popup = window.open('about:blank', '_blank');
      if (popup) {
        popup.opener = null;
      } else {
        popupWasBlocked = true;
      }
    }

    setOpeningBinaryId(item.id);
    try {
      const res = await fetch(fullUrl, {
        credentials: 'include',
        headers: authHeaders,
      });
      if (!res.ok) {
        throw new Error(`Could not load file (HTTP ${res.status})`);
      }
      const blob = await res.blob();
      const blobUrl = URL.createObjectURL(blob);
      if (isPdf) {
        if (popup) {
          if (popup.closed) {
            URL.revokeObjectURL(blobUrl);
            return;
          }
          try {
            popup.location.replace(blobUrl);
            setTimeout(() => URL.revokeObjectURL(blobUrl), 60_000);
            return;
          } catch {
            try {
              popup.close();
            } catch {}
            popupWasBlocked = true;
          }
        }
        if (popupWasBlocked) {
          if (!visibleRef.current || scopeKeyRef.current !== startedScope) {
            URL.revokeObjectURL(blobUrl);
            return;
          }
          setOpenFile({
            item,
            url: fullUrl,
            initialWebBlobUrl: blobUrl,
            popupBlocked: true,
          });
          return;
        }
      }
      triggerWebBlobDownload(blobUrl, item.filename);
      setTimeout(() => URL.revokeObjectURL(blobUrl), 60_000);
    } catch (err) {
      if (popup && !popup.closed) {
        try {
          popup.close();
        } catch {}
      }
      showToast(err instanceof Error ? err.message : 'Could not open file', 'warning');
    } finally {
      setOpeningBinaryId((prev) => (prev === item.id ? null : prev));
    }
  };

  const handleOpenItem = useCallback(
    (item: ProjectFile) => {
      const fullUrl = resolveUrl(item.url);
      if (isHtmlMockupFile(item)) {
        setOpenFile(null);
        setZoomImage(null);
        setOpenHtml({ url: fullUrl, title: item.filename });
        return;
      }
      if (isImageFile(item)) {
        setOpenFile(null);
        setOpenHtml(null);
        setZoomImage({ uri: fullUrl, alt: item.filename });
        return;
      }
      if (isTextPreviewableFile(item)) {
        setOpenHtml(null);
        setZoomImage(null);
        setOpenFile({ item, url: fullUrl });
        return;
      }
      if (Platform.OS === 'web') {
        void handleOpenWebBinary(item, fullUrl);
        return;
      }
      // On native iOS/Android, avoid unauthenticated Linking.openURL (returns 401 on bearer-protected hubs).
      setOpenHtml(null);
      setZoomImage(null);
      setOpenFile({ item, url: fullUrl });
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [resolveUrl],
  );

  // Safety fallback in case native Modal onShow is delayed; ensures initialAttachment opens reliably after sheet slide-in.
  useEffect(() => {
    if (!visible) {
      setModalPresented(Platform.OS === 'web');
      return undefined;
    }
    if (Platform.OS === 'web' || modalPresented) return undefined;
    const timer = setTimeout(() => setModalPresented(true), 420);
    return () => clearTimeout(timer);
  }, [modalPresented, visible]);

  // When opened directly from a chat attachment link, launch its authenticated preview once the Files Explorer sheet has presented.
  const openedInitialRef = useRef<string | null>(null);
  useEffect(() => {
    if (!visible || !initialAttachment) {
      openedInitialRef.current = null;
      return;
    }
    if (!modalPresented) return;
    const key = `${initialAttachment.id}:${initialAttachment.url}`;
    if (openedInitialRef.current === key) return;
    openedInitialRef.current = key;
    const inferredType = inferContentTypeFromFilename(initialAttachment.filename);
    const placeholderItem: ProjectFile = {
      id: initialAttachment.id,
      url: initialAttachment.url,
      filename: initialAttachment.filename,
      content_type: inferredType,
      kind: inferKindFromContentType(inferredType, initialAttachment.filename),
      size_bytes: 0,
      uploader_id: 'bridge',
      created_at: new Date().toISOString(),
      archived_at: null,
      refs: [],
    };
    handleOpenItem(placeholderItem);
  }, [handleOpenItem, initialAttachment, modalPresented, visible]);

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

  const openFileActions = useCallback(
    (item: ProjectFile) => {
      if (!canWrite) return;
      if (Platform.OS !== 'web') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
      }
      setConfirmDelete(false);
      setActionItem(item);
    },
    [canWrite],
  );

  const closeFileActions = useCallback(() => {
    if (mutatingAction) return;
    setActionItem(null);
    setConfirmDelete(false);
  }, [mutatingAction]);

  const handleToggleArchiveAction = async () => {
    if (!actionItem || mutatingAction) return;
    const target = actionItem;
    const nextArchived = !Boolean(target.archived_at);
    setMutatingAction('archive');
    try {
      await api.setAttachmentArchived(target.id, nextArchived);
      setActionItem(null);
      setConfirmDelete(false);
      setItems((prev) => prev.filter((row) => row.id !== target.id));
      showToast(
        nextArchived
          ? `Archived ${target.filename} (recoverable in Archived)`
          : `Restored ${target.filename}`,
        'success',
      );
      void fetchFiles({ offset: 0, append: false, clearBeforeFetch: false });
    } catch (err) {
      showToast(
        err instanceof Error
          ? err.message
          : nextArchived
            ? 'Failed to archive file'
            : 'Failed to restore file',
        'danger',
      );
    } finally {
      setMutatingAction(null);
    }
  };

  const handleDeleteAction = async () => {
    if (!actionItem || mutatingAction) return;
    const target = actionItem;
    setMutatingAction('delete');
    try {
      await api.deleteAttachment(target.id);
      setActionItem(null);
      setConfirmDelete(false);
      setItems((prev) => prev.filter((row) => row.id !== target.id));
      showToast(`Deleted ${target.filename}`, 'success');
      void fetchFiles({ offset: 0, append: false, clearBeforeFetch: false });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete file', 'danger');
    } finally {
      setMutatingAction(null);
    }
  };

  const activeKindMeta = kindMeta(kind);

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onShow={() => setModalPresented(true)}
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
              onPress={() => void fetchFiles({ offset: 0, append: false, clearBeforeFetch: false })}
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

        {/* Shared Search + Category Filter Header */}
        <ListFilterHeader
          query={query}
          onChangeQuery={(nextText) =>
            setScopeFilters((prev) => ({
              scopeKey,
              query: nextText,
              debouncedQuery: prev.scopeKey === scopeKey ? prev.debouncedQuery : '',
              kind: prev.scopeKey === scopeKey ? prev.kind : 'all',
              archived: prev.scopeKey === scopeKey ? prev.archived : false,
            }))
          }
          placeholder={
            channel
              ? 'Filter thread files, mockups, or notes…'
              : 'Search project files, mockups, uploaders, notes…'
          }
          clearLabel="Clear file search"
          summary={`${total} ${total === 1 ? 'file' : 'files'}`}
          filterSections={
            [
              {
                id: 'category',
                label: 'Category',
                multi: false,
                selected: [showArchived ? 'archived' : kind],
                defaultValue: ['all'],
                onChange: (next) => {
                  const chosen = next[0] ?? 'all';
                  setScopeFilters((prev) => ({
                    scopeKey,
                    query: prev.scopeKey === scopeKey ? prev.query : '',
                    debouncedQuery: prev.scopeKey === scopeKey ? prev.debouncedQuery : '',
                    kind: chosen === 'archived' ? 'all' : (chosen as KindFilter),
                    archived: chosen === 'archived',
                  }));
                },
                options: [
                  ...KIND_META.map((cat) => ({
                    id: cat.key,
                    label: cat.label,
                    count: tabCounts[cat.key],
                    icon: cat.icon,
                    tone: cat.tone,
                  })),
                  {
                    id: 'archived',
                    label: 'Archived',
                    count: archivedTotal,
                    icon: 'archive',
                    tone: 'warning',
                  },
                ],
              },
            ] satisfies BridgeFilterSection[]
          }
        />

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
          {/* Always show inline error banner when a refresh or load-more fails while items exist */}
          {error && items.length > 0 ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.dangerSoft,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>
                {error}
              </Text>
              <Pressable
                accessibilityRole="button"
                onPress={() => void fetchFiles({ offset: 0, append: false, clearBeforeFetch: false })}
                style={{
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.xs,
                  backgroundColor: colors.danger,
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
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Refreshing files…
              </Text>
            </View>
          ) : null}

          {storage && storage.limit_bytes > 0 ? (() => {
            const projectBytes = storage.project_used_bytes ?? 0;
            const pct = Math.min(100, Math.max(0, (storage.used_bytes / storage.limit_bytes) * 100));
            const fillColor =
              pct >= 95 ? colors.danger : pct >= 80 ? colors.warning : colors.accent;
            return (
              <View
                style={{
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.border,
                  gap: spacing.xs,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    {`Project files · ${formatFileSize(projectBytes)}`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                    {`Hub ${formatFileSize(storage.used_bytes)} / ${formatFileSize(storage.limit_bytes)} · Max ${formatFileSize(storage.max_file_bytes)}/file`}
                  </Text>
                </View>
                <View
                  style={{
                    height: 4,
                    borderRadius: 999,
                    backgroundColor: colors.surfaceRaised,
                    overflow: 'hidden',
                  }}
                >
                  <View
                    style={{
                      height: '100%',
                      width: `${Math.max(pct, storage.used_bytes > 0 ? 1.5 : 0)}%`,
                      borderRadius: 999,
                      backgroundColor: fillColor,
                    }}
                  />
                </View>
              </View>
            );
          })() : null}

          {showArchived ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.xs,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <Icon name="archive" size={14} color={colors.warning} />
              <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
                Archived files are hidden from the main list and still count toward Hub storage until permanently deleted. Tap and hold any file to restore or delete it.
              </Text>
            </View>
          ) : null}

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
              <Text style={[typography.subhead, { color: colors.danger, textAlign: 'center' }]}>
                {error}
              </Text>
              <Pressable
                accessibilityRole="button"
                onPress={() => void fetchFiles({ offset: 0, append: false, clearBeforeFetch: true })}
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
          ) : items.length === 0 ? (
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
              <Icon name={showArchived ? 'archive' : 'file'} size={24} color={colors.textMuted} />
              <Text style={[typography.headline, { color: colors.text }]}>
                {debouncedQuery
                  ? 'No matching files'
                  : showArchived
                    ? 'No archived files'
                    : kind === 'all'
                      ? 'No files shared yet'
                      : `No ${activeKindMeta.emptyLabel} yet`}
              </Text>
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, textAlign: 'center', lineHeight: 18 },
                ]}
              >
                {showArchived
                  ? 'Tap and hold any file in the explorer to archive it safely here.'
                  : channel
                    ? 'Screenshots, HTML mockups, plans, and data files shared in this thread appear here automatically.'
                    : 'Every mockup, plan, screenshot, and artifact shared across this project is indexed here.'}
              </Text>
            </View>
          ) : (
            <>
              {items.map((item) => {
                const meta = kindMeta(item.kind);
                const fullUrl = resolveUrl(item.url);
                const isHtml = isHtmlMockupFile(item);
                const isImg = isImageFile(item);
                const topRef = item.refs[0];
                const extraRefCount = Math.max(0, item.refs.length - 3);
                const isOpening = openingBinaryId === item.id;

                return (
                  <Pressable
                    key={item.id}
                    accessibilityRole="button"
                    accessibilityLabel={`Open ${item.filename}`}
                    accessibilityHint={canWrite ? 'Tap and hold for archive or delete options' : undefined}
                    disabled={isOpening}
                    delayLongPress={300}
                    onPress={() => handleOpenItem(item)}
                    onLongPress={canWrite ? () => openFileActions(item) : undefined}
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
                      opacity: isOpening ? 0.65 : 1,
                    })}
                  >
                    {/* Thumbnail or Icon badge */}
                    {isImg ? (
                      <Image
                        source={
                          authHeaders ? { uri: fullUrl, headers: authHeaders } : { uri: fullUrl }
                        }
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
                        {isOpening ? (
                          <BridgeLoader size="xs" accessibilityLabel="Opening file" />
                        ) : (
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
                        )}
                      </View>
                    )}

                    {/* Details */}
                    <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.subhead,
                            { color: colors.text, fontWeight: '700', flex: 1, minWidth: 120 },
                          ]}
                        >
                          {item.filename}
                        </Text>
                        <Badge
                          label={isHtml ? 'HTML Mockup' : meta.label}
                          tone={meta.tone}
                        />
                        {item.archived_at ? (
                          <Badge label="Archived" tone="warning" icon="archive" />
                        ) : null}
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

                      {/* Source reference chips + Copy absolute URL */}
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
                              {formatFileRefLabel(ref)}
                            </Text>
                          </Pressable>
                        ))}

                        {extraRefCount > 0 ? (
                          <View
                            style={{
                              paddingHorizontal: 7,
                              paddingVertical: 3,
                              borderRadius: radius.full,
                              backgroundColor: colors.surfaceMuted,
                              borderWidth: 1,
                              borderColor: colors.borderSubtle,
                            }}
                          >
                            <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                              {`+${extraRefCount} more`}
                            </Text>
                          </View>
                        ) : null}

                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel={`Copy link to ${item.filename}`}
                          onPress={(e) => {
                            e.stopPropagation();
                            void copyText(fullUrl, 'Copied file URL');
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

                        {canWrite ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Actions for ${item.filename}`}
                            onPress={(e) => {
                              e.stopPropagation();
                              openFileActions(item);
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'center',
                              paddingHorizontal: 8,
                              paddingVertical: 3,
                              borderRadius: radius.full,
                              backgroundColor: colors.canvas,
                              borderWidth: 1,
                              borderColor: colors.borderSubtle,
                              opacity: pressed ? 0.7 : 1,
                            })}
                          >
                            <Icon name="more" size={12} color={colors.textMuted} />
                          </Pressable>
                        ) : null}
                      </View>
                    </View>
                  </Pressable>
                );
              })}

              {/* Server-backed pagination */}
              {remainingCount > 0 ? (
                <View style={{ alignItems: 'center', paddingTop: spacing.xs, gap: spacing.xs }}>
                  {loadMoreError ? (
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.danger, textAlign: 'center' },
                      ]}
                    >
                      {loadMoreError}
                    </Text>
                  ) : null}
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={
                      loadMoreError
                        ? `Retry loading more files (${remainingCount} remaining)`
                        : `Load more files (${remainingCount} remaining)`
                    }
                    disabled={loading || loadingMore}
                    onPress={() =>
                      void fetchFiles({
                        offset: items.length,
                        append: true,
                        clearBeforeFetch: false,
                      })
                    }
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.xs,
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.sm,
                      minHeight: MIN_TOUCH_TARGET,
                      borderRadius: radius.full,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: loadMoreError ? colors.dangerBorder : colors.accentBorder,
                      opacity: loading || loadingMore || pressed ? 0.7 : 1,
                    })}
                  >
                    {loadingMore ? (
                      <BridgeLoader size="xs" accessibilityLabel="Loading more files" />
                    ) : null}
                    <Text
                      style={[
                        typography.subhead,
                        {
                          color: loadMoreError ? colors.danger : colors.accent,
                          fontWeight: '600',
                        },
                      ]}
                    >
                      {loadingMore
                        ? 'Loading more…'
                        : loadMoreError
                          ? `Retry load more (${remainingCount} remaining)`
                          : `Load more (${remainingCount} remaining)`}
                    </Text>
                  </Pressable>
                </View>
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

        {/* Authenticated Text / Markdown / Plan / Data / Binary Info Viewer */}
        {openFile ? (
          <AuthenticatedFileModal
            item={openFile.item}
            url={openFile.url}
            authHeaders={authHeaders}
            initialWebBlobUrl={openFile.initialWebBlobUrl}
            popupBlocked={openFile.popupBlocked}
            onCopyText={copyText}
            onToast={showToast}
            onClose={() => setOpenFile(null)}
          />
        ) : null}

        {/* File Actions Sheet (Long-press or overflow button: Archive / Restore / Delete) */}
        {actionItem ? (
          <Modal
            visible
            transparent
            animationType="fade"
            onRequestClose={closeFileActions}
          >
            <Pressable
              onPress={closeFileActions}
              style={{
                flex: 1,
                backgroundColor: 'rgba(6, 10, 18, 0.62)',
                justifyContent: 'flex-end',
                alignItems: 'center',
                padding: spacing.lg,
                paddingBottom: Math.max(insets.bottom, spacing.lg),
              }}
            >
              <Pressable
                onPress={(e) => e.stopPropagation()}
                style={{
                  width: '100%',
                  maxWidth: 440,
                  backgroundColor: colors.surface,
                  borderRadius: radius.lg,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.lg,
                  gap: spacing.md,
                  boxShadow: colors.shadowCard,
                }}
              >
                <View style={{ gap: 3 }}>
                  <Text numberOfLines={2} style={[typography.headline, { color: colors.text }]}>
                    {actionItem.filename}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {`${actionItem.uploader_id} · ${formatFileSize(actionItem.size_bytes)}${actionItem.archived_at ? ' · Archived' : ''}`}
                  </Text>
                </View>

                {confirmDelete ? (
                  <View
                    style={{
                      padding: spacing.md,
                      borderRadius: radius.md,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      gap: spacing.sm,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                      <Icon name="alert" size={15} color={colors.danger} />
                      <Text style={[typography.subhead, { color: colors.danger, fontWeight: '700' }]}>
                        Delete permanently?
                      </Text>
                    </View>
                    <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
                      {`"${actionItem.filename}" will be permanently removed from the hub and cannot be recovered.`}
                    </Text>
                    <View style={{ flexDirection: 'row', gap: spacing.sm, marginTop: 2 }}>
                      <Pressable
                        accessibilityRole="button"
                        disabled={Boolean(mutatingAction)}
                        onPress={() => setConfirmDelete(false)}
                        style={({ pressed }) => ({
                          flex: 1,
                          minHeight: MIN_TOUCH_TARGET,
                          borderRadius: radius.md,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: pressed || mutatingAction ? 0.7 : 1,
                        })}
                      >
                        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                          Back
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        disabled={Boolean(mutatingAction)}
                        onPress={() => void handleDeleteAction()}
                        style={({ pressed }) => ({
                          flex: 1,
                          minHeight: MIN_TOUCH_TARGET,
                          borderRadius: radius.md,
                          backgroundColor: colors.danger,
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'center',
                          gap: spacing.xs,
                          opacity: pressed || mutatingAction ? 0.72 : 1,
                        })}
                      >
                        {mutatingAction === 'delete' ? (
                          <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Deleting file" />
                        ) : (
                          <Icon name="trash" size={14} color={colors.onAccent} />
                        )}
                        <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                          {mutatingAction === 'delete' ? 'Deleting…' : 'Delete'}
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : (
                  <View style={{ gap: spacing.sm }}>
                    <Pressable
                      accessibilityRole="button"
                      disabled={Boolean(mutatingAction)}
                      onPress={() => void handleToggleArchiveAction()}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.md,
                        padding: spacing.md,
                        borderRadius: radius.md,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                        borderWidth: 1,
                        borderColor: actionItem.archived_at ? colors.accentBorder : colors.border,
                        opacity: mutatingAction ? 0.6 : 1,
                      })}
                    >
                      {mutatingAction === 'archive' ? (
                        <BridgeLoader size="xs" accessibilityLabel="Updating archive status" />
                      ) : (
                        <Icon
                          name={actionItem.archived_at ? 'refresh' : 'archive'}
                          size={18}
                          color={actionItem.archived_at ? colors.accent : colors.warning}
                        />
                      )}
                      <View style={{ flex: 1, gap: 2 }}>
                        <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                          {actionItem.archived_at ? 'Restore file' : 'Archive file'}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {actionItem.archived_at
                            ? 'Move back into active project files.'
                            : 'Hide from the main list; recoverable anytime from Archived.'}
                        </Text>
                      </View>
                    </Pressable>

                    {canDeleteFile(actionItem) ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={Boolean(mutatingAction)}
                        onPress={() => setConfirmDelete(true)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: spacing.md,
                          padding: spacing.md,
                          borderRadius: radius.md,
                          backgroundColor: pressed ? colors.dangerSoft : colors.canvas,
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                          opacity: mutatingAction ? 0.6 : 1,
                        })}
                      >
                        <Icon name="trash" size={18} color={colors.danger} />
                        <View style={{ flex: 1, gap: 2 }}>
                          <Text style={[typography.subhead, { color: colors.danger, fontWeight: '700' }]}>
                            Delete permanently
                          </Text>
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            Remove this file and its stored content permanently.
                          </Text>
                        </View>
                      </Pressable>
                    ) : null}

                    <Pressable
                      accessibilityRole="button"
                      disabled={Boolean(mutatingAction)}
                      onPress={closeFileActions}
                      style={({ pressed }) => ({
                        minHeight: MIN_TOUCH_TARGET,
                        borderRadius: radius.md,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.border,
                        alignItems: 'center',
                        justifyContent: 'center',
                        opacity: pressed || mutatingAction ? 0.7 : 1,
                      })}
                    >
                      <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
                        Cancel
                      </Text>
                    </Pressable>
                  </View>
                )}
              </Pressable>
            </Pressable>
          </Modal>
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
