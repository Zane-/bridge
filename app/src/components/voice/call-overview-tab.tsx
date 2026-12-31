import React from 'react';
import { Pressable, Text, useWindowDimensions, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import {
  getCallAgentReplyBudget,
  getCallAgentStateDisplay,
  getCallUsageSummary,
  type VoiceIdentity,
} from '@/lib/voice';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call, CallLine } from '@/types/bridge';

import { TranscriptText } from './call-transcript-tab';

export function CallOverviewTab({
  call,
  lines,
  activeSpeaker,
  activeAudioSpeakers = [],
  mediaAvailable,
  mediaUnavailableReason,
  audioConnected = false,
  canPropose,
  onProposeTask,
  onOpenTranscript,
}: {
  call: Call;
  lines: CallLine[];
  activeSpeaker: CallLine | null;
  activeAudioSpeakers?: VoiceIdentity[];
  mediaAvailable: boolean;
  mediaUnavailableReason: string | null;
  audioConnected?: boolean;
  canPropose: boolean;
  onProposeTask: () => void;
  onOpenTranscript: () => void;
}) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const twoColumn = width >= 720;
  const recentLines = lines.slice(-2);
  const usageSummary = getCallUsageSummary(call.usage);
  const heldAgents =
    call.ended_at === null
      ? call.participants
          .filter((p) => p.kind === 'agent' && p.left_at === null)
          .map((agent) => ({
            agent,
            state: getCallAgentStateDisplay(agent),
            budget: getCallAgentReplyBudget(agent),
          }))
          .filter(
            (
              entry,
            ): entry is {
              agent: (typeof call.participants)[number];
              state: NonNullable<ReturnType<typeof getCallAgentStateDisplay>>;
              budget: ReturnType<typeof getCallAgentReplyBudget>;
            } => Boolean(entry.state?.isHeld),
          )
      : [];
  const floorSpeaker = activeSpeaker
    ? {
        handle: activeSpeaker.speaker,
        kind: activeSpeaker.kind,
        hasCaption: true,
      }
    : audioConnected && activeAudioSpeakers.length > 0
      ? {
          handle: activeAudioSpeakers[0].handle,
          kind: activeAudioSpeakers[0].kind,
          hasCaption: false,
        }
      : null;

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
            borderColor: floorSpeaker ? colors.accentBorder : colors.border,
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
              label={floorSpeaker ? 'Speaking' : call.ended_at ? 'Ended' : 'Open floor'}
              tone={floorSpeaker ? 'accent' : 'neutral'}
            />
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm + 2 }}>
            {floorSpeaker ? (
              <Avatar
                name={floorSpeaker.handle}
                agentId={floorSpeaker.handle}
                size={40}
                isAdmin={floorSpeaker.kind === 'human'}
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
                {floorSpeaker
                  ? floorSpeaker.handle
                  : call.ended_at
                    ? 'Call ended'
                    : 'Floor is open'}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {floorSpeaker
                  ? `${floorSpeaker.kind}${floorSpeaker.kind === 'agent' ? ' · read-only' : ''}`
                  : call.ended_at
                    ? 'Saved transcript and undecided proposals remain available.'
                    : audioConnected
                      ? 'Echo cancellation & noise suppression are on by default.'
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
            ) : floorSpeaker ? (
              <Text style={[typography.subhead, { color: colors.textMuted, fontSize: 13 }]}>
                Speaking (waiting for live caption…)
              </Text>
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

      {/* Held/stopped agent alert when an invited agent cannot answer */}
      {heldAgents.length > 0 ? (
        <View
          style={{
            padding: spacing.md,
            borderRadius: radius.lg,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: heldAgents.some((entry) => entry.state.tone === 'danger')
              ? colors.dangerBorder
              : colors.warningBorder,
            gap: spacing.sm,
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
              Agent status
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {`${heldAgents.length} ${heldAgents.length === 1 ? 'agent' : 'agents'} paused or limited`}
            </Text>
          </View>
          <View style={{ gap: spacing.xs + 2 }}>
            {heldAgents.map(({ agent, state, budget }) => {
              const detailColor =
                state.tone === 'danger' ? colors.danger : colors.warning;
              return (
                <View
                  key={`held-${agent.handle}`}
                  style={{
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.md,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                    gap: 3,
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
                        flex: 1,
                        minWidth: 0,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                        {agent.handle}
                      </Text>
                      <Badge label={state.label} tone={state.tone} />
                    </View>
                    {budget ? (
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: budget.exhausted ? colors.danger : colors.textMuted, fontWeight: '600' },
                        ]}
                      >
                        {budget.label}
                      </Text>
                    ) : null}
                  </View>
                  {state.detail ? (
                    <Text style={[typography.caption, { color: detailColor, lineHeight: 17 }]}>
                      {state.detail}
                    </Text>
                  ) : null}
                </View>
              );
            })}
          </View>
        </View>
      ) : null}

      {/* Usage & cost breakdown card */}
      <View
        style={{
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
            Usage &amp; cost
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {usageSummary ? 'API-equivalent estimate' : 'No usage yet'}
          </Text>
        </View>

        {!usageSummary ? (
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 18 }]}>
            {call.ended_at !== null
              ? 'No usage was recorded for this call.'
              : 'STT audio, TTS characters, router tokens, agent turns, and estimated cost appear here once recorded.'}
          </Text>
        ) : (
          <>
            <View style={{ gap: spacing.sm }}>
              {(twoColumn
                ? [usageSummary.buckets.slice(0, 2), usageSummary.buckets.slice(2, 4)]
                : usageSummary.buckets.map((bucket) => [bucket])
              ).map((row, rowIdx) => (
                <View
                  key={`usage-row-${rowIdx}`}
                  style={{
                    flexDirection: twoColumn ? 'row' : 'column',
                    gap: spacing.sm,
                  }}
                >
                  {row.map((bucket) => (
                    <View
                      key={bucket.key}
                      style={{
                        flex: twoColumn ? 1 : undefined,
                        minWidth: 0,
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: spacing.sm,
                        borderRadius: radius.md,
                        backgroundColor: colors.surface,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                        gap: 2,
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
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.textMuted, fontWeight: '600' },
                          ]}
                        >
                          {bucket.label}
                        </Text>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.text, fontWeight: '700' },
                          ]}
                        >
                          {bucket.costLabel}
                        </Text>
                      </View>
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textSecondary },
                        ]}
                      >
                        {bucket.metric}
                      </Text>
                    </View>
                  ))}
                </View>
              ))}
            </View>

            <View
              style={{
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
                paddingTop: spacing.xs + 2,
                gap: 2,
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
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '700', fontSize: 13.5 }]}>
                  Total estimated cost
                </Text>
                <Text
                  style={[
                    typography.subhead,
                    typography.tabular,
                    { color: colors.text, fontWeight: '700', fontSize: 14 },
                  ]}
                >
                  {usageSummary.totalCostLabel}
                </Text>
              </View>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Local speech and unreported provider costs count as $0.00.
              </Text>
            </View>
          </>
        )}
      </View>
    </View>
  );
}
