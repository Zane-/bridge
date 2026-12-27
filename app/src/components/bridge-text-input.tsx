import React, { useCallback, useMemo, useRef } from 'react';
import {
  Platform,
  Pressable,
  StyleSheet,
  TextInput as RNTextInput,
  type TextInputProps,
  type TextStyle,
  type ViewStyle,
} from 'react-native';

import { splitSingleLineTextInputStyle } from '@/lib/text-input-style';

export type BridgeTextInputProps = TextInputProps;
export type BridgeTextInputRef = React.ComponentRef<typeof RNTextInput>;

const WEB_NO_OUTLINE =
  Platform.OS === 'web'
    ? ({ outlineStyle: 'none', outlineWidth: 0 } as unknown as TextStyle)
    : undefined;

const INNER_SINGLE_LINE_RESET: TextStyle = {
  width: '100%',
  padding: 0,
  paddingTop: 0,
  paddingBottom: 0,
  paddingVertical: 0,
  paddingLeft: 0,
  paddingRight: 0,
  paddingHorizontal: 0,
  margin: 0,
  borderWidth: 0,
  backgroundColor: 'transparent',
  textAlignVertical: 'center',
  includeFontPadding: false,
};

/**
 * Vertically-centered drop-in replacement for React Native `<TextInput>`.
 *
 * - **Single-line (`!multiline`):** Splits box/padding/border/height styles onto an outer
 *   `justifyContent: 'center'` `<Pressable>` (forwarding taps anywhere inside the field to
 *   `focus()`), strips `lineHeight`, and resets inner `<RNTextInput>` vertical insets to `0` so
 *   placeholders and typed text stay dead-centered on iOS Fabric, Android, and Web.
 * - **Multiline (`multiline`):** Preserves native multiline scrolling and `lineHeight` with
 *   `textAlignVertical: 'top'`.
 */
export const BridgeTextInput = React.forwardRef<BridgeTextInputRef, BridgeTextInputProps>(
  function BridgeTextInput({ multiline, style, editable = true, ...rest }, forwardedRef) {
    const innerRef = useRef<BridgeTextInputRef | null>(null);

    const setRefs = useCallback(
      (node: BridgeTextInputRef | null) => {
        innerRef.current = node;
        if (typeof forwardedRef === 'function') {
          forwardedRef(node);
        } else if (forwardedRef) {
          forwardedRef.current = node;
        }
      },
      [forwardedRef],
    );

    const flatStyle = useMemo(
      () => (StyleSheet.flatten(style) ?? undefined) as Record<string, unknown> | undefined,
      [style],
    );

    const { containerStyle, textStyle } = useMemo(
      () => splitSingleLineTextInputStyle(flatStyle),
      [flatStyle],
    );

    if (multiline) {
      return (
        <RNTextInput
          ref={setRefs}
          multiline
          editable={editable}
          {...rest}
          style={[{ textAlignVertical: 'top' }, style]}
        />
      );
    }

    const baseContainer = containerStyle as ViewStyle;
    const outerStyle: ViewStyle = {
      ...baseContainer,
      justifyContent: 'center',
      ...(baseContainer.flex != null && baseContainer.minWidth === undefined
        ? { minWidth: 0 }
        : null),
    };

    return (
      <Pressable
        accessible={false}
        disabled={editable === false}
        onPress={() => innerRef.current?.focus()}
        style={outerStyle}
      >
        <RNTextInput
          ref={setRefs}
          editable={editable}
          {...rest}
          style={[textStyle as TextStyle, INNER_SINGLE_LINE_RESET, WEB_NO_OUTLINE]}
        />
      </Pressable>
    );
  },
);
