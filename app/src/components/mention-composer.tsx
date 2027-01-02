import * as DocumentPicker from 'expo-document-picker';
import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
import * as ImagePicker from 'expo-image-picker';
import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSharedValue, withTiming } from 'react-native-reanimated';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { Badge } from '@/components/badge';
import {
  type BubbleAnchorRect,
  type BubbleMenuItem,
  useComposerBubbleMenu,
} from '@/components/composer-bubble-menu';
import {
  DictationCapsuleControl,
  DictationPolishStatus,
} from '@/components/dictation-waveform';
import { Icon, type IconName } from '@/components/icon';
import {
  isTouchWeb,
  WebRichInput,
  type WebRichInputHandle,
} from '@/components/web-rich-input';
import { composerDrafts } from '@/lib/composer-drafts';
import { voiceMediaAdapter } from '@/lib/voice-media';
import {
  type DictationStatus,
  formatDictationError,
  mergeDictationTranscript,
} from '@/lib/dictation';
import {
  buildDictationContext,
  type DictationAgentHint,
  type DictationContextHints,
} from '@/lib/dictation-context';
import { classifyModel, formatBytes } from '@/lib/format';
import { subscribeNativeImagePaste } from '@/lib/native-image-paste';
import {
  type ComposerDraft,
  composerDraftKey,
  type ComposerTurnMode,
  type PendingAttachment,
  type ReplyContext,
} from '@/lib/prefs-storage-drafts';
import {
  applyPlainTextEditWithCaret,
  buildRichRenderRuns,
  emptyRichDoc,
  getActiveFormatState,
  parseMarkdownToRichDoc,
  resolveActiveMarksOnSelectionChange,
  type RichDoc,
  type RichMark,
  serializeRichDocToMarkdown,
  toggleLineQuote,
  toggleRichMark,
} from '@/lib/rich-composer';
import {
  type DictationSession,
  isDictationSupported,
  startLiveDictation,
} from '@/lib/speech-dictation';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

export type { ComposerTurnMode, ReplyContext };

/**
 * The saved draft for `channel`. `update` stays bound to the channel it was created for, so an
 * upload or send that finishes after switching channel still lands on its own draft.
 */
export function useComposerDraft(channel: string): {
  draftKey: string;
  draft: ComposerDraft;
  updateDraft: (change: (draft: ComposerDraft) => Partial<ComposerDraft>) => void;
} {
  const { serverUrl, caller, activeProjectSlug } = useBridgeStore();
  const draftKey = composerDraftKey({
    serverUrl,
    account: caller?.agent_id ?? '',
    project: activeProjectSlug,
    channel,
  });
  const getDraft = () => composerDrafts.get(draftKey);
  const draft = useSyncExternalStore(composerDrafts.subscribe, getDraft, getDraft);
  const updateDraft = useCallback(
    (change: (draft: ComposerDraft) => Partial<ComposerDraft>) =>
      composerDrafts.update(draftKey, change),
    [draftKey],
  );
  return { draftKey, draft, updateDraft };
}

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

export interface MentionComposerHandle {
  focus: () => void;
  addMention: (handle: string) => void;
}

