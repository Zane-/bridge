import * as Haptics from 'expo-haptics';
import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  Keyboard,
  Platform,
  Pressable,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withDelay,
  withSpring,
  withTiming,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { Icon, type IconName } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';

const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

export interface BubbleAnchorRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type BubblePreviewKind = 'bold' | 'italic' | 'code' | 'quote';

export interface BubbleMenuItem {
  key: string;
  label: string;
  labelStyle?: { fontWeight?: '600' | '700' | '800'; fontStyle?: 'italic' | 'normal' };
  hint?: string;
  /** Solid icon glyph shown on the left (mutually exclusive with `glyph`). */
  icon?: IconName;
  /** Clean typographic glyph (e.g. `B`, `I`, `</>`, `❝`) for rich-text actions. */
  glyph?: string;
  glyphStyle?: { fontWeight?: '600' | '700' | '800'; fontStyle?: 'italic' | 'normal' };
  /** Visual rich-text preview shown on the right instead of raw Markdown syntax. */
  previewKind?: BubblePreviewKind;
  active?: boolean;
  accessibilityRole?: 'button' | 'radio' | 'checkbox';
  accessibilityLabel: string;
  onPress: () => void;
}

export interface BubbleMenuSpec {
  id: string;
  anchor: BubbleAnchorRect;
  /** Preferred compact popover width (clamped to viewport minus margin). */
  preferredWidth: number;
  /** Keep popover open when tapping items so multi-toggle options (e.g. Bold/Italic/Code) update live. */
  keepOpenOnSelect?: boolean;
  items: BubbleMenuItem[];
}

interface ComposerBubbleMenuContextValue {
  activeMenuId: string | null;
  openMenu: (spec: BubbleMenuSpec) => void;
  updateMenuItems: (id: string, items: BubbleMenuItem[]) => void;
  closeMenu: (id?: string) => void;
}

const ComposerBubbleMenuContext = createContext<ComposerBubbleMenuContextValue>({
  activeMenuId: null,
  openMenu: () => {},
  updateMenuItems: () => {},
  closeMenu: () => {},
});

export function useComposerBubbleMenu(): ComposerBubbleMenuContextValue {
  return useContext(ComposerBubbleMenuContext);
}

interface InternalMenuState {
  spec: BubbleMenuSpec;
  closing: boolean;
  nonce: number;
}

export function ComposerBubbleMenuProvider({ children }: { children: React.ReactNode }) {
  const [state, setState] = useState<InternalMenuState | null>(null);
  const nonceRef = useRef(0);

  const openMenu = useCallback((spec: BubbleMenuSpec) => {
    nonceRef.current += 1;
    setState({ spec, closing: false, nonce: nonceRef.current });
  }, []);

  const updateMenuItems = useCallback((id: string, items: BubbleMenuItem[]) => {
    setState((prev) => {
      if (!prev || prev.closing || prev.spec.id !== id) return prev;
      return {
        ...prev,
        spec: {
          ...prev.spec,
          items,
        },
      };
    });
  }, []);

  const closeMenu = useCallback((id?: string) => {
    setState((prev) => {
      if (!prev) return null;
      if (id && prev.spec.id !== id) return prev;
      if (prev.closing) return prev;
      return { ...prev, closing: true };
    });
  }, []);

  const clearIfNonceMatches = useCallback((nonce: number) => {
    setState((prev) => (prev && prev.nonce === nonce ? null : prev));
  }, []);

  const value = useMemo<ComposerBubbleMenuContextValue>(
    () => ({
      activeMenuId: state && !state.closing ? state.spec.id : null,
      openMenu,
      updateMenuItems,
      closeMenu,
    }),
    [closeMenu, openMenu, state, updateMenuItems],
  );

  return (
    <ComposerBubbleMenuContext.Provider value={value}>
      {children}
      {state ? (
        <ConnectedPopoverOverlay
          key={state.nonce}
          spec={state.spec}
          closing={state.closing}
          onRequestClose={() => closeMenu(state.spec.id)}
          onRetractComplete={() => clearIfNonceMatches(state.nonce)}
        />
      ) : null}
    </ComposerBubbleMenuContext.Provider>
  );
}

