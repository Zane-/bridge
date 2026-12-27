/**
 * Pure style-splitting helper for single-line `<BridgeTextInput>`.
 *
 * On iOS Fabric (`RCTUITextField`), setting `paddingVertical` (`_textContainerInset`) or
 * `lineHeight` (`NSParagraphStyle.minimumLineHeight/maximumLineHeight`) directly on a single-line
 * `<TextInput>` shifts placeholder glyphs downward below the geometric vertical center.
 *
 * Splitting box/layout styles onto a `justifyContent: 'center'` wrapper `<Pressable>` while
 * rendering the inner `<TextInput>` with zero vertical padding and no `lineHeight` guarantees
 * sub-pixel vertical centering across iOS, Android, and Web.
 */

const TEXT_ONLY_KEYS = new Set<string>([
  'color',
  'fontSize',
  'fontWeight',
  'fontFamily',
  'fontStyle',
  'fontVariant',
  'letterSpacing',
  'textAlign',
  'textTransform',
  'textDecorationLine',
  'textDecorationStyle',
  'textDecorationColor',
  'writingDirection',
]);

/** Keys deliberately omitted from single-line `<TextInput>` because they break iOS vertical centering. */
const STRIPPED_SINGLE_LINE_KEYS = new Set<string>(['lineHeight']);

export interface SplitTextInputStyles {
  containerStyle: Record<string, unknown>;
  textStyle: Record<string, unknown>;
}

export function splitSingleLineTextInputStyle(
  flatStyle: Record<string, unknown> | null | undefined,
): SplitTextInputStyles {
  const containerStyle: Record<string, unknown> = {};
  const textStyle: Record<string, unknown> = {};

  if (!flatStyle) {
    return { containerStyle, textStyle };
  }

  for (const [key, value] of Object.entries(flatStyle)) {
    if (value === undefined) continue;
    if (STRIPPED_SINGLE_LINE_KEYS.has(key)) continue;
    if (TEXT_ONLY_KEYS.has(key)) {
      textStyle[key] = value;
    } else {
      containerStyle[key] = value;
    }
  }

  return { containerStyle, textStyle };
}
