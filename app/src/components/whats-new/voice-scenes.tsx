// Illustrations for the voice call slides in What's New.

import React from 'react';
import { Text, View } from 'react-native';
import Animated from 'react-native-reanimated';

import { radius, spacing, typography, useAppTheme } from '@/theme';

import { Icon, type IconName } from '../icon';
import { SceneRows, useStaggerEntrance } from './scene-primitives';

/** The frame every custom voice scene sits in. */
function SceneCard({ active, children }: { active: boolean; children: React.ReactNode }) {
  const { colors } = useAppTheme();
  const entrance = useStaggerEntrance(active, 60, 10);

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
        entrance,
      ]}
    >
      {children}
    </Animated.View>
  );
}

export function VoiceCallScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const controls = useStaggerEntrance(active, 260, 8);
  const people: { name: string; state: string; color: string }[] = [
    { name: 'You', state: 'Talking', color: colors.success },
    { name: 'Sam', state: 'In call', color: colors.textMuted },
    { name: 'Agent A', state: 'Listening', color: colors.textMuted },
  ];
  const buttons: { icon: IconName; color: string }[] = [
    { icon: 'mic', color: colors.accent },
    { icon: 'photo', color: colors.textSecondary },
    { icon: 'phone-down', color: colors.danger },
  ];

  return (
    <SceneCard active={active}>
      <View style={{ flexDirection: 'row', justifyContent: 'space-between', gap: spacing.sm }}>
        {people.map((person) => (
          <View key={person.name} style={{ flex: 1, alignItems: 'center', gap: 3 }}>
            <View
              style={{
                width: 40,
                height: 40,
                borderRadius: 20,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 2,
                borderColor: person.color === colors.success ? colors.success : colors.border,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                {person.name.slice(0, 1)}
              </Text>
            </View>
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {person.name}
            </Text>
            <Text style={[typography.caption, { color: person.color, fontSize: 10.5 }]}>
              {person.state}
            </Text>
          </View>
        ))}
      </View>
      <Animated.View
        style={[{ flexDirection: 'row', justifyContent: 'center', gap: spacing.sm }, controls]}
      >
        {buttons.map((button) => (
          <View
            key={button.icon}
            style={{
              width: 34,
              height: 34,
              borderRadius: radius.full,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name={button.icon} size={15} color={button.color} />
          </View>
        ))}
      </Animated.View>
    </SceneCard>
  );
}

export function HandRaiseScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'waveform',
          tone: 'accent',
          title: 'Agent A',
          detail: 'Answering your question',
          pill: 'Speaking',
        },
        {
          icon: 'bell',
          tone: 'warning',
          title: 'Agent B',
          detail: '“The retry limit would explain that.”',
          pill: 'Hand up',
        },
        {
          icon: 'clock',
          tone: 'success',
          title: 'Agent C',
          detail: 'Called on while Agent A talks',
          pill: 'Up next',
        },
      ]}
    />
  );
}

export function AgentVoicesScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const voices: { agent: string; voice: string; bars: number[]; color: string }[] = [
    { agent: 'Agent A', voice: 'Heart', bars: [6, 14, 10, 18, 8, 12], color: colors.accent },
    { agent: 'Agent B', voice: 'Adam', bars: [12, 8, 16, 6, 14, 10], color: colors.success },
    { agent: 'Agent C', voice: 'Bella', bars: [8, 18, 6, 12, 16, 8], color: colors.warning },
  ];

  return (
    <SceneCard active={active}>
      {voices.map((row) => (
        <View
          key={row.agent}
          style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}
        >
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {row.agent}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>
              {row.voice}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3, height: 20 }}>
            {row.bars.map((height, index) => (
              <View
                key={index}
                style={{ width: 4, height, borderRadius: 2, backgroundColor: row.color }}
              />
            ))}
          </View>
        </View>
      ))}
    </SceneCard>
  );
}

export function TranscriptScene({ active }: { active: boolean }) {
  const { colors } = useAppTheme();
  const lines: { speaker: string; text: string; note?: string }[] = [
    { speaker: 'You', text: 'Why is the build so slow?' },
    { speaker: 'Agent A', text: 'The cache is rebuilt on every run, so', note: 'interrupted' },
    { speaker: 'Sam', text: 'Let’s file that and move on.' },
  ];

  return (
    <SceneCard active={active}>
      {lines.map((line) => (
        <View key={line.speaker} style={{ gap: 2 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              {line.speaker}
            </Text>
            {line.note ? (
              <Text style={[typography.caption, { color: colors.warning, fontSize: 10.5 }]}>
                {line.note}
              </Text>
            ) : null}
          </View>
          <Text style={[typography.caption, { color: colors.text }]}>{line.text}</Text>
        </View>
      ))}
    </SceneCard>
  );
}

export function CallFollowupScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'file',
          tone: 'accent',
          title: 'Call summary',
          detail: 'Written by Agent A',
        },
        {
          icon: 'check',
          tone: 'success',
          title: 'Cache the build between runs',
          detail: 'Added to the backlog',
          pill: 'Approved',
        },
        {
          icon: 'bug',
          tone: 'warning',
          title: 'Upload button overlaps',
          detail: 'Screenshot attached',
          pill: 'Proposed',
        },
      ]}
    />
  );
}

export function VoiceSetupScene({ active }: { active: boolean }) {
  return (
    <SceneRows
      active={active}
      rows={[
        {
          icon: 'broadcast',
          tone: 'success',
          title: 'LiveKit server',
          detail: 'Reachable over Tailscale',
          pill: 'OK',
        },
        {
          icon: 'mic',
          tone: 'success',
          title: 'Voice worker',
          detail: 'Speech runs on this computer',
          pill: 'OK',
        },
        {
          icon: 'terminal',
          tone: 'accent',
          title: 'bridge doctor',
          detail: 'Checks both before your first call',
        },
      ]}
    />
  );
}
