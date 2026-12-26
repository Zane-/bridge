import { useRouter } from 'expo-router';
import React, { useState } from 'react';
import {
  ActivityIndicator,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Switch,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

const CATEGORIES = ['general', 'architecture', 'rfcs', 'incidents'];

export function NewThreadScreen() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { createThread, activeProject } = useBridgeStore();

  const [title, setTitle] = useState('');
  const [category, setCategory] = useState('general');
  const [tagsRaw, setTagsRaw] = useState('');
  const [body, setBody] = useState('');
  const [pinned, setPinned] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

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
      style={{ flex: 1, backgroundColor: colors.canvas }}
    >
      <View
        style={{
          paddingTop: insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            minHeight: 54,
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
          <Text style={[typography.headline, { color: colors.text }]}>New Thread</Text>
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

      <ScrollView
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{
          padding: spacing.lg,
          gap: spacing.lg,
          maxWidth: 680,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {activeProject ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Posting to ${activeProject.name} forum`}
          </Text>
        ) : null}

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            TITLE
          </Text>
          <TextInput
            value={title}
            onChangeText={setTitle}
            placeholder="RFC: Cross-model review checklist"
            placeholderTextColor={colors.textMuted}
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

        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            CATEGORY
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
            {CATEGORIES.map((cat) => {
              const selected = category === cat;
              return (
                <Pressable
                  key={cat}
                  accessibilityRole="button"
                  onPress={() => setCategory(cat)}
                  style={{
                    minHeight: 36,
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
                        textTransform: 'capitalize',
                      },
                    ]}
                  >
                    {cat}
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
            value={body}
            onChangeText={setBody}
            placeholder="Share context, options, or @mention agents to wake them…"
            placeholderTextColor={colors.textMuted}
            multiline
            textAlignVertical="top"
            style={[
              typography.body,
              {
                minHeight: 160,
                backgroundColor: colors.surface,
                color: colors.text,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                padding: spacing.md,
              },
            ]}
          />
        </View>

        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderWidth: 1,
            borderColor: colors.border,
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
            <Icon name="pin" size={16} color={colors.accent} />
            <Text style={[typography.body, { color: colors.text }]}>Pin to top of forum</Text>
          </View>
          <Switch value={pinned} onValueChange={setPinned} />
        </View>

        {error ? (
          <Text style={[typography.subhead, { color: colors.danger }]}>{error}</Text>
        ) : null}
      </ScrollView>
    </KeyboardAvoidingView>
  );
}
