import * as DocumentPicker from 'expo-document-picker';
import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
import * as ImagePicker from 'expo-image-picker';
import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  ActivityIndicator,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  View,
} from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { Icon, type IconName } from '@/components/icon';
import { classifyModel, formatBytes, splitMentionPreviewRuns } from '@/lib/format';
import { subscribeNativeImagePaste } from '@/lib/native-image-paste';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AttachmentMeta } from '@/types/bridge';

export type ComposerTurnMode = 'auto' | 'discuss' | 'plan' | 'build';

const COMPOSER_TURN_MODES: {
  key: ComposerTurnMode;
  label: string;
  hint: string;
  icon: IconName;
}[] = [
  { key: 'auto', label: 'Auto', hint: 'Use project default routing', icon: 'sparkles' },
  { key: 'discuss', label: 'Discuss', hint: 'Read-only reply, no file edits', icon: 'message' },
  { key: 'plan', label: 'Plan', hint: 'Outline plan or Decision card first', icon: 'clipboard' },
  { key: 'build', label: 'Build', hint: 'Edit, test & push in a worktree', icon: 'terminal' },
];

export interface ReplyContext {
  seq: number;
  authorId: string;
  displayName: string;
  excerpt: string;
}

export interface MentionComposerHandle {
  focus: () => void;
  addMention: (handle: string) => void;
}

export interface MentionComposerProps {
  channel?: string;
  value: string;
  onChangeText: (text: string) => void;
  onSend: (composedBody: string) => void | Promise<void>;
  sending: boolean;
  placeholder: string;
  sendLabel?: string;
  sendVariant?: 'icon' | 'button';
  bottomInset?: number;
  replyContext?: ReplyContext | null;
  onClearReply?: () => void;
}

interface MentionOption {
  handle: string;
  displayName: string;
  subtitle: string;
  kind: 'all' | 'agent' | 'human';
  avatarUrl?: string | null;
  online?: boolean;
}

interface PendingAttachment {
  localId: string;
  filename: string;
  previewUri?: string;
  isImage: boolean;
  uploading: boolean;
  meta?: AttachmentMeta;
  error?: string;
}

interface ActiveMention {
  start: number;
  end: number;
  query: string;
}

function findActiveMention(text: string, cursor: number): ActiveMention | null {
  const safeCursor = Math.max(0, Math.min(cursor, text.length));
  const before = text.slice(0, safeCursor);
  const match = /(^|[\s([{\u2014-])@([A-Za-z0-9_.-]*)$/.exec(before);
  if (!match) return null;
  const query = match[2] ?? '';
  const atIndex = safeCursor - query.length - 1;
  return {
    start: atIndex,
    end: safeCursor,
    query,
  };
}

function extractPrNumbers(text: string): number[] {
  const out: number[] = [];
  const seen = new Set<number>();
  const re = /(?<![a-zA-Z0-9_])#([1-9][0-9]{1,6})\b/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const n = Number.parseInt(m[1], 10);
    if (Number.isFinite(n) && !seen.has(n)) {
      seen.add(n);
      out.push(n);
    }
  }
  return out;
}

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      if (typeof reader.result === 'string') {
        resolve(reader.result);
      } else {
        reject(new Error('Could not read file payload'));
      }
    };
    reader.onerror = () => reject(new Error('Failed to read file'));
    reader.readAsDataURL(blob);
  });
}

