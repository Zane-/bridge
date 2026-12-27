import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Platform, Pressable } from 'react-native';

import { Icon } from '@/components/icon';
import { radius, useAppTheme } from '@/theme';

export interface CopyIconButtonProps {
  text: string;
  label?: string;
}

/**
 * Self-contained top-right clipboard copy button with subtle haptic + checkmark feedback.
 * Avoids subscribing to global store state so virtualized message lists stay fast.
 */
export const CopyIconButton = React.memo(function CopyIconButton({
  text,
  label = 'Copy message',
}: CopyIconButtonProps) {
  const { colors } = useAppTheme();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) {
        clearTimeout(timerRef.current);
      }
    };
  }, []);

  const handleCopy = useCallback(() => {
    void Clipboard.setStringAsync(text)
      .then(() => {
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
        }
        setCopied(true);
        if (timerRef.current) {
          clearTimeout(timerRef.current);
        }
        timerRef.current = setTimeout(() => {
          setCopied(false);
          timerRef.current = null;
        }, 1600);
      })
      .catch(() => {});
  }, [text]);

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={copied ? 'Copied' : label}
      hitSlop={6}
      onPress={handleCopy}
      style={({ pressed }) => ({
        width: 28,
        height: 28,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: copied ? colors.successBorder : colors.borderSubtle,
        backgroundColor: copied
          ? colors.successSoft
          : pressed
            ? colors.surfaceRaised
            : 'transparent',
        alignItems: 'center',
        justifyContent: 'center',
        flexShrink: 0,
      })}
    >
      <Icon
        name={copied ? 'check' : 'copy'}
        size={13}
        color={copied ? colors.success : colors.textMuted}
      />
    </Pressable>
  );
});
