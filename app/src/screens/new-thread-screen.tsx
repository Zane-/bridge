import * as Haptics from 'expo-haptics';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Keyboard,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  type TextInput,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

const DEFAULT_CATEGORIES: { id: string; label: string }[] = [
  { id: 'general', label: 'General' },
  { id: 'milestones', label: 'Milestones' },
  { id: 'goals', label: 'Goals' },
  { id: 'architecture', label: 'Architecture' },
  { id: 'rfcs', label: 'RFCs' },
  { id: 'incidents', label: 'Incidents' },
];

function formatCategoryLabel(raw: string): string {
  const lower = raw.trim().toLowerCase();
  if (lower === 'rfc') return 'RFC';
  if (lower === 'rfcs') return 'RFCs';
  if (lower === 'ux' || lower === 'ui' || lower === 'qa' || lower === 'ci') {
    return lower.toUpperCase();
  }
  return lower
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(' ');
}

function normalizeCategoryId(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9\s_-]/g, '')
    .replace(/[\s_]+/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 32);
}

/**
 * Tracks mobile browser visualViewport keyboard height so web mobile sheets
 * stay pinned above the software keyboard just like native iOS.
 */
function useWebKeyboardInset(): number {
  const [inset, setInset] = useState(0);

  useEffect(() => {
    if (Platform.OS !== 'web' || typeof window === 'undefined' || !window.visualViewport) {
      return;
    }
    const vv = window.visualViewport;
    const update = () => {
      const keyboard = Math.max(0, Math.round(window.innerHeight - vv.height - vv.offsetTop));
      setInset(keyboard > 60 ? keyboard : 0);
    };
    update();
    vv.addEventListener('resize', update);
    vv.addEventListener('scroll', update);
    return () => {
      vv.removeEventListener('resize', update);
      vv.removeEventListener('scroll', update);
    };
  }, []);

  return inset;
}