export const MentionComposer = forwardRef<MentionComposerHandle, MentionComposerProps>(
  function MentionComposer(
    {
      channel,
      value,
      onChangeText,
      onSend,
      sending,
      placeholder,
      sendLabel = 'Send message',
      sendVariant = 'icon',
      bottomInset = 0,
      replyContext,
      onClearReply,
    },
    ref,
  ) {
    const { colors } = useAppTheme();
    const {
      agents,
      messages,
      caller,
      uploadAttachment,
      setTyping,
      showToast,
      setQuickRef,
      serverUrl,
      authToken,
    } = useBridgeStore();
    const inputRef = useRef<React.ComponentRef<typeof TextInput>>(null);
    const isTypingSentRef = useRef(false);
    const lastTypingSentAtRef = useRef(0);
    const typingIdleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const typingChannelRef = useRef<string | undefined>(channel);
    typingChannelRef.current = channel;

    const clearTypingState = useCallback(
      (notifyServer: boolean, targetChannel?: string) => {
        if (typingIdleTimerRef.current) {
          clearTimeout(typingIdleTimerRef.current);
          typingIdleTimerRef.current = null;
        }
        const ch = targetChannel ?? typingChannelRef.current;
        if (notifyServer && isTypingSentRef.current && ch) {
          setTyping(ch, false);
        }
        isTypingSentRef.current = false;
        lastTypingSentAtRef.current = 0;
      },
      [setTyping],
    );

    const pulseTyping = useCallback(
      (hasContent: boolean) => {
        const ch = typingChannelRef.current;
        if (!ch) return;
        if (!hasContent) {
          clearTypingState(true, ch);
          return;
        }
        const now = Date.now();
        if (!isTypingSentRef.current || now - lastTypingSentAtRef.current >= 4000) {
          isTypingSentRef.current = true;
          lastTypingSentAtRef.current = now;
          setTyping(ch, true, 'typing', 10);
        }
        if (typingIdleTimerRef.current) {
          clearTimeout(typingIdleTimerRef.current);
        }
        typingIdleTimerRef.current = setTimeout(() => {
          typingIdleTimerRef.current = null;
          if (isTypingSentRef.current && typingChannelRef.current === ch) {
            isTypingSentRef.current = false;
            lastTypingSentAtRef.current = 0;
            setTyping(ch, false);
          }
        }, 4500);
      },
      [clearTypingState, setTyping],
    );

    useEffect(() => {
      return () => {
        clearTypingState(true, channel);
      };
    }, [channel, clearTypingState]);
    const [selection, setSelection] = useState<{ start: number; end: number }>({
      start: value.length,
      end: value.length,
    });
    const [highlightIndex, setHighlightIndex] = useState(0);
    const [dismissedAt, setDismissedAt] = useState<number | null>(null);
    const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
    const [showFormatBar, setShowFormatBar] = useState(false);
    const [turnMode, setTurnMode] = useState<ComposerTurnMode>('auto');
    const [showModePicker, setShowModePicker] = useState(false);
    const [webScrollY, setWebScrollY] = useState(0);
    const prevValueRef = useRef(value);

    // Ensure native UITextView/EditText clears immediately when the controlled value resets to empty.
    useEffect(() => {
      const prev = prevValueRef.current;
      prevValueRef.current = value;
      if (Platform.OS !== 'web' && prev.length > 0 && value.length === 0) {
        inputRef.current?.clear();
      }
      if (value.length === 0 && webScrollY !== 0) {
        setWebScrollY(0);
      }
    }, [value, webScrollY]);

    const mentionSegments = useMemo(() => splitMentionPreviewRuns(value), [value]);
    const hasInlineMentions = useMemo(
      () => mentionSegments.some((seg) => seg.kind === 'mention'),
      [mentionSegments],
    );

    const mentionOptions = useMemo<MentionOption[]>(() => {
      const seen = new Set<string>(['all']);
      const list: MentionOption[] = [
        {
          handle: 'all',
          displayName: 'Everyone',
          subtitle: 'Broadcast · wakes all agents',
          kind: 'all',
        },
      ];

      const sortedAgents = [...agents].sort((a, b) => {
        if (a.online !== b.online) return a.online ? -1 : 1;
        return (a.display_name || a.agent_id).localeCompare(b.display_name || b.agent_id);
      });

      for (const agent of sortedAgents) {
        const key = agent.agent_id.toLowerCase();
        if (!key || seen.has(key)) continue;
        seen.add(key);
        const modelInfo = classifyModel(agent.model, agent.agent_id);
        list.push({
          handle: agent.agent_id,
          displayName: agent.display_name || agent.agent_id,
          subtitle: `${modelInfo.label}${agent.online ? ' · online' : ''}`,
          kind: 'agent',
          avatarUrl: agent.avatar_url,
          online: agent.online,
        });
      }

      if (caller?.agent_id) {
        const key = caller.agent_id.toLowerCase();
        if (!seen.has(key)) {
          seen.add(key);
          list.push({
            handle: caller.agent_id,
            displayName: caller.agent_id.charAt(0).toUpperCase() + caller.agent_id.slice(1),
            subtitle: caller.role === 'admin' ? 'Human · admin' : caller.role,
            kind: 'human',
          });
        }
      }

      for (const msg of messages) {
        const key = msg.author_id.toLowerCase();
        if (!key || seen.has(key)) continue;
        seen.add(key);
        list.push({
          handle: msg.author_id,
          displayName:
            msg.author_display ||
            msg.author_id.charAt(0).toUpperCase() + msg.author_id.slice(1),
          subtitle: msg.author_role === 'admin' ? 'Human' : 'Participant',
          kind: msg.author_role === 'admin' ? 'human' : 'agent',
        });
      }

      return list;
    }, [agents, caller, messages]);

    const optionByHandle = useMemo(() => {
      const map = new Map<string, MentionOption>();
      for (const opt of mentionOptions) {
        map.set(opt.handle.toLowerCase(), opt);
        // Also resolve short display names like @neon -> neon-mac, @tuppence -> opus-mac
        const dn = opt.displayName.toLowerCase();
        if (dn && !dn.includes(' ') && !map.has(dn)) {
          map.set(dn, opt);
        }
      }
      return map;
    }, [mentionOptions]);

    const insertInlineMention = useCallback(
      (rawHandle: string) => {
        const normalized = rawHandle.trim().replace(/^@/, '').toLowerCase();
        if (!normalized) return;
        const resolved = optionByHandle.get(normalized)?.handle ?? normalized;
        const tag = `@${resolved}`;
        const escaped = tag.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        if (new RegExp(`(^|[\\s([{\\u2014-])${escaped}(?=$|[\\s.,!?;:)])`, 'i').test(value)) {
          return;
        }
        const nextText = value.trim().length === 0 ? `${tag} ` : `${tag} ${value}`;
        onChangeText(nextText);
        pulseTyping(true);
        setSelection({ start: nextText.length, end: nextText.length });
        setHighlightIndex(0);
        setDismissedAt(null);
      },
      [onChangeText, optionByHandle, pulseTyping, value],
    );

    useImperativeHandle(
      ref,
      () => ({
        focus: () => {
          inputRef.current?.focus();
        },
        addMention: (handle: string) => {
          insertInlineMention(handle);
        },
      }),
      [insertInlineMention],
    );

    const activeMention = useMemo(
      () => findActiveMention(value, selection.end),
      [value, selection.end],
    );

    const filteredOptions = useMemo(() => {
      if (!activeMention) return [];
      if (dismissedAt !== null && dismissedAt === activeMention.start) return [];
      const q = activeMention.query.trim().toLowerCase();
      if (!q) return mentionOptions;
      return mentionOptions.filter(
        (opt) =>
          opt.handle.toLowerCase().includes(q) ||
          opt.displayName.toLowerCase().includes(q) ||
          opt.subtitle.toLowerCase().includes(q),
      );
    }, [activeMention, dismissedAt, mentionOptions]);

    const prChips = useMemo(() => extractPrNumbers(value), [value]);
    const showPopover = filteredOptions.length > 0;
    const safeHighlight =
      filteredOptions.length > 0 ? Math.min(highlightIndex, filteredOptions.length - 1) : 0;

    // Keep @mentions inline where typed instead of extracting them into a top chip tray.
    const handleChangeText = useCallback(
      (next: string) => {
        const delta = next.length - value.length;
        onChangeText(next);
        pulseTyping(Boolean(next.trim()));
        setSelection((prev) => {
          const pos =
            prev.end < value.length
              ? Math.max(0, Math.min(next.length, prev.end + delta))
              : next.length;
          return { start: pos, end: pos };
        });
        setHighlightIndex(0);
        setDismissedAt(null);
      },
      [onChangeText, pulseTyping, value.length],
    );

    const selectMentionOption = useCallback(
      (option: MentionOption) => {
        if (!activeMention) return;
        const prefix = value.slice(0, activeMention.start);
        const suffix = value.slice(activeMention.end);
        const needsLeadingSpace = prefix.length > 0 && !/[\s([{\u2014-]$/.test(prefix);
        const hasTrailingSpace = /^\s/.test(suffix);
        const inserted = `${needsLeadingSpace ? ' ' : ''}@${option.handle}${hasTrailingSpace ? '' : ' '}`;
        const nextText = `${prefix}${inserted}${suffix}`;
        const nextCursor = prefix.length + inserted.length;
        onChangeText(nextText);
        pulseTyping(true);
        setSelection({ start: nextCursor, end: nextCursor });
        setHighlightIndex(0);
        setDismissedAt(null);
        if (Platform.OS === 'ios') {
          void Haptics.selectionAsync();
        }
        requestAnimationFrame(() => {
          inputRef.current?.focus();
        });
      },
      [activeMention, onChangeText, pulseTyping, value],
    );

    const queueAndUpload = useCallback(
      async (item: {
        filename: string;
        contentType: string;
        dataBase64: string;
        previewUri?: string;
        isImage: boolean;
      }) => {
        const localId = `att-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
        setAttachments((prev) => [
          ...prev,
          {
            localId,
            filename: item.filename,
            previewUri: item.previewUri,
            isImage: item.isImage,
            uploading: true,
          },
        ]);
        try {
          const meta = await uploadAttachment({
            filename: item.filename,
            content_type: item.contentType,
            data_base64: item.dataBase64,
          });
          setAttachments((prev) =>
            prev.map((a) =>
              a.localId === localId
                ? { ...a, uploading: false, meta, isImage: meta.is_image, filename: meta.filename }
                : a,
            ),
          );
          if (Platform.OS === 'ios') {
            void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
          }
        } catch (err) {
          const message = err instanceof Error ? err.message : 'Upload failed';
          setAttachments((prev) => prev.filter((a) => a.localId !== localId));
          showToast(message, 'danger');
        }
      },
      [showToast, uploadAttachment],
    );

    const handlePickPhoto = useCallback(async () => {
      if (Platform.OS === 'web') {
        const doc = (globalThis as unknown as { document?: Document }).document;
        if (!doc) return;
        const input = doc.createElement('input');
        input.type = 'file';
        input.accept = 'image/*';
        input.multiple = true;
        input.onchange = () => {
          const files = input.files ? Array.from(input.files) : [];
          for (const file of files) {
            void blobToBase64(file).then((dataUri) =>
              queueAndUpload({
                filename: file.name || 'image.png',
                contentType: file.type || 'image/png',
                dataBase64: dataUri,
                previewUri: dataUri,
                isImage: true,
              }),
            );
          }
        };
        input.click();
        return;
      }

      try {
        const perm = await ImagePicker.requestMediaLibraryPermissionsAsync();
        if (!perm.granted) {
          showToast('Allow Photos access in Settings to attach images', 'warning');
          return;
        }
        const res = await ImagePicker.launchImageLibraryAsync({
          mediaTypes: ['images'],
          allowsMultipleSelection: true,
          quality: 0.82,
          base64: true,
        });
        if (res.canceled || !res.assets?.length) return;
        for (const asset of res.assets) {
          if (!asset.base64) continue;
          const mime = asset.mimeType || 'image/jpeg';
          const ext = mime.includes('png') ? 'png' : 'jpg';
          const filename = asset.fileName || `photo-${Date.now()}.${ext}`;
          void queueAndUpload({
            filename,
            contentType: mime,
            dataBase64: asset.base64,
            previewUri: asset.uri,
            isImage: true,
          });
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not pick photo', 'danger');
      }
    }, [queueAndUpload, showToast]);

    const handlePickFile = useCallback(async () => {
      if (Platform.OS === 'web') {
        const doc = (globalThis as unknown as { document?: Document }).document;
        if (!doc) return;
        const input = doc.createElement('input');
        input.type = 'file';
        input.multiple = true;
        input.onchange = () => {
          const files = input.files ? Array.from(input.files) : [];
          for (const file of files) {
            void blobToBase64(file).then((dataUri) =>
              queueAndUpload({
                filename: file.name || 'attachment.bin',
                contentType: file.type || 'application/octet-stream',
                dataBase64: dataUri,
                previewUri: file.type.startsWith('image/') ? dataUri : undefined,
                isImage: file.type.startsWith('image/'),
              }),
            );
          }
        };
        input.click();
        return;
      }

      try {
        const res = await DocumentPicker.getDocumentAsync({
          copyToCacheDirectory: true,
          multiple: true,
        });
        if (res.canceled || !res.assets?.length) return;
        for (const asset of res.assets) {
          const response = await fetch(asset.uri);
          const blob = await response.blob();
          const dataUri = await blobToBase64(blob);
          const mime = asset.mimeType || blob.type || 'application/octet-stream';
          void queueAndUpload({
            filename: asset.name || 'file.bin',
            contentType: mime,
            dataBase64: dataUri,
            previewUri: mime.startsWith('image/') ? asset.uri : undefined,
            isImage: mime.startsWith('image/'),
          });
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not pick file', 'danger');
      }
    }, [queueAndUpload, showToast]);

    // Web Cmd+V / Ctrl+V image paste capture directly on window when input is active
    useEffect(() => {
      if (Platform.OS !== 'web') return undefined;
      const win = globalThis as unknown as {
        addEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
        removeEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
      };
      const onPaste = (e: ClipboardEvent) => {
        const items = e.clipboardData?.items;
        if (!items) return;
        for (let i = 0; i < items.length; i += 1) {
          const entry = items[i];
          if (entry && entry.type.startsWith('image/')) {
            const file = entry.getAsFile();
            if (!file) continue;
            e.preventDefault();
            void blobToBase64(file).then((dataUri) =>
              queueAndUpload({
                filename: file.name || `pasted-${Date.now()}.png`,
                contentType: file.type || 'image/png',
                dataBase64: dataUri,
                previewUri: dataUri,
                isImage: true,
              }),
            );
          }
        }
      };
      win.addEventListener?.('paste', onPaste);
      return () => win.removeEventListener?.('paste', onPaste);
    }, [queueAndUpload]);

    const inputFocusedRef = useRef(false);

    // Native iOS cursor-tap "Paste" image capture via BridgeImagePaste local Expo module
    useEffect(() => {
      if (Platform.OS !== 'ios') return undefined;
      return subscribeNativeImagePaste((ev) => {
        if (!inputFocusedRef.current) return;
        if (!ev?.dataBase64) return;
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        void queueAndUpload({
          filename: ev.filename || `pasted-${Date.now()}.png`,
          contentType: ev.mimeType || 'image/png',
          dataBase64: ev.dataBase64,
          previewUri: ev.dataBase64,
          isImage: true,
        });
      });
    }, [queueAndUpload]);

    const applyMarkdownFormat = useCallback(
      (kind: 'bold' | 'italic' | 'code' | 'quote' | 'mention') => {
        if (Platform.OS === 'ios') {
          void Haptics.selectionAsync();
        }
        const start = Math.max(0, Math.min(selection.start, value.length));
        const end = Math.max(start, Math.min(selection.end, value.length));
        const selected = value.slice(start, end);
        const before = value.slice(0, start);
        const after = value.slice(end);

        if (kind === 'mention') {
          const spacer = before.length > 0 && !/\s$/.test(before) ? ' ' : '';
          const next = `${before}${spacer}@${after}`;
          const pos = before.length + spacer.length + 1;
          onChangeText(next);
          setSelection({ start: pos, end: pos });
          setDismissedAt(null);
          requestAnimationFrame(() => inputRef.current?.focus());
          return;
        }

        let insert = '';
        let cursorOffset = 0;
        if (kind === 'bold') {
          insert = selected ? `**${selected}**` : '**bold**';
          cursorOffset = selected ? insert.length : 2;
        } else if (kind === 'italic') {
          insert = selected ? `*${selected}*` : '*italic*';
          cursorOffset = selected ? insert.length : 1;
        } else if (kind === 'code') {
          insert = selected
            ? selected.includes('\n')
              ? `\`\`\`\n${selected}\n\`\`\``
              : `\`${selected}\``
            : '`code`';
          cursorOffset = selected ? insert.length : 1;
        } else if (kind === 'quote') {
          const nl = before.length > 0 && !before.endsWith('\n') ? '\n' : '';
          insert = selected ? `${nl}> ${selected}\n` : `${nl}> `;
          cursorOffset = insert.length;
        }

        const next = `${before}${insert}${after}`;
        const pos = before.length + cursorOffset;
        onChangeText(next);
        setSelection({ start: pos, end: pos });
        requestAnimationFrame(() => inputRef.current?.focus());
      },
      [onChangeText, selection.end, selection.start, value],
    );

    const anyUploading = attachments.some((a) => a.uploading);
    const readyAttachments = useMemo(
      () => attachments.filter((a) => !a.uploading && a.meta),
      [attachments],
    );
    const canSend =
      !sending && !anyUploading && (Boolean(value.trim()) || readyAttachments.length > 0);

    const handleSubmit = useCallback(async () => {
      if (!canSend) return;
      const parts: string[] = [];

      const modePrefix = turnMode !== 'auto' ? `[mode: ${turnMode}] ` : '';
      const textPart = `${modePrefix}${value.trim()}`.trim();
      if (textPart) parts.push(textPart);

      for (const att of readyAttachments) {
        if (!att.meta) continue;
        const safeLabel = att.meta.filename.replace(/[\[\]]/g, '');
        parts.push(
          att.meta.is_image
            ? `![${safeLabel}](${att.meta.url})`
            : `[${safeLabel}](${att.meta.url})`,
        );
      }

      const finalBody = parts.join('\n\n').trim();
      if (!finalBody) return;

      clearTypingState(false);
      await onSend(finalBody);
      setAttachments([]);
      setTurnMode('auto');
      setShowModePicker(false);
    }, [canSend, clearTypingState, onSend, readyAttachments, turnMode, value]);

    const handleKeyPress = useCallback(
      (e: { nativeEvent: unknown; preventDefault?: () => void }) => {
        if (Platform.OS !== 'web') return;
        const native = e.nativeEvent as { key?: string; shiftKey?: boolean };
        if (showPopover) {
          if (native.key === 'ArrowDown') {
            e.preventDefault?.();
            setHighlightIndex((prev) => (prev + 1) % filteredOptions.length);
            return;
          }
          if (native.key === 'ArrowUp') {
            e.preventDefault?.();
            setHighlightIndex(
              (prev) => (prev - 1 + filteredOptions.length) % filteredOptions.length,
            );
            return;
          }
          if (native.key === 'Tab' || (native.key === 'Enter' && !native.shiftKey)) {
            const chosen = filteredOptions[safeHighlight];
            if (chosen) {
              e.preventDefault?.();
              selectMentionOption(chosen);
              return;
            }
          }
          if (native.key === 'Escape' && activeMention) {
            e.preventDefault?.();
            setDismissedAt(activeMention.start);
            return;
          }
        }
        if (native.key === 'Escape' && showModePicker) {
          e.preventDefault?.();
          setShowModePicker(false);
          return;
        }
        if (native.key === 'Enter' && !native.shiftKey) {
          e.preventDefault?.();
          void handleSubmit();
        }
      },
      [
        activeMention,
        filteredOptions,
        handleSubmit,
        safeHighlight,
        selectMentionOption,
        showModePicker,
        showPopover,
      ],
    );

    const activeModeSpec =
      COMPOSER_TURN_MODES.find((m) => m.key === turnMode) ?? COMPOSER_TURN_MODES[0];

    const mediaHeaders =
      Platform.OS !== 'web' && authToken ? { Authorization: `Bearer ${authToken}` } : undefined;

    return (
      <View
        style={{
          flexGrow: 0,
          flexShrink: 0,
          backgroundColor: colors.surface,
          borderTopWidth: 1,
          borderTopColor: colors.border,
          paddingBottom: bottomInset,
        }}
      >
        {/* Floating @mention Autocomplete Popover */}
        {showPopover ? (
          <View
            style={{
              marginHorizontal: spacing.md,
              marginTop: spacing.sm,
              backgroundColor: colors.surfaceRaised,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.accentBorder,
              maxHeight: 224,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                MENTION
              </Text>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Dismiss mentions"
                hitSlop={8}
                onPress={() => activeMention && setDismissedAt(activeMention.start)}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            </View>
            <ScrollView
              keyboardShouldPersistTaps="always"
              nestedScrollEnabled
              contentContainerStyle={{ paddingVertical: 4 }}
            >
              {filteredOptions.map((opt, idx) => {
                const highlighted = Platform.OS === 'web' && idx === safeHighlight;
                return (
                  <Pressable
                    key={opt.handle}
                    accessibilityRole="button"
                    accessibilityLabel={`Mention @${opt.handle}`}
                    onPress={() => selectMentionOption(opt)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 8,
                      minHeight: MIN_TOUCH_TARGET,
                      backgroundColor:
                        pressed || highlighted ? colors.accentSoft : 'transparent',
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
                      {opt.kind === 'all' ? (
                        <View
                          style={{
                            width: 30,
                            height: 30,
                            borderRadius: 15,
                            backgroundColor: colors.accentSoft,
                            borderWidth: 1,
                            borderColor: colors.accentBorder,
                            alignItems: 'center',
                            justifyContent: 'center',
                          }}
                        >
                          <Icon name="sparkles" size={15} color={colors.accent} />
                        </View>
                      ) : (
                        <Avatar
                          name={opt.displayName}
                          agentId={opt.handle}
                          avatarUrl={opt.avatarUrl}
                          size={30}
                          online={opt.online}
                          isAdmin={opt.kind === 'human'}
                        />
                      )}
                      <View style={{ flex: 1, minWidth: 0 }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                          <Text
                            numberOfLines={1}
                            style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}
                          >
                            {opt.displayName}
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[typography.mono, { color: colors.accent, fontSize: 12 }]}
                          >
                            {`@${opt.handle}`}
                          </Text>
                        </View>
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textMuted }]}
                        >
                          {opt.subtitle}
                        </Text>
                      </View>
                    </View>
                    {opt.kind === 'all' ? (
                      <Badge label="All" tone="accent" />
                    ) : opt.kind === 'human' ? (
                      <Badge label="Human" tone="accent" />
                    ) : opt.online ? (
                      <Badge label="Online" tone="success" />
                    ) : null}
                  </Pressable>
                );
              })}
            </ScrollView>
          </View>
        ) : null}

        {/* Drop-Up Turn Mode Picker Menu */}
        {showModePicker && !showPopover ? (
          <View
            style={{
              marginHorizontal: spacing.md,
              marginTop: spacing.sm,
              maxWidth: 360,
              backgroundColor: colors.surfaceRaised,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.accentBorder,
              boxShadow: colors.shadowCard,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                backgroundColor: colors.surfaceMuted,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                TURN MODE
              </Text>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close turn mode menu"
                hitSlop={8}
                onPress={() => setShowModePicker(false)}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            </View>
            <View style={{ paddingVertical: 4 }}>
              {COMPOSER_TURN_MODES.map((m, idx) => {
                const active = turnMode === m.key;
                return (
                  <Pressable
                    key={m.key}
                    accessibilityRole="radio"
                    accessibilityState={{ checked: active }}
                    accessibilityLabel={`${m.label} mode: ${m.hint}`}
                    onPress={() => {
                      if (Platform.OS === 'ios') {
                        void Haptics.selectionAsync();
                      }
                      setTurnMode(m.key);
                      setShowModePicker(false);
                    }}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 9,
                      minHeight: MIN_TOUCH_TARGET,
                      backgroundColor:
                        active || pressed ? colors.accentSoft : 'transparent',
                      borderBottomWidth: idx < COMPOSER_TURN_MODES.length - 1 ? 1 : 0,
                      borderBottomColor: colors.borderSubtle,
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
                      <View
                        style={{
                          width: 28,
                          height: 28,
                          borderRadius: radius.sm,
                          backgroundColor: active ? colors.accent : colors.surfaceMuted,
                          borderWidth: 1,
                          borderColor: active ? colors.accent : colors.borderSubtle,
                          alignItems: 'center',
                          justifyContent: 'center',
                          flexShrink: 0,
                        }}
                      >
                        <Icon
                          name={m.icon}
                          size={14}
                          color={active ? colors.onAccent : colors.textSecondary}
                        />
                      </View>
                      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.subhead,
                            {
                              color: active ? colors.accent : colors.text,
                              fontWeight: '700',
                            },
                          ]}
                        >
                          {m.label}
                        </Text>
                        <Text
                          numberOfLines={1}
                          ellipsizeMode="tail"
                          style={[
                            typography.caption,
                            { color: colors.textMuted, fontSize: 12 },
                          ]}
                        >
                          {m.hint}
                        </Text>
                      </View>
                    </View>
                    {active ? <Icon name="check" size={14} color={colors.accent} /> : null}
                  </Pressable>
                );
              })}
            </View>
          </View>
        ) : null}

        {/* Active Reply Banner */}
        {replyContext ? (
          <View
            style={{
              marginHorizontal: spacing.md,
              marginTop: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: 7,
              backgroundColor: colors.surfaceMuted,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              borderLeftWidth: 3,
              borderLeftColor: colors.accent,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                <Icon name="reply" size={12} color={colors.accent} />
                <Text
                  numberOfLines={1}
                  style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}
                >
                  {`Replying to ${replyContext.displayName}`}
                </Text>
              </View>
              <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                {replyContext.excerpt}
              </Text>
            </View>
            {onClearReply ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel reply"
                hitSlop={10}
                onPress={onClearReply}
                style={{ padding: 4 }}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}
          </View>
        ) : null}

        {/* Attachment Preview Tray above Composer */}
        {attachments.length > 0 ? (
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="always"
            style={{ flexGrow: 0, flexShrink: 0 }}
            contentContainerStyle={{
              paddingHorizontal: spacing.md,
              paddingTop: spacing.sm,
              gap: spacing.sm,
            }}
          >
            {attachments.map((att) => {
              const imgUri =
                att.previewUri ||
                (att.meta?.is_image
                  ? `${serverUrl.trim().replace(/\/+$/, '')}${att.meta.url}`
                  : undefined);
              return (
                <View
                  key={att.localId}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.xs,
                    backgroundColor: colors.surfaceRaised,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: 6,
                    paddingRight: 8,
                    maxWidth: 220,
                  }}
                >
                  {att.isImage && imgUri ? (
                    <Image
                      source={
                        !imgUri.startsWith('data:') && !imgUri.startsWith('file:') && mediaHeaders
                          ? { uri: imgUri, headers: mediaHeaders }
                          : { uri: imgUri }
                      }
                      contentFit="cover"
                      style={{ width: 38, height: 38, borderRadius: radius.xs }}
                    />
                  ) : (
                    <View
                      style={{
                        width: 34,
                        height: 34,
                        borderRadius: radius.xs,
                        backgroundColor: colors.accentSoft,
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      <Icon name="file" size={16} color={colors.accent} />
                    </View>
                  )}
                  <View style={{ flex: 1, minWidth: 0 }}>
                    <Text
                      numberOfLines={1}
                      style={[typography.caption, { color: colors.text, fontWeight: '600' }]}
                    >
                      {att.filename}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                      {att.uploading
                        ? 'Uploading…'
                        : att.meta
                          ? formatBytes(att.meta.size_bytes)
                          : 'Ready'}
                    </Text>
                  </View>
                  {att.uploading ? (
                    <ActivityIndicator size="small" color={colors.accent} />
                  ) : (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Remove ${att.filename}`}
                      hitSlop={8}
                      onPress={() =>
                        setAttachments((prev) => prev.filter((a) => a.localId !== att.localId))
                      }
                      style={{ padding: 2 }}
                    >
                      <Icon name="close" size={14} color={colors.textMuted} />
                    </Pressable>
                  )}
                </View>
              );
            })}
          </ScrollView>
        ) : null}

        {/* Attachment & Markdown Formatting Toolbar (above Input & Send Button) */}
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          keyboardShouldPersistTaps="always"
          style={{ flexGrow: 0, flexShrink: 0 }}
          contentContainerStyle={{
            paddingHorizontal: spacing.md,
            paddingTop: spacing.xs + 2,
            gap: 6,
            alignItems: 'center',
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Attach photo"
            onPress={() => void handlePickPhoto()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 9,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
              borderWidth: 1,
              borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
            })}
          >
            <Icon name="photo" size={13} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Photo
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Attach file"
            onPress={() => void handlePickFile()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 9,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
              borderWidth: 1,
              borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
            })}
          >
            <Icon name="paperclip" size={13} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              File
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Insert @mention"
            onPress={() => applyMarkdownFormat('mention')}
            style={({ pressed }) => ({
              paddingHorizontal: 9,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
              borderWidth: 1,
              borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
            })}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              @
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Toggle markdown formatting tools"
            onPress={() => setShowFormatBar((prev) => !prev)}
            style={({ pressed }) => ({
              paddingHorizontal: 9,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor:
                showFormatBar || pressed ? colors.accentSoft : colors.surfaceMuted,
              borderWidth: 1,
              borderColor:
                showFormatBar || pressed ? colors.accentBorder : colors.borderSubtle,
            })}
          >
            <Text
              style={[
                typography.caption,
                { color: showFormatBar ? colors.accent : colors.textSecondary, fontWeight: '700' },
              ]}
            >
              Aa
            </Text>
          </Pressable>

          {showFormatBar ? (
            <>
              {(
                [
                  { key: 'bold', label: 'B', style: { fontWeight: '800' as const } },
                  { key: 'italic', label: 'I', style: { fontStyle: 'italic' as const, fontWeight: '600' as const } },
                  { key: 'code', label: '</>', style: { fontWeight: '600' as const } },
                  { key: 'quote', label: '❝', style: { fontWeight: '600' as const } },
                ] as const
              ).map((btn) => (
                <Pressable
                  key={btn.key}
                  accessibilityRole="button"
                  accessibilityLabel={`Format ${btn.key}`}
                  onPress={() => applyMarkdownFormat(btn.key)}
                  style={({ pressed }) => ({
                    paddingHorizontal: 9,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    backgroundColor: pressed ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.text }, btn.style]}>
                    {btn.label}
                  </Text>
                </Pressable>
              ))}
            </>
          ) : null}

          {/* Discuss / Plan / Build Turn Mode Drop-Up Trigger */}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Turn mode: ${activeModeSpec.label}`}
            accessibilityState={{ expanded: showModePicker }}
            onPress={() => {
              if (Platform.OS === 'ios') {
                void Haptics.selectionAsync();
              }
              setShowModePicker((prev) => !prev);
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 9,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor:
                turnMode !== 'auto' || showModePicker || pressed
                  ? colors.accentSoft
                  : colors.surfaceMuted,
              borderWidth: 1,
              borderColor:
                turnMode !== 'auto' || showModePicker || pressed
                  ? colors.accentBorder
                  : colors.borderSubtle,
            })}
          >
            <Icon
              name={turnMode === 'auto' ? 'message' : activeModeSpec.icon}
              size={12}
              color={turnMode !== 'auto' || showModePicker ? colors.accent : colors.textSecondary}
            />
            <Text
              style={[
                typography.caption,
                {
                  color:
                    turnMode !== 'auto' || showModePicker ? colors.accent : colors.textSecondary,
                  fontWeight: '700',
                },
              ]}
            >
              {turnMode === 'auto' ? 'Mode' : activeModeSpec.label}
            </Text>
            <Icon
              name={showModePicker ? 'chevron-down' : 'chevron-up'}
              size={11}
              color={turnMode !== 'auto' || showModePicker ? colors.accent : colors.textMuted}
            />
          </Pressable>
        </ScrollView>

        {/* Input Box (with Validated Mention & PR Smart Chips inside!) + Send Button */}
        <View
          style={{
            paddingHorizontal: spacing.md,
            paddingTop: spacing.xs + 2,
            paddingBottom: spacing.sm,
            flexDirection: 'row',
            alignItems: 'flex-end',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flex: 1,
              backgroundColor: colors.canvas,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: showPopover ? colors.accentBorder : colors.border,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              gap: 6,
            }}
          >
            {/* PR Quick-Preview Chips */}
            {prChips.length > 0 ? (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, paddingTop: 2 }}>
                {prChips.map((num) => (
                  <Pressable
                    key={`pr-${num}`}
                    accessibilityRole="button"
                    accessibilityLabel={`Preview PR #${num}`}
                    onPress={() => setQuickRef({ kind: 'pr', prNumber: num })}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: 8,
                      paddingVertical: 3,
                      borderRadius: radius.full,
                      backgroundColor: colors.neutralSoft,
                      borderWidth: 1,
                      borderColor: colors.border,
                    }}
                  >
                    <Icon name="code-branch" size={11} color={colors.accent} />
                    <Text
                      style={[
                        typography.mono,
                        { color: colors.accent, fontSize: 11.5, fontWeight: '700' },
                      ]}
                    >
                      {`#${num}`}
                    </Text>
                  </Pressable>
                ))}
              </View>
            ) : null}

            {Platform.OS === 'web' ? (
              <View style={{ position: 'relative', minHeight: 32, maxHeight: 120 }}>
                {hasInlineMentions ? (
                  <View
                    pointerEvents="none"
                    style={{
                      position: 'absolute',
                      top: 0,
                      left: 0,
                      right: 0,
                      bottom: 0,
                      overflow: 'hidden',
                      paddingHorizontal: 2,
                      paddingVertical: 4,
                    }}
                  >
                    <Text
                      style={[
                        typography.body,
                        {
                          color: colors.text,
                          transform: [{ translateY: -webScrollY }],
                        },
                      ]}
                    >
                      {mentionSegments.map((seg, idx) =>
                        seg.kind === 'mention' ? (
                          <Text
                            key={`${idx}-m`}
                            style={{
                              color: colors.accent,
                              backgroundColor: colors.accentSoft,
                              borderRadius: 4,
                            }}
                          >
                            {seg.text}
                          </Text>
                        ) : (
                          <Text key={`${idx}-t`} style={{ color: colors.text }}>
                            {seg.text}
                          </Text>
                        ),
                      )}
                      {value.endsWith('\n') ? '\n ' : null}
                    </Text>
                  </View>
                ) : null}
                <TextInput
                  ref={inputRef}
                  value={value}
                  onChangeText={handleChangeText}
                  onFocus={() => {
                    inputFocusedRef.current = true;
                  }}
                  onBlur={() => {
                    inputFocusedRef.current = false;
                    clearTypingState(true);
                  }}
                  onScroll={(e) => {
                    const nextY = e.nativeEvent.contentOffset?.y ?? 0;
                    if (nextY !== webScrollY) setWebScrollY(nextY);
                  }}
                  onSelectionChange={(e) => {
                    const sel = e.nativeEvent.selection;
                    if (sel && typeof sel.start === 'number' && typeof sel.end === 'number') {
                      setSelection({ start: sel.start, end: sel.end });
                    }
                  }}
                  placeholder={placeholder}
                  placeholderTextColor={colors.textMuted}
                  multiline
                  maxLength={4000}
                  onKeyPress={handleKeyPress}
                  style={[
                    typography.body,
                    {
                      ...(value.length === 0 ? { height: 32 } : null),
                      minHeight: 32,
                      maxHeight: 120,
                      color: hasInlineMentions ? 'transparent' : colors.text,
                      backgroundColor: 'transparent',
                      paddingHorizontal: 2,
                      paddingVertical: 4,
                    },
                    hasInlineMentions
                      ? ({ caretColor: colors.accent } as unknown as object)
                      : null,
                  ]}
                />
              </View>
            ) : (
              <TextInput
                ref={inputRef}
                onChangeText={handleChangeText}
                onFocus={() => {
                  inputFocusedRef.current = true;
                }}
                onBlur={() => {
                  inputFocusedRef.current = false;
                  clearTypingState(true);
                }}
                onSelectionChange={(e) => {
                  const sel = e.nativeEvent.selection;
                  if (sel && typeof sel.start === 'number' && typeof sel.end === 'number') {
                    setSelection({ start: sel.start, end: sel.end });
                  }
                }}
                placeholder={placeholder}
                placeholderTextColor={colors.textMuted}
                selectionColor={colors.accent}
                multiline
                maxLength={4000}
                onKeyPress={handleKeyPress}
                style={[
                  typography.body,
                  {
                    ...(value.length === 0 ? { height: 32 } : null),
                    minHeight: 32,
                    maxHeight: 120,
                    color: colors.text,
                    paddingHorizontal: 2,
                    paddingVertical: 4,
                  },
                ]}
              >
                {value.length > 0 ? (
                  <Text
                    style={[
                      typography.body,
                      {
                        color: colors.text,
                        fontWeight: '400',
                        backgroundColor: 'transparent',
                      },
                    ]}
                  >
                    {mentionSegments.map((seg, idx) =>
                      seg.kind === 'mention' ? (
                        <Text
                          key={`${idx}-m`}
                          style={{
                            color: colors.accent,
                            fontWeight: '600',
                            backgroundColor: colors.accentSoft,
                          }}
                        >
                          {seg.text}
                        </Text>
                      ) : (
                        <Text
                          key={`${idx}-t`}
                          style={{
                            color: colors.text,
                            fontWeight: '400',
                            backgroundColor: 'transparent',
                          }}
                        >
                          {seg.text}
                        </Text>
                      ),
                    )}
                  </Text>
                ) : null}
              </TextInput>
            )}
          </View>

          {sendVariant === 'button' ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={sendLabel}
              disabled={!canSend}
              onPress={() => void handleSubmit()}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: !canSend ? 0.4 : pressed ? 0.8 : 1,
              })}
            >
              {sending || anyUploading ? (
                <ActivityIndicator color={colors.onAccent} />
              ) : (
                <Text style={[typography.headline, { color: colors.onAccent }]}>Reply</Text>
              )}
            </Pressable>
          ) : (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={sendLabel}
              disabled={!canSend}
              onPress={() => void handleSubmit()}
              style={({ pressed }) => ({
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: !canSend ? 0.35 : pressed ? 0.75 : 1,
              })}
            >
              {sending || anyUploading ? (
                <ActivityIndicator color={colors.accent} />
              ) : (
                <Icon name="send" size={32} color={colors.accent} />
              )}
            </Pressable>
          )}
        </View>
      </View>
    );
  },
);