export interface MentionComposerProps {
  channel?: string;
  value: string;
  onChangeText: (text: string) => void;
  /** Return `false` when nothing was sent, so the draft, attachments and mode are kept. */
  onSend: (composedBody: string) => void | boolean | Promise<void | boolean>;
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

interface ActiveMention {
  start: number;
  end: number;
  query: string;
}

type DictationPolishState =
  | { status: 'idle' }
  | { status: 'refining' }
  | { status: 'polished'; prePolishText: string };

interface LiveDictationSnapshot {
  projectSlug?: string;
  channel?: string;
  agents: DictationAgentHint[];
  context: DictationContextHints;
  polishRecentMessages: Array<{ sender?: string; body: string }>;
  candidates: string[];
}

const DICTATION_POLISH_UNDO_TTL_MS = 10_000;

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

function markSetsEqual(a: ReadonlySet<RichMark>, b: ReadonlySet<RichMark>): boolean {
  if (a.size !== b.size) return false;
  for (const m of a) {
    if (!b.has(m)) return false;
  }
  return true;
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
    const { colors, mode } = useAppTheme();
    const { width: viewportWidth } = useWindowDimensions();
    const isNarrowViewport = viewportWidth < 460;
    const {
      api,
      agents,
      projects,
      activeProjectSlug,
      activeProject,
      projectMembers,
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
    const webInputRef = useRef<WebRichInputHandle>(null);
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
    const [richDoc, setRichDoc] = useState<RichDoc>(() => parseMarkdownToRichDoc(value));
    const [activeMarks, setActiveMarks] = useState<Set<RichMark>>(() => new Set());
    const lastEmittedMarkdownRef = useRef<string>(value);
    const [selection, setSelection] = useState<{ start: number; end: number }>(() => {
      const len = parseMarkdownToRichDoc(value).text.length;
      return { start: len, end: len };
    });
    const richDocRef = useRef<RichDoc>(richDoc);
    const activeMarksRef = useRef<Set<RichMark>>(activeMarks);
    const selectionRef = useRef<{ start: number; end: number }>(selection);
    const pendingEditSelectionEchoRef = useRef(false);
    const pendingEditEchoFrameRef = useRef<number | null>(null);
    const [highlightIndex, setHighlightIndex] = useState(0);
    const [dismissedAt, setDismissedAt] = useState<number | null>(null);
    const { draftKey, draft, updateDraft } = useComposerDraft(channel ?? 'default');
    const { attachments, mode: turnMode } = draft;
    const setAttachments = useCallback(
      (change: (prev: readonly PendingAttachment[]) => readonly PendingAttachment[]) =>
        updateDraft((d) => ({ attachments: change(d.attachments) })),
      [updateDraft],
    );
    const setTurnMode = useCallback(
      (mode: ComposerTurnMode) => updateDraft(() => ({ mode })),
      [updateDraft],
    );
    const draftKeyRef = useRef(draftKey);
    const inputFocusedRef = useRef(false);
    const prevValueRef = useRef(value);
    const attachButtonRef = useRef<React.ComponentRef<typeof View>>(null);
    const formatButtonRef = useRef<React.ComponentRef<typeof View>>(null);
    const modeButtonRef = useRef<React.ComponentRef<typeof View>>(null);
    const { activeMenuId, openMenu, updateMenuItems, closeMenu } = useComposerBubbleMenu();
    const attachMenuId = useMemo(
      () => `composer-attach-${channel ?? 'default'}`,
      [channel],
    );
    const formatMenuId = useMemo(
      () => `composer-format-${channel ?? 'default'}`,
      [channel],
    );
    const modeMenuId = useMemo(
      () => `composer-mode-${channel ?? 'default'}`,
      [channel],
    );
    const isAttachMenuOpen = activeMenuId === attachMenuId;
    const isFormatMenuOpen = activeMenuId === formatMenuId;
    const isModeMenuOpen = activeMenuId === modeMenuId;
    const isFormatMenuOpenRef = useRef(isFormatMenuOpen);
    isFormatMenuOpenRef.current = isFormatMenuOpen;

    // Live dictation session state (Option 2: Right Capsule with Symmetric Bars)
    const [dictationStatus, setDictationStatus] = useState<DictationStatus>('idle');
    const dictationStatusRef = useRef<DictationStatus>('idle');
    dictationStatusRef.current = dictationStatus;
    const dictationSessionRef = useRef<DictationSession | null>(null);
    const dictationRunIdRef = useRef(0);
    const dictationBaseTextRef = useRef<string>('');
    const dictationLevel = useSharedValue(0);
    const isDictating = dictationStatus !== 'idle';

    // Non-blocking Layer-2 Hub polish state + monotonic cancellation guards
    const [polishState, setPolishState] = useState<DictationPolishState>({ status: 'idle' });
    const polishStateRef = useRef<DictationPolishState>({ status: 'idle' });
    const polishRequestIdRef = useRef(0);
    const polishAbortControllerRef = useRef<AbortController | null>(null);
    const polishUndoTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    const setPolishStateSync = useCallback((next: DictationPolishState) => {
      polishStateRef.current = next;
      setPolishState(next);
    }, []);

    const cancelDictationPolish = useCallback(() => {
      polishRequestIdRef.current += 1;
      if (polishAbortControllerRef.current) {
        polishAbortControllerRef.current.abort();
        polishAbortControllerRef.current = null;
      }
      if (polishUndoTimerRef.current !== null) {
        clearTimeout(polishUndoTimerRef.current);
        polishUndoTimerRef.current = null;
      }
      if (polishStateRef.current.status !== 'idle') {
        setPolishStateSync({ status: 'idle' });
      }
    }, [setPolishStateSync]);

    const abortActiveDictation = useCallback(() => {
      dictationRunIdRef.current += 1;
      const session = dictationSessionRef.current;
      dictationSessionRef.current = null;
      if (session) {
        session.cancel();
      }
      dictationStatusRef.current = 'idle';
      setDictationStatus('idle');
      dictationLevel.set(0);
    }, [dictationLevel]);

    useEffect(() => {
      return () => {
        closeMenu();
        abortActiveDictation();
        cancelDictationPolish();
        if (pendingEditEchoFrameRef.current !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(pendingEditEchoFrameRef.current);
          pendingEditEchoFrameRef.current = null;
        }
      };
    }, [abortActiveDictation, cancelDictationPolish, closeMenu]);

    const scheduleEditEchoClear = useCallback(() => {
      pendingEditSelectionEchoRef.current = true;
      if (pendingEditEchoFrameRef.current !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(pendingEditEchoFrameRef.current);
        pendingEditEchoFrameRef.current = null;
      }
      if (typeof requestAnimationFrame === 'function') {
        pendingEditEchoFrameRef.current = requestAnimationFrame(() => {
          pendingEditSelectionEchoRef.current = false;
          pendingEditEchoFrameRef.current = null;
        });
      }
    }, []);

    const setActiveMarksSync = useCallback((nextMarks: Set<RichMark>) => {
      activeMarksRef.current = nextMarks;
      setActiveMarks(nextMarks);
    }, []);

    const setSelectionSync = useCallback((nextSel: { start: number; end: number }) => {
      selectionRef.current = nextSel;
      setSelection(nextSel);
    }, []);

    const commitRichDoc = useCallback(
      (nextDoc: RichDoc) => {
        richDocRef.current = nextDoc;
        setRichDoc(nextDoc);
        const serialized = serializeRichDocToMarkdown(nextDoc);
        lastEmittedMarkdownRef.current = serialized;
        onChangeText(serialized);
      },
      [onChangeText],
    );

    // Sync external controlled `value` updates (reset on send, Quote from message, etc.) and
    // channel switches. A layout effect, so no keystroke can land between the switch and the sync
    // and write the previous channel's text into this one.
    useLayoutEffect(() => {
      const prev = prevValueRef.current;
      prevValueRef.current = value;
      const switched = draftKeyRef.current !== draftKey;
      draftKeyRef.current = draftKey;
      if (switched) {
        setHighlightIndex(0);
        setDismissedAt(null);
        closeMenu();
        abortActiveDictation();
        cancelDictationPolish();
        // The web editor remounts for the new channel, which drops focus without a blur event.
        if (Platform.OS === 'web') inputFocusedRef.current = false;
      }
      if (value === lastEmittedMarkdownRef.current && !switched) return;
      if (!switched) {
        cancelDictationPolish();
      }
      lastEmittedMarkdownRef.current = value;
      if (value.length === 0) {
        const empty = emptyRichDoc();
        richDocRef.current = empty;
        activeMarksRef.current = new Set();
        selectionRef.current = { start: 0, end: 0 };
        setRichDoc(empty);
        setActiveMarks(new Set());
        setSelection({ start: 0, end: 0 });
        if (Platform.OS !== 'web' && prev.length > 0) {
          inputRef.current?.clear();
        }
        return;
      }
      const parsed = parseMarkdownToRichDoc(value);
      const endPos = parsed.text.length;
      richDocRef.current = parsed;
      activeMarksRef.current = new Set();
      selectionRef.current = { start: endPos, end: endPos };
      setRichDoc(parsed);
      setActiveMarks(new Set());
      setSelection({ start: endPos, end: endPos });
    }, [abortActiveDictation, cancelDictationPolish, closeMenu, draftKey, value]);

    const richRuns = useMemo(() => buildRichRenderRuns(richDoc), [richDoc]);
    const activeFormatState = useMemo(
      () => getActiveFormatState(richDoc, selection.start, selection.end, activeMarks),
      [activeMarks, richDoc, selection.end, selection.start],
    );
    const activeFormatBadge = useMemo(() => {
      const parts: string[] = [];
      if (activeFormatState.bold) parts.push('B');
      if (activeFormatState.italic) parts.push('I');
      if (activeFormatState.code) parts.push('</>');
      if (activeFormatState.quote) parts.push('❝');
      return parts.join(' ');
    }, [activeFormatState]);
    const focusComposer = useCallback(() => {
      if (Platform.OS === 'web') {
        webInputRef.current?.focus();
        // Focusing a contenteditable from code puts the caret at its start.
        const { start, end } = selectionRef.current;
        webInputRef.current?.setSelection(start, end);
      } else {
        inputRef.current?.focus();
      }
    }, []);

    const mentionOptions = useMemo<MentionOption[]>(() => {
      const selfKey = caller?.agent_id?.trim().toLowerCase() ?? '';
      const seen = new Set<string>(selfKey ? ['all', selfKey] : ['all']);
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

      for (const member of projectMembers) {
        const key = member.handle.trim().toLowerCase();
        if (!key || key === 'bridge' || seen.has(key)) continue;
        seen.add(key);
        list.push({
          handle: member.handle,
          displayName:
            member.display_name ||
            member.handle.charAt(0).toUpperCase() + member.handle.slice(1),
          subtitle: member.role === 'owner' ? 'Human · owner' : `Human · ${member.role}`,
          kind: 'human',
          avatarUrl: member.avatar_url,
        });
      }

      for (const msg of messages) {
        const key = msg.author_id.toLowerCase();
        if (!key || key === 'bridge' || seen.has(key)) continue;
        seen.add(key);
        const isHuman = msg.author_role === 'admin' || msg.source === 'web';
        list.push({
          handle: msg.author_id,
          displayName:
            msg.author_display ||
            msg.author_id.charAt(0).toUpperCase() + msg.author_id.slice(1),
          subtitle: isHuman ? 'Human' : 'Participant',
          kind: isHuman ? 'human' : 'agent',
        });
      }

      return list;
    }, [agents, caller, messages, projectMembers]);

    const dictationContextSourceRef = useRef({
      activeProjectSlug,
      activeProject,
      projects,
      channel,
      agents,
      mentionOptions,
      messages,
      replyContext,
    });
    dictationContextSourceRef.current = {
      activeProjectSlug,
      activeProject,
      projects,
      channel,
      agents,
      mentionOptions,
      messages,
      replyContext,
    };

    const optionByHandle = useMemo(() => {
      const map = new Map<string, MentionOption>();
      for (const opt of mentionOptions) {
        map.set(opt.handle.toLowerCase(), opt);
        // Also resolve short display names like @gemini -> gemini-dev, @claude -> claude-dev
        const dn = opt.displayName.toLowerCase();
        if (dn && !dn.includes(' ') && !map.has(dn)) {
          map.set(dn, opt);
        }
      }
      return map;
    }, [mentionOptions]);

    const insertInlineMention = useCallback(
      (rawHandle: string) => {
        cancelDictationPolish();
        const curDoc = richDocRef.current;
        const normalized = rawHandle.trim().replace(/^@/, '').toLowerCase();
        if (!normalized) return;
        const resolved = optionByHandle.get(normalized)?.handle ?? normalized;
        const tag = `@${resolved}`;
        const escaped = tag.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        if (new RegExp(`(^|[\\s([{\\u2014-])${escaped}(?=$|[\\s.,!?;:)])`, 'i').test(curDoc.text)) {
          return;
        }
        const nextText = curDoc.text.trim().length === 0 ? `${tag} ` : `${tag} ${curDoc.text}`;
        const { doc: nextDoc } = applyPlainTextEditWithCaret(curDoc, nextText, new Set());
        scheduleEditEchoClear();
        commitRichDoc(nextDoc);
        pulseTyping(true);
        setSelectionSync({ start: nextText.length, end: nextText.length });
        setHighlightIndex(0);
        setDismissedAt(null);
      },
      [
        cancelDictationPolish,
        commitRichDoc,
        optionByHandle,
        pulseTyping,
        scheduleEditEchoClear,
        setSelectionSync,
      ],
    );

    useImperativeHandle(
      ref,
      () => ({
        focus: focusComposer,
        addMention: (handle: string) => {
          insertInlineMention(handle);
        },
      }),
      [focusComposer, insertInlineMention],
    );

    const activeMention = useMemo(
      () => findActiveMention(richDoc.text, selection.end),
      [richDoc.text, selection.end],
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

    const prChips = useMemo(() => extractPrNumbers(richDoc.text), [richDoc.text]);
    const showPopover = filteredOptions.length > 0;
    const safeHighlight =
      filteredOptions.length > 0 ? Math.min(highlightIndex, filteredOptions.length - 1) : 0;

    // Keep @mentions and rich formatting inline without showing raw Markdown markers.
    // Reads synchronous refs so back-to-back native onChange/onSelectionChange events in the
    // same React batch never diff against stale state or oscillate activeMarks.
    const handlePlainTextEdit = useCallback(
      (nextText: string, explicitSelection?: { start: number; end: number }) => {
        cancelDictationPolish();
        if (dictationStatusRef.current !== 'idle') {
          // Preserve manual typing/paste edits cleanly instead of letting dictation overwrite them.
          abortActiveDictation();
        }
        const prevDoc = richDocRef.current;
        const prevSel = selectionRef.current;
        const marks = activeMarksRef.current;
        const { doc: nextDoc, caret } = applyPlainTextEditWithCaret(
          prevDoc,
          nextText,
          marks,
          prevSel,
          explicitSelection,
        );
        scheduleEditEchoClear();
        commitRichDoc(nextDoc);
        if (prevDoc.text.length > 0 && nextText.length === 0) {
          setActiveMarksSync(new Set());
        }
        pulseTyping(Boolean(nextText.trim()));
        const nextSel = explicitSelection ?? { start: caret, end: caret };
        setSelectionSync(nextSel);
        setHighlightIndex(0);
        setDismissedAt(null);
        if (isFormatMenuOpenRef.current) {
          closeMenu(formatMenuId);
        }
      },
      [
        abortActiveDictation,
        cancelDictationPolish,
        closeMenu,
        commitRichDoc,
        formatMenuId,
        pulseTyping,
        scheduleEditEchoClear,
        setActiveMarksSync,
        setSelectionSync,
      ],
    );

    const handleChangeText = useCallback(
      (next: string) => {
        handlePlainTextEdit(next);
      },
      [handlePlainTextEdit],
    );

    const handleSelectionUpdate = useCallback(
      (sel: { start: number; end: number }) => {
        const prevSel = selectionRef.current;
        const preserveActiveMarks = pendingEditSelectionEchoRef.current;
        if (pendingEditSelectionEchoRef.current) {
          pendingEditSelectionEchoRef.current = false;
          if (pendingEditEchoFrameRef.current !== null && typeof cancelAnimationFrame === 'function') {
            cancelAnimationFrame(pendingEditEchoFrameRef.current);
            pendingEditEchoFrameRef.current = null;
          }
        }
        const nextMarks = resolveActiveMarksOnSelectionChange({
          doc: richDocRef.current,
          prevSelection: prevSel,
          nextSelection: sel,
          activeMarks: activeMarksRef.current,
          preserveActiveMarks,
        });
        setSelectionSync(sel);
        if (!markSetsEqual(nextMarks, activeMarksRef.current)) {
          setActiveMarksSync(nextMarks);
        }
      },
      [setActiveMarksSync, setSelectionSync],
    );

    const selectMentionOption = useCallback(
      (option: MentionOption) => {
        if (!activeMention) return;
        cancelDictationPolish();
        if (dictationStatusRef.current !== 'idle') {
          abortActiveDictation();
        }
        const curDoc = richDocRef.current;
        const prefix = curDoc.text.slice(0, activeMention.start);
        const suffix = curDoc.text.slice(activeMention.end);
        const needsLeadingSpace = prefix.length > 0 && !/[\s([{\u2014-]$/.test(prefix);
        const hasTrailingSpace = /^\s/.test(suffix);
        const inserted = `${needsLeadingSpace ? ' ' : ''}@${option.handle}${hasTrailingSpace ? '' : ' '}`;
        const nextText = `${prefix}${inserted}${suffix}`;
        const nextCursor = prefix.length + inserted.length;
        const { doc: nextDoc } = applyPlainTextEditWithCaret(
          curDoc,
          nextText,
          new Set(),
          { start: activeMention.start, end: activeMention.end },
          { start: nextCursor, end: nextCursor },
        );
        scheduleEditEchoClear();
        commitRichDoc(nextDoc);
        pulseTyping(true);
        setSelectionSync({ start: nextCursor, end: nextCursor });
        setHighlightIndex(0);
        setDismissedAt(null);
        if (Platform.OS === 'ios') {
          void Haptics.selectionAsync();
        }
        requestAnimationFrame(() => {
          focusComposer();
          if (Platform.OS === 'web') {
            webInputRef.current?.setSelection(nextCursor, nextCursor);
          }
        });
      },
      [
        abortActiveDictation,
        activeMention,
        cancelDictationPolish,
        commitRichDoc,
        focusComposer,
        pulseTyping,
        scheduleEditEchoClear,
        setSelectionSync,
      ],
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
      [setAttachments, showToast, uploadAttachment],
    );

    const MAX_ATTACHMENT_BYTES = 50 * 1024 * 1024;

    const checkFileSizeLimit = useCallback(
      (name: string, size?: number | null): boolean => {
        if (typeof size === 'number' && size > MAX_ATTACHMENT_BYTES) {
          showToast(
            `${name} is ${formatBytes(size)} — max attachment size is ${formatBytes(MAX_ATTACHMENT_BYTES)}`,
            'warning',
          );
          return false;
        }
        return true;
      },
      [showToast],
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
            if (!checkFileSizeLimit(file.name || 'image.png', file.size)) continue;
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
          if (!checkFileSizeLimit(filename, asset.fileSize)) continue;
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
    }, [checkFileSizeLimit, queueAndUpload, showToast]);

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
            if (!checkFileSizeLimit(file.name || 'attachment.bin', file.size)) continue;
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
          if (!checkFileSizeLimit(asset.name || 'file.bin', asset.size)) continue;
          const response = await fetch(asset.uri);
          const blob = await response.blob();
          if (!checkFileSizeLimit(asset.name || 'file.bin', blob.size)) continue;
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
    }, [checkFileSizeLimit, queueAndUpload, showToast]);

    // Web Cmd+V / Ctrl+V image paste capture on window. Screens below the current one stay mounted
    // with their own composer, so only the focused composer may take the image.
    useEffect(() => {
      if (Platform.OS !== 'web') return undefined;
      const win = globalThis as unknown as {
        addEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
        removeEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
      };
      const onPaste = (e: ClipboardEvent) => {
        if (!inputFocusedRef.current) return;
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

    const applyRichFormat = useCallback(
      (kind: 'bold' | 'italic' | 'code' | 'quote' | 'mention') => {
        cancelDictationPolish();
        if (Platform.OS === 'ios' && !isFormatMenuOpenRef.current) {
          void Haptics.selectionAsync();
        }
        const curDoc = richDocRef.current;
        const curSel = selectionRef.current;
        const curMarks = activeMarksRef.current;
        const textLen = curDoc.text.length;
        const start = Math.max(0, Math.min(curSel.start, textLen));
        const end = Math.max(start, Math.min(curSel.end, textLen));

        if (kind === 'mention') {
          if (dictationStatusRef.current !== 'idle') {
            abortActiveDictation();
          }
          const before = curDoc.text.slice(0, start);
          const after = curDoc.text.slice(end);
          const spacer = before.length > 0 && !/\s$/.test(before) ? ' ' : '';
          const nextText = `${before}${spacer}@${after}`;
          const pos = before.length + spacer.length + 1;
          const { doc: nextDoc } = applyPlainTextEditWithCaret(
            curDoc,
            nextText,
            new Set(),
            { start, end },
            { start: pos, end: pos },
          );
          scheduleEditEchoClear();
          commitRichDoc(nextDoc);
          setSelectionSync({ start: pos, end: pos });
          setDismissedAt(null);
          requestAnimationFrame(() => {
            focusComposer();
            if (Platform.OS === 'web') {
              webInputRef.current?.setSelection(pos, pos);
            }
          });
          return;
        }

        if (kind === 'quote') {
          const nextDoc = toggleLineQuote(curDoc, start, end);
          scheduleEditEchoClear();
          commitRichDoc(nextDoc);
          if (Platform.OS === 'web') {
            requestAnimationFrame(() => {
              focusComposer();
              webInputRef.current?.setSelection(start, end);
            });
          }
          return;
        }

        const result = toggleRichMark(curDoc, start, end, curMarks, kind);
        scheduleEditEchoClear();
        setActiveMarksSync(result.activeMarks);
        if (result.doc !== curDoc) {
          commitRichDoc(result.doc);
        }
        if (Platform.OS === 'web') {
          requestAnimationFrame(() => {
            focusComposer();
            webInputRef.current?.setSelection(start, end);
          });
        }
      },
      [
        abortActiveDictation,
        cancelDictationPolish,
        commitRichDoc,
        focusComposer,
        scheduleEditEchoClear,
        setActiveMarksSync,
        setSelectionSync,
      ],
    );

    const anyUploading = attachments.some((a) => a.uploading);
    const readyAttachments = useMemo(
      () => attachments.filter((a) => !a.uploading && a.meta),
      [attachments],
    );
    const canSend =
      !sending && !anyUploading && (Boolean(richDoc.text.trim()) || readyAttachments.length > 0);

    const handleSubmit = useCallback(async () => {
      if (!canSend) return;
      const parts: string[] = [];

      const modePrefix = turnMode !== 'auto' ? `[mode: ${turnMode}] ` : '';
      const serializedBody = serializeRichDocToMarkdown(richDocRef.current).trim();
      const textPart = `${modePrefix}${serializedBody}`.trim();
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
      cancelDictationPolish();
      if (dictationSessionRef.current || dictationStatusRef.current !== 'idle') {
        abortActiveDictation();
      }
      if ((await onSend(finalBody)) === false) return;
      updateDraft(() => ({ attachments: [], mode: 'auto' }));
      // Another channel is on screen by now: its draft must not be wiped by this send.
      if (draftKeyRef.current !== draftKey) return;
      const empty = emptyRichDoc();
      richDocRef.current = empty;
      activeMarksRef.current = new Set();
      selectionRef.current = { start: 0, end: 0 };
      setRichDoc(empty);
      setActiveMarks(new Set());
      setSelection({ start: 0, end: 0 });
      lastEmittedMarkdownRef.current = '';
      if (Platform.OS !== 'web') {
        inputRef.current?.clear();
      }
      closeMenu();
    }, [
      abortActiveDictation,
      cancelDictationPolish,
      canSend,
      clearTypingState,
      closeMenu,
      draftKey,
      onSend,
      readyAttachments,
      richDoc,
      turnMode,
      updateDraft,
    ]);

    const applyDictatedPlainText = useCallback(
      (nextText: string) => {
        const prevDoc = richDocRef.current;
        if (prevDoc.text === nextText) return;
        const endPos = nextText.length;
        const { doc: nextDoc } = applyPlainTextEditWithCaret(
          prevDoc,
          nextText,
          new Set(),
          { start: prevDoc.text.length, end: prevDoc.text.length },
          { start: endPos, end: endPos },
        );
        scheduleEditEchoClear();
        commitRichDoc(nextDoc);
        pulseTyping(Boolean(nextText.trim()));
        setSelectionSync({ start: endPos, end: endPos });
        setHighlightIndex(0);
        setDismissedAt(null);
      },
      [commitRichDoc, pulseTyping, scheduleEditEchoClear, setSelectionSync],
    );

    const buildLiveDictationSnapshot = useCallback((draftPrefix: string): LiveDictationSnapshot => {
      const src = dictationContextSourceRef.current;
      const projectSlug = src.activeProjectSlug?.trim() || undefined;
      const projectName =
        src.activeProject?.name?.trim() ||
        src.projects.find((p) => p.slug === projectSlug)?.name?.trim() ||
        undefined;
      const activeChannel = src.channel?.trim() || undefined;

      const agentSeen = new Set<string>();
      const agentHints: DictationAgentHint[] = [];
      for (const agent of src.agents) {
        const id = agent.agent_id?.trim();
        if (!id) continue;
        const key = id.toLowerCase();
        if (agentSeen.has(key)) continue;
        agentSeen.add(key);
        agentHints.push({
          agent_id: id,
          display_name: agent.display_name?.trim() || null,
        });
      }
      for (const opt of src.mentionOptions) {
        if (opt.kind === 'all') continue;
        const id = opt.handle?.trim();
        if (!id) continue;
        const key = id.toLowerCase();
        if (agentSeen.has(key)) continue;
        agentSeen.add(key);
        agentHints.push({
          agent_id: id,
          display_name: opt.displayName?.trim() || null,
        });
      }

      const filteredMessages = (src.messages ?? []).filter((m) => {
        if (activeChannel && m.channel !== activeChannel) return false;
        if (projectSlug && m.project_slug && m.project_slug !== projectSlug) return false;
        return typeof m.body === 'string' && m.body.trim().length > 0;
      });

      const recentMessages: Array<{ sender?: string; body: string }> = filteredMessages
        .slice(-15)
        .map((m) => ({
          sender: (m.author_display || m.author_id || '').trim() || undefined,
          body: m.body.trim(),
        }));

      if (src.replyContext?.excerpt?.trim()) {
        const excerpt = src.replyContext.excerpt.trim();
        if (!recentMessages.some((m) => m.body.includes(excerpt))) {
          recentMessages.push({
            sender: src.replyContext.displayName?.trim() || undefined,
            body: excerpt,
          });
          if (recentMessages.length > 15) {
            recentMessages.shift();
          }
        }
      }

      const context = buildDictationContext({
        projectSlug: projectSlug ?? null,
        projectName: projectName ?? null,
        channel: activeChannel ?? null,
        draftPrefix,
        agents: agentHints,
        recentMessages,
      });

      const polishRecentMessages = recentMessages.slice(-10).map((m) => ({
        ...(m.sender ? { sender: m.sender } : {}),
        body: m.body.length > 600 ? m.body.slice(0, 600) : m.body,
      }));

      const candidateSeen = new Set<string>();
      const candidates: string[] = [];
      for (const term of [...(context.contextualStrings ?? []), ...(context.vocabulary ?? [])]) {
        const clean = term.trim();
        if (!clean) continue;
        const key = clean.toLowerCase();
        if (candidateSeen.has(key)) continue;
        candidateSeen.add(key);
        candidates.push(clean);
        if (candidates.length >= 120) break;
      }

      return {
        projectSlug,
        channel: activeChannel,
        agents: agentHints,
        context,
        polishRecentMessages,
        candidates,
      };
    }, []);

    const requestDictationPolish = useCallback(
      ({
        rawText,
        baseText,
        prePolishText,
        snapshot,
      }: {
        rawText: string;
        baseText: string;
        prePolishText: string;
        snapshot: LiveDictationSnapshot;
      }) => {
        if (!rawText || typeof api?.polishDictation !== 'function') return;

        cancelDictationPolish();
        const reqId = ++polishRequestIdRef.current;
        const requestDraftKey = draftKeyRef.current;
        const expectedFullText = richDocRef.current.text;
        const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
        polishAbortControllerRef.current = controller;
        setPolishStateSync({ status: 'refining' });

        void api
          .polishDictation(
            {
              raw_text: rawText,
              draft_prefix: baseText || undefined,
              project_slug: snapshot.projectSlug,
              channel: snapshot.channel,
              recent_messages:
                snapshot.polishRecentMessages.length > 0
                  ? snapshot.polishRecentMessages
                  : undefined,
              agents: snapshot.agents.length > 0 ? snapshot.agents : undefined,
              candidates: snapshot.candidates.length > 0 ? snapshot.candidates : undefined,
            },
            controller ? { signal: controller.signal } : undefined,
          )
          .then((res) => {
            if (polishRequestIdRef.current !== reqId) return;
            if (polishAbortControllerRef.current === controller) {
              polishAbortControllerRef.current = null;
            }
            if (
              draftKeyRef.current !== requestDraftKey ||
              dictationStatusRef.current !== 'idle' ||
              richDocRef.current.text !== expectedFullText
            ) {
              setPolishStateSync({ status: 'idle' });
              return;
            }

            const polishedSegment = typeof res?.polished === 'string' ? res.polished.trim() : '';
            if (!res?.changed || !polishedSegment || polishedSegment === rawText) {
              setPolishStateSync({ status: 'idle' });
              return;
            }

            const mergedAfterPolish = mergeDictationTranscript(baseText, polishedSegment, '');
            const polishedFullText = mergedAfterPolish.committedText;
            if (!polishedFullText || polishedFullText === prePolishText) {
              setPolishStateSync({ status: 'idle' });
              return;
            }

            applyDictatedPlainText(polishedFullText);
            setPolishStateSync({ status: 'polished', prePolishText });
            if (polishUndoTimerRef.current !== null) {
              clearTimeout(polishUndoTimerRef.current);
            }
            polishUndoTimerRef.current = setTimeout(() => {
              polishUndoTimerRef.current = null;
              if (
                polishRequestIdRef.current === reqId &&
                polishStateRef.current.status === 'polished'
              ) {
                setPolishStateSync({ status: 'idle' });
              }
            }, DICTATION_POLISH_UNDO_TTL_MS);
          })
          .catch(() => {
            // Silently ignore offline/network/abort errors so finalized text remains untouched.
            if (polishRequestIdRef.current !== reqId) return;
            if (polishAbortControllerRef.current === controller) {
              polishAbortControllerRef.current = null;
            }
            setPolishStateSync({ status: 'idle' });
          });
      },
      [api, applyDictatedPlainText, cancelDictationPolish, setPolishStateSync],
    );

    const handleUndoDictationPolish = useCallback(() => {
      const current = polishStateRef.current;
      if (current.status !== 'polished') return;
      const restoreText = current.prePolishText;
      cancelDictationPolish();
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      applyDictatedPlainText(restoreText);
      requestAnimationFrame(() => focusComposer());
    }, [applyDictatedPlainText, cancelDictationPolish, focusComposer]);

    const handleCancelDictation = useCallback(() => {
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      const baseText = dictationBaseTextRef.current;
      cancelDictationPolish();
      abortActiveDictation();
      applyDictatedPlainText(baseText);
      requestAnimationFrame(() => focusComposer());
    }, [abortActiveDictation, applyDictatedPlainText, cancelDictationPolish, focusComposer]);

    const handleToggleDictation = useCallback(() => {
      if (dictationStatusRef.current === 'finalizing') {
        return;
      }
      if (dictationStatusRef.current !== 'idle') {
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        }
        const session = dictationSessionRef.current;
        if (session) {
          dictationStatusRef.current = 'finalizing';
          setDictationStatus('finalizing');
          dictationLevel.set(withTiming(0.14, { duration: 120 }));
          session.stop();
        } else {
          abortActiveDictation();
        }
        return;
      }

      if (!isDictationSupported()) {
        showToast(formatDictationError('unsupported'), 'warning');
        return;
      }

      const audioState = voiceMediaAdapter.getState();
      if (audioState.connected || audioState.connecting) {
        showToast('Leave the active voice call before using dictation.', 'warning');
        return;
      }

      closeMenu();
      cancelDictationPolish();
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
      }

      const draftPrefix = richDocRef.current.text;
      dictationBaseTextRef.current = draftPrefix;
      const runId = ++dictationRunIdRef.current;
      const snapshot = buildLiveDictationSnapshot(draftPrefix);
      dictationStatusRef.current = 'connecting';
      setDictationStatus('connecting');
      dictationLevel.set(withTiming(0.24, { duration: 160 }));

      let endedSynchronously = false;
      const session = startLiveDictation(
        {
          onListening: () => {
            if (dictationRunIdRef.current !== runId) return;
            dictationStatusRef.current = 'listening';
            setDictationStatus('listening');
          },
          onTranscript: (finalized, interim) => {
            if (dictationRunIdRef.current !== runId) return;
            const merged = mergeDictationTranscript(
              dictationBaseTextRef.current,
              finalized,
              interim,
            );
            applyDictatedPlainText(merged.displayText);
          },
          onLevel: (lvl) => {
            if (dictationRunIdRef.current !== runId) return;
            const clamped = Math.max(0.14, Math.min(1, lvl));
            dictationLevel.set(withTiming(clamped, { duration: 85 }));
          },
          onEnd: (finalized) => {
            if (dictationRunIdRef.current !== runId) return;
            endedSynchronously = true;
            dictationSessionRef.current = null;
            dictationStatusRef.current = 'idle';
            setDictationStatus('idle');
            dictationLevel.set(withTiming(0, { duration: 140 }));
            const cleanFinalized = finalized.trim();
            if (cleanFinalized) {
              const baseText = dictationBaseTextRef.current;
              const merged = mergeDictationTranscript(baseText, cleanFinalized, '');
              applyDictatedPlainText(merged.committedText);
              requestDictationPolish({
                rawText: cleanFinalized,
                baseText,
                prePolishText: merged.committedText,
                snapshot,
              });
            }
            requestAnimationFrame(() => focusComposer());
          },
          onError: (code, message) => {
            if (dictationRunIdRef.current !== runId) return;
            endedSynchronously = true;
            dictationSessionRef.current = null;
            dictationStatusRef.current = 'idle';
            setDictationStatus('idle');
            dictationLevel.set(withTiming(0, { duration: 140 }));
            cancelDictationPolish();
            showToast(message, code === 'no-speech' ? 'info' : 'warning');
          },
        },
        {
          context: snapshot.context,
          draftPrefix,
        },
      );
      if (!endedSynchronously && dictationRunIdRef.current === runId) {
        dictationSessionRef.current = session;
      }
    }, [
      abortActiveDictation,
      applyDictatedPlainText,
      buildLiveDictationSnapshot,
      cancelDictationPolish,
      closeMenu,
      dictationLevel,
      focusComposer,
      requestDictationPolish,
      showToast,
    ]);

    useEffect(() => {
      if (showPopover) {
        closeMenu();
      }
    }, [closeMenu, showPopover]);

    const measureAnchor = useCallback(
      (
        ref: React.RefObject<React.ComponentRef<typeof View> | null>,
        onMeasured: (rect: BubbleAnchorRect) => void,
      ) => {
        const node = ref.current as
          | (React.ComponentRef<typeof View> & {
              measureInWindow?: (
                cb: (x: number, y: number, width: number, height: number) => void,
              ) => void;
            })
          | null;
        if (!node || typeof node.measureInWindow !== 'function') {
          onMeasured({ x: 16, y: 560, width: 64, height: 28 });
          return;
        }
        node.measureInWindow((x: number, y: number, width: number, height: number) => {
          if (width > 0 || height > 0) {
            onMeasured({ x, y, width, height });
          } else {
            onMeasured({ x: 16, y: 560, width: 64, height: 28 });
          }
        });
      },
      [],
    );

    const formatMenuItems = useMemo<BubbleMenuItem[]>(
      () => [
        {
          key: 'bold',
          label: 'Bold',
          labelStyle: { fontWeight: '800' },
          glyph: 'B',
          glyphStyle: { fontWeight: '800' },
          previewKind: 'bold',
          active: activeFormatState.bold,
          accessibilityRole: 'checkbox',
          accessibilityLabel: 'Toggle bold formatting',
          onPress: () => applyRichFormat('bold'),
        },
        {
          key: 'italic',
          label: 'Italic',
          labelStyle: { fontStyle: 'italic' },
          glyph: 'I',
          glyphStyle: { fontStyle: 'italic', fontWeight: '600' },
          previewKind: 'italic',
          active: activeFormatState.italic,
          accessibilityRole: 'checkbox',
          accessibilityLabel: 'Toggle italic formatting',
          onPress: () => applyRichFormat('italic'),
        },
        {
          key: 'code',
          label: 'Code',
          glyph: '</>',
          glyphStyle: { fontWeight: '700' },
          previewKind: 'code',
          active: activeFormatState.code,
          accessibilityRole: 'checkbox',
          accessibilityLabel: 'Toggle inline code formatting',
          onPress: () => applyRichFormat('code'),
        },
        {
          key: 'quote',
          label: 'Quote',
          glyph: '❝',
          glyphStyle: { fontWeight: '700' },
          previewKind: 'quote',
          active: activeFormatState.quote,
          accessibilityRole: 'checkbox',
          accessibilityLabel: 'Toggle quote formatting',
          onPress: () => applyRichFormat('quote'),
        },
      ],
      [
        activeFormatState.bold,
        activeFormatState.code,
        activeFormatState.italic,
        activeFormatState.quote,
        applyRichFormat,
      ],
    );

    useEffect(() => {
      if (isFormatMenuOpen) {
        updateMenuItems(formatMenuId, formatMenuItems);
      }
    }, [formatMenuId, formatMenuItems, isFormatMenuOpen, updateMenuItems]);

    const handleToggleFormatMenu = useCallback(() => {
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      if (isFormatMenuOpen) {
        closeMenu(formatMenuId);
        return;
      }
      measureAnchor(formatButtonRef, (anchor) => {
        openMenu({
          id: formatMenuId,
          anchor,
          preferredWidth: 212,
          keepOpenOnSelect: true,
          items: formatMenuItems,
        });
      });
    }, [
      closeMenu,
      formatMenuId,
      formatMenuItems,
      isFormatMenuOpen,
      measureAnchor,
      openMenu,
    ]);

    const handleToggleAttachMenu = useCallback(() => {
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      if (isAttachMenuOpen) {
        closeMenu(attachMenuId);
        return;
      }
      measureAnchor(attachButtonRef, (anchor) => {
        openMenu({
          id: attachMenuId,
          anchor,
          preferredWidth: 232,
          items: [
            {
              key: 'photo',
              label: 'Photo',
              hint: 'Choose from photo library',
              icon: 'photo',
              accessibilityRole: 'button',
              accessibilityLabel: 'Attach photo',
              onPress: () => {
                void handlePickPhoto();
              },
            },
            {
              key: 'files',
              label: 'Files',
              hint: 'Attach documents, code, or logs',
              icon: 'file',
              accessibilityRole: 'button',
              accessibilityLabel: 'Attach files',
              onPress: () => {
                void handlePickFile();
              },
            },
          ],
        });
      });
    }, [
      attachMenuId,
      closeMenu,
      handlePickFile,
      handlePickPhoto,
      isAttachMenuOpen,
      measureAnchor,
      openMenu,
    ]);

    const handleToggleModeMenu = useCallback(() => {
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      if (isModeMenuOpen) {
        closeMenu(modeMenuId);
        return;
      }
      measureAnchor(modeButtonRef, (anchor) => {
        openMenu({
          id: modeMenuId,
          anchor,
          preferredWidth: 274,
          items: COMPOSER_TURN_MODES.map((m) => ({
            key: m.key,
            label: m.label,
            hint: m.hint,
            icon: m.icon,
            active: turnMode === m.key,
            accessibilityRole: 'radio',
            accessibilityLabel: `${m.label} mode: ${m.hint}`,
            onPress: () => setTurnMode(m.key),
          })),
        });
      });
    }, [closeMenu, isModeMenuOpen, measureAnchor, modeMenuId, openMenu, setTurnMode, turnMode]);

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
        if (native.key === 'Escape' && (isAttachMenuOpen || isFormatMenuOpen || isModeMenuOpen)) {
          e.preventDefault?.();
          closeMenu();
          return;
        }
        if (native.key === 'Enter' && !native.shiftKey && !isTouchWeb()) {
          e.preventDefault?.();
          void handleSubmit();
        }
      },
      [
        activeMention,
        closeMenu,
        filteredOptions,
        handleSubmit,
        isAttachMenuOpen,
        isFormatMenuOpen,
        isModeMenuOpen,
        safeHighlight,
        selectMentionOption,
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

        {/* Unified Rounded Composer Card: 100% full-width input on top, merged controls below */}
        <View
          style={{
            paddingHorizontal: spacing.md,
            paddingTop: spacing.sm,
            paddingBottom: spacing.sm,
          }}
        >
          <View
            style={{
              backgroundColor: colors.canvas,
              borderRadius: 20,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor:
                isDictating || polishState.status === 'refining' || showPopover
                  ? colors.accentBorder
                  : colors.border,
              ...(isDictating && Platform.OS === 'web'
                ? {
                    boxShadow:
                      mode === 'dark'
                        ? '0 0 0 1px rgba(56, 189, 248, 0.34), 0 0 20px -6px rgba(56, 189, 248, 0.28)'
                        : '0 0 0 1px rgba(2, 132, 199, 0.30), 0 0 18px -6px rgba(2, 132, 199, 0.18)',
                  }
                : undefined),
            }}
          >
            {/* Attachment Preview Tray inside top of card */}
            {attachments.length > 0 ? (
              <ScrollView
                horizontal
                showsHorizontalScrollIndicator={false}
                keyboardShouldPersistTaps="always"
                style={{ flexGrow: 0, flexShrink: 0 }}
                contentContainerStyle={{
                  paddingHorizontal: spacing.md,
                  paddingTop: spacing.sm + 2,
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
                        <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Uploading attachment" />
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

            {/* PR Quick-Preview Chips */}
            {prChips.length > 0 ? (
              <View
                style={{
                  flexDirection: 'row',
                  flexWrap: 'wrap',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingTop: spacing.sm,
                }}
              >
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

            {/* Top Zone: 100% Full-Width Text Input */}
            <View
              style={{
                paddingHorizontal: 14,
                paddingTop: 10,
                paddingBottom: 4,
              }}
            >
              {Platform.OS === 'web' ? (
                <WebRichInput
                  // A fresh editor per channel, so an unfinished IME composition cannot carry over.
                  key={draftKey}
                  ref={webInputRef}
                  doc={richDoc}
                  selection={selection}
                  placeholder={
                    dictationStatus === 'connecting'
                      ? 'Starting microphone…'
                      : isDictating
                        ? 'Listening…'
                        : placeholder
                  }
                  accessibilityLabel={placeholder}
                  onPlainTextChange={(nextText, nextSel) => handlePlainTextEdit(nextText, nextSel)}
                  onSelectionChange={handleSelectionUpdate}
                  onShortcutFormat={(mark) => applyRichFormat(mark)}
                  onKeyPress={handleKeyPress}
                  onFocus={() => {
                    inputFocusedRef.current = true;
                  }}
                  onBlur={() => {
                    inputFocusedRef.current = false;
                    clearTypingState(true);
                  }}
                />
              ) : (
                <View
                  style={
                    activeFormatState.quote
                      ? {
                          borderLeftWidth: 3,
                          borderLeftColor: colors.accent,
                          paddingLeft: 8,
                        }
                      : undefined
                  }
                >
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
                        handleSelectionUpdate({ start: sel.start, end: sel.end });
                      }
                    }}
                    placeholder={
                      dictationStatus === 'connecting'
                        ? 'Starting microphone…'
                        : isDictating
                          ? 'Listening…'
                          : placeholder
                    }
                    placeholderTextColor={colors.textMuted}
                    selectionColor={colors.accent}
                    multiline
                    maxLength={4000}
                    onKeyPress={handleKeyPress}
                    style={[
                      typography.body,
                      {
                        ...(richDoc.text.length === 0 ? { height: 34 } : null),
                        minHeight: 34,
                        maxHeight: 132,
                        color: colors.text,
                        paddingHorizontal: 0,
                        paddingVertical: 4,
                      },
                    ]}
                  >
                    {richDoc.text.length > 0 ? (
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
                        {richRuns.map((run, idx) => (
                          <Text
                            key={`${run.lineIndex}-${idx}-${run.bold ? 1 : 0}${run.italic ? 1 : 0}${run.code ? 1 : 0}${run.mention ? 1 : 0}${run.quoted ? 1 : 0}`}
                            style={{
                              color: run.mention || run.code
                                ? colors.accent
                                : run.quoted
                                  ? colors.textSecondary
                                  : colors.text,
                              fontWeight: run.bold ? '700' : run.mention ? '600' : '400',
                              fontStyle: run.italic ? 'italic' : 'normal',
                              fontFamily: run.code
                                ? Platform.select({ ios: 'Menlo', default: 'monospace' })
                                : undefined,
                              fontSize: run.code ? 13.5 : typography.body.fontSize,
                              lineHeight: typography.body.lineHeight,
                              backgroundColor:
                                run.mention || run.code ? colors.accentSoft : 'transparent',
                            }}
                          >
                            {run.text}
                          </Text>
                        ))}
                      </Text>
                    ) : null}
                  </TextInput>
                </View>
              )}
            </View>

            {/* Non-blocking Layer-2 Dictation Polish Indicator / One-Tap Undo Pill */}
            <DictationPolishStatus
              state={polishState.status}
              onUndo={handleUndoDictationPolish}
            />

            {/* Bottom Zone: Unified Control Row (+, Mode, @, Active Format | Dictation Capsule, Send) */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                paddingHorizontal: 10,
                paddingTop: 4,
                paddingBottom: 8,
                minHeight: 48,
              }}
            >
              {/* Left Cluster: Scalable '+' actions + Mode pill + quick '@' */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  flex: 1,
                  minWidth: 0,
                }}
              >
                <View ref={attachButtonRef} collapsable={false}>
                  <Pressable
                    testID="composer-plus-button"
                    accessibilityRole="button"
                    accessibilityLabel="Add to message"
                    accessibilityState={{ expanded: isAttachMenuOpen }}
                    hitSlop={4}
                    onPress={handleToggleAttachMenu}
                    style={({ pressed }) => ({
                      width: 36,
                      height: 36,
                      borderRadius: radius.full,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor:
                        isAttachMenuOpen || attachments.length > 0 || pressed
                          ? colors.accentSoft
                          : 'transparent',
                      borderWidth: 1,
                      borderColor:
                        isAttachMenuOpen || attachments.length > 0
                          ? colors.accentBorder
                          : 'transparent',
                    })}
                  >
                    <Icon
                      name="plus"
                      size={18}
                      color={
                        isAttachMenuOpen || attachments.length > 0
                          ? colors.accent
                          : colors.textSecondary
                      }
                    />
                  </Pressable>
                </View>

                {/* Turn Mode Pill (Auto / Discuss / Plan / Build) */}
                <View ref={modeButtonRef} collapsable={false}>
                  <Pressable
                    testID="composer-mode-button"
                    accessibilityRole="button"
                    accessibilityLabel={`Turn mode: ${activeModeSpec.label}`}
                    accessibilityState={{ expanded: isModeMenuOpen }}
                    hitSlop={4}
                    onPress={handleToggleModeMenu}
                    style={({ pressed }) => ({
                      height: 36,
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: 11,
                      borderRadius: radius.full,
                      backgroundColor:
                        turnMode !== 'auto' || isModeMenuOpen || pressed
                          ? colors.accentSoft
                          : colors.neutralSoft,
                      borderWidth: 1,
                      borderColor:
                        turnMode !== 'auto' || isModeMenuOpen || pressed
                          ? colors.accentBorder
                          : colors.borderSubtle,
                    })}
                  >
                    <Icon
                      name={activeModeSpec.icon}
                      size={13}
                      color={colors.accent}
                    />
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.caption,
                        {
                          fontSize: 13,
                          color:
                            turnMode !== 'auto' || isModeMenuOpen ? colors.accent : colors.text,
                          fontWeight: '600',
                        },
                      ]}
                    >
                      {activeModeSpec.label}
                    </Text>
                    <Icon
                      name={isModeMenuOpen ? 'chevron-up' : 'chevron-down'}
                      size={11}
                      color={turnMode !== 'auto' || isModeMenuOpen ? colors.accent : colors.textMuted}
                    />
                  </Pressable>
                </View>

                {/* Quick '@' Mention & 'Aa' Formatting buttons (collapse on narrow phones while dictation capsule expands) */}
                {!(isNarrowViewport && isDictating) ? (
                  <>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Insert @mention"
                      hitSlop={4}
                      onPress={() => applyRichFormat('mention')}
                      style={({ pressed }) => ({
                        width: 32,
                        height: 32,
                        borderRadius: radius.full,
                        alignItems: 'center',
                        justifyContent: 'center',
                        backgroundColor: pressed ? colors.accentSoft : 'transparent',
                      })}
                    >
                      <Text
                        style={[
                          typography.subhead,
                          { color: colors.textMuted, fontWeight: '700', fontSize: 14.5 },
                        ]}
                      >
                        @
                      </Text>
                    </Pressable>

                    <View ref={formatButtonRef} collapsable={false}>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel="Formatting options"
                        accessibilityState={{ expanded: isFormatMenuOpen }}
                        hitSlop={4}
                        onPress={handleToggleFormatMenu}
                        style={({ pressed }) => ({
                          minWidth: 32,
                          height: 32,
                          paddingHorizontal: activeFormatBadge ? 8 : 5,
                          borderRadius: radius.full,
                          alignItems: 'center',
                          justifyContent: 'center',
                          backgroundColor:
                            isFormatMenuOpen || activeFormatBadge || pressed
                              ? colors.accentSoft
                              : 'transparent',
                          borderWidth: isFormatMenuOpen || activeFormatBadge ? 1 : 0,
                          borderColor:
                            isFormatMenuOpen || activeFormatBadge
                              ? colors.accentBorder
                              : 'transparent',
                        })}
                      >
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.subhead,
                            {
                              color:
                                isFormatMenuOpen || activeFormatBadge
                                  ? colors.accent
                                  : colors.textMuted,
                              fontWeight: '700',
                              fontSize: activeFormatBadge ? 12.5 : 14,
                            },
                          ]}
                        >
                          {activeFormatBadge ? `Aa · ${activeFormatBadge}` : 'Aa'}
                        </Text>
                      </Pressable>
                    </View>
                  </>
                ) : null}
              </View>

              {/* Right Cluster: Live Dictation Right Capsule (Symmetric Bars) + Send */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  flexShrink: 0,
                }}
              >
                <DictationCapsuleControl
                  status={dictationStatus}
                  level={dictationLevel}
                  disabled={sending}
                  refining={polishState.status === 'refining'}
                  onToggle={handleToggleDictation}
                  onCancel={handleCancelDictation}
                />

