import * as Haptics from 'expo-haptics';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Keyboard,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

const CATEGORIES: { id: string; label: string }[] = [
  { id: 'general', label: 'General' },
  { id: 'architecture', label: 'Architecture' },
  { id: 'rfcs', label: 'RFCs' },
  { id: 'incidents', label: 'Incidents' },
];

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
  const { createThread, activeProject, agents, caller } = useBridgeStore();

  const [title, setTitle] = useState('');
  const [category, setCategory] = useState('general');
  const [tagsRaw, setTagsRaw] = useState('');
  const [body, setBody] = useState('');
  const [pinned, setPinned] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [keyboardOpen, setKeyboardOpen] = useState(false);
  const [bodyFocused, setBodyFocused] = useState(false);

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

  // Native iOS modal pageSheet sits below the Dynamic Island already; avoid double-padding top.
  const headerTopPadding = Platform.OS === 'ios' ? spacing.sm : insets.top;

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
      {/* Fixed modal top bar */}
      <View
        style={{
          paddingTop: headerTopPadding,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        {Platform.OS === 'ios' ? (
          <View
            style={{
              width: 38,
              height: 4,
              borderRadius: 2,
              backgroundColor: colors.neutralBorder,
              alignSelf: 'center',
              marginBottom: 4,
            }}
          />
        ) : null}
        <View
          style={{
            minHeight: 50,
            paddingHorizontal: spacing.lg,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={() => router.back()}
            style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}
          >
            <Text style={[typography.headline, { color: colors.textSecondary }]}>Cancel</Text>
          </Pressable>
          <View style={{ alignItems: 'center' }}>
            <Text style={[typography.headline, { color: colors.text }]}>New Thread</Text>
            {activeProject ? (
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {activeProject.name} forum
              </Text>
            ) : null}
          </View>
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
              <ActivityIndicator size="small" color={colors.accent} />
            ) : (
              <Text style={[typography.headline, { color: colors.accent }]}>Post</Text>
            )}
          </Pressable>
        </View>
      </View>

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
          <TextInput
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
            {CATEGORIES.map((cat) => {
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
          </View>
        </View>

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            TAGS (COMMA SEPARATED)
          </Text>
          <TextInput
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
          <TextInput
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
