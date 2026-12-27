import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  Text,
  type TextInput,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

function slugifyChannelInput(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/^#+/, '')
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
}

export function CreateChannelModal({
  visible,
  existingChannels,
  onClose,
  onCreated,
}: {
  visible: boolean;
  existingChannels: string[];
  onClose: () => void;
  onCreated?: (channelName: string) => void;
}) {
  const { colors } = useAppTheme();
  const { activeProject, createChannel, showToast } = useBridgeStore();
  const [rawName, setRawName] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const inputRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  useEffect(() => {
    if (!visible) {
      setRawName('');
      return;
    }
    const timer = setTimeout(() => {
      inputRef.current?.focus();
    }, 60);
    return () => clearTimeout(timer);
  }, [visible]);

  const slug = useMemo(() => slugifyChannelInput(rawName), [rawName]);
  const alreadyExists = useMemo(
    () => Boolean(slug) && existingChannels.some((c) => c.toLowerCase() === slug),
    [existingChannels, slug],
  );
  const canCreate = Boolean(slug) && !submitting;

  const handleSubmit = async () => {
    if (!canCreate) return;
    setSubmitting(true);
    try {
      const created = await createChannel(slug);
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      onClose();
      onCreated?.(created.name);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not create channel', 'danger');
    } finally {
      setSubmitting(false);
    }
  };

  if (!visible) return null;

  return (
    <Modal visible transparent animationType="fade" onRequestClose={onClose}>
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{ flex: 1 }}
      >
        <Pressable
          style={{
            flex: 1,
            backgroundColor: 'rgba(6, 10, 18, 0.72)',
            justifyContent: 'center',
            alignItems: 'center',
            padding: spacing.lg,
          }}
          onPress={onClose}
        >
          <Pressable
            onPress={(e) => e.stopPropagation()}
            style={{
              width: '100%',
              maxWidth: 400,
              backgroundColor: colors.surface,
              borderRadius: radius.lg,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              boxShadow: colors.shadowCard,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <Icon name="hash" size={16} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.text }]}>New Channel</Text>
              </View>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close new channel dialog"
                hitSlop={8}
                onPress={onClose}
                style={({ pressed }) => ({
                  width: 28,
                  height: 28,
                  borderRadius: 14,
                  backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
                  alignItems: 'center',
                  justifyContent: 'center',
                })}
              >
                <Icon name="close" size={14} color={colors.textSecondary} />
              </Pressable>
            </View>

            <View style={{ padding: spacing.lg, gap: spacing.md }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {`Create a new channel in ${activeProject?.name || 'this project'}. Synced across iOS, Web, and agents.`}
              </Text>

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  backgroundColor: colors.canvas,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 10,
                }}
              >
                <Text style={[typography.headline, { color: colors.accent }]}>#</Text>
                <BridgeTextInput
                  ref={inputRef}
                  value={rawName}
                  onChangeText={setRawName}
                  placeholder="deployments, ideas, alerts…"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  maxLength={64}
                  returnKeyType="done"
                  onSubmitEditing={() => void handleSubmit()}
                  style={[
                    typography.body,
                    {
                      flex: 1,
                      minWidth: 0,
                      color: colors.text,
                    },
                  ]}
                />
              </View>

              {slug ? (
                <Text
                  style={[
                    typography.caption,
                    { color: alreadyExists ? colors.warning : colors.textSecondary },
                  ]}
                >
                  {alreadyExists
                    ? `Channel #${slug} already exists — tapping Create will switch to it.`
                    : `Will create #${slug}`}
                </Text>
              ) : null}

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'flex-end',
                  gap: spacing.sm,
                  marginTop: 4,
                }}
              >
                <Pressable
                  accessibilityRole="button"
                  onPress={onClose}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.md,
                    paddingVertical: 9,
                    borderRadius: radius.sm,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
                    borderWidth: 1,
                    borderColor: colors.border,
                  })}
                >
                  <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  disabled={!canCreate}
                  onPress={() => void handleSubmit()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.lg,
                    paddingVertical: 9,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: !canCreate ? 0.45 : pressed ? 0.82 : 1,
                  })}
                >
                  {submitting ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Creating channel" />
                  ) : (
                    <Icon name="plus" size={14} color={colors.onAccent} />
                  )}
                  <Text
                    style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}
                  >
                    {alreadyExists ? 'Open Channel' : 'Create'}
                  </Text>
                </Pressable>
              </View>
            </View>
          </Pressable>
        </Pressable>
      </KeyboardAvoidingView>
    </Modal>
  );
}
