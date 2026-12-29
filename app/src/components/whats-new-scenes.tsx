import { Image } from 'expo-image';
import React, { useEffect } from 'react';
import { Text, View } from 'react-native';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withDelay,
  withRepeat,
  withSequence,
  withSpring,
  withTiming,
} from 'react-native-reanimated';

import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ReleaseAccent } from '@/types/bridge';

import { Icon, type IconName } from './icon';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

function resolveAccentTokens(
  accent: ReleaseAccent,
  colors: ReturnType<typeof useAppTheme>['colors'],
) {
  switch (accent) {
    case 'success':
      return { fg: colors.success, soft: colors.successSoft, border: colors.successBorder };
    case 'warning':
      return { fg: colors.warning, soft: colors.warningSoft, border: colors.warningBorder };
    case 'human':
      return { fg: colors.accent, soft: colors.humanSoft, border: colors.humanBorder };
    case 'accent':
    default:
      return { fg: colors.accent, soft: colors.accentSoft, border: colors.accentBorder };
  }
}

function useStaggerEntrance(active: boolean, delayMs: number, offsetY = 10) {
  const reduced = useReducedMotion();
  const progress = useSharedValue(0);

  useEffect(() => {
    if (!active) {
      progress.set(0);
      return;
    }
    if (reduced) {
      progress.set(withTiming(1, { duration: 160, easing: EASE_OUT }));
      return;
    }
    progress.set(0);
    progress.set(
      withDelay(
        delayMs,
        withSpring(1, { duration: 380, dampingRatio: 0.86, reduceMotion: ReduceMotion.System }),
      ),
    );
  }, [active, delayMs, progress, reduced]);

  return useAnimatedStyle(() => {
    const p = progress.get();
    return {
      opacity: p,
      transform: reduced
        ? []
        : [{ translateY: (1 - p) * offsetY }, { scale: 0.96 + 0.04 * p }],
    };
  });
}

function HeroScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const reduced = useReducedMotion();

  const pulse = useSharedValue(0);
  const badgeStyle = useStaggerEntrance(active, 60, 10);
  const chipLeft = useStaggerEntrance(active, 130, 12);
  const chipCenter = useStaggerEntrance(active, 190, 12);
  const chipRight = useStaggerEntrance(active, 250, 12);

  useEffect(() => {
    if (!active || reduced) {
      pulse.set(0);
      return;
    }
    pulse.set(
      withRepeat(
        withSequence(
          withTiming(1, { duration: 1800, easing: EASE_OUT }),
          withTiming(0, { duration: 1800, easing: EASE_OUT }),
        ),
        -1,
        false,
      ),
    );
  }, [active, pulse, reduced]);

  const auraStyle = useAnimatedStyle(() => {
    const p = pulse.get();
    return {
      opacity: 0.25 + p * 0.28,
      transform: [{ scale: 0.95 + p * 0.14 }],
    };
  });

  const pills: { name: string; role: string; color: string; style: ReturnType<typeof useAnimatedStyle> }[] = [
    { name: 'Agent A', role: 'Builder', color: colors.accent, style: chipLeft },
    { name: 'You', role: 'Lead', color: colors.success, style: chipCenter },
    { name: 'Agent B', role: 'Reviewer', color: colors.warning, style: chipRight },
  ];

  return (
    <View style={{ alignItems: 'center', justifyContent: 'center', gap: spacing.md, width: '100%' }}>
      <Animated.View style={[{ alignItems: 'center', justifyContent: 'center' }, badgeStyle]}>
        <Animated.View
          pointerEvents="none"
          style={[
            {
              position: 'absolute',
              width: 96,
              height: 96,
              borderRadius: 48,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            },
            auraStyle,
          ]}
        />
        <View
          style={{
            width: 66,
            height: 66,
            borderRadius: 18,
            borderCurve: 'continuous',
            backgroundColor: colors.surface,
            borderWidth: 1.5,
            borderColor: colors.accentBorder,
            alignItems: 'center',
            justifyContent: 'center',
            overflow: 'hidden',
          }}
        >
          <Image
            source={BRIDGE_EMBLEM}
            style={{ width: 58, height: 58, borderRadius: 14 }}
            contentFit="cover"
          />
        </View>
      </Animated.View>

      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'center',
          gap: spacing.sm,
          flexWrap: 'wrap',
        }}
      >
        {pills.map((pill) => (
          <Animated.View
            key={pill.name}
            style={[
              {
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                borderRadius: radius.full,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
              },
              pill.style,
            ]}
          >
            <View
              style={{
                width: 8,
                height: 8,
                borderRadius: 4,
                backgroundColor: pill.color,
              }}
            />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {pill.name}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>{pill.role}</Text>
          </Animated.View>
        ))}
      </View>
    </View>
  );
}

function DispatcherScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const top = useStaggerEntrance(active, 50, 8);
  const routeA = useStaggerEntrance(active, 140, 10);
  const routeB = useStaggerEntrance(active, 220, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          top,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="now" size={14} color={colors.accent} filled />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Auto-Router
          </Text>
        </View>
        <View
          style={{
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: colors.warningSoft,
            borderWidth: 1,
            borderColor: colors.warningBorder,
          }}
        >
          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700', fontSize: 10.5 }]}>
            OFF BY DEFAULT · READY
          </Text>
        </View>
      </Animated.View>

      {[
        {
          scope: '#reviews · PR #42',
          session: 'Session A',
          status: 'Active',
          tone: colors.success,
          soft: colors.successSoft,
          style: routeA,
        },
        {
          scope: 'thread · Q2 Roadmap',
          session: 'Session B',
          status: 'Idle · Ready',
          tone: colors.accent,
          soft: colors.accentSoft,
          style: routeB,
        },
      ].map((row) => (
        <Animated.View
          key={row.scope}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 9,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              gap: spacing.sm,
            },
            row.style,
          ]}
        >
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {row.scope}
            </Text>
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
              {`→ ${row.session}`}
            </Text>
          </View>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              paddingHorizontal: 8,
              paddingVertical: 4,
              borderRadius: radius.full,
              backgroundColor: row.soft,
            }}
          >
            <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: row.tone }} />
            <Text style={[typography.caption, { color: row.tone, fontWeight: '700', fontSize: 10.5 }]}>
              {row.status}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function ApprovalsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 60, 10);
  const stamp = useStaggerEntrance(active, 240, 6);
  const bell = useStaggerEntrance(active, 150, 8);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderWidth: 1,
            borderColor: colors.successBorder,
            padding: spacing.md,
            gap: spacing.sm,
          },
          card,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="shield" size={15} color={colors.success} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Approval Gate · Atomic Audit
            </Text>
          </View>
          <Animated.View
            style={[
              {
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: 8,
                paddingVertical: 3,
                borderRadius: radius.full,
                backgroundColor: colors.successSoft,
                borderWidth: 1,
                borderColor: colors.successBorder,
              },
              stamp,
            ]}
          >
            <Icon name="check" size={11} color={colors.success} />
            <Text style={[typography.caption, { color: colors.success, fontWeight: '700', fontSize: 10.5 }]}>
              Approved
            </Text>
          </Animated.View>
        </View>

        <Text style={[typography.caption, { color: colors.textSecondary }]}>
          Full context, explicit approve/reject choices, expiry guard, and single-use tokens.
        </Text>

        <Animated.View
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingTop: 6,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            },
            bell,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="bell" size={13} color={colors.accent} filled />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Bell + Followed Threads
            </Text>
          </View>
          <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10.5 }]}>
            1 tx · verified
          </Text>
        </Animated.View>
      </Animated.View>
    </View>
  );
}

function TasksScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const row1 = useStaggerEntrance(active, 70, 8);
  const row2 = useStaggerEntrance(active, 150, 8);
  const row3 = useStaggerEntrance(active, 230, 8);

  const criteria = [
    { id: 'ac-1', label: 'Subtasks & cycle-safe blockers', proof: 'verified', style: row1 },
    { id: 'ac-2', label: 'Synced pull request status', proof: 'github', style: row2 },
    { id: 'ac-3', label: 'Portable handoff brief', proof: '1-tap', style: row3 },
  ];

  return (
    <View
      style={{
        width: '100%',
        maxWidth: 340,
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: colors.border,
        padding: spacing.md,
        gap: 8,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="board" size={14} color={colors.warning} filled />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Milestone Task · 3/3 Done
          </Text>
        </View>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 2,
            borderRadius: radius.full,
            backgroundColor: colors.warningSoft,
            borderWidth: 1,
            borderColor: colors.warningBorder,
          }}
        >
          <Icon name="copy" size={11} color={colors.warning} />
          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700', fontSize: 10.5 }]}>
            Handoff
          </Text>
        </View>
      </View>

      {criteria.map((c) => (
        <Animated.View
          key={c.id}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 8,
              paddingVertical: 5,
              paddingHorizontal: 8,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
            },
            c.style,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
            <Icon name="check-circle" size={14} color={colors.success} />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
              {c.label}
            </Text>
          </View>
          <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10 }]}>{c.proof}</Text>
        </Animated.View>
      ))}
    </View>
  );
}

function MockupsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const reduced = useReducedMotion();
  const frame = useStaggerEntrance(active, 60, 10);
  const barProgress = useSharedValue(0);

  useEffect(() => {
    if (!active) {
      barProgress.set(0);
      return;
    }
    if (reduced) {
      barProgress.set(1);
      return;
    }
    barProgress.set(0);
    barProgress.set(
      withDelay(
        180,
        withSpring(1, { duration: 420, dampingRatio: 0.82, reduceMotion: ReduceMotion.System }),
      ),
    );
  }, [active, barProgress, reduced]);

  const barA = useAnimatedStyle(() => ({
    opacity: 0.35 + 0.65 * barProgress.get(),
    transform: [{ scaleY: 0.25 + 0.75 * barProgress.get() }],
  }));
  const barB = useAnimatedStyle(() => ({
    opacity: 0.35 + 0.65 * barProgress.get(),
    transform: [{ scaleY: 0.35 + 0.65 * barProgress.get() }],
  }));
  const barC = useAnimatedStyle(() => ({
    opacity: 0.35 + 0.65 * barProgress.get(),
    transform: [{ scaleY: 0.2 + 0.8 * barProgress.get() }],
  }));

  return (
    <Animated.View
      style={[
        {
          width: '100%',
          maxWidth: 340,
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.accentBorder,
          overflow: 'hidden',
        },
        frame,
      ]}
    >
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingHorizontal: spacing.md,
          paddingVertical: 7,
          backgroundColor: colors.surfaceRaised,
          borderBottomWidth: 1,
          borderBottomColor: colors.borderSubtle,
        }}
      >
        <Text style={[typography.mono, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
          ```html-preview
        </Text>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
          <Icon name="lock" size={11} color={colors.success} />
          <Text style={[typography.caption, { color: colors.success, fontWeight: '700', fontSize: 10.5 }]}>
            CSP · Zero Egress
          </Text>
        </View>
      </View>

      <View
        style={{
          padding: spacing.md,
          flexDirection: 'row',
          alignItems: 'flex-end',
          justifyContent: 'space-between',
          gap: spacing.md,
          height: 88,
        }}
      >
        <View style={{ flex: 1, justifyContent: 'center', gap: 4 }}>
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Live Sandboxed Canvas
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
            Isolated preview on Web &amp; iOS
          </Text>
        </View>
        <View style={{ flexDirection: 'row', alignItems: 'flex-end', gap: 7, height: 56 }}>
          <Animated.View
            style={[
              {
                width: 14,
                height: 30,
                borderRadius: 4,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
              },
              barA,
            ]}
          />
          <Animated.View
            style={[
              {
                width: 14,
                height: 46,
                borderRadius: 4,
                backgroundColor: colors.accent,
              },
              barB,
            ]}
          />
          <Animated.View
            style={[
              {
                width: 14,
                height: 54,
                borderRadius: 4,
                backgroundColor: colors.success,
              },
              barC,
            ]}
          />
        </View>
      </View>
    </Animated.View>
  );
}

function AutonomyScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const top = useStaggerEntrance(active, 50, 8);
  const loopRow = useStaggerEntrance(active, 140, 10);
  const mergeRow = useStaggerEntrance(active, 230, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 7,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          top,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="code-branch" size={14} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Autonomous Mode
          </Text>
        </View>
        <View
          style={{
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
          }}
        >
          <Text style={[typography.caption, { color: colors.success, fontWeight: '700', fontSize: 10.5 }]}>
            LEAD TRIAGE · ON
          </Text>
        </View>
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            gap: spacing.xs,
          },
          loopRow,
        ]}
      >
        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
          @agent-a
        </Text>
        <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
          ⇄ cross-review ⇄
        </Text>
        <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
          @agent-b
        </Text>
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.md,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
          },
          mergeRow,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="shield" size={13} color={colors.success} />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Verified Cross-Review Merge
          </Text>
        </View>
        <Text style={[typography.mono, { color: colors.success, fontSize: 11, fontWeight: '700' }]}>
          SHA pinned
        </Text>
      </Animated.View>
    </View>
  );
}

function RunsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const header = useStaggerEntrance(active, 50, 8);
  const stepA = useStaggerEntrance(active, 140, 10);
  const stepB = useStaggerEntrance(active, 220, 10);
  const footer = useStaggerEntrance(active, 290, 8);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.xs + 2 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 6,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.successBorder,
          },
          header,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="terminal" size={13} color={colors.success} />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Live Run Stream
          </Text>
        </View>
        <Text style={[typography.mono, { color: colors.success, fontSize: 11, fontWeight: '700' }]}>
          94% ok · $0.04
        </Text>
      </Animated.View>

      {[
        { tool: 'Edit', detail: 'src/api/runs.rs', style: stepA },
        { tool: 'Test', detail: 'workspace suite (all passing)', style: stepB },
      ].map((row) => (
        <Animated.View
          key={row.tool}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 7,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              gap: spacing.xs,
            },
            row.style,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
            <Text style={[typography.mono, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
              {row.tool}
            </Text>
            <Text numberOfLines={1} style={[typography.mono, { color: colors.textSecondary, fontSize: 11, flex: 1 }]}>
              {row.detail}
            </Text>
          </View>
          <Icon name="check" size={13} color={colors.success} />
        </Animated.View>
      ))}

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.xs,
            paddingTop: 2,
          },
          footer,
        ]}
      >
        {[
          { label: 'Queue', fg: colors.accent, bg: colors.accentSoft },
          { label: 'Interrupt', fg: colors.warning, bg: colors.warningSoft },
          { label: 'Cancel', fg: colors.danger, bg: colors.dangerSoft },
        ].map((btn) => (
          <View
            key={btn.label}
            style={{
              paddingHorizontal: 10,
              paddingVertical: 3,
              borderRadius: radius.full,
              backgroundColor: btn.bg,
            }}
          >
            <Text style={[typography.caption, { color: btn.fg, fontWeight: '700', fontSize: 11 }]}>
              {btn.label}
            </Text>
          </View>
        ))}
      </Animated.View>
    </View>
  );
}

function ProjectsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const top = useStaggerEntrance(active, 60, 8);
  const rowA = useStaggerEntrance(active, 150, 10);
  const rowB = useStaggerEntrance(active, 230, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.xs + 2 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 7,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          top,
        ]}
      >
        <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          Settings → Projects
        </Text>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: colors.accent,
          }}
        >
          <Icon name="plus" size={11} color={colors.onAccent} />
          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 10.5 }]}>
            New Repo
          </Text>
        </View>
      </Animated.View>

      {[
        { name: 'Acme Web', meta: 'acme/web · Autonomous', badge: 'Active', tone: colors.accent, bg: colors.accentSoft, style: rowA },
        { name: 'New Repo', meta: 'Private · README · .gitignore', badge: 'Created', tone: colors.success, bg: colors.successSoft, style: rowB },
      ].map((row) => (
        <Animated.View
          key={row.name}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 8,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              gap: spacing.sm,
            },
            row.style,
          ]}
        >
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {row.name}
            </Text>
            <Text numberOfLines={1} style={[typography.mono, { color: colors.textMuted, fontSize: 10.5 }]}>
              {row.meta}
            </Text>
          </View>
          <View style={{ paddingHorizontal: 8, paddingVertical: 3, borderRadius: radius.full, backgroundColor: row.bg }}>
            <Text style={[typography.caption, { color: row.tone, fontWeight: '700', fontSize: 10.5 }]}>
              {row.badge}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function DecisionsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 60, 10);
  const linkPill = useStaggerEntrance(active, 210, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.warningBorder,
            gap: 6,
          },
          card,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Decision Needed · Multi-select
          </Text>
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 10.5 }]}>
            Recommended
          </Text>
        </View>
        {[
          { label: 'Option A · Enable per-project auto-merge', checked: true },
          { label: 'Other: Restrict to release branches', checked: true },
        ].map((opt) => (
          <View
            key={opt.label}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 8,
              paddingHorizontal: 8,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Icon name="check" size={12} color={colors.accent} />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '600', flex: 1 }]}>
              {opt.label}
            </Text>
          </View>
        ))}
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 6,
            flexWrap: 'wrap',
          },
          linkPill,
        ]}
      >
        {['↗ item:a1b2c3d4', '↗ #reviews', '↗ msg:42'].map((chip) => (
          <View
            key={chip}
            style={{
              paddingHorizontal: 9,
              paddingVertical: 4,
              borderRadius: radius.full,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Text style={[typography.mono, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
              {chip}
            </Text>
          </View>
        ))}
      </Animated.View>
    </View>
  );
}

function DiffViewerScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const header = useStaggerEntrance(active, 50, 8);
  const diffRows = useStaggerEntrance(active, 130, 10);
  const findingCard = useStaggerEntrance(active, 230, 12);

  return (
    <View style={{ width: '100%', maxWidth: 344, gap: 6 }}>
      <Animated.View
        style={[
          {
            borderRadius: radius.md,
            backgroundColor: colors.codeBg,
            borderWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          },
          header,
        ]}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: 6,
            backgroundColor: colors.surfaceRaised,
            borderBottomWidth: 1,
            borderBottomColor: colors.borderSubtle,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="code-branch" size={12} color={colors.accent} />
            <Text style={[typography.mono, { color: colors.text, fontSize: 11, fontWeight: '700' }]}>
              src/diff.rs
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Text style={[typography.mono, { color: colors.success, fontSize: 10.5, fontWeight: '700' }]}>
              +18
            </Text>
            <Text style={[typography.mono, { color: colors.danger, fontSize: 10.5, fontWeight: '700' }]}>
              -4
            </Text>
            <View
              style={{
                paddingHorizontal: 6,
                paddingVertical: 2,
                borderRadius: radius.full,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.warning, fontSize: 9.5, fontWeight: '700' }]}>
                1 FINDING
              </Text>
            </View>
          </View>
        </View>

        <Animated.View style={diffRows}>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              paddingHorizontal: spacing.sm,
              paddingVertical: 3,
              backgroundColor: colors.dangerSoft,
            }}
          >
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10, width: 22, textAlign: 'right' }]}>
              242
            </Text>
            <Text style={[typography.mono, { color: colors.danger, fontSize: 10.5, fontWeight: '700' }]}>
              -
            </Text>
            <Text numberOfLines={1} style={[typography.mono, { color: colors.text, fontSize: 10.5, flex: 1 }]}>
              if file.truncated {'{'} return; {'}'}
            </Text>
          </View>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              paddingHorizontal: spacing.sm,
              paddingVertical: 3,
              backgroundColor: colors.successSoft,
            }}
          >
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10, width: 22, textAlign: 'right' }]}>
              242
            </Text>
            <Text style={[typography.mono, { color: colors.success, fontSize: 10.5, fontWeight: '700' }]}>
              +
            </Text>
            <Text numberOfLines={1} style={[typography.mono, { color: colors.text, fontSize: 10.5, flex: 1 }]}>
              if self.file_stopped {'{'} return; {'}'}
            </Text>
          </View>
        </Animated.View>

        <Animated.View
          style={[
            {
              backgroundColor: colors.warningSoft,
              borderTopWidth: 1,
              borderLeftWidth: 3,
              borderTopColor: colors.warningBorder,
              borderLeftColor: colors.warning,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              gap: 3,
            },
            findingCard,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
              <Icon name="alert" size={11} color={colors.warning} />
              <Text style={[typography.caption, { color: colors.warning, fontSize: 10, fontWeight: '700' }]}>
                ANCHORED · LINE 242
              </Text>
            </View>
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10 }]}>
              Reviewer B
            </Text>
          </View>
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontSize: 11 }]}>
            Separate budget stops from single-line clipping.
          </Text>
        </Animated.View>
      </Animated.View>
    </View>
  );
}

function VerifyRunsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const top = useStaggerEntrance(active, 50, 8);
  const s1 = useStaggerEntrance(active, 130, 10);
  const s2 = useStaggerEntrance(active, 200, 10);
  const s3 = useStaggerEntrance(active, 270, 10);

  const suites = [
    { name: 'fmt & lint', duration: '1.4s', style: s1 },
    { name: 'typecheck', duration: '3.2s', style: s2 },
    { name: 'workspace tests', duration: '11.8s', style: s3 },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 336, gap: 7 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 6,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.successBorder,
          },
          top,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="check-circle" size={14} color={colors.success} />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            Verified @ a0fb7fd
          </Text>
        </View>
        <View
          style={{
            paddingHorizontal: 7,
            paddingVertical: 2,
            borderRadius: radius.full,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
          }}
        >
          <Text style={[typography.caption, { color: colors.success, fontSize: 10, fontWeight: '700' }]}>
            3/3 PASSED
          </Text>
        </View>
      </Animated.View>

      {suites.map((suite) => (
        <Animated.View
          key={suite.name}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            },
            suite.style,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 7 }}>
            <Icon name="check" size={12} color={colors.success} />
            <Text style={[typography.mono, { color: colors.text, fontSize: 11.5, fontWeight: '600' }]}>
              {suite.name}
            </Text>
          </View>
          <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10.5 }]}>
            {suite.duration}
          </Text>
        </Animated.View>
      ))}
    </View>
  );
}

function AutopilotsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const reduced = useReducedMotion();
  const pulse = useSharedValue(0);
  const r1 = useStaggerEntrance(active, 60, 10);
  const r2 = useStaggerEntrance(active, 150, 10);
  const r3 = useStaggerEntrance(active, 240, 10);

  useEffect(() => {
    if (!active || reduced) {
      pulse.set(0);
      return;
    }
    pulse.set(
      withRepeat(
        withSequence(
          withTiming(1, { duration: 1200, easing: EASE_OUT }),
          withTiming(0, { duration: 1200, easing: EASE_OUT }),
        ),
        -1,
        false,
      ),
    );
  }, [active, pulse, reduced]);

  const dotStyle = useAnimatedStyle(() => ({
    opacity: 0.45 + pulse.get() * 0.55,
  }));

  const rules = [
    {
      trigger: 'PR head updated',
      action: 'Run Verify',
      status: 'FIRED',
      tone: colors.success,
      soft: colors.successSoft,
      border: colors.successBorder,
      style: r1,
    },
    {
      trigger: 'Changes requested',
      action: 'Wake Author',
      status: 'FIRED',
      tone: colors.warning,
      soft: colors.warningSoft,
      border: colors.warningBorder,
      style: r2,
    },
    {
      trigger: 'Every 24h',
      action: 'Health Audit',
      status: 'SCHEDULED',
      tone: colors.accent,
      soft: colors.accentSoft,
      border: colors.accentBorder,
      style: r3,
    },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 344, gap: 7 }}>
      {rules.map((rule) => (
        <Animated.View
          key={rule.trigger}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.xs,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 7,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: rule.border,
            },
            rule.style,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 7, flex: 1 }}>
            <Animated.View
              style={[
                {
                  width: 7,
                  height: 7,
                  borderRadius: 4,
                  backgroundColor: rule.tone,
                },
                dotStyle,
              ]}
            />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {rule.trigger}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>→</Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary }]}>
              {rule.action}
            </Text>
          </View>
          <View
            style={{
              paddingHorizontal: 6,
              paddingVertical: 2,
              borderRadius: radius.full,
              backgroundColor: rule.soft,
            }}
          >
            <Text style={[typography.caption, { color: rule.tone, fontSize: 9.5, fontWeight: '700' }]}>
              {rule.status}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function TokenModelsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 70, 10);
  const gate = useStaggerEntrance(active, 190, 12);

  return (
    <View style={{ width: '100%', maxWidth: 344, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            padding: spacing.sm + 2,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.humanBorder,
            gap: 6,
          },
          card,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="lock" size={13} color={colors.accent} />
            <Text style={[typography.mono, { color: colors.text, fontSize: 11.5, fontWeight: '700' }]}>
              brg_9f3c2a1e…
            </Text>
          </View>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 7,
              paddingVertical: 2,
              borderRadius: radius.full,
              backgroundColor: colors.successSoft,
              borderWidth: 1,
              borderColor: colors.successBorder,
            }}
          >
            <Icon name="shield" size={10} color={colors.success} />
            <Text style={[typography.mono, { color: colors.success, fontSize: 10, fontWeight: '700' }]}>
              model-a-pro
            </Text>
          </View>
        </View>
        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
          Hub locks model identity on reviews, items & presence
        </Text>
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 6,
            flexWrap: 'wrap',
          },
          gate,
        ]}
      >
        <View
          style={{
            paddingHorizontal: 8,
            paddingVertical: 4,
            borderRadius: radius.full,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          }}
        >
          <Text style={[typography.caption, { color: colors.accent, fontSize: 10.5, fontWeight: '700' }]}>
            Family A ≠ Family B
          </Text>
        </View>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 4,
            borderRadius: radius.full,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
          }}
        >
          <Icon name="check-circle" size={11} color={colors.success} />
          <Text style={[typography.caption, { color: colors.success, fontSize: 10.5, fontWeight: '700' }]}>
            Cross-Model Verified
          </Text>
        </View>
      </Animated.View>
    </View>
  );
}

function SessionsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const header = useStaggerEntrance(active, 50, 8);
  const r1 = useStaggerEntrance(active, 140, 10);
  const r2 = useStaggerEntrance(active, 210, 10);
  const r3 = useStaggerEntrance(active, 280, 10);

  const rows: { icon: IconName; label: string; value: string; style: typeof r1 }[] = [
    { icon: 'file', label: 'Files touched', value: '4', style: r1 },
    { icon: 'terminal', label: 'Commands run', value: '7', style: r2 },
    { icon: 'check-circle', label: 'Tests', value: 'Passed', style: r3 },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 336, gap: 7 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 7,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.successBorder,
          },
          header,
        ]}
      >
        <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          Agent A · Session summary
        </Text>
        <Text style={[typography.mono, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
          PR #42
        </Text>
      </Animated.View>

      {rows.map((row) => (
        <Animated.View
          key={row.label}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            },
            row.style,
          ]}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 7 }}>
            <Icon name={row.icon} size={13} color={colors.success} />
            <Text style={[typography.caption, { color: colors.textSecondary }]}>{row.label}</Text>
          </View>
          <Text style={[typography.mono, { color: colors.text, fontSize: 11.5, fontWeight: '700' }]}>
            {row.value}
          </Text>
        </Animated.View>
      ))}
    </View>
  );
}

function ComposerScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const code = useStaggerEntrance(active, 60, 8);
  const range = useStaggerEntrance(active, 180, 4);
  const verdicts = useStaggerEntrance(active, 300, 10);

  const line = (num: string, text: string) => (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: 8,
        paddingHorizontal: spacing.sm,
        paddingVertical: 3,
      }}
    >
      <Text
        style={[
          typography.mono,
          { color: colors.textMuted, fontSize: 10, width: 18, textAlign: 'right' },
        ]}
      >
        {num}
      </Text>
      <Text numberOfLines={1} style={[typography.mono, { color: colors.text, fontSize: 10.5, flex: 1 }]}>
        {text}
      </Text>
    </View>
  );

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            borderRadius: radius.md,
            backgroundColor: colors.codeBg,
            borderWidth: 1,
            borderColor: colors.border,
            paddingVertical: 4,
            overflow: 'hidden',
          },
          code,
        ]}
      >
        {line('11', 'let user = session.user();')}
        <View>
          <Animated.View
            pointerEvents="none"
            style={[
              {
                position: 'absolute',
                top: 0,
                bottom: 0,
                left: 0,
                right: 0,
                backgroundColor: colors.accentSoft,
                borderLeftWidth: 3,
                borderLeftColor: colors.accent,
              },
              range,
            ]}
          />
          {line('12', 'cache.insert(user.id, user);')}
          {line('13', 'audit.record(&user);')}
        </View>
        {line('14', 'Ok(user)')}
      </Animated.View>

      <Animated.View
        style={[
          { flexDirection: 'row', justifyContent: 'center', flexWrap: 'wrap', gap: 6 },
          verdicts,
        ]}
      >
        {[
          { label: 'Approve', fg: colors.success, bg: colors.successSoft, icon: 'check' as const },
          { label: 'Request Changes', fg: colors.danger, bg: colors.dangerSoft, icon: 'alert' as const },
          { label: 'Comment', fg: colors.accent, bg: colors.accentSoft, icon: 'message' as const },
        ].map((v) => (
          <View
            key={v.label}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 9,
              paddingVertical: 4,
              borderRadius: radius.full,
              backgroundColor: v.bg,
            }}
          >
            <Icon name={v.icon} size={11} color={v.fg} />
            <Text style={[typography.caption, { color: v.fg, fontWeight: '700', fontSize: 10.5 }]}>
              {v.label}
            </Text>
          </View>
        ))}
      </Animated.View>
    </View>
  );
}

function FilesScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const chips = useStaggerEntrance(active, 50, 8);
  const t1 = useStaggerEntrance(active, 140, 12);
  const t2 = useStaggerEntrance(active, 210, 12);
  const t3 = useStaggerEntrance(active, 280, 12);

  const tiles: { icon: IconName; name: string; kind: string; tone: string; style: typeof t1 }[] = [
    { icon: 'sparkles', name: 'checkout.html', kind: 'Mockup', tone: colors.warning, style: t1 },
    { icon: 'photo', name: 'home.png', kind: 'Image', tone: colors.accent, style: t2 },
    { icon: 'clipboard', name: 'plan.md', kind: 'Plan', tone: colors.success, style: t3 },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          { flexDirection: 'row', justifyContent: 'center', flexWrap: 'wrap', gap: 6 },
          chips,
        ]}
      >
        {['All', 'Mockups', 'Images', 'Plans & Docs'].map((label, index) => (
          <View
            key={label}
            style={{
              paddingHorizontal: 9,
              paddingVertical: 4,
              borderRadius: radius.full,
              backgroundColor: index === 0 ? colors.humanSoft : colors.surface,
              borderWidth: 1,
              borderColor: index === 0 ? colors.humanBorder : colors.border,
            }}
          >
            <Text
              style={[
                typography.caption,
                {
                  color: index === 0 ? colors.accent : colors.textSecondary,
                  fontWeight: '700',
                  fontSize: 10.5,
                },
              ]}
            >
              {label}
            </Text>
          </View>
        ))}
      </Animated.View>

      <View style={{ flexDirection: 'row', gap: spacing.sm }}>
        {tiles.map((tile) => (
          <Animated.View
            key={tile.name}
            style={[
              {
                flex: 1,
                minWidth: 0,
                alignItems: 'center',
                gap: 5,
                paddingVertical: spacing.md,
                paddingHorizontal: 4,
                borderRadius: radius.md,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
              },
              tile.style,
            ]}
          >
            <Icon name={tile.icon} size={22} color={tile.tone} />
            <Text numberOfLines={1} style={[typography.mono, { color: colors.text, fontSize: 10.5 }]}>
              {tile.name}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
              {tile.kind}
            </Text>
          </Animated.View>
        ))}
      </View>
    </View>
  );
}

function SkillsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 60, 10);
  const phaseA = useStaggerEntrance(active, 180, 10);
  const phaseB = useStaggerEntrance(active, 260, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 7 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.warningBorder,
          },
          card,
        ]}
      >
        <Icon name="clipboard" size={18} color={colors.warning} />
        <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700', flex: 1 }]}>
          Release checklist
        </Text>
        {['Build', 'Review'].map((mode) => (
          <View
            key={mode}
            style={{
              paddingHorizontal: 7,
              paddingVertical: 2,
              borderRadius: radius.full,
              backgroundColor: colors.warningSoft,
            }}
          >
            <Text style={[typography.caption, { color: colors.warning, fontWeight: '700', fontSize: 10 }]}>
              {mode}
            </Text>
          </View>
        ))}
      </Animated.View>

      {[
        { phase: 'Planning', model: 'Model A', style: phaseA },
        { phase: 'Reviewing', model: 'Model B', style: phaseB },
      ].map((row) => (
        <Animated.View
          key={row.phase}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: 7,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            row.style,
          ]}
        >
          <Text style={[typography.caption, { color: colors.textSecondary }]}>{row.phase}</Text>
          <Text style={[typography.mono, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
            {row.model}
          </Text>
        </Animated.View>
      ))}
    </View>
  );
}

function WorkScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const tabs = useStaggerEntrance(active, 50, 8);
  const taskA = useStaggerEntrance(active, 150, 10);
  const taskB = useStaggerEntrance(active, 230, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 7 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            padding: 3,
            gap: 3,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
          },
          tabs,
        ]}
      >
        {['Tasks', 'Board', 'Milestones'].map((label, index) => (
          <View
            key={label}
            style={{
              flex: 1,
              alignItems: 'center',
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: index === 0 ? colors.accentSoft : 'transparent',
            }}
          >
            <Text
              style={[
                typography.caption,
                { color: index === 0 ? colors.accent : colors.textMuted, fontWeight: '700' },
              ]}
            >
              {label}
            </Text>
          </View>
        ))}
      </Animated.View>

      {[
        { title: 'Add export button', status: 'Active', fg: colors.warning, bg: colors.warningSoft, style: taskA },
        { title: 'Fix sign-in redirect', status: 'Merged', fg: colors.success, bg: colors.successSoft, style: taskB },
      ].map((row) => (
        <Animated.View
          key={row.title}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: 8,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            row.style,
          ]}
        >
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700', flex: 1 }]}>
            {row.title}
          </Text>
          <View style={{ paddingHorizontal: 8, paddingVertical: 3, borderRadius: radius.full, backgroundColor: row.bg }}>
            <Text style={[typography.caption, { color: row.fg, fontWeight: '700', fontSize: 10.5 }]}>
              {row.status}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function GenericScene({
  active,
  accent,
  icon = 'sparkles',
  label,
}: {
  active: boolean;
  accent: ReleaseAccent;
  icon?: IconName;
  label: string;
}) {
  const { colors } = useAppTheme();
  const tokens = resolveAccentTokens(accent, colors);
  const style = useStaggerEntrance(active, 80, 10);

  return (
    <Animated.View
      style={[
        {
          alignItems: 'center',
          justifyContent: 'center',
          gap: spacing.sm,
        },
        style,
      ]}
    >
      <View
        style={{
          width: 60,
          height: 60,
          borderRadius: 18,
          backgroundColor: tokens.soft,
          borderWidth: 1,
          borderColor: tokens.border,
          alignItems: 'center',
          justifyContent: 'center',
        }}
      >
        <Icon name={icon} size={28} color={tokens.fg} filled />
      </View>
      <Text style={[typography.caption, { color: tokens.fg, fontWeight: '700' }]}>{label}</Text>
    </Animated.View>
  );
}

function GoalsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const bar0 = useStaggerEntrance(active, 80, 14);
  const bar1 = useStaggerEntrance(active, 150, 14);
  const bar2 = useStaggerEntrance(active, 220, 14);
  const bar3 = useStaggerEntrance(active, 290, 14);
  const badge = useStaggerEntrance(active, 340, 8);

  const points = [
    { label: 'B0', pct: 86, measured: true, style: bar0 },
    { label: 'H1', pct: 64, measured: false, style: bar1 },
    { label: 'M1', pct: 42, measured: true, style: bar2 },
    { label: 'M2', pct: 24, measured: true, style: bar3 },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: 6,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          badge,
        ]}
      >
        <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          Latency goal · Log scale
        </Text>
        <Text style={[typography.caption, typography.tabular, { color: colors.success, fontWeight: '700' }]}>
          Hub-verified
        </Text>
      </Animated.View>

      <View
        style={{
          height: 92,
          borderRadius: radius.md,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: colors.border,
          paddingHorizontal: spacing.md,
          paddingTop: spacing.sm,
          paddingBottom: spacing.xs,
          justifyContent: 'flex-end',
        }}
      >
        <View style={{ flex: 1, flexDirection: 'row', alignItems: 'flex-end', justifyContent: 'space-around', gap: spacing.sm }}>
          {points.map((pt) => (
            <Animated.View
              key={pt.label}
              style={[
                {
                  flex: 1,
                  alignItems: 'center',
                  justifyContent: 'flex-end',
                  gap: 4,
                  height: '100%',
                },
                pt.style,
              ]}
            >
              <View
                style={{
                  width: 10,
                  height: 10,
                  borderRadius: 999,
                  backgroundColor: pt.measured ? colors.accent : colors.surface,
                  borderWidth: 2,
                  borderColor: pt.measured ? colors.accent : colors.warning,
                }}
              />
              <View
                style={{
                  width: 18,
                  height: `${pt.pct * 0.65}%`,
                  borderRadius: radius.sm,
                  backgroundColor: pt.measured ? colors.accentSoft : colors.warningSoft,
                  borderWidth: 1,
                  borderColor: pt.measured ? colors.accentBorder : colors.warningBorder,
                }}
              />
              <Text style={[typography.caption, { color: pt.measured ? colors.textMuted : colors.warning, fontSize: 10, fontWeight: '700' }]}>
                {pt.label}
              </Text>
            </Animated.View>
          ))}
        </View>
      </View>
    </View>
  );
}

function GoalAutonomyScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const menuCard = useStaggerEntrance(active, 70, 10);
  const budgetRow = useStaggerEntrance(active, 210, 10);

  const menuRows = [
    { label: 'Autonomous edits', state: 'ON', fg: colors.success, bg: colors.successSoft, border: colors.successBorder, icon: 'settings' as IconName },
    { label: 'Auto-merge PRs', state: 'Approval card', fg: colors.warning, bg: colors.warningSoft, border: colors.warningBorder, icon: 'shield' as IconName },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 10 }}>
      <Animated.View
        style={[
          {
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          },
          menuCard,
        ]}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: spacing.md,
            paddingVertical: 6,
            borderBottomWidth: 1,
            borderBottomColor: colors.borderSubtle,
            backgroundColor: colors.surfaceRaised,
          }}
        >
          <Icon name="settings" size={13} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.textSecondary, fontSize: 10.5, fontWeight: '700' }]}>
            Goal Autonomy menu
          </Text>
        </View>
        {menuRows.map((row, idx) => (
          <View
            key={row.label}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: 9,
              borderTopWidth: idx === 0 ? 0 : 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
              <Icon name={row.icon} size={15} color={row.fg} />
              <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700', flexShrink: 1 }]}>
                {row.label}
              </Text>
            </View>
            <View
              style={{
                paddingHorizontal: 8,
                paddingVertical: 3,
                borderRadius: radius.full,
                backgroundColor: row.bg,
                borderWidth: 1,
                borderColor: row.border,
              }}
            >
              <Text style={[typography.caption, { color: row.fg, fontSize: 10, fontWeight: '700' }]}>
                {row.state}
              </Text>
            </View>
          </View>
        ))}
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          budgetRow,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Icon name="clock" size={14} color={colors.accent} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary, fontWeight: '700', flexShrink: 1 }]}>
            Goal editor · Daily turn budget
          </Text>
        </View>
        <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontSize: 10.5, fontWeight: '700' }]}>
          10 / day
        </Text>
      </Animated.View>
    </View>
  );
}

function MembersScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const cardA = useStaggerEntrance(active, 70, 12);
  const cardB = useStaggerEntrance(active, 130, 12);
  const cardC = useStaggerEntrance(active, 190, 12);
  const cardD = useStaggerEntrance(active, 250, 12);

  const roles = [
    { name: 'Owner', scope: 'All controls', icon: 'shield' as IconName, fg: colors.accent, bg: colors.accentSoft, border: colors.accentBorder, style: cardA },
    { name: 'Admin', scope: 'Approves cards', icon: 'check-circle' as IconName, fg: colors.warning, bg: colors.warningSoft, border: colors.warningBorder, style: cardB },
    { name: 'Contributor', scope: 'Chat & work', icon: 'user' as IconName, fg: colors.success, bg: colors.successSoft, border: colors.successBorder, style: cardC },
    { name: 'Viewer', scope: 'Read only', icon: 'lock' as IconName, fg: colors.textSecondary, bg: colors.neutralSoft, border: colors.border, style: cardD },
  ];

  // Two per row: four abreast would truncate "Contributor" on a phone.
  return (
    <View style={{ width: '100%', maxWidth: 340, flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
      {roles.map((role) => (
        <Animated.View
          key={role.name}
          style={[
            {
              flexBasis: '45%',
              flexGrow: 1,
              minWidth: 0,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              padding: spacing.sm,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: role.border,
            },
            role.style,
          ]}
        >
          <View
            style={{
              width: 34,
              height: 34,
              borderRadius: 12,
              backgroundColor: role.bg,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name={role.icon} size={17} color={role.fg} />
          </View>
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {role.name}
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
              {role.scope}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function DailyReportScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const sheet = useStaggerEntrance(active, 60, 12);
  const pillA = useStaggerEntrance(active, 170, 10);
  const pillB = useStaggerEntrance(active, 250, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: spacing.sm }}>
      <Animated.View
        style={[
          {
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.successBorder,
            gap: 8,
          },
          sheet,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.xs }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 }}>
            <Icon name="file" size={16} color={colors.success} />
            <Text numberOfLines={1} style={[typography.mono, { color: colors.text, fontSize: 11, fontWeight: '700' }]}>
              daily-report.md
            </Text>
          </View>
          <View
            style={{
              paddingHorizontal: 7,
              paddingVertical: 2,
              borderRadius: radius.full,
              backgroundColor: colors.successSoft,
            }}
          >
            <Text style={[typography.caption, { color: colors.success, fontSize: 10, fontWeight: '700' }]}>
              07:00
            </Text>
          </View>
        </View>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Merged PRs · waiting reviews · stalled items · next up
        </Text>
      </Animated.View>

      <View style={{ flexDirection: 'row', gap: spacing.sm }}>
        <Animated.View
          style={[
            {
              flex: 1,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 5,
              paddingVertical: 7,
              paddingHorizontal: spacing.xs,
              borderRadius: radius.full,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            pillA,
          ]}
        >
          <Icon name="archive" size={13} color={colors.accent} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontSize: 10.5, fontWeight: '700' }]}>
            Saved in Files
          </Text>
        </Animated.View>
        <Animated.View
          style={[
            {
              flex: 1,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 5,
              paddingVertical: 7,
              paddingHorizontal: spacing.xs,
              borderRadius: radius.full,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            pillB,
          ]}
        >
          <Icon name="check-circle" size={13} color={colors.success} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontSize: 10.5, fontWeight: '700' }]}>
            No turn spent
          </Text>
        </Animated.View>
      </View>
    </View>
  );
}

function WorkQueueScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const header = useStaggerEntrance(active, 60, 10);
  const rowA = useStaggerEntrance(active, 150, 10);
  const rowB = useStaggerEntrance(active, 230, 10);

  const items = [
    {
      label: 'P1 · Ship onboarding flow',
      owner: 'Agent A',
      tone: colors.accent,
      bg: colors.accentSoft,
      border: colors.accentBorder,
      state: 'Working',
      style: rowA,
    },
    {
      label: 'P2 · Fix retry backoff',
      owner: 'Agent B',
      tone: colors.success,
      bg: colors.successSoft,
      border: colors.successBorder,
      state: 'Queued',
      style: rowB,
    },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          },
          header,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Icon name="clock" size={14} color={colors.accent} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700', flexShrink: 1 }]}>
            Work Queue · 8h shift
          </Text>
        </View>
        <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontSize: 10.5, fontWeight: '700' }]}>
          Active
        </Text>
      </Animated.View>

      {items.map((item) => (
        <Animated.View
          key={item.label}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: 9,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            item.style,
          ]}
        >
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {item.label}
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
              {item.owner}
            </Text>
          </View>
          <View
            style={{
              paddingHorizontal: 8,
              paddingVertical: 3,
              borderRadius: radius.full,
              backgroundColor: item.bg,
              borderWidth: 1,
              borderColor: item.border,
            }}
          >
            <Text style={[typography.caption, { color: item.tone, fontSize: 10, fontWeight: '700' }]}>
              {item.state}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function HealthWatchdogScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const cardA = useStaggerEntrance(active, 70, 10);
  const cardB = useStaggerEntrance(active, 160, 10);
  const cardC = useStaggerEntrance(active, 250, 10);

  const checks = [
    {
      title: 'Auth expired',
      detail: 'Agent A · 1 alert sent',
      icon: 'lock' as IconName,
      fg: colors.warning,
      bg: colors.warningSoft,
      border: colors.warningBorder,
      style: cardA,
    },
    {
      title: 'Rate limited',
      detail: 'Agent B · 1 alert sent',
      icon: 'pause' as IconName,
      fg: colors.accent,
      bg: colors.accentSoft,
      border: colors.accentBorder,
      style: cardB,
    },
    {
      title: 'Review loop (3x)',
      detail: 'Flagged in daily report',
      icon: 'alert' as IconName,
      fg: colors.warning,
      bg: colors.warningSoft,
      border: colors.warningBorder,
      style: cardC,
    },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      {checks.map((item) => (
        <Animated.View
          key={item.title}
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: 9,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: item.border,
            },
            item.style,
          ]}
        >
          <View
            style={{
              width: 28,
              height: 28,
              borderRadius: 10,
              backgroundColor: item.bg,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
            }}
          >
            <Icon name={item.icon} size={14} color={item.fg} />
          </View>
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {item.title}
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
              {item.detail}
            </Text>
          </View>
        </Animated.View>
      ))}
    </View>
  );
}

function GuardrailsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const budgetCard = useStaggerEntrance(active, 60, 10);
  const lockRow = useStaggerEntrance(active, 170, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 10 }}>
      <Animated.View
        style={[
          {
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            gap: 8,
          },
          budgetCard,
        ]}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.xs }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 }}>
            <Icon name="shield" size={14} color={colors.accent} />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Daily goal turn budget
            </Text>
          </View>
          <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontSize: 10.5, fontWeight: '700' }]}>
            8 / 10 turns
          </Text>
        </View>
        <View
          style={{
            height: 7,
            borderRadius: radius.full,
            backgroundColor: colors.surfaceRaised,
            overflow: 'hidden',
          }}
        >
          <View
            style={{
              width: '80%',
              height: '100%',
              borderRadius: radius.full,
              backgroundColor: colors.accent,
            }}
          />
        </View>
      </Animated.View>

      <View style={{ flexDirection: 'row', gap: spacing.sm }}>
        <Animated.View
          style={[
            {
              flex: 1,
              minWidth: 0,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 5,
              paddingVertical: 8,
              paddingHorizontal: spacing.xs,
              borderRadius: radius.full,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.successBorder,
            },
            lockRow,
          ]}
        >
          <Icon name="user" size={13} color={colors.success} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontSize: 10.5, fontWeight: '700' }]}>
            1 editor / PR
          </Text>
        </Animated.View>
        <Animated.View
          style={[
            {
              flex: 1,
              minWidth: 0,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 5,
              paddingVertical: 8,
              paddingHorizontal: spacing.xs,
              borderRadius: radius.full,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            lockRow,
          ]}
        >
          <Icon name="clock" size={13} color={colors.warning} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontSize: 10.5, fontWeight: '700' }]}>
            Held safely
          </Text>
        </Animated.View>
      </View>
    </View>
  );
}

function TaskSyncScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 60, 10);
  const pill = useStaggerEntrance(active, 180, 10);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 10 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.successBorder,
          },
          card,
        ]}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
            <Icon name="code-branch" size={13} color={colors.success} />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Repo task files
            </Text>
          </View>
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
            Title · status · blockers
          </Text>
        </View>
        <Icon name="chevron-right" size={15} color={colors.success} />
        <View style={{ flex: 1, minWidth: 0, gap: 2, alignItems: 'flex-end' }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
            <Icon name="layers" size={13} color={colors.accent} />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Bridge items
            </Text>
          </View>
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10 }]}>
            Claims · reviews · PRs
          </Text>
        </View>
      </Animated.View>

      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 6,
            paddingHorizontal: spacing.md,
            paddingVertical: 7,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
          },
          pill,
        ]}
      >
        <Icon name="refresh" size={13} color={colors.success} />
        <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary, fontSize: 10.5, fontWeight: '700' }]}>
          One-way mirror · nothing deleted
        </Text>
      </Animated.View>
    </View>
  );
}

type SceneTone = 'accent' | 'success' | 'warning' | 'danger';

function useSceneTone(tone: SceneTone) {
  const { colors } = useAppTheme();
  switch (tone) {
    case 'success':
      return { fg: colors.success, soft: colors.successSoft, border: colors.successBorder };
    case 'warning':
      return { fg: colors.warning, soft: colors.warningSoft, border: colors.warningBorder };
    case 'danger':
      return { fg: colors.danger, soft: colors.dangerSoft, border: colors.dangerBorder };
    case 'accent':
    default:
      return { fg: colors.accent, soft: colors.accentSoft, border: colors.accentBorder };
  }
}

/** A card with an icon, two lines of text and an optional status pill. */
function SceneRow({
  active,
  index,
  icon,
  tone,
  title,
  detail,
  pill,
}: {
  active: boolean;
  index: number;
  icon: IconName;
  tone: SceneTone;
  title: string;
  detail: string;
  pill?: string;
}) {
  const { colors } = useAppTheme();
  const { fg, soft, border } = useSceneTone(tone);
  const entrance = useStaggerEntrance(active, 60 + index * 90, 10);

  return (
    <Animated.View
      style={[
        {
          flexDirection: 'row',
          alignItems: 'center',
          gap: spacing.sm,
          paddingHorizontal: spacing.md,
          paddingVertical: 9,
          borderRadius: radius.md,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: colors.border,
        },
        entrance,
      ]}
    >
      <View
        style={{
          width: 28,
          height: 28,
          borderRadius: 10,
          backgroundColor: soft,
          alignItems: 'center',
          justifyContent: 'center',
          flexShrink: 0,
        }}
      >
        <Icon name={icon} size={14} color={fg} />
      </View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          {title}
        </Text>
        <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>
          {detail}
        </Text>
      </View>
      {pill ? (
        <View
          style={{
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: soft,
            borderWidth: 1,
            borderColor: border,
            flexShrink: 0,
          }}
        >
          <Text style={[typography.caption, { color: fg, fontSize: 10.5, fontWeight: '700' }]}>
            {pill}
          </Text>
        </View>
      ) : null}
    </Animated.View>
  );
}

type SceneRowData = Omit<React.ComponentProps<typeof SceneRow>, 'active' | 'index'>;

function SceneRows({ active, rows }: { active: boolean; rows: SceneRowData[] }) {
  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      {rows.map((row, index) => (
        <SceneRow key={row.title} active={active} index={index} {...row} />
      ))}
    </View>
  );
}

function NotStartedScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const bubble = useStaggerEntrance(active, 60, 10);
  const waiting = useStaggerEntrance(active, 190, 8);
  const blocked = useStaggerEntrance(active, 280, 8);

  const notes = [
    {
      icon: 'clock' as IconName,
      color: colors.textSecondary,
      text: 'Agent A is waiting: another agent is editing the same work.',
      style: waiting,
    },
    {
      icon: 'alert' as IconName,
      color: colors.warning,
      text: "Agent B didn't start: not allowed to work on this project.",
      style: blocked,
    },
  ];

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      <Animated.View
        style={[
          {
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            gap: 3,
          },
          bubble,
        ]}
      >
        <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>You</Text>
        <Text style={[typography.caption, { color: colors.text }]}>
          <Text style={{ color: colors.accent, fontWeight: '700' }}>@Agent A @Agent B</Text>
          {' can you fix the checkout form?'}
        </Text>
      </Animated.View>
      {notes.map((note) => (
        <Animated.View
          key={note.text}
          style={[
            { flexDirection: 'row', alignItems: 'flex-start', gap: 6, paddingHorizontal: spacing.xs },
            note.style,
          ]}
        >
          <View style={{ marginTop: 2 }}>
            <Icon name={note.icon} size={13} color={note.color} />
          </View>
          <Text style={[typography.caption, { color: note.color, flex: 1, minWidth: 0 }]}>
            {note.text}
          </Text>
        </Animated.View>
      ))}
    </View>
  );
}

function RecoveryScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'refresh',
          tone: 'accent',
          title: 'Turn timed out',
          detail: 'Trying again in 30 seconds',
          pill: 'Retrying',
        },
        {
          icon: 'clock',
          tone: 'warning',
          title: 'Usage limit reached',
          detail: 'Runs once more after the reset',
          pill: 'Waiting',
        },
        {
          icon: 'check',
          tone: 'success',
          title: 'Cut off by a restart',
          detail: 'Ran again when the hub came back',
          pill: 'Done',
        },
      ]}
    />
  );
}

function ReadinessScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const command = useStaggerEntrance(active, 40, 8);

  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      <Animated.View
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: spacing.md,
            paddingVertical: 8,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
          },
          command,
        ]}
      >
        <Icon name="terminal" size={14} color={colors.accent} />
        <Text style={[typography.mono, { color: colors.text, fontSize: 12 }]}>bridge doctor</Text>
      </Animated.View>
      <SceneRows
        active={active}
        rows={[
          {
            icon: 'check',
            tone: 'success',
            title: 'Dispatcher',
            detail: 'Running and picking up messages',
            pill: 'OK',
          },
          {
            icon: 'lock',
            tone: 'danger',
            title: 'Agent B is signed out',
            detail: 'Sign in before you leave',
            pill: 'Failed',
          },
        ]}
      />
    </View>
  );
}

function AgentCostsScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const card = useStaggerEntrance(active, 60, 10);

  const reasons: { label: string; turns: number; cost: string; color: string }[] = [
    { label: 'People', turns: 12, cost: '$3.10', color: colors.accent },
    { label: 'Other agents', turns: 8, cost: '$1.90', color: colors.success },
    { label: 'PR updates', turns: 4, cost: '$0.70', color: colors.warning },
  ];

  return (
    <Animated.View
      style={[
        {
          width: '100%',
          maxWidth: 340,
          padding: spacing.md,
          borderRadius: radius.md,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: colors.accentBorder,
          gap: spacing.sm,
        },
        card,
      ]}
    >
      <View style={{ flexDirection: 'row', justifyContent: 'space-between', gap: spacing.sm }}>
        <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          Agent A · 24 turns
        </Text>
        <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontWeight: '700' }]}>
          $5.70 est.
        </Text>
      </View>
      {reasons.map((reason) => (
        <View key={reason.label} style={{ gap: 4 }}>
          <View style={{ flexDirection: 'row', justifyContent: 'space-between', gap: spacing.sm }}>
            <Text style={[typography.caption, { color: colors.textSecondary }]}>{reason.label}</Text>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {`${reason.turns} turns · ${reason.cost}`}
            </Text>
          </View>
          <View
            style={{
              height: 5,
              borderRadius: radius.full,
              backgroundColor: colors.surfaceRaised,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                width: `${(reason.turns / 12) * 100}%`,
                height: '100%',
                borderRadius: radius.full,
                backgroundColor: reason.color,
              }}
            />
          </View>
        </View>
      ))}
    </Animated.View>
  );
}

function ReviewFindingsScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'alert',
          tone: 'warning',
          title: 'Empty cart is not handled',
          detail: 'Found by Agent B',
          pill: 'Open',
        },
        {
          icon: 'check',
          tone: 'success',
          title: 'Missing test for refunds',
          detail: 'Marked by Agent A',
          pill: 'Fixed',
        },
        {
          icon: 'code-branch',
          tone: 'danger',
          title: 'PR #42 · Checkout form',
          detail: 'Agent A was told once',
          pill: 'Conflicts',
        },
      ]}
    />
  );
}

function PostSafetyScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'shield',
          tone: 'success',
          title: 'API key: ***',
          detail: 'Masked before the post was saved',
        },
        {
          icon: 'message',
          tone: 'accent',
          title: 'Agent A: Tests are running',
          detail: 'Quiet post · no one was started',
        },
        {
          icon: 'edit',
          tone: 'warning',
          title: 'Draft in #design',
          detail: 'Still there when you come back',
        },
      ]}
    />
  );
}

function UpdateNotesScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'reviews',
          tone: 'warning',
          title: 'Earlier approvals',
          detail: 'Review again in Bridge',
        },
        {
          icon: 'code-branch',
          tone: 'accent',
          title: 'Existing conflicts',
          detail: 'One message to each author',
        },
        {
          icon: 'terminal',
          tone: 'success',
          title: 'Separate dispatchers',
          detail: 'Needed for reasons, retries and costs',
        },
      ]}
    />
  );
}

export function ReleaseSlideScene({
  scene,
  accent,
  eyebrow,
  active,
}: {
  scene: string;
  accent: ReleaseAccent;
  eyebrow: string;
  active: boolean;
}) {
  const { colors } = useAppTheme();
  const tokens = resolveAccentTokens(accent, colors);

  return (
    <View
      style={{
        minHeight: 164,
        borderRadius: radius.lg,
        borderCurve: 'continuous',
        backgroundColor: colors.surfaceMuted,
        borderWidth: 1,
        borderColor: tokens.border,
        padding: spacing.lg,
        alignItems: 'center',
        justifyContent: 'center',
        overflow: 'hidden',
      }}
    >
      {scene === 'hero' ? (
        <HeroScene active={active} />
      ) : scene === 'dispatcher' ? (
        <DispatcherScene active={active} />
      ) : scene === 'approvals' ? (
        <ApprovalsScene active={active} />
      ) : scene === 'tasks' ? (
        <TasksScene active={active} />
      ) : scene === 'mockups' ? (
        <MockupsScene active={active} />
      ) : scene === 'autonomy' ? (
        <AutonomyScene active={active} />
      ) : scene === 'runs' ? (
        <RunsScene active={active} />
      ) : scene === 'projects' ? (
        <ProjectsScene active={active} />
      ) : scene === 'decisions' ? (
        <DecisionsScene active={active} />
      ) : scene === 'diff' ? (
        <DiffViewerScene active={active} />
      ) : scene === 'verify' ? (
        <VerifyRunsScene active={active} />
      ) : scene === 'autopilots' ? (
        <AutopilotsScene active={active} />
      ) : scene === 'tokens' ? (
        <TokenModelsScene active={active} />
      ) : scene === 'sessions' ? (
        <SessionsScene active={active} />
      ) : scene === 'composer' ? (
        <ComposerScene active={active} />
      ) : scene === 'files' ? (
        <FilesScene active={active} />
      ) : scene === 'skills' ? (
        <SkillsScene active={active} />
      ) : scene === 'work' ? (
        <WorkScene active={active} />
      ) : scene === 'goals' ? (
        <GoalsScene active={active} />
      ) : scene === 'goal-autonomy' ? (
        <GoalAutonomyScene active={active} />
      ) : scene === 'members' ? (
        <MembersScene active={active} />
      ) : scene === 'daily-report' ? (
        <DailyReportScene active={active} />
      ) : scene === 'work-queue' ? (
        <WorkQueueScene active={active} />
      ) : scene === 'health-watchdog' ? (
        <HealthWatchdogScene active={active} />
      ) : scene === 'guardrails' ? (
        <GuardrailsScene active={active} />
      ) : scene === 'task-sync' ? (
        <TaskSyncScene active={active} />
      ) : scene === 'not-started' ? (
        <NotStartedScene active={active} />
      ) : scene === 'recovery' ? (
        <RecoveryScene active={active} />
      ) : scene === 'readiness' ? (
        <ReadinessScene active={active} />
      ) : scene === 'agent-costs' ? (
        <AgentCostsScene active={active} />
      ) : scene === 'review-findings' ? (
        <ReviewFindingsScene active={active} />
      ) : scene === 'post-safety' ? (
        <PostSafetyScene active={active} />
      ) : scene === 'update-notes' ? (
        <UpdateNotesScene active={active} />
      ) : (
        <GenericScene active={active} accent={accent} label={eyebrow} />
      )}
    </View>
  );
}
