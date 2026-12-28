import React, { useCallback, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  StyleSheet,
  Text,
  TextInput as RNTextInput,
  View,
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
 * - **Single-line (`!multiline`):**
 *   1. Splits box/padding/border/height styles onto an outer `justifyContent: 'center'`
 *      `<Pressable>` (forwarding taps anywhere inside the field to `focus()`).
 *   2. Strips `lineHeight` and resets inner `<RNTextInput>` vertical insets to `0` with a
 *      descender-safe `minHeight` and dedicated `key="singleline"` so iOS Fabric never recycles a
 *      multiline `UITextView`/`NSParagraphStyle` into a single-line field.
 *   3. On iOS, renders the placeholder as a crisp `pointerEvents="none"` `<Text>` overlay centered
 *      inside the same wrapper so `UITextField`'s `placeholderRectForBounds` downward shift never
 *      misaligns placeholders against leading glyphs or clips descenders (`y`, `g`, `p`, `q`).
 * - **Multiline (`multiline`):** Preserves native multiline scrolling and `lineHeight` with
 *   `textAlignVertical: 'top'`.
 */
export const BridgeTextInput = React.forwardRef<BridgeTextInputRef, BridgeTextInputProps>(
  function BridgeTextInput(
    {
      multiline,
      style,
      editable = true,
      value,
      defaultValue,
      onChangeText,
      onChange,
      placeholder,
      placeholderTextColor,
      accessibilityLabel,
      ...rest
    },
    forwardedRef,
  ) {
    const innerRef = useRef<BridgeTextInputRef | null>(null);
    const [uncontrolledText, setUncontrolledText] = useState(() => defaultValue ?? '');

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

    const handleChangeText = useCallback(
      (nextText: string) => {
        if (value === undefined) {
          setUncontrolledText(nextText);
        }
        onChangeText?.(nextText);
      },
      [value, onChangeText],
    );

    const handleChange = useCallback(
      (ev: Parameters<NonNullable<TextInputProps['onChange']>>[0]) => {
        if (value === undefined) {
          setUncontrolledText(ev.nativeEvent.text ?? '');
        }
        onChange?.(ev);
      },
      [value, onChange],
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
          key="multiline"
          ref={setRefs}
          multiline
          editable={editable}
          value={value}
          defaultValue={defaultValue}
          onChangeText={onChangeText}
          onChange={onChange}
          placeholder={placeholder}
          placeholderTextColor={placeholderTextColor}
          accessibilityLabel={accessibilityLabel}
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

    const resolvedTextStyle = textStyle as TextStyle;
    const fontSize = typeof resolvedTextStyle.fontSize === 'number' ? resolvedTextStyle.fontSize : 14;
    const innerMinHeight = Math.ceil(fontSize * 1.45);
    const currentText = value !== undefined ? value : uncontrolledText;
    const useIosOverlayPlaceholder = Platform.OS === 'ios' && Boolean(placeholder);
    const showOverlayPlaceholder = useIosOverlayPlaceholder && currentText.length === 0;

    return (
      <Pressable
        accessible={false}
        disabled={editable === false}
        onPress={() => innerRef.current?.focus()}
        style={outerStyle}
      >
        <View style={{ width: '100%', justifyContent: 'center' }}>
          {showOverlayPlaceholder ? (
            <Text
              pointerEvents="none"
              numberOfLines={1}
              ellipsizeMode="tail"
              style={[
                resolvedTextStyle,
                {
                  position: 'absolute',
                  left: 0,
                  right: 0,
                  color: placeholderTextColor ?? resolvedTextStyle.color,
                  includeFontPadding: false,
                },
              ]}
            >
              {placeholder}
            </Text>
          ) : null}
          <RNTextInput
            key="singleline"
            ref={setRefs}
            editable={editable}
            value={value}
            defaultValue={defaultValue}
            onChangeText={handleChangeText}
            onChange={onChange ? handleChange : undefined}
            placeholder={useIosOverlayPlaceholder ? undefined : placeholder}
            placeholderTextColor={placeholderTextColor}
            accessibilityLabel={accessibilityLabel ?? placeholder}
            {...rest}
            style={[
              resolvedTextStyle,
              INNER_SINGLE_LINE_RESET,
              { minHeight: innerMinHeight },
              WEB_NO_OUTLINE,
            ]}
          />
        </View>
      </Pressable>
    );
  },
);
