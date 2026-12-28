import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useState,
} from 'react';
import {
  Modal,
  Platform,
  Pressable,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { markdownToSelectablePlainText } from '@/lib/select-text';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

export interface SelectTextOptions {
  title?: string;
  isCode?: boolean;
}

interface SelectTextPayload {
  raw: string;
  title: string;
  isCode: boolean;
}

interface SelectTextContextValue {
  openSelectText: (text: string, opts?: SelectTextOptions) => void;
}

const SelectTextContext = createContext<SelectTextContextValue>({
  openSelectText: () => {},
});

export function useSelectText(): SelectTextContextValue {
  return useContext(SelectTextContext);
}

/**
 * Global native `UITextView` (`<TextInput editable={false} multiline />`) text-selection sheet.
 *
 * React Native's `<Text selectable>` on iOS only pops up a bare `Copy` UIMenuController with
 * no selection highlight or draggable grabber handles. Presenting the text inside a real
 * read-only `UITextView` gives genuine iOS word/range selection handles, Copy, Look Up, and Share.
 */
export function SelectTextProvider({ children }: { children: React.ReactNode }) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const [payload, setPayload] = useState<SelectTextPayload | null>(null);
  const [viewMode, setViewMode] = useState<'readable' | 'markdown'>('readable');
  const [copiedAll, setCopiedAll] = useState(false);

  const openSelectText = useCallback((text: string, opts?: SelectTextOptions) => {
    const clean = text.trim();
    if (!clean) return;
    if (Platform.OS === 'ios') {
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    }
    setCopiedAll(false);
    setViewMode(opts?.isCode ? 'markdown' : 'readable');
    setPayload({
      raw: text,
      title: opts?.title || (opts?.isCode ? 'Select Code' : 'Select Text'),
      isCode: Boolean(opts?.isCode),
    });
  }, []);

  const close = useCallback(() => {
    setPayload(null);
    setCopiedAll(false);
  }, []);

  const displayedText = useMemo(() => {
    if (!payload) return '';
    if (payload.isCode || viewMode === 'markdown') return payload.raw;
    return markdownToSelectablePlainText(payload.raw) || payload.raw;
  }, [payload, viewMode]);

  const handleCopyAll = useCallback(() => {
    if (!displayedText) return;
    void Clipboard.setStringAsync(displayedText)
      .then(() => {
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
        }
        setCopiedAll(true);
        setTimeout(() => setCopiedAll(false), 1600);
      })
      .catch(() => {});
  }, [displayedText]);

  const ctxValue = useMemo<SelectTextContextValue>(
    () => ({ openSelectText }),
    [openSelectText],
  );

  return (
    <SelectTextContext.Provider value={ctxValue}>
      {children}
      <Modal
        visible={payload !== null}
        animationType="slide"
        presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
        allowSwipeDismissal={Platform.OS === 'ios'}
        onRequestClose={close}
      >
        <View
          style={{
            flex: 1,
            backgroundColor: colors.canvas,
            paddingTop: Platform.OS === 'ios' ? 0 : insets.top,
            paddingBottom: Math.max(insets.bottom, spacing.md),
          }}
        >
          <ModalHeader
            title={payload?.title || 'Select Text'}
            align="center"
            centerClearance={104}
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Copy all text"
                onPress={handleCopyAll}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.full,
                  backgroundColor: copiedAll ? colors.successSoft : colors.accentSoft,
                  borderWidth: 1,
                  borderColor: copiedAll ? colors.successBorder : colors.accentBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon
                  name={copiedAll ? 'check' : 'copy'}
                  size={13}
                  color={copiedAll ? colors.success : colors.accent}
                />
                <Text
                  style={[
                    typography.caption,
                    {
                      color: copiedAll ? colors.success : colors.accent,
                      fontWeight: '700',
                    },
                  ]}
                >
                  {copiedAll ? 'Copied' : 'Copy All'}
                </Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close text selector"
                onPress={close}
                style={{
                  width: MIN_TOUCH_TARGET,
                  height: MIN_TOUCH_TARGET,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={22} color={colors.textSecondary} />
              </Pressable>
            }
          />

          {/* Mode Toggle & Instruction Strip */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              backgroundColor: colors.surface,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
              Double-tap or press &amp; hold any word to drag selection handles.
            </Text>

            {payload && !payload.isCode ? (
              <View
                accessibilityRole="tablist"
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  backgroundColor: colors.canvas,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: 3,
                  gap: 3,
                }}
              >
                {(
                  [
                    { key: 'readable', label: 'Clean' },
                    { key: 'markdown', label: 'Raw' },
                  ] as const
                ).map((opt) => {
                  const active = viewMode === opt.key;
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="tab"
                      accessibilityState={{ selected: active }}
                      onPress={() => setViewMode(opt.key)}
                      style={{
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        borderCurve: 'continuous',
                        backgroundColor: active ? colors.accentSoft : 'transparent',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : 'transparent',
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '500',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            ) : null}
          </View>

          {/* True Read-Only Native UITextView for Native iOS Selection Handles */}
          <View style={{ flex: 1, paddingHorizontal: spacing.lg, paddingTop: spacing.md }}>
            <TextInput
              value={displayedText}
              editable={false}
              multiline
              scrollEnabled
              selectionColor={colors.accent}
              textAlignVertical="top"
              style={[
                payload?.isCode || viewMode === 'markdown' ? typography.mono : typography.body,
                {
                  flex: 1,
                  color: colors.text,
                  fontSize: payload?.isCode ? 13.5 : 16,
                  lineHeight: payload?.isCode ? 20 : 24,
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.md,
                },
              ]}
            />
          </View>
        </View>
      </Modal>
    </SelectTextContext.Provider>
  );
}

export interface SelectTextIconButtonProps {
  text: string;
  title?: string;
  isCode?: boolean;
}

/**
 * Compact native-only top-right button next to Copy that opens the `UITextView` selection sheet.
 * Returns `null` on Web where native browser drag-selection already works directly inline.
 */
export const SelectTextIconButton = React.memo(function SelectTextIconButton({
  text,
  title,
  isCode = false,
}: SelectTextIconButtonProps) {
  const { colors } = useAppTheme();
  const { openSelectText } = useSelectText();

  if (Platform.OS === 'web') return null;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel="Select text"
      hitSlop={6}
      onPress={() => openSelectText(text, { title, isCode })}
      style={({ pressed }) => ({
        width: 28,
        height: 28,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
        backgroundColor: pressed ? colors.accentSoft : 'transparent',
        alignItems: 'center',
        justifyContent: 'center',
        flexShrink: 0,
      })}
    >
      <Icon name="select-text" size={13} color={colors.textMuted} />
    </Pressable>
  );
});
