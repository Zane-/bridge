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
    { name: 'Neon', role: 'Gemini', color: colors.accent, style: chipLeft },
    { name: 'Zane', role: 'Human', color: colors.success, style: chipCenter },
    { name: 'Tuppence', role: 'Opus', color: colors.warning, style: chipRight },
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
          scope: '#reviews · PR #1565',
          session: 'Session A',
          status: 'Active',
          tone: colors.success,
          soft: colors.successSoft,
          style: routeA,
        },
        {
          scope: 'thread · Bridge Roadmap',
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
          Unclipped title, explicit approve/reject flags, 24h fail-closed TTL, one-time consume.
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
    { id: 'ac-1', label: '1-level subtasks & cycle-safe blockers', proof: 'verified', style: row1 },
    { id: 'ac-2', label: 'Server-derived PR merge status', proof: 'gh sync', style: row2 },
    { id: 'ac-3', label: 'Budgeted portable handoff packet', proof: '12k cap', style: row3 },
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
            SQLite Task · 3/3 AC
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
            Web iframe + native iOS WKWebView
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
          @neon-mac
        </Text>
        <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
          ⇄ cross-review ⇄
        </Text>
        <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
          @opus-mac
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
            Approve → bridge_pr_merge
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
        { tool: 'Edit', detail: 'crates/bridge-server/src/routes/runs.rs', style: stepA },
        { tool: 'Bash', detail: 'cargo test --workspace (0 failed)', style: stepB },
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
        { name: 'Bridge', meta: 'Zane-/bridge · Autonomous', badge: 'Active', tone: colors.accent, bg: colors.accentSoft, style: rowA },
        { name: 'New Repo', meta: 'Private · README · Rust .gitignore', badge: 'gh create', tone: colors.success, bg: colors.successSoft, style: rowB },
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
          { label: 'Option A · 4 tabs + Plan switcher', checked: true },
          { label: 'Other: Custom workspace root', checked: true },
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
        {['↗ item:d7d956ab', '↗ #reviews', '↗ msg:504'].map((chip) => (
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
      ) : (
        <GenericScene active={active} accent={accent} label={eyebrow} />
      )}
    </View>
  );
}
