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

export interface BubbleMenuItem {
  key: string;
  label: string;
  hint?: string;
  /** Icon badge shown on the left (mutually exclusive with `glyph`). */
  icon?: IconName;
  /** Short typographic glyph badge (e.g. `B`, `I`, `</>`, `❝`) for formatting bubbles. */
  glyph?: string;
  glyphStyle?: { fontWeight?: '600' | '700' | '800'; fontStyle?: 'italic' | 'normal' };
  /** Optional subtle right-side syntax chip (e.g. `**bold**`). */
  rightTag?: string;
  active?: boolean;
  accessibilityRole?: 'button' | 'radio';
  accessibilityLabel: string;
  onPress: () => void;
}

export interface BubbleMenuSpec {
  id: string;
  anchor: BubbleAnchorRect;
  /** Preferred compact floating width (clamped to screen width minus margin). */
  preferredWidth: number;
  items: BubbleMenuItem[];
}

interface ComposerBubbleMenuContextValue {
  activeMenuId: string | null;
  openMenu: (spec: BubbleMenuSpec) => void;
  closeMenu: (id?: string) => void;
}

const ComposerBubbleMenuContext = createContext<ComposerBubbleMenuContextValue>({
  activeMenuId: null,
  openMenu: () => {},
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
      closeMenu,
    }),
    [closeMenu, openMenu, state],
  );

  return (
    <ComposerBubbleMenuContext.Provider value={value}>
      {children}
      {state ? (
        <FloatingBubbleOverlay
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

interface FloatingBubbleItemProps {
  item: BubbleMenuItem;
  index: number;
  total: number;
  closing: boolean;
  originDx: number;
  originDy: number;
  onSelect: (item: BubbleMenuItem) => void;
  onFinalRetract?: () => void;
}

function FloatingBubbleItem({
  item,
  index,
  total,
  closing,
  originDx,
  originDy,
  onSelect,
  onFinalRetract,
}: FloatingBubbleItemProps) {
  const { colors } = useAppTheme();
  const reducedMotion = useReducedMotion();
  const progress = useSharedValue(0);
  const pressedScale = useSharedValue(1);

  const distFromBottom = total - 1 - index;

  useEffect(() => {
    if (!closing) {
      if (reducedMotion) {
        progress.set(withTiming(1, { duration: 140, easing: EASE_OUT }));
      } else {
        progress.set(
          withDelay(
            distFromBottom * 24,
            withSpring(1, {
              duration: 300,
              dampingRatio: 0.78,
              reduceMotion: ReduceMotion.System,
            }),
          ),
        );
      }
      return;
    }

    const closeDelay = reducedMotion ? 0 : index * 16;
    const closeDuration = reducedMotion ? 130 : 185;
    progress.set(
      withDelay(
        closeDelay,
        withTiming(
          0,
          {
            duration: closeDuration,
            easing: EASE_OUT,
            reduceMotion: ReduceMotion.System,
          },
          (finished) => {
            if (finished && onFinalRetract) {
              scheduleOnRN(onFinalRetract);
            }
          },
        ),
      ),
    );
  }, [closing, distFromBottom, index, onFinalRetract, progress, reducedMotion]);

  const animatedStyle = useAnimatedStyle(() => {
    const t = progress.get();
    const pScale = pressedScale.get();
    const clampedOpacity = Math.max(0, Math.min(1, t * 1.35));
    if (reducedMotion) {
      return {
        opacity: clampedOpacity,
        transform: [{ scale: pScale }],
      };
    }
    const inv = 1 - t;
    const scale = (0.72 + 0.28 * t) * pScale;
    return {
      opacity: clampedOpacity,
      transform: [
        { translateX: inv * originDx },
        { translateY: inv * originDy },
        { scale },
      ],
    };
  });

  const active = Boolean(item.active);

  return (
    <Animated.View style={animatedStyle}>
      <Pressable
        accessibilityRole={item.accessibilityRole ?? 'button'}
        accessibilityState={
          item.accessibilityRole === 'radio' ? { checked: active } : undefined
        }
        accessibilityLabel={item.accessibilityLabel}
        pressRetentionOffset={12}
        onPressIn={() => {
          pressedScale.set(withTiming(0.96, { duration: 95, easing: EASE_OUT }));
        }}
        onPressOut={() => {
          pressedScale.set(withTiming(1, { duration: 130, easing: EASE_OUT }));
        }}
        onPress={() => onSelect(item)}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          paddingHorizontal: 12,
          paddingVertical: item.hint ? 8 : 7,
          minHeight: item.hint ? 46 : 40,
          borderRadius: 20,
          borderCurve: 'continuous',
          backgroundColor: pressed ? colors.surfaceMuted : colors.surfaceRaised,
          borderWidth: 1,
          borderColor: active || pressed ? colors.accentBorder : colors.border,
          boxShadow: colors.shadowCard,
        })}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 9,
            flex: 1,
            minWidth: 0,
          }}
        >
          <View
            style={{
              width: 26,
              height: 26,
              borderRadius: 13,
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
                size={13}
                color={active ? colors.onAccent : colors.accent}
              />
            ) : (
              <Text
                style={[
                  typography.caption,
                  {
                    color: active ? colors.onAccent : colors.accent,
                    fontSize: 11,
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
        {active ? (
          <Icon name="check" size={14} color={colors.accent} />
        ) : item.rightTag ? (
          <Text
            numberOfLines={1}
            style={[
              typography.mono,
              {
                fontSize: 11,
                color: colors.textMuted,
              },
            ]}
          >
            {item.rightTag}
          </Text>
        ) : null}
      </Pressable>
    </Animated.View>
  );
}

interface FloatingBubbleOverlayProps {
  spec: BubbleMenuSpec;
  closing: boolean;
  onRequestClose: () => void;
  onRetractComplete: () => void;
}

function FloatingBubbleOverlay({
  spec,
  closing,
  onRequestClose,
  onRetractComplete,
}: FloatingBubbleOverlayProps) {
  const { width: winWidth, height: winHeight } = useWindowDimensions();
  const completedRef = useRef(false);

  const finishRetract = useCallback(() => {
    if (completedRef.current) return;
    completedRef.current = true;
    onRetractComplete();
  }, [onRetractComplete]);

  // Safety timeout so close never lingers if an animation callback is skipped on Web or resize.
  useEffect(() => {
    if (!closing) return undefined;
    const maxWait = Math.max(240, spec.items.length * 20 + 230);
    const id = setTimeout(finishRetract, maxWait);
    return () => clearTimeout(id);
  }, [closing, finishRetract, spec.items.length]);

  // Retract smoothly if the keyboard moves/dismisses so floating bubbles stay anchored.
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
      onRequestClose();
    },
    [closing, onRequestClose],
  );

  const safeMargin = 12;
  const menuWidth = Math.min(spec.preferredWidth, Math.max(160, winWidth - safeMargin * 2));
  const anchorCenterX = spec.anchor.x + spec.anchor.width / 2;
  const rawLeft = anchorCenterX - menuWidth / 2;
  const left = Math.max(safeMargin, Math.min(rawLeft, winWidth - menuWidth - safeMargin));
  const menuCenterX = left + menuWidth / 2;
  const originDx = (anchorCenterX - menuCenterX) * 0.72;

  const bottomOffset = Math.max(16, winHeight - spec.anchor.y + 10);
  const hasHints = spec.items.some((item) => Boolean(item.hint));
  const itemPitch = hasHints ? 53 : 47;
  const lastCloseIndex = spec.items.length - 1;

  return (
    <View
      pointerEvents={closing ? 'none' : 'box-none'}
      style={[StyleSheet.absoluteFill, { zIndex: 900 }]}
    >
      {/* Transparent tap-outside dismiss backdrop (keeps chat bright & keyboard focused) */}
      <Pressable
        accessibilityRole="button"
        accessibilityLabel="Dismiss floating menu"
        onPress={onRequestClose}
        style={StyleSheet.absoluteFill}
      />

      {/* Airy floating bubble stack directly above the tapped trigger button */}
      <View
        pointerEvents="box-none"
        style={{
          position: 'absolute',
          left,
          bottom: bottomOffset,
          width: menuWidth,
          gap: 7,
        }}
      >
        {spec.items.map((item, idx) => {
          const distFromBottom = spec.items.length - 1 - idx;
          const originDy = (distFromBottom + 0.85) * itemPitch;
          return (
            <FloatingBubbleItem
              key={item.key}
              item={item}
              index={idx}
              total={spec.items.length}
              closing={closing}
              originDx={originDx}
              originDy={originDy}
              onSelect={handleSelect}
              onFinalRetract={idx === lastCloseIndex ? finishRetract : undefined}
            />
          );
        })}
      </View>
    </View>
  );
}
