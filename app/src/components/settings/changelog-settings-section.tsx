import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ReleaseNote } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

function ReleaseCard({
  release,
  isLatest,
  isSeen,
  defaultExpanded,
  onOpenTour,
}: {
  release: ReleaseNote;
  isLatest: boolean;
  isSeen: boolean;
  defaultExpanded: boolean;
  onOpenTour: (version: string) => void;
}) {
  const { colors } = useAppTheme();
  const [expanded, setExpanded] = useState(defaultExpanded);

  // Skip the intro overview slide in the bullet changelog when detailed feature slides exist.
  const detailSlides =
    release.slides.length > 1 && release.slides[0]?.scene === 'hero'
      ? release.slides.slice(1)
      : release.slides;

  return (
    <SettingsSectionCard>
      {/* Release header */}
      <View style={{ gap: spacing.xs }}>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Badge label={`v${release.version}`} tone={isLatest ? 'accent' : 'neutral'} />
            {release.badge ? <Badge label={release.badge} tone="neutral" /> : null}
            {!isSeen ? (
              <Badge label="NEW" tone="success" />
            ) : (
              <Badge label="Seen" tone="muted" icon="check" />
            )}
          </View>
          <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
            {release.released_at}
          </Text>
        </View>

        <Text style={[typography.title, { color: colors.text, fontSize: 18 }]}>{release.title}</Text>
        <Text style={[typography.subhead, { color: colors.textSecondary, lineHeight: 20 }]}>
          {release.summary}
        </Text>
      </View>

      {/* Interactive tour CTA */}
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap' }}>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`Play What's New slideshow for v${release.version}`}
          onPress={() => onOpenTour(release.version)}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 6,
            minHeight: 40,
            paddingHorizontal: spacing.md,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.accent,
            opacity: pressed ? 0.82 : 1,
          })}
        >
          <Icon name="sparkles" size={15} color={colors.onAccent} />
          <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
            {`Play What's New Tour (${release.slides.length} slides)`}
          </Text>
        </Pressable>

        {detailSlides.length > 0 ? (
          <Pressable
            accessibilityRole="button"
            onPress={() => setExpanded((prev) => !prev)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: 40,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              {expanded ? 'Hide notes' : `Read ${detailSlides.length} highlights`}
            </Text>
            <Icon
              name={expanded ? 'chevron-down' : 'chevron-right'}
              size={13}
              color={colors.textMuted}
            />
          </Pressable>
        ) : null}
      </View>

      {/* Structured release notes */}
      {expanded && detailSlides.length > 0 ? (
        <View
          style={{
            gap: spacing.sm,
            paddingTop: spacing.xs,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          {detailSlides.map((slide) => (
            <View
              key={slide.id}
              style={{
                padding: spacing.md,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                gap: 6,
              }}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                {slide.eyebrow}
              </Text>
              <Text style={[typography.headline, { color: colors.text }]}>{slide.title}</Text>
              <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
                {slide.subtitle}
              </Text>
              {slide.highlights.length > 0 ? (
                <View style={{ gap: 4, paddingTop: 2 }}>
                  {slide.highlights.map((h) => (
                    <View
                      key={h.label}
                      style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}
                    >
                      <View
                        style={{
                          width: 5,
                          height: 5,
                          borderRadius: 3,
                          backgroundColor: colors.accent,
                          marginTop: 6,
                          flexShrink: 0,
                        }}
                      />
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.textSecondary, flex: 1, lineHeight: 17 },
                        ]}
                      >
                        <Text style={{ color: colors.text, fontWeight: '600' }}>{h.label}: </Text>
                        {h.detail}
                      </Text>
                    </View>
                  ))}
                </View>
              ) : null}
            </View>
          ))}
        </View>
      ) : null}
    </SettingsSectionCard>
  );
}

export function ChangelogSettingsSection({
  onOpenTour,
}: {
  onOpenTour: (version: string) => void;
}) {
  const { colors } = useAppTheme();
  const { releases, latestRelease, seenReleaseVersions } = useBridgeStore();
  const seenSet = new Set(seenReleaseVersions);

  if (releases.length === 0) {
    return (
      <SettingsSectionCard>
        <View style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}>
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            No release notes published yet.
          </Text>
        </View>
      </SettingsSectionCard>
    );
  }

  return (
    <View style={{ gap: spacing.md }}>
      {releases.map((release, idx) => (
        <ReleaseCard
          key={release.version}
          release={release}
          isLatest={release.version === latestRelease?.version}
          isSeen={seenSet.has(release.version)}
          defaultExpanded={idx === 0}
          onOpenTour={onOpenTour}
        />
      ))}

      <Text style={[typography.caption, { color: colors.textMuted, paddingHorizontal: spacing.xs }]}>
        Major updates automatically show their animated tour once per person across Web and iOS (and step aside whenever an approval is waiting).
      </Text>
    </View>
  );
}
