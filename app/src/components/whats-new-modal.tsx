import * as Haptics from 'expo-haptics';
import { useRouter, type Href } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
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

import { isValidReleaseCtaRoute } from '@/data/releases';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ReleaseAccent, ReleaseNote } from '@/types/bridge';

import { Icon } from './icon';
import { ReleaseSlideScene } from './whats-new-scenes';

const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

function accentColor(
  accent: ReleaseAccent,
  colors: ReturnType<typeof useAppTheme>['colors'],
): string {
  switch (accent) {
    case 'success':
      return colors.success;
    case 'warning':
      return colors.warning;
    case 'human':
    case 'accent':
    default:
      return colors.accent;
  }
}

function HighlightRow({
  label,
  detail,
  dotColor,
  index,
  slideKey,
}: {
  label: string;
  detail: string;
  dotColor: string;
  index: number;
  slideKey: string;
}) {
  const { colors } = useAppTheme();
  const reduced = useReducedMotion();
  const progress = useSharedValue(0);

  useEffect(() => {
    if (reduced) {
      progress.set(withTiming(1, { duration: 140, easing: EASE_OUT }));
      return;
    }
    progress.set(0);
    progress.set(
      withDelay(
        80 + index * 55,
        withTiming(1, { duration: 240, easing: EASE_OUT, reduceMotion: ReduceMotion.System }),
      ),
    );
  }, [index, progress, reduced, slideKey]);

  const animStyle = useAnimatedStyle(() => {
    const p = progress.get();
    return {
      opacity: p,
      transform: reduced ? [] : [{ translateY: (1 - p) * 10 }],
    };
  });

  return (
    <Animated.View
      style={[
        {
          flexDirection: 'row',
          alignItems: 'flex-start',
          gap: spacing.sm,
          paddingVertical: 7,
          paddingHorizontal: spacing.md,
          borderRadius: radius.md,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
        },
        animStyle,
      ]}
    >
      <View
        style={{
          width: 8,
          height: 8,
          borderRadius: 4,
          backgroundColor: dotColor,
          marginTop: 6,
        }}
      />
      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>{label}</Text>
        <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
          {detail}
        </Text>
      </View>
    </Animated.View>
  );
}

