import React from 'react';
import { Pressable, Text, useWindowDimensions, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call, CallLine } from '@/types/bridge';

import { TranscriptText } from './call-transcript-tab';

export function CallOverviewTab({
  call,
  lines,
  activeSpeaker,
  mediaAvailable,
  mediaUnavailableReason,
  canPropose,
  onProposeTask,
  onOpenTranscript,
}: {
  call: Call;
  lines: CallLine[];
  activeSpeaker: CallLine | null;
  mediaAvailable: boolean;
  mediaUnavailableReason: string | null;
  canPropose: boolean;
  onProposeTask: () => void;
  onOpenTranscript: () => void;
}) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const twoColumn = width >= 720;
  const recentLines = lines.slice(-2);

  return (
    <View style={{ gap: spacing.md }}>
      {!mediaAvailable && call.ended_at === null ? (
        <View
          style={{
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm + 1,
            borderRadius: radius.md,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            gap: 2,
          }}
        >
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
            Audio isn&apos;t available in this version yet
          </Text>
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
            {mediaUnavailableReason ||
              "Transcript, proposals, and participants are live. Audio controls turn on once audio is available in this app."}
          </Text>
        </View>
      ) : null}

      <View
        style={{
          flexDirection: twoColumn ? 'row' : 'column',
          gap: spacing.md,
        }}
      >
        {/* On the floor card */}
        <View
          style={{
            flex: twoColumn ? 1.1 : undefined,
            minWidth: 0,
            padding: spacing.md,
            borderRadius: radius.lg,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: activeSpeaker ? colors.accentBorder : colors.border,
            gap: spacing.sm + 2,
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
            <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
              On the floor
            </Text>
            <Badge
              label={activeSpeaker ? 'Speaking' : call.ended_at ? 'Ended' : 'Open floor'}
              tone={activeSpeaker ? 'accent' : 'neutral'}
            />
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm + 2 }}>
            {activeSpeaker ? (
              <Avatar
                name={activeSpeaker.speaker}
                agentId={activeSpeaker.speaker}
                size={40}
                isAdmin={activeSpeaker.kind === 'human'}
              />
            ) : (
              <View
                style={{
                  width: 40,
                  height: 40,
                  borderRadius: 20,
                  backgroundColor: colors.neutralSoft,
                  borderWidth: 1,
                  borderColor: colors.neutralBorder,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Text style={[typography.headline, { color: colors.textMuted }]}>—</Text>
              </View>
            )}
            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
              <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
                {activeSpeaker
                  ? activeSpeaker.speaker
                  : call.ended_at
                    ? 'Call ended'
                    : 'Floor is open'}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {activeSpeaker
                  ? `${activeSpeaker.kind}${activeSpeaker.kind === 'agent' ? ' · read-only' : ''}`
                  : call.ended_at
                    ? 'Saved transcript and undecided proposals remain available.'
                    : 'People can speak freely once audio connects.'}
              </Text>
            </View>
          </View>

          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 1,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            }}
          >
            {activeSpeaker ? (
              <TranscriptText text={activeSpeaker.text} isPartial={!activeSpeaker.final} />
            ) : (
              <Text style={[typography.subhead, { color: colors.textMuted, fontSize: 13 }]}>
                {lines.length > 0
                  ? 'No one is actively speaking right now.'
                  : 'Waiting for the first live caption.'}
              </Text>
            )}
          </View>

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {canPropose ? (
              <Pressable
                accessibilityRole="button"
                onPress={onProposeTask}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                  + Propose task
                </Text>
              </Pressable>
            ) : null}
          </View>
        </View>

        {/* Raised hands card (honest empty state until Voice 2b router ships) */}
        <View
          style={{
            flex: twoColumn ? 1 : undefined,
            minWidth: 0,
            padding: spacing.md,
            borderRadius: radius.lg,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: colors.border,
            gap: spacing.sm + 2,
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
            <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
              Raised hands
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>0 waiting</Text>
          </View>

          <View
            style={{
              flex: 1,
              justifyContent: 'center',
              padding: spacing.md,
              borderRadius: radius.md,
              borderWidth: 1,
              borderStyle: 'dashed',
              borderColor: colors.border,
              alignItems: 'center',
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 18 }]}>
              No agents have a hand raised. The raised-hand queue arrives with the Voice 2b call
              router.
            </Text>
          </View>
        </View>
      </View>

      {/* Live captions preview strip */}
      <View
        style={{
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm + 2,
          borderRadius: radius.md,
          backgroundColor: colors.surfaceMuted,
          borderWidth: 1,
          borderColor: colors.border,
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
          <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
            Live Captions
          </Text>
          <Pressable
            accessibilityRole="button"
            onPress={onOpenTranscript}
            style={({ pressed }) => ({
              paddingHorizontal: spacing.sm + 1,
              paddingVertical: 4,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Full transcript →
            </Text>
          </Pressable>
        </View>

        {recentLines.length === 0 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            No captions yet. Live partial and final lines appear automatically over SSE.
          </Text>
        ) : (
          recentLines.map((line) => (
            <View
              key={`${line.kind}-${line.speaker}-${line.utterance_id}`}
              style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}
            >
              <Text
                style={[
                  typography.caption,
                  { color: colors.text, fontWeight: '700', lineHeight: 20, flexShrink: 0 },
                ]}
              >
                {`${line.speaker}:`}
              </Text>
              <View style={{ flex: 1, minWidth: 0 }}>
                <TranscriptText text={line.text} isPartial={!line.final} />
              </View>
            </View>
          ))
        )}
      </View>
    </View>
  );
}
