import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import {
  formatHookDurationMs,
  formatHookPhaseMeta,
  formatHookStatusMeta,
  formatInjectedChars,
  formatTraceItemKindMeta,
  formatTraceScore,
  isLegacyAdaptedTrace,
  type RunContextTraceSummary,
} from '@/lib/context-hooks';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export function RunContextTracePanel({
  loading,
  error,
  summary,
  allLegacy,
  onRetry,
}: {
  loading: boolean;
  error: string | null;
  summary: RunContextTraceSummary;
  allLegacy: boolean;
  onRetry: () => void;
}) {
  const { colors } = useAppTheme();

  return (
    <Pressable
      onPress={(e) => {
        e.stopPropagation?.();
      }}
      style={{
        padding: spacing.sm,
        borderRadius: radius.sm,
        backgroundColor: colors.canvas,
        borderWidth: 1,
        borderColor: summary.hasWarnings ? colors.warningBorder : colors.borderSubtle,
        gap: 6,
      }}
    >
      {loading ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <BridgeLoader size={12} tone="accent" accessibilityLabel="Loading context trace" />
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Loading context trace…
          </Text>
        </View>
      ) : error ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, flex: 1, minWidth: 0 }]}>
            {error}
          </Text>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Retry loading context trace"
            onPress={(e) => {
              e.stopPropagation?.();
              onRetry();
            }}
            style={({ pressed }) => ({
              paddingHorizontal: 8,
              paddingVertical: 3,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600', fontSize: 11 }]}>
              Retry
            </Text>
          </Pressable>
        </View>
      ) : summary.hookCount === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          No context hooks or project memories were recorded for this run.
        </Text>
      ) : (
        <>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
            <Badge
              label={`${summary.hookCount} ${summary.hookCount === 1 ? 'hook' : 'hooks'}`}
              tone="neutral"
              icon="layers"
            />
            {summary.totalItemsInjected > 0 ? (
              <Badge
                label={`${summary.totalItemsInjected} ${summary.totalItemsInjected === 1 ? 'item' : 'items'}`}
                tone="accent"
                icon="sparkles"
              />
            ) : null}
            {summary.cacheHitCount > 0 ? (
              <Badge label={`${summary.cacheHitCount} cached`} tone="accent" icon="now" />
            ) : null}
            {!allLegacy ? (
              <Badge label={formatHookDurationMs(summary.totalDurationMs)} tone="neutral" mono />
            ) : null}
            {summary.totalCharsInjected > 0 ? (
              <Badge label={formatInjectedChars(summary.totalCharsInjected)} tone="neutral" mono />
            ) : null}
            {summary.hasWarnings ? (
              <Badge
                label={`${summary.warningCount} ${summary.warningCount === 1 ? 'warning' : 'warnings'}`}
                tone="warning"
                icon="alert"
              />
            ) : null}
          </View>

          {summary.phasesPresent.flatMap((phase) =>
            summary.byPhase[phase].map((trace, traceIdx) => {
              const phaseMeta = formatHookPhaseMeta(trace.phase);
              const statusMeta = formatHookStatusMeta(trace.status, trace.cache_hit);
              const legacy = isLegacyAdaptedTrace(trace);
              return (
                <View
                  key={`${trace.id}-${trace.hook_id}-${trace.phase}-${traceIdx}`}
                  style={{
                    paddingTop: 6,
                    borderTopWidth: 1,
                    borderTopColor: colors.borderSubtle,
                    gap: 4,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 5,
                    }}
                  >
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.mono,
                        {
                          fontSize: 11.5,
                          fontWeight: '700',
                          color: colors.text,
                          flexShrink: 1,
                        },
                      ]}
                    >
                      {trace.hook_id}
                    </Text>
                    <Badge label={phaseMeta.shortLabel} tone={phaseMeta.tone} />
                    <Badge
                      label={statusMeta.label}
                      tone={statusMeta.tone}
                      icon={statusMeta.icon}
                    />
                    {!legacy ? (
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textSecondary, fontSize: 11 },
                        ]}
                      >
                        {formatHookDurationMs(trace.duration_ms)}
                      </Text>
                    ) : null}
                    {trace.chars_injected > 0 ? (
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textMuted, fontSize: 11 },
                        ]}
                      >
                        {`· ${formatInjectedChars(trace.chars_injected)}`}
                      </Text>
                    ) : null}
                  </View>

                  {trace.note ? (
                    <Text
                      numberOfLines={2}
                      style={[
                        typography.caption,
                        {
                          color: statusMeta.isWarning ? colors.warning : colors.textMuted,
                          fontSize: 11,
                        },
                      ]}
                    >
                      {trace.note}
                    </Text>
                  ) : null}

                  {trace.items.length > 0 ? (
                    <View
                      style={{
                        paddingLeft: spacing.sm,
                        borderLeftWidth: 2,
                        borderLeftColor: colors.borderSubtle,
                        gap: 4,
                      }}
                    >
                      {trace.items.map((item, itemIdx) => {
                        const kindMeta = formatTraceItemKindMeta(item.kind);
                        const scoreLabel = formatTraceScore(item.score);
                        return (
                          <View
                            key={`${trace.id}-${item.item_id}-${item.kind}-${itemIdx}`}
                            style={{ gap: 2 }}
                          >
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                flexWrap: 'wrap',
                                gap: 5,
                              }}
                            >
                              <Badge
                                label={kindMeta.label}
                                tone={kindMeta.tone}
                                icon={kindMeta.icon}
                              />
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.caption,
                                  { color: colors.text, fontWeight: '600', flexShrink: 1 },
                                ]}
                              >
                                {item.title}
                              </Text>
                              {scoreLabel ? (
                                <Badge label={scoreLabel} tone="neutral" mono />
                              ) : null}
                            </View>
                            {item.reason ? (
                              <Text
                                numberOfLines={2}
                                style={[
                                  typography.caption,
                                  { color: colors.textMuted, fontSize: 11 },
                                ]}
                              >
                                {item.reason}
                              </Text>
                            ) : null}
                          </View>
                        );
                      })}
                    </View>
                  ) : null}
                </View>
              );
            }),
          )}
        </>
      )}
    </Pressable>
  );
}
