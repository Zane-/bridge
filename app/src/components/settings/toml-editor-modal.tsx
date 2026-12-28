import React, { useEffect, useState } from 'react';
import {
  Keyboard,
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
  useWindowDimensions,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { DESKTOP_BREAKPOINT, MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { DispatchConfigValidation } from '@/types/bridge';

export interface TomlEditorModalProps {
  visible: boolean;
  onClose: () => void;
  draft: string;
  onChangeDraft: (next: string) => void;
  validation: DispatchConfigValidation | null;
  validating: boolean;
  saving: boolean;
  isDirty: boolean;
  dispatcherActive: boolean;
  smartQuotesPresent: boolean;
  onAppendProject: () => void;
  onAppendAgent: () => void;
  onFixSmartQuotes: () => void;
  onValidate: () => void;
  onRevert: () => void;
  onCopy: () => void;
  onSave: () => Promise<boolean>;
}

/**
 * Dedicated popout TOML editor modal whose multiline `<BridgeTextInput>` owns `flex: 1` inside a
 * full-screen `KeyboardAvoidingView` so the entire text area renders strictly above the iOS
 * keyboard and scrolls smoothly down to the final line with zero overlap.
 */
export function TomlEditorModal({
  visible,
  onClose,
  draft,
  onChangeDraft,
  validation,
  validating,
  saving,
  isDirty,
  dispatcherActive,
  smartQuotesPresent,
  onAppendProject,
  onAppendAgent,
  onFixSmartQuotes,
  onValidate,
  onRevert,
  onCopy,
  onSave,
}: TomlEditorModalProps) {
  const { colors, mode } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const isDesktop = Platform.OS === 'web' && width >= DESKTOP_BREAKPOINT;

  const [keyboardVisible, setKeyboardVisible] = useState(false);

  useEffect(() => {
    if (!visible || Platform.OS === 'web') {
      setKeyboardVisible(false);
      return undefined;
    }
    const showEvent = Platform.OS === 'ios' ? 'keyboardWillShow' : 'keyboardDidShow';
    const hideEvent = Platform.OS === 'ios' ? 'keyboardWillHide' : 'keyboardDidHide';
    const showSub = Keyboard.addListener(showEvent, () => setKeyboardVisible(true));
    const hideSub = Keyboard.addListener(hideEvent, () => setKeyboardVisible(false));
    return () => {
      showSub.remove();
      hideSub.remove();
    };
  }, [visible]);

  const lineCount = draft ? draft.split('\n').length : 1;
  const saveDisabled = saving || (validation !== null && !validation.valid);

  const handleClose = () => {
    Keyboard.dismiss();
    onClose();
  };

  const handleSavePress = async () => {
    Keyboard.dismiss();
    const ok = await onSave();
    if (ok) {
      onClose();
    }
  };

  const content = (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : Platform.OS === 'android' ? 'height' : undefined}
      keyboardVerticalOffset={0}
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
      }}
    >
      {/* Top Bar */}
      <View
        style={{
          paddingTop: isDesktop ? spacing.sm : Math.max(insets.top, spacing.sm),
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          flexShrink: 0,
        }}
      >
        <View
          style={{
            position: 'relative',
            minHeight: 50,
            paddingHorizontal: spacing.md,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close editor"
            onPress={handleClose}
            style={({ pressed }) => ({
              minHeight: MIN_TOUCH_TARGET,
              paddingHorizontal: spacing.xs,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              zIndex: 2,
              opacity: pressed ? 0.65 : 1,
            })}
          >
            <Icon name="chevron-left" size={16} color={colors.accent} />
            <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
              Done
            </Text>
          </Pressable>

          <View
            pointerEvents="none"
            style={{
              position: 'absolute',
              left: 96,
              right: 96,
              top: 0,
              bottom: 0,
              alignItems: 'center',
              justifyContent: 'center',
              zIndex: 1,
            }}
          >
            <Text
              numberOfLines={1}
              style={[typography.headline, { color: colors.text, textAlign: 'center', fontSize: 15 }]}
            >
              dispatch.toml
            </Text>
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                {
                  color:
                    validation && !validation.valid
                      ? colors.danger
                      : isDirty
                        ? colors.warning
                        : colors.textMuted,
                  fontSize: 11,
                },
              ]}
            >
              {validating
                ? 'Validating…'
                : validation && !validation.valid
                  ? validation.line
                    ? `Error on line ${validation.line}`
                    : 'Schema error'
                  : isDirty
                    ? 'Unsaved edits'
                    : dispatcherActive
                      ? 'Hot-reload active'
                      : 'Valid TOML'}
            </Text>
          </View>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Save dispatch.toml"
            disabled={saveDisabled}
            onPress={() => void handleSavePress()}
            style={({ pressed }) => ({
              minHeight: 34,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.accent,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              zIndex: 2,
              opacity: saveDisabled ? 0.45 : pressed ? 0.8 : 1,
            })}
          >
            {saving ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving" />
            ) : (
              <Icon name="check" size={13} color={colors.onAccent} />
            )}
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              Save
            </Text>
          </Pressable>
        </View>

        {/* Compact Editing Toolbar */}
        <ScrollView
          horizontal
          keyboardShouldPersistTaps="always"
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{
            paddingHorizontal: spacing.md,
            paddingBottom: spacing.sm,
            gap: spacing.xs,
            alignItems: 'center',
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={onAppendProject}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="plus" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Project
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            onPress={onAppendAgent}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="plus" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Agent
            </Text>
          </Pressable>

          {smartQuotesPresent ? (
            <Pressable
              accessibilityRole="button"
              onPress={onFixSmartQuotes}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.sm,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="alert" size={12} color={colors.warning} />
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                Fix Quotes
              </Text>
            </Pressable>
          ) : null}

          <Pressable
            accessibilityRole="button"
            disabled={validating}
            onPress={onValidate}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: validating ? 0.5 : pressed ? 0.75 : 1,
            })}
          >
            <Icon name="check" size={12} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Validate
            </Text>
          </Pressable>

          {isDirty ? (
            <Pressable
              accessibilityRole="button"
              onPress={onRevert}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="refresh" size={12} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Revert
              </Text>
            </Pressable>
          ) : null}

          <Pressable
            accessibilityRole="button"
            onPress={onCopy}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="copy" size={12} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Copy
            </Text>
          </Pressable>
        </ScrollView>
      </View>

      {/* Compact inline syntax/schema error bar */}
      {validation && !validation.valid && validation.error ? (
        <View
          style={{
            flexShrink: 0,
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.xs + 2,
            backgroundColor: colors.dangerSoft,
            borderBottomWidth: 1,
            borderBottomColor: colors.dangerBorder,
            flexDirection: 'row',
            alignItems: 'flex-start',
            gap: spacing.xs,
          }}
        >
          <Icon name="alert" size={14} color={colors.danger} />
          <Text
            numberOfLines={3}
            style={[typography.mono, { color: colors.danger, fontSize: 11.5, flex: 1, lineHeight: 16 }]}
          >
            {validation.line
              ? `Line ${validation.line}${validation.column ? `:${validation.column}` : ''} — ${validation.error}`
              : validation.error}
          </Text>
        </View>
      ) : null}

      {/* Full-height scrollable editor strictly bounded above the keyboard */}
      <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.codeBg }}>
        <BridgeTextInput
          value={draft}
          onChangeText={onChangeDraft}
          multiline
          scrollEnabled
          autoCapitalize="none"
          autoCorrect={false}
          spellCheck={false}
          textContentType="none"
          keyboardAppearance={mode === 'dark' ? 'dark' : 'light'}
          placeholder="enabled = true"
          placeholderTextColor={colors.textMuted}
          style={[
            typography.mono,
            {
              flex: 1,
              paddingHorizontal: spacing.md,
              paddingTop: spacing.md,
              paddingBottom: spacing.xxl,
              backgroundColor: colors.codeBg,
              color: colors.text,
              fontSize: isDesktop ? 13 : 13,
              lineHeight: 20,
            },
          ]}
        />
      </View>

      {/* Bottom status bar — sits flush above keyboard when open */}
      <View
        style={{
          flexShrink: 0,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          paddingHorizontal: spacing.md,
          paddingTop: spacing.xs + 2,
          paddingBottom:
            isDesktop || keyboardVisible ? spacing.xs + 2 : Math.max(insets.bottom, spacing.sm),
          backgroundColor: colors.surface,
          borderTopWidth: 1,
          borderTopColor: colors.border,
        }}
      >
        <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
          {`${lineCount} lines · ${draft.length} chars`}
        </Text>

        {keyboardVisible && Platform.OS !== 'web' ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Dismiss keyboard"
            onPress={() => Keyboard.dismiss()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="chevron-down" size={13} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Hide Keyboard
            </Text>
          </Pressable>
        ) : (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {dispatcherActive ? 'Saves & hot-reloads live' : 'Saves atomically'}
          </Text>
        )}
      </View>
    </KeyboardAvoidingView>
  );

  return (
    <Modal
      visible={visible}
      animationType={isDesktop ? 'fade' : 'slide'}
      presentationStyle={Platform.OS === 'ios' ? 'fullScreen' : undefined}
      transparent={isDesktop}
      onRequestClose={handleClose}
    >
      {isDesktop ? (
        <View
          style={{
            flex: 1,
            backgroundColor: 'rgba(0,0,0,0.62)',
            justifyContent: 'center',
            alignItems: 'center',
            padding: spacing.xl,
          }}
        >
          <View
            style={{
              width: '100%',
              maxWidth: 880,
              height: '86%',
              borderRadius: radius.lg,
              borderWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
              backgroundColor: colors.canvas,
            }}
          >
            {content}
          </View>
        </View>
      ) : (
        content
      )}
    </Modal>
  );
}