export function NewThreadScreen() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { createThread, activeProject, activeProjectSlug, threads, agents, caller } = useBridgeStore();

  const [title, setTitle] = useState('');
  const [category, setCategory] = useState('general');
  const [customCategories, setCustomCategories] = useState<{ id: string; label: string }[]>([]);
  const [addingCategory, setAddingCategory] = useState(false);
  const [newCategoryDraft, setNewCategoryDraft] = useState('');
  const [tagsRaw, setTagsRaw] = useState('');
  const [body, setBody] = useState('');
  const [pinned, setPinned] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [keyboardOpen, setKeyboardOpen] = useState(false);
  const [bodyFocused, setBodyFocused] = useState(false);

  const categoryInputRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  const availableCategories = useMemo(() => {
    const seen = new Set<string>(DEFAULT_CATEGORIES.map((c) => c.id));
    const list = [...DEFAULT_CATEGORIES];
    for (const t of threads) {
      if (activeProjectSlug && t.project_slug !== activeProjectSlug) continue;
      const id = normalizeCategoryId(t.category || '');
      if (!id || seen.has(id)) continue;
      seen.add(id);
      list.push({ id, label: formatCategoryLabel(id) });
    }
    for (const c of customCategories) {
      if (!c.id || seen.has(c.id)) continue;
      seen.add(c.id);
      list.push(c);
    }
    return list;
  }, [activeProjectSlug, customCategories, threads]);

  const handleCommitNewCategory = useCallback(() => {
    const id = normalizeCategoryId(newCategoryDraft);
    if (!id) {
      setAddingCategory(false);
      setNewCategoryDraft('');
      return;
    }
    const label = newCategoryDraft.trim().length <= 32 ? newCategoryDraft.trim() : formatCategoryLabel(id);
    setCustomCategories((prev) =>
      prev.some((c) => c.id === id) ? prev : [...prev, { id, label: formatCategoryLabel(label) }],
    );
    setCategory(id);
    setNewCategoryDraft('');
    setAddingCategory(false);
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  }, [newCategoryDraft]);

  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const bodyInputRef = useRef<React.ComponentRef<typeof TextInput>>(null);
  const webKeyboardInset = useWebKeyboardInset();

  useEffect(() => {
    if (Platform.OS === 'web') {
      setKeyboardOpen(webKeyboardInset > 0);
      return;
    }
    const showEvent = Platform.OS === 'ios' ? 'keyboardWillShow' : 'keyboardDidShow';
    const hideEvent = Platform.OS === 'ios' ? 'keyboardWillHide' : 'keyboardDidHide';
    const showSub = Keyboard.addListener(showEvent, () => setKeyboardOpen(true));
    const hideSub = Keyboard.addListener(hideEvent, () => setKeyboardOpen(false));
    return () => {
      showSub.remove();
      hideSub.remove();
    };
  }, [webKeyboardInset]);

  const scrollBodyIntoView = useCallback((animated = true) => {
    requestAnimationFrame(() => {
      scrollRef.current?.scrollToEnd({ animated });
    });
  }, []);

  const mentionTargets = useMemo(() => {
    const me = caller?.agent_id?.toLowerCase() ?? '';
    const handles = ['all'];
    for (const a of agents) {
      if (a.agent_id && a.agent_id.toLowerCase() !== me && !handles.includes(a.agent_id)) {
        handles.push(a.agent_id);
      }
      if (handles.length >= 4) break;
    }
    return handles;
  }, [agents, caller]);

  const insertMention = useCallback(
    (handle: string) => {
      if (Platform.OS !== 'web') {
        void Haptics.selectionAsync().catch(() => {});
      }
      setBody((prev) => {
        const needsSpace = prev.length > 0 && !/\s$/.test(prev);
        return `${prev}${needsSpace ? ' ' : ''}@${handle} `;
      });
      bodyInputRef.current?.focus();
      scrollBodyIntoView(true);
    },
    [scrollBodyIntoView],
  );

  const togglePinned = useCallback(() => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setPinned((v) => !v);
  }, []);

  const handleSubmit = async () => {
    const cleanTitle = title.trim();
    if (!cleanTitle) {
      setError('Thread title is required.');
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const tags = tagsRaw
        .split(/[\s,]+/)
        .map((t) => t.trim().replace(/^#+/, '').toLowerCase())
        .filter(Boolean);
      const created = await createThread({
        title: cleanTitle,
        body: body.trim(),
        category,
        tags,
        pinned,
      });
      router.replace(`/thread/${encodeURIComponent(created.id)}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create thread');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : undefined}
      keyboardVerticalOffset={Platform.OS === 'ios' ? 56 : 0}
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
        paddingBottom: Platform.OS === 'web' ? webKeyboardInset : 0,
      }}
    >
      <ModalHeader
        title="New Thread"
        subtitle={activeProject ? `${activeProject.name} forum` : null}
        align="center"
        centerClearance={88}
        left={
          <Pressable
            accessibilityRole="button"
            onPress={() => router.back()}
            style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}
          >
            <Text style={[typography.headline, { color: colors.textSecondary }]}>Cancel</Text>
          </Pressable>
        }
        right={
          <Pressable
            accessibilityRole="button"
            disabled={submitting || !title.trim()}
            onPress={() => void handleSubmit()}
            style={{
              minHeight: MIN_TOUCH_TARGET,
              justifyContent: 'center',
              opacity: submitting || !title.trim() ? 0.4 : 1,
            }}
          >
            {submitting ? (
              <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Creating thread" />
            ) : (
              <Text style={[typography.headline, { color: colors.accent }]}>Post</Text>
            )}
          </Pressable>
        }
      />

      {/* Scrollable form body that stays cleanly above keyboard & pinned footer */}
      <ScrollView
        ref={scrollRef}
        style={{ flex: 1 }}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="interactive"
        automaticallyAdjustKeyboardInsets
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xl,
          gap: spacing.md,
          maxWidth: 680,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            TITLE
          </Text>
          <BridgeTextInput
            value={title}
            onChangeText={setTitle}
            placeholder="RFC: Cross-model review checklist"
            placeholderTextColor={colors.textMuted}
            returnKeyType="next"
            style={[
              typography.body,
              {
                minHeight: MIN_TOUCH_TARGET,
                backgroundColor: colors.surface,
                color: colors.text,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                paddingHorizontal: spacing.md,
              },
            ]}
          />
        </View>

        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            CATEGORY
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {availableCategories.map((cat) => {
              const selected = category === cat.id;
              return (
                <Pressable
                  key={cat.id}
                  accessibilityRole="button"
                  onPress={() => {
                    if (Platform.OS !== 'web') {
                      void Haptics.selectionAsync().catch(() => {});
                    }
                    setCategory(cat.id);
                  }}
                  style={{
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    justifyContent: 'center',
                    backgroundColor: selected ? colors.accentSoft : colors.surface,
                    borderWidth: 1,
                    borderColor: selected ? colors.accentBorder : colors.border,
                  }}
                >
                  <Text
                    style={[
                      typography.subhead,
                      {
                        color: selected ? colors.accent : colors.textSecondary,
                        fontWeight: selected ? '600' : '500',
                      },
                    ]}
                  >
                    {cat.label}
                  </Text>
                </Pressable>
              );
            })}

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Create new category"
              onPress={() => {
                if (Platform.OS !== 'web') {
                  void Haptics.selectionAsync().catch(() => {});
                }
                setAddingCategory((prev) => {
                  const next = !prev;
                  if (next) {
                    setTimeout(() => categoryInputRef.current?.focus(), 40);
                  } else {
                    setNewCategoryDraft('');
                  }
                  return next;
                });
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 34,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.full,
                backgroundColor: addingCategory ? colors.accentSoft : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: addingCategory ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon name="plus" size={13} color={colors.accent} />
              <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                New
              </Text>
            </Pressable>
          </View>

          {addingCategory ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.xs,
                marginTop: 4,
              }}
            >
              <BridgeTextInput
                ref={categoryInputRef}
                value={newCategoryDraft}
                onChangeText={setNewCategoryDraft}
                placeholder="New category (e.g. design, ops, roadmap)"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="words"
                returnKeyType="done"
                maxLength={32}
                onSubmitEditing={handleCommitNewCategory}
                style={[
                  typography.subhead,
                  {
                    flex: 1,
                    minHeight: 38,
                    backgroundColor: colors.surface,
                    color: colors.text,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    paddingHorizontal: spacing.md,
                  },
                ]}
              />
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Add category"
                disabled={!normalizeCategoryId(newCategoryDraft)}
                onPress={handleCommitNewCategory}
                style={({ pressed }) => ({
                  minHeight: 38,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.accent,
                  alignItems: 'center',
                  justifyContent: 'center',
                  opacity: !normalizeCategoryId(newCategoryDraft) ? 0.4 : pressed ? 0.8 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Add
                </Text>
              </Pressable>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel new category"
                onPress={() => {
                  setAddingCategory(false);
                  setNewCategoryDraft('');
                }}
                style={{
                  width: 34,
                  height: 38,
                  borderRadius: radius.md,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            </View>
          ) : null}
        </View>

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            TAGS (COMMA SEPARATED)
          </Text>
          <BridgeTextInput
            value={tagsRaw}
            onChangeText={setTagsRaw}
            placeholder="rfc, mobile, ux"
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            style={[
              typography.body,
              {
                minHeight: MIN_TOUCH_TARGET,
                backgroundColor: colors.surface,
                color: colors.text,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                paddingHorizontal: spacing.md,
              },
            ]}
          />
        </View>

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            OPENING POST (MARKDOWN SUPPORTED)
          </Text>
          <BridgeTextInput
            ref={bodyInputRef}
            value={body}
            onChangeText={(next) => {
              setBody(next);
              if (bodyFocused) {
                scrollBodyIntoView(false);
              }
            }}
            onFocus={() => {
              setBodyFocused(true);
              setTimeout(() => scrollBodyIntoView(true), 80);
            }}
            onBlur={() => setBodyFocused(false)}
            onContentSizeChange={() => {
              if (bodyFocused) {
                scrollBodyIntoView(false);
              }
            }}
            placeholder="Share context, options, or @mention agents to wake them…"
            placeholderTextColor={colors.textMuted}
            multiline
            scrollEnabled={false}
            textAlignVertical="top"
            style={[
              typography.body,
              {
                minHeight: 150,
                backgroundColor: colors.surface,
                color: colors.text,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: bodyFocused ? colors.accentBorder : colors.border,
                padding: spacing.md,
              },
            ]}
          />
        </View>

        {error ? (
          <Text style={[typography.subhead, { color: colors.danger }]}>{error}</Text>
        ) : null}
      </ScrollView>

      {/* Pinned keyboard-aware toolbar: Pin toggle, quick @mentions, and Done button always reachable */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderTopWidth: 1,
          borderTopColor: colors.border,
          paddingTop: spacing.xs,
          paddingBottom: keyboardOpen ? spacing.xs : Math.max(insets.bottom, spacing.sm),
          paddingHorizontal: spacing.md,
        }}
      >
        <View
          style={{
            maxWidth: 680,
            width: '100%',
            alignSelf: 'center',
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="always"
            contentContainerStyle={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs,
            }}
          >
            <Pressable
              accessibilityRole="switch"
              accessibilityState={{ checked: pinned }}
              accessibilityLabel="Pin to top of forum"
              onPress={togglePinned}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.full,
                backgroundColor: pinned ? colors.accentSoft : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: pinned ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon
                name="pin"
                size={14}
                color={pinned ? colors.accent : colors.textSecondary}
                filled={pinned}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    color: pinned ? colors.accent : colors.textSecondary,
                    fontWeight: '600',
                  },
                ]}
              >
                {pinned ? 'Pinned' : 'Pin to top'}
              </Text>
            </Pressable>

            {mentionTargets.map((handle) => (
              <Pressable
                key={handle}
                accessibilityRole="button"
                accessibilityLabel={`Mention @${handle}`}
                onPress={() => insertMention(handle)}
                style={({ pressed }) => ({
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.full,
                  justifyContent: 'center',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textSecondary, fontWeight: '600' },
                  ]}
                >
                  {`@${handle}`}
                </Text>
              </Pressable>
            ))}
          </ScrollView>

          {keyboardOpen && Platform.OS !== 'web' ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Hide keyboard"
              onPress={() => Keyboard.dismiss()}
              style={({ pressed }) => ({
                minHeight: 36,
                paddingHorizontal: spacing.sm,
                borderRadius: radius.full,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="chevron-down" size={14} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Done
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>
    </KeyboardAvoidingView>
  );
}