function RichPreviewPill({ kind }: { kind: BubblePreviewKind }) {
  const { colors } = useAppTheme();
  if (kind === 'bold') {
    return (
      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '800' }]}>
        Bold
      </Text>
    );
  }
  if (kind === 'italic') {
    return (
      <Text style={[typography.caption, { color: colors.textMuted, fontStyle: 'italic' }]}>
        Italic
      </Text>
    );
  }
  if (kind === 'code') {
    return (
      <View
        style={{
          paddingHorizontal: 6,
          paddingVertical: 1.5,
          borderRadius: 5,
          backgroundColor: colors.accentSoft,
          borderWidth: 1,
          borderColor: colors.accentBorder,
        }}
      >
        <Text style={[typography.mono, { fontSize: 11, color: colors.accent }]}>code</Text>
      </View>
    );
  }
  return (
    <View
      style={{
        borderLeftWidth: 2.5,
        borderLeftColor: colors.accent,
        paddingLeft: 6,
      }}
    >
      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>Quote</Text>
    </View>
  );
}

interface PopoverRowProps {
  item: BubbleMenuItem;
  index: number;
  total: number;
  closing: boolean;
  showCheckSlot: boolean;
  dividerColor: string;
  onSelect: (item: BubbleMenuItem) => void;
}

function PopoverRow({
  item,
  index,
  total,
  closing,
  showCheckSlot,
  dividerColor,
  onSelect,
}: PopoverRowProps) {
  const { colors } = useAppTheme();
  const reducedMotion = useReducedMotion();
  const rowProgress = useSharedValue(reducedMotion ? 1 : 0);
  const distFromBottom = total - 1 - index;

  useEffect(() => {
    if (reducedMotion) {
      rowProgress.set(1);
      return;
    }
    if (!closing) {
      rowProgress.set(
        withDelay(
          distFromBottom * 18,
          withSpring(1, {
            duration: 240,
            dampingRatio: 0.85,
            reduceMotion: ReduceMotion.System,
          }),
        ),
      );
    }
  }, [closing, distFromBottom, reducedMotion, rowProgress]);

  const rowAnimStyle = useAnimatedStyle(() => {
    if (reducedMotion) return {};
    const v = rowProgress.get();
    return {
      opacity: Math.max(0, Math.min(1, v)),
      transform: [{ translateY: (1 - v) * 6 }],
    };
  });

  const active = Boolean(item.active);

  return (
    <Animated.View style={rowAnimStyle}>
      <Pressable
        accessibilityRole={item.accessibilityRole ?? 'button'}
        accessibilityState={
          item.accessibilityRole === 'radio' || item.accessibilityRole === 'checkbox'
            ? { checked: active }
            : undefined
        }
        accessibilityLabel={item.accessibilityLabel}
        pressRetentionOffset={10}
        onPress={() => onSelect(item)}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          paddingHorizontal: 13,
          paddingVertical: item.hint ? 9.5 : 9,
          minHeight: item.hint ? 48 : 42,
          backgroundColor: active || pressed ? colors.accentSoft : 'transparent',
          borderBottomWidth: index < total - 1 ? StyleSheet.hairlineWidth : 0,
          borderBottomColor: dividerColor,
        })}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 10,
            flex: 1,
            minWidth: 0,
          }}
        >
          <View
            style={{
              width: 26,
              height: 26,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: active ? colors.accent : colors.accentSoft,
              borderWidth: 1,
              borderColor: active ? colors.accent : colors.accentBorder,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
            }}
          >
            {item.icon ? (
              <Icon
                name={item.icon}
                size={13.5}
                filled
                color={active ? colors.onAccent : colors.accent}
              />
            ) : (
              <Text
                style={[
                  typography.caption,
                  {
                    color: active ? colors.onAccent : colors.accent,
                    fontSize: 11.5,
                    fontWeight: '700',
                  },
                  item.glyphStyle,
                ]}
              >
                {item.glyph ?? ''}
              </Text>
            )}
          </View>
          <View style={{ flex: 1, minWidth: 0, gap: item.hint ? 1 : 0 }}>
            <Text
              numberOfLines={1}
              style={[
                typography.subhead,
                {
                  fontSize: 13.5,
                  lineHeight: 17,
                  color: active ? colors.accent : colors.text,
                  fontWeight: '700',
                },
                item.labelStyle,
              ]}
            >
              {item.label}
            </Text>
            {item.hint ? (
              <Text
                numberOfLines={1}
                ellipsizeMode="tail"
                style={[
                  typography.caption,
                  {
                    fontSize: 11.5,
                    lineHeight: 15,
                    color: colors.textMuted,
                  },
                ]}
              >
                {item.hint}
              </Text>
            ) : null}
          </View>
        </View>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 8,
            flexShrink: 0,
          }}
        >
          {item.previewKind ? <RichPreviewPill kind={item.previewKind} /> : null}
          {active ? (
            <View
              style={{
                width: 20,
                height: 20,
                borderRadius: 10,
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="check" size={11.5} filled color={colors.onAccent} />
            </View>
          ) : showCheckSlot ? (
            <View
              style={{
                width: 20,
                height: 20,
                borderRadius: 10,
                borderWidth: 1.5,
                borderColor: colors.border,
                backgroundColor: 'transparent',
              }}
            />
          ) : null}
        </View>
      </Pressable>
    </Animated.View>
  );
}