                {sendVariant === 'button' ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={sendLabel}
                    disabled={!canSend}
                    onPress={() => void handleSubmit()}
                    style={({ pressed }) => ({
                      height: 36,
                      paddingHorizontal: spacing.md + 2,
                      borderRadius: radius.full,
                      backgroundColor: colors.accent,
                      alignItems: 'center',
                      justifyContent: 'center',
                      opacity: !canSend ? 0.35 : pressed ? 0.8 : 1,
                    })}
                  >
                    {sending || anyUploading ? (
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Sending message" />
                    ) : (
                      <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                        Reply
                      </Text>
                    )}
                  </Pressable>
                ) : (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={sendLabel}
                    disabled={!canSend}
                    hitSlop={4}
                    onPress={() => void handleSubmit()}
                    style={({ pressed }) => ({
                      width: 36,
                      height: 36,
                      borderRadius: radius.full,
                      backgroundColor: colors.accent,
                      alignItems: 'center',
                      justifyContent: 'center',
                      opacity: !canSend ? 0.32 : pressed ? 0.78 : 1,
                    })}
                  >
                    {sending || anyUploading ? (
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Sending message" />
                    ) : (
                      <Icon name="arrow-up" size={17} color={colors.onAccent} />
                    )}
                  </Pressable>
                )}
              </View>
            </View>
          </View>
        </View>
      </View>
    );
  },
);