export function WhatsNewModal() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const reduced = useReducedMotion();
  const {
    releases,
    latestRelease,
    pendingApprovals,
    pendingApprovalsTotal,
    projects,
    activeProjectSlug,
    whatsNewOpen,
    whatsNewInitialVersion,
    closeWhatsNew,
  } = useBridgeStore();

  const approvalBannerLabel = useMemo(() => {
    const noun = pendingApprovalsTotal === 1 ? 'approval' : 'approvals';
    const waitingSlugs = Array.from(new Set(pendingApprovals.map((a) => a.project_slug)));
    const otherSlugs = waitingSlugs.filter((s) => s !== activeProjectSlug);
    if (otherSlugs.length === 1 && waitingSlugs.length === 1) {
      const name = projects.find((p) => p.slug === otherSlugs[0])?.name || otherSlugs[0];
      return `${pendingApprovalsTotal} ${noun} waiting in ${name} — jump to Activity`;
    }
    if (otherSlugs.length > 0) {
      return `${pendingApprovalsTotal} ${noun} waiting across projects — jump to Activity`;
    }
    return `${pendingApprovalsTotal} ${noun} waiting — jump to Activity`;
  }, [activeProjectSlug, pendingApprovals, pendingApprovalsTotal, projects]);

  const [selectedVersion, setSelectedVersion] = useState<string>('');
  const [slideIndex, setSlideIndex] = useState(0);
  const [slideDir, setSlideDir] = useState<1 | -1>(1);
  const wasOpenRef = React.useRef(false);
  const slideScrollRef = React.useRef<React.ComponentRef<typeof ScrollView>>(null);
  const webTouchStartRef = React.useRef<{ x: number; y: number } | null>(null);

  const activeRelease: ReleaseNote | null = useMemo(() => {
    if (releases.length === 0) return null;
    if (selectedVersion) {
      const found = releases.find((r) => r.version === selectedVersion);
      if (found) return found;
    }
    return latestRelease ?? releases[0] ?? null;
  }, [latestRelease, releases, selectedVersion]);

  const slides = activeRelease?.slides ?? [];
  const totalSlides = slides.length;
  const currentSlide = slides[Math.min(slideIndex, Math.max(totalSlides - 1, 0))] ?? null;
  const isFirst = slideIndex <= 0;
  const isLast = slideIndex >= totalSlides - 1;

  // Reset version & slide index strictly on open (false -> true), never on background reloads.
  useEffect(() => {
    const justOpened = whatsNewOpen && !wasOpenRef.current;
    wasOpenRef.current = whatsNewOpen;
    if (!justOpened) return;
    const targetVer = whatsNewInitialVersion || latestRelease?.version || releases[0]?.version || '';
    setSelectedVersion(targetVer);
    setSlideIndex(0);
    setSlideDir(1);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [whatsNewOpen, whatsNewInitialVersion]);

  // Modal backdrop + card spring entrance.
  const modalAnim = useSharedValue(0);
  useEffect(() => {
    if (!whatsNewOpen) {
      modalAnim.set(0);
      return;
    }
    if (reduced) {
      modalAnim.set(withTiming(1, { duration: 160, easing: EASE_OUT }));
      return;
    }
    modalAnim.set(0);
    modalAnim.set(
      withSpring(1, { duration: 340, dampingRatio: 0.88, reduceMotion: ReduceMotion.System }),
    );
  }, [modalAnim, reduced, whatsNewOpen]);

  // Per-slide transition + interactive drag offset on the UI thread.
  const slideEnter = useSharedValue(1);
  const dragX = useSharedValue(0);

  useEffect(() => {
    if (!whatsNewOpen) return;
    slideScrollRef.current?.scrollTo({ y: 0, animated: false });
    dragX.set(0);
    if (reduced) {
      slideEnter.set(withTiming(1, { duration: 150, easing: EASE_OUT }));
      return;
    }
    slideEnter.set(0);
    slideEnter.set(
      withTiming(1, { duration: 240, easing: EASE_OUT, reduceMotion: ReduceMotion.System }),
    );
  }, [dragX, reduced, slideIndex, selectedVersion, slideEnter, whatsNewOpen]);

  const triggerSelectionHaptic = useCallback(() => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  }, []);

  const goToSlide = useCallback(
    (nextIndex: number) => {
      if (totalSlides <= 0) return;
      const clamped = Math.max(0, Math.min(totalSlides - 1, nextIndex));
      if (clamped === slideIndex) return;
      setSlideDir(clamped > slideIndex ? 1 : -1);
      setSlideIndex(clamped);
      triggerSelectionHaptic();
    },
    [slideIndex, totalSlides, triggerSelectionHaptic],
  );

  const handleDismiss = useCallback(
    (completed: boolean) => {
      if (Platform.OS !== 'web') {
        if (completed) {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
        } else {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
        }
      }
      void closeWhatsNew(true, activeRelease?.version);
    },
    [activeRelease?.version, closeWhatsNew],
  );

  const handleCtaPress = useCallback(() => {
    if (!currentSlide?.cta_route || !isValidReleaseCtaRoute(currentSlide.cta_route)) return;
    const target = currentSlide.cta_route as Href;
    if (Platform.OS !== 'web') {
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    }
    void closeWhatsNew(true, activeRelease?.version);
    router.push(target);
  }, [activeRelease?.version, closeWhatsNew, currentSlide, router]);

  // Keyboard navigation on Web (ArrowLeft / ArrowRight / Escape).
  useEffect(() => {
    if (!whatsNewOpen || Platform.OS !== 'web' || typeof window === 'undefined') return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        handleDismiss(false);
      } else if (event.key === 'ArrowRight') {
        event.preventDefault();
        if (isLast) {
          handleDismiss(true);
        } else {
          goToSlide(slideIndex + 1);
        }
      } else if (event.key === 'ArrowLeft') {
        event.preventDefault();
        if (!isFirst) {
          goToSlide(slideIndex - 1);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [goToSlide, handleDismiss, isFirst, isLast, slideIndex, whatsNewOpen]);

  // UI-thread horizontal swipe gesture with velocity + distance commit and rubber-band resistance.
  // Composed with Gesture.Native() on native so vertical ScrollView scrolling is never blocked;
  // on Web we bypass GestureDetector (which sets touch-action: none and breaks iOS Safari scrolling)
  // and use passive touch-start/end swipe detection instead.
  const canGoPrev = !isFirst;
  const canGoNext = !isLast;
  const panGesture = useMemo(
    () =>
      Gesture.Simultaneous(
        Gesture.Native(),
        Gesture.Pan()
          .activeOffsetX([-18, 18])
          .failOffsetY([-14, 14])
          .onUpdate((e) => {
            const tx = e.translationX;
            const hittingEdge = (tx > 0 && !canGoPrev) || (tx < 0 && !canGoNext);
            dragX.set(hittingEdge ? tx * 0.28 : tx * 0.72);
          })
          .onEnd((e) => {
            const commitNext = canGoNext && (e.translationX < -56 || e.velocityX < -420);
            const commitPrev = canGoPrev && (e.translationX > 56 || e.velocityX > 420);
            dragX.set(
              withSpring(0, {
                duration: 320,
                dampingRatio: 0.85,
                velocity: e.velocityX,
                reduceMotion: ReduceMotion.System,
              }),
            );
            if (commitNext) {
              scheduleOnRN(goToSlide, slideIndex + 1);
            } else if (commitPrev) {
              scheduleOnRN(goToSlide, slideIndex - 1);
            }
          }),
      ),
    [canGoNext, canGoPrev, dragX, goToSlide, slideIndex],
  );

  const backdropStyle = useAnimatedStyle(() => ({
    opacity: modalAnim.get(),
  }));

  const cardStyle = useAnimatedStyle(() => {
    const p = modalAnim.get();
    return {
      opacity: p,
      transform: reduced ? [] : [{ translateY: (1 - p) * 18 }, { scale: 0.95 + 0.05 * p }],
    };
  });

  const slideContentStyle = useAnimatedStyle(() => {
    const p = slideEnter.get();
    const dx = dragX.get();
    return {
      opacity: p,
      transform: reduced
        ? [{ translateX: dx }]
        : [{ translateX: dx + (1 - p) * slideDir * 22 }],
    };
  });

  if (!whatsNewOpen || !activeRelease || !currentSlide) {
    return null;
  }

  const slideAccent = accentColor(currentSlide.accent, colors);
  const slideKey = `${activeRelease.version}:${currentSlide.id}`;

  return (
    <Modal
      visible={whatsNewOpen}
      transparent
      animationType="none"
      statusBarTranslucent
      onRequestClose={() => handleDismiss(false)}
    >
      <Animated.View
        style={[
          {
            flex: 1,
            backgroundColor: colors.overlay,
            alignItems: 'center',
            justifyContent: 'center',
            padding: spacing.lg,
          },
          backdropStyle,
        ]}
      >
        <Pressable
          accessibilityLabel="Close What's New"
          onPress={() => handleDismiss(false)}
          style={{ position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 }}
        />

        <Animated.View
          style={[
            {
              width: '100%',
              maxWidth: 560,
              maxHeight: '90%',
              backgroundColor: colors.surface,
              borderRadius: 22,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
            },
            cardStyle,
          ]}
        >
          {/* Header: release badge, version selector (if multiple), close button */}
          <View
            style={{
              flexShrink: 0,
              paddingHorizontal: spacing.lg,
              paddingTop: spacing.md,
              paddingBottom: spacing.sm,
              gap: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    paddingHorizontal: 9,
                    paddingVertical: 4,
                    borderRadius: radius.full,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  }}
                >
                  <Icon name="sparkles" size={12} color={colors.accent} />
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.accent, fontWeight: '800', letterSpacing: 0.4 },
                    ]}
                  >
                    {`v${activeRelease.version}`}
                  </Text>
                </View>
                <Text
                  numberOfLines={1}
                  style={[typography.subhead, { color: colors.text, fontWeight: '700', flexShrink: 1 }]}
                >
                  {activeRelease.title}
                </Text>
              </View>

              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Dismiss What's New"
                hitSlop={8}
                onPress={() => handleDismiss(false)}
                style={({ pressed }) => ({
                  width: 34,
                  height: 34,
                  borderRadius: radius.full,
                  alignItems: 'center',
                  justifyContent: 'center',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                  opacity: pressed ? 0.72 : 1,
                })}
              >
                <Icon name="close" size={16} color={colors.textSecondary} />
              </Pressable>
            </View>

            {/* Optional release switcher when multiple versions exist */}
            {releases.length > 1 ? (
              <ScrollView
                horizontal
                showsHorizontalScrollIndicator={false}
                contentContainerStyle={{ gap: spacing.xs }}
              >
                {releases.map((rel) => {
                  const selected = rel.version === activeRelease.version;
                  return (
                    <Pressable
                      key={rel.version}
                      accessibilityRole="button"
                      onPress={() => {
                        setSelectedVersion(rel.version);
                        setSlideIndex(0);
                        setSlideDir(1);
                        triggerSelectionHaptic();
                      }}
                      style={{
                        paddingHorizontal: 10,
                        paddingVertical: 4,
                        borderRadius: radius.full,
                        backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: selected ? colors.accentBorder : colors.borderSubtle,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: selected ? colors.accent : colors.textMuted,
                            fontWeight: selected ? '700' : '500',
                          },
                        ]}
                      >
                        {`v${rel.version} · ${rel.released_at}`}
                      </Text>
                    </Pressable>
                  );
                })}
              </ScrollView>
            ) : null}

            {/* Waiting approval banner if manually replaying while an approval is pending */}
            {pendingApprovalsTotal > 0 ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  void closeWhatsNew(false);
                  router.push('/');
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  borderRadius: radius.md,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                  opacity: pressed ? 0.8 : 1,
                })}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                  <Icon name="alert" size={14} color={colors.warning} />
                  <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                    {approvalBannerLabel}
                  </Text>
                </View>
                <Icon name="chevron-right" size={14} color={colors.warning} />
              </Pressable>
            ) : null}

            {/* Interactive progress bar segments */}
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, paddingTop: 2 }}>
              {slides.map((s, idx) => {
                const isActive = idx === slideIndex;
                const isPassed = idx < slideIndex;
                return (
                  <Pressable
                    key={s.id}
                    accessibilityRole="button"
                    accessibilityLabel={`Go to slide ${idx + 1} of ${totalSlides}: ${s.title}`}
                    hitSlop={{ top: 8, bottom: 8, left: 2, right: 2 }}
                    onPress={() => goToSlide(idx)}
                    style={{
                      flex: 1,
                      height: 4,
                      borderRadius: 2,
                      backgroundColor: isActive
                        ? slideAccent
                        : isPassed
                          ? colors.accentBorder
                          : colors.neutralBorder,
                    }}
                  />
                );
              })}
            </View>
          </View>

          {/* Swipeable animated slide body */}
          {(() => {
            const slideScrollView = (
              <ScrollView
                ref={slideScrollRef}
                style={{
                  flexShrink: 1,
                  minHeight: 0,
                  ...(Platform.OS === 'web'
                    ? ({ touchAction: 'pan-y', WebkitOverflowScrolling: 'touch' } as object)
                    : null),
                }}
                showsVerticalScrollIndicator={Platform.OS === 'web'}
                contentContainerStyle={{ padding: spacing.lg }}
                onTouchStart={
                  Platform.OS === 'web'
                    ? (e) => {
                        const t = e.nativeEvent.touches?.[0];
                        if (t) {
                          webTouchStartRef.current = { x: t.pageX, y: t.pageY };
                        }
                      }
                    : undefined
                }
                onTouchEnd={
                  Platform.OS === 'web'
                    ? (e) => {
                        const start = webTouchStartRef.current;
                        webTouchStartRef.current = null;
                        const t = e.nativeEvent.changedTouches?.[0];
                        if (!start || !t) return;
                        const dx = t.pageX - start.x;
                        const dy = t.pageY - start.y;
                        if (Math.abs(dx) >= 56 && Math.abs(dx) > Math.abs(dy) * 1.6) {
                          if (dx < 0 && canGoNext) {
                            goToSlide(slideIndex + 1);
                          } else if (dx > 0 && canGoPrev) {
                            goToSlide(slideIndex - 1);
                          }
                        }
                      }
                    : undefined
                }
              >
                <Animated.View style={[{ gap: spacing.md }, slideContentStyle]}>
                  <ReleaseSlideScene
                    scene={currentSlide.scene}
                    accent={currentSlide.accent}
                    eyebrow={currentSlide.eyebrow}
                    active={whatsNewOpen}
                  />

                  <View style={{ gap: 6 }}>
                    <Text
                      style={[
                        typography.caption,
                        { color: slideAccent, fontWeight: '800', letterSpacing: 0.7 },
                      ]}
                    >
                      {currentSlide.eyebrow}
                    </Text>
                    <Text style={[typography.title, { color: colors.text }]}>
                      {currentSlide.title}
                    </Text>
                    <Text style={[typography.body, { color: colors.textSecondary, lineHeight: 22 }]}>
                      {currentSlide.subtitle}
                    </Text>
                  </View>

                  {currentSlide.highlights.length > 0 ? (
                    <View style={{ gap: spacing.xs }}>
                      {currentSlide.highlights.map((item, idx) => (
                        <HighlightRow
                          key={`${slideKey}:${item.label}`}
                          label={item.label}
                          detail={item.detail}
                          dotColor={slideAccent}
                          index={idx}
                          slideKey={slideKey}
                        />
                      ))}
                    </View>
                  ) : null}

                  {currentSlide.cta_label && isValidReleaseCtaRoute(currentSlide.cta_route) ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={handleCtaPress}
                      style={({ pressed }) => ({
                        alignSelf: 'flex-start',
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        minHeight: 38,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.full,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                        {currentSlide.cta_label}
                      </Text>
                      <Icon name="chevron-right" size={14} color={colors.accent} />
                    </Pressable>
                  ) : null}
                </Animated.View>
              </ScrollView>
            );

            return Platform.OS === 'web' ? (
              slideScrollView
            ) : (
              <GestureDetector gesture={panGesture}>{slideScrollView}</GestureDetector>
            );
          })()}

          {/* Footer controls */}
          <View
            style={{
              flexShrink: 0,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.md,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
              backgroundColor: colors.surfaceMuted,
              gap: spacing.sm,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={isFirst ? 'Skip tour' : 'Previous slide'}
              onPress={() => (isFirst ? handleDismiss(false) : goToSlide(slideIndex - 1))}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                opacity: pressed ? 0.7 : 1,
              })}
            >
              {!isFirst ? <Icon name="chevron-left" size={16} color={colors.textSecondary} /> : null}
              <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
                {isFirst ? 'Skip' : 'Back'}
              </Text>
            </Pressable>

            <Text
              style={[
                typography.caption,
                typography.tabular,
                { color: colors.textMuted, fontWeight: '600' },
              ]}
            >
              {`${slideIndex + 1} / ${totalSlides}`}
            </Text>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={isLast ? 'Finish What is New' : 'Next slide'}
              onPress={() => (isLast ? handleDismiss(true) : goToSlide(slideIndex + 1))}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.full,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                backgroundColor: colors.accent,
                opacity: pressed ? 0.82 : 1,
              })}
            >
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                {isLast ? "Let's Go!" : 'Next'}
              </Text>
              <Icon
                name={isLast ? 'check' : 'chevron-right'}
                size={15}
                color={colors.onAccent}
              />
            </Pressable>
          </View>
        </Animated.View>
      </Animated.View>
    </Modal>
  );
}