interface ConnectedPopoverOverlayProps {
  spec: BubbleMenuSpec;
  closing: boolean;
  onRequestClose: () => void;
  onRetractComplete: () => void;
}

function ConnectedPopoverOverlay({
  spec,
  closing,
  onRequestClose,
  onRetractComplete,
}: ConnectedPopoverOverlayProps) {
  const { colors, mode } = useAppTheme();
  const { width: winWidth, height: winHeight } = useWindowDimensions();
  const reducedMotion = useReducedMotion();
  const cardProgress = useSharedValue(0);
  const completedRef = useRef(false);

  const finishRetract = useCallback(() => {
    if (completedRef.current) return;
    completedRef.current = true;
    onRetractComplete();
  }, [onRetractComplete]);

  useEffect(() => {
    if (!closing) {
      if (reducedMotion) {
        cardProgress.set(withTiming(1, { duration: 130, easing: EASE_OUT }));
      } else {
        cardProgress.set(
          withSpring(1, {
            duration: 290,
            dampingRatio: 0.76,
            reduceMotion: ReduceMotion.System,
          }),
        );
      }
      return;
    }

    cardProgress.set(
      withTiming(
        0,
        {
          duration: reducedMotion ? 120 : 175,
          easing: EASE_OUT,
          reduceMotion: ReduceMotion.System,
        },
        (finished) => {
          if (finished) {
            scheduleOnRN(finishRetract);
          }
        },
      ),
    );
  }, [cardProgress, closing, finishRetract, reducedMotion]);

  // Safety timeout so close never lingers if an animation callback is skipped on Web/resize.
  useEffect(() => {
    if (!closing) return undefined;
    const id = setTimeout(finishRetract, 240);
    return () => clearTimeout(id);
  }, [closing, finishRetract]);

  // Retract smoothly when keyboard moves or Escape is pressed on Web.
  useEffect(() => {
    if (Platform.OS === 'web') {
      const win = globalThis as unknown as {
        addEventListener?: (t: string, fn: (e: KeyboardEvent) => void) => void;
        removeEventListener?: (t: string, fn: (e: KeyboardEvent) => void) => void;
      };
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          onRequestClose();
        }
      };
      const onResize = () => onRequestClose();
      win.addEventListener?.('keydown', onKeyDown);
      win.addEventListener?.('resize', onResize as unknown as (e: KeyboardEvent) => void);
      return () => {
        win.removeEventListener?.('keydown', onKeyDown);
        win.removeEventListener?.('resize', onResize as unknown as (e: KeyboardEvent) => void);
      };
    }

    const willHide = Keyboard.addListener('keyboardWillHide', onRequestClose);
    const didHide = Keyboard.addListener('keyboardDidHide', onRequestClose);
    const willShow = Keyboard.addListener('keyboardWillShow', onRequestClose);
    return () => {
      willHide.remove();
      didHide.remove();
      willShow.remove();
    };
  }, [onRequestClose]);

  const handleSelect = useCallback(
    (item: BubbleMenuItem) => {
      if (closing) return;
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync();
      }
      item.onPress();
      if (!spec.keepOpenOnSelect) {
        onRequestClose();
      }
    },
    [closing, onRequestClose, spec.keepOpenOnSelect],
  );

  const safeMargin = 12;
  const menuWidth = Math.min(spec.preferredWidth, Math.max(180, winWidth - safeMargin * 2));
  const anchorCenterX = spec.anchor.x + spec.anchor.width / 2;
  const rawLeft = anchorCenterX - menuWidth / 2;
  const left = Math.max(safeMargin, Math.min(rawLeft, winWidth - menuWidth - safeMargin));
  const menuCenterX = left + menuWidth / 2;
  const originDx = (anchorCenterX - menuCenterX) * 0.55;
  const bottomOffset = Math.max(16, winHeight - spec.anchor.y + 10);

  const isDark = mode === 'dark';
  const scrimBg = isDark ? 'rgba(4, 8, 16, 0.34)' : 'rgba(15, 23, 42, 0.14)';
  const cardBg = isDark ? '#172236' : colors.surface;
  const cardBorder = isDark ? 'rgba(148, 197, 255, 0.32)' : 'rgba(15, 23, 42, 0.14)';
  const dividerColor = isDark ? 'rgba(148, 186, 235, 0.14)' : 'rgba(15, 23, 42, 0.08)';

  const scrimAnimStyle = useAnimatedStyle(() => ({
    opacity: Math.max(0, Math.min(1, cardProgress.get())),
  }));

  const cardAnimStyle = useAnimatedStyle(() => {
    const t = cardProgress.get();
    const clampedOpacity = Math.max(0, Math.min(1, t * 1.4));
    if (reducedMotion) {
      return { opacity: clampedOpacity };
    }
    const inv = 1 - t;
    return {
      opacity: clampedOpacity,
      transform: [
        { translateX: inv * originDx },
        { translateY: inv * 20 },
        { scale: 0.8 + 0.2 * t },
      ],
    };
  });

  return (
    <View
      pointerEvents={closing ? 'none' : 'box-none'}
      style={[StyleSheet.absoluteFill, { zIndex: 900 }]}
    >
      {/* Subtle animated scrim + tap-outside dismiss (keeps keyboard locked!) */}
      <Animated.View
        pointerEvents="box-none"
        style={[StyleSheet.absoluteFill, { backgroundColor: scrimBg }, scrimAnimStyle]}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Dismiss menu"
          onPress={onRequestClose}
          style={StyleSheet.absoluteFill}
        />
      </Animated.View>

      {/* Single connected floating popover card with crisp rim + deep drop shadow */}
      <Animated.View
        style={[
          {
            position: 'absolute',
            left,
            bottom: bottomOffset,
            width: menuWidth,
            borderRadius: 16,
            borderCurve: 'continuous',
            backgroundColor: cardBg,
            borderWidth: 1,
            borderColor: cardBorder,
            ...(Platform.OS === 'web'
              ? {
                  boxShadow: isDark
                    ? '0 18px 44px rgba(0, 0, 0, 0.85), 0 6px 16px rgba(0, 0, 0, 0.65), inset 0 1px 0 rgba(255, 255, 255, 0.09)'
                    : '0 14px 34px rgba(15, 23, 42, 0.18), 0 4px 12px rgba(15, 23, 42, 0.10)',
                }
              : {
                  shadowColor: '#000000',
                  shadowOpacity: isDark ? 0.68 : 0.22,
                  shadowRadius: isDark ? 22 : 16,
                  shadowOffset: { width: 0, height: 10 },
                  elevation: 16,
                }),
          },
          cardAnimStyle,
        ]}
      >
        <View
          style={{
            borderRadius: 15,
            borderCurve: 'continuous',
            overflow: 'hidden',
          }}
        >
          {spec.items.map((item, idx) => (
            <PopoverRow
              key={item.key}
              item={item}
              index={idx}
              total={spec.items.length}
              closing={closing}
              showCheckSlot={Boolean(spec.keepOpenOnSelect)}
              dividerColor={dividerColor}
              onSelect={handleSelect}
            />
          ))}
        </View>
      </Animated.View>
    </View>
  );
}
