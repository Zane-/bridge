import React, { useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { formatUtteranceOffset, splitRedactedSegments } from '@/lib/voice';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { CallLine } from '@/types/bridge';

import { CallScreenshots } from './call-screenshots';

type TranscriptFilter = 'all' | 'human' | 'agent' | 'interrupted';

const FILTERS: { key: TranscriptFilter; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'human', label: 'Humans' },
  { key: 'agent', label: 'Agents' },
  { key: 'interrupted', label: 'Interrupted' },
];

export function TranscriptText({
  text,
  isPartial,
}: {
  text: string;
  isPartial: boolean;
}) {
  const { colors } = useAppTheme();
  const segments = useMemo(() => splitRedactedSegments(text), [text]);

  return (
    <Text style={[typography.subhead, { color: colors.text, lineHeight: 20 }]}>
      {segments.map((seg, idx) =>
        seg.redacted ? (
          <Text
            key={idx}
            style={[
              typography.mono,
              {
                color: colors.warning,
                backgroundColor: colors.codeBg,
                fontSize: 11.5,
              },
            ]}
          >
            {` ${seg.text} `}
          </Text>
        ) : (
          <React.Fragment key={idx}>{seg.text}</React.Fragment>
        ),
      )}
      {isPartial ? (
        <Text style={{ color: colors.accent, fontWeight: '700' }}>{' ▍'}</Text>
      ) : null}
    </Text>
  );
}

export function CallTranscriptTab({
  lines,
  canPropose,
  onProposeFromLine,
}: {
  lines: CallLine[];
  canPropose: boolean;
  onProposeFromLine: (line: CallLine) => void;
}) {
  const { colors } = useAppTheme();
  const [filter, setFilter] = useState<TranscriptFilter>('all');

  const filtered = useMemo(
    () =>
      lines.filter((line) => {
        if (filter === 'human') return line.kind === 'human';
        if (filter === 'agent') return line.kind === 'agent';
        if (filter === 'interrupted') return line.interrupted;
        return true;
      }),
    [filter, lines],
  );

  return (
    <View style={{ gap: spacing.md }}>
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
          {FILTERS.map((item) => {
            const active = filter === item.key;
            return (
              <Pressable
                key={item.key}
                accessibilityRole="button"
                accessibilityState={{ selected: active }}
                onPress={() => setFilter(item.key)}
                style={({ pressed }) => ({
                  paddingHorizontal: 10,
                  paddingVertical: 5,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.border,
                  backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textMuted,
                      fontWeight: '600',
                    },
                  ]}
                >
                  {item.label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Final lines saved · masked · no dispatch wakeups
        </Text>
      </View>

      {filtered.length === 0 ? (
        <View
          style={{
            padding: spacing.lg,
            borderRadius: radius.md,
            borderWidth: 1,
            borderStyle: 'dashed',
            borderColor: colors.border,
            alignItems: 'center',
          }}
        >
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            {lines.length === 0
              ? 'No captions yet. Lines appear here as people and agents speak.'
              : 'No transcript lines match this filter.'}
          </Text>
        </View>
      ) : (
        <View style={{ gap: spacing.sm }}>
          {filtered.map((line) => {
            const key = `${line.kind}-${line.speaker}-${line.utterance_id}`;
            const isHuman = line.kind === 'human';
            const isPartial = !line.final;
            const timeLabel = formatUtteranceOffset(line.started_at_ms);

            return (
              <View
                key={key}
                style={{
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm + 2,
                  borderRadius: radius.md,
                  backgroundColor: isHuman ? colors.humanSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderStyle: isPartial ? 'dashed' : 'solid',
                  borderColor: line.interrupted
                    ? colors.warningBorder
                    : isPartial
                      ? colors.accentBorder
                      : isHuman
                        ? colors.humanBorder
                        : colors.border,
                  gap: 6,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 6,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                      {line.speaker}
                    </Text>
                    <Badge label={isHuman ? 'human' : 'agent'} tone={isHuman ? 'accent' : 'neutral'} />
                    {isPartial ? <Badge label="live" tone="accent" /> : null}
                    {line.interrupted ? <Badge label="interrupted" tone="warning" /> : null}
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                    <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                      {timeLabel}
                    </Text>
                    {canPropose && line.text.trim().length > 0 ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Propose task from ${line.speaker}'s line`}
                        onPress={() => onProposeFromLine(line)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          opacity: pressed ? 0.72 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                          + Propose
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                </View>

                {line.interrupted && line.text.trim().length === 0 ? (
                  <Text style={[typography.subhead, { color: colors.textMuted, fontStyle: 'italic' }]}>
                    Interrupted before audio played.
                  </Text>
                ) : (
                  <TranscriptText text={line.text} isPartial={isPartial} />
                )}
                {line.attachment_id ? <CallScreenshots ids={[line.attachment_id]} /> : null}
              </View>
            );
          })}
        </View>
      )}
    </View>
  );
}
