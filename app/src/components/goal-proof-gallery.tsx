import { Image } from 'expo-image';
import React, { useCallback, useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import type { GoalProofItem, GoalProofSourceKind } from '@/lib/goals';
import { useBridgeMedia } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';

export interface GoalProofGalleryProps {
  items: readonly GoalProofItem[];
  agentLabelById?: ReadonlyMap<string, string>;
  /** `'compact'` renders a horizontal strip (Overview); `'grid'` renders a full gallery (Experiments). */
  variant?: 'compact' | 'grid';
  /** Optional link from compact strip to jump to the full gallery in Experiments. */
  onViewAll?: () => void;
}

function sourceBadgeTone(kind: GoalProofSourceKind): BadgeTone {
  switch (kind) {
    case 'evidence':
      return 'success';
    case 'experiment':
      return 'accent';
    case 'step_submission':
      return 'warning';
  }
}

export function GoalProofGallery({
  items,
  agentLabelById,
  variant = 'grid',
  onViewAll,
}: GoalProofGalleryProps) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const { serverUrl, authToken } = useBridgeMedia();

  const [zoomIndex, setZoomIndex] = useState<number | null>(null);
  const [failedImages, setFailedImages] = useState<Record<string, boolean>>({});

  const trimmedServerUrl = useMemo(() => serverUrl.trim().replace(/\/+$/, ''), [serverUrl]);
  const mediaHeaders = useMemo(
    () =>
      Platform.OS !== 'web' && authToken ? { Authorization: `Bearer ${authToken}` } : undefined,
    [authToken],
  );

  const buildAttachmentUri = useCallback(
    (attachmentId: string) =>
      `${trimmedServerUrl}/api/attachments/${encodeURIComponent(attachmentId)}`,
    [trimmedServerUrl],
  );

  const markImageFailed = useCallback((attachmentId: string) => {
    setFailedImages((prev) => (prev[attachmentId] ? prev : { ...prev, [attachmentId]: true }));
  }, []);

  const resolveActorLabel = useCallback(
    (actor: string) => agentLabelById?.get(actor.toLowerCase()) || actor,
    [agentLabelById],
  );

  if (variant === 'compact' && items.length === 0) {
    return null;
  }

  const zoomItem = zoomIndex !== null ? (items[zoomIndex] ?? null) : null;
  const cardStyle = {
    backgroundColor: colors.surface,
    borderRadius: radius.lg,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.border,
    padding: spacing.md,
    width: '100%' as const,
    minWidth: 0,
    gap: spacing.sm,
    overflow: 'hidden' as const,
  };

  const renderTile = (item: GoalProofItem, index: number, compact: boolean) => {
    const uri = buildAttachmentUri(item.attachmentId);
    const failed = Boolean(failedImages[item.attachmentId]);
    const actorLabel = resolveActorLabel(item.actor);

    return (
      <Pressable
        key={item.attachmentId}
        accessibilityRole="button"
        accessibilityLabel={`Open proof ${item.sourceLabel}: ${item.title || item.summary}`}
        onPress={() => setZoomIndex(index)}
        style={({ pressed }) => ({
          width: compact ? 184 : undefined,
          flexGrow: compact ? 0 : 1,
          flexBasis: compact ? undefined : isDesktop ? '31%' : '47%',
          minWidth: compact ? 184 : isDesktop ? 210 : 148,
          maxWidth: compact ? 184 : isDesktop ? '33.3%' : '100%',
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          backgroundColor: colors.surfaceMuted,
          overflow: 'hidden',
          opacity: pressed ? 0.84 : 1,
        })}
      >
        <View
          style={{
            width: '100%',
            height: compact ? 104 : 140,
            backgroundColor: colors.surfaceRaised,
            alignItems: 'center',
            justifyContent: 'center',
            overflow: 'hidden',
          }}
        >
          {failed ? (
            <View style={{ alignItems: 'center', gap: 4, padding: spacing.sm }}>
              <Icon name="file" size={24} color={colors.textMuted} />
              <Text
                numberOfLines={1}
                style={[typography.caption, typography.mono, { color: colors.textMuted, fontSize: 11 }]}
              >
                {item.attachmentId.slice(0, 12)}
              </Text>
            </View>
          ) : (
            <Image
              source={mediaHeaders ? { uri, headers: mediaHeaders } : { uri }}
              contentFit="cover"
              onError={() => markImageFailed(item.attachmentId)}
              style={{ width: '100%', height: '100%' }}
            />
          )}
          <View
            pointerEvents="none"
            style={{
              position: 'absolute',
              top: 6,
              right: 6,
              width: 24,
              height: 24,
              borderRadius: radius.full,
              backgroundColor: 'rgba(6, 10, 18, 0.56)',
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name="expand" size={12} color="#ffffff" />
          </View>
        </View>

        <View style={{ padding: spacing.sm, gap: 4 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 4 }}>
            <Badge label={item.sourceLabel} tone={sourceBadgeTone(item.sourceKind)} />
            {item.deltaLabel ? <Badge label={item.deltaLabel} tone="neutral" mono /> : null}
          </View>
          {item.title ? (
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.text, fontWeight: '700' }]}
            >
              {item.title}
            </Text>
          ) : null}
          <Text
            numberOfLines={compact ? 1 : 2}
            style={[typography.caption, { color: colors.textSecondary }]}
          >
            {item.summary}
          </Text>
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
            {`${actorLabel}${item.timestamp ? ` · ${formatRelativeTime(item.timestamp)}` : ''}`}
          </Text>
        </View>
      </Pressable>
    );
  };

  return (
    <View style={cardStyle}>
      <View
        style={{
          flexDirection: 'row',
          justifyContent: 'space-between',
          alignItems: 'center',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Icon name="photo" size={14} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
            {`PROOF & RENDERS (${items.length})`}
          </Text>
        </View>
        {variant === 'compact' && onViewAll ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="View all proof and renders"
            onPress={onViewAll}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 3,
              paddingHorizontal: spacing.sm,
              paddingVertical: 3,
              borderRadius: radius.full,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              View all
            </Text>
            <Icon name="chevron-right" size={11} color={colors.accent} />
          </Pressable>
        ) : null}
      </View>

      {items.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          No visual proof or render attachments yet. Screenshots and files attached to evidence, experiments, or step sign-offs appear here automatically.
        </Text>
      ) : variant === 'compact' ? (
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{ gap: spacing.sm, paddingVertical: 2 }}
        >
          {items.slice(0, 8).map((item, idx) => renderTile(item, idx, true))}
        </ScrollView>
      ) : (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, width: '100%' }}>
          {items.map((item, idx) => renderTile(item, idx, false))}
        </View>
      )}

      {/* Fullscreen Proof Lightbox — mounted strictly on demand */}
      {zoomItem && zoomIndex !== null ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={() => setZoomIndex(null)}
        >
          <View
            style={{
              flex: 1,
              backgroundColor: 'rgba(6, 10, 18, 0.92)',
              justifyContent: 'center',
              alignItems: 'center',
              padding: spacing.lg,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Dismiss proof preview"
              onPress={() => setZoomIndex(null)}
              style={{
                position: 'absolute',
                top: 0,
                left: 0,
                right: 0,
                bottom: 0,
              }}
            />
            <View
              style={{
                width: '100%',
                maxWidth: 960,
                alignItems: 'center',
                gap: spacing.md,
              }}
            >
              {failedImages[zoomItem.attachmentId] ? (
                <View
                  style={{
                    width: '100%',
                    maxWidth: 460,
                    padding: spacing.xl,
                    borderRadius: radius.md,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                    alignItems: 'center',
                    gap: spacing.sm,
                  }}
                >
                  <Icon name="file" size={34} color={colors.accent} />
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                    {zoomItem.title || zoomItem.sourceLabel}
                  </Text>
                  <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                    {`Attachment ${zoomItem.attachmentId}`}
                  </Text>
                </View>
              ) : (
                <Image
                  source={
                    mediaHeaders
                      ? { uri: buildAttachmentUri(zoomItem.attachmentId), headers: mediaHeaders }
                      : { uri: buildAttachmentUri(zoomItem.attachmentId) }
                  }
                  contentFit="contain"
                  onError={() => markImageFailed(zoomItem.attachmentId)}
                  style={{ width: '100%', height: 480, borderRadius: radius.md }}
                />
              )}

              <View
                style={{
                  width: '100%',
                  maxWidth: 720,
                  gap: spacing.xs,
                  alignItems: 'center',
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Badge label={zoomItem.sourceLabel} tone={sourceBadgeTone(zoomItem.sourceKind)} />
                  {zoomItem.deltaLabel ? (
                    <Badge label={zoomItem.deltaLabel} tone="neutral" mono />
                  ) : null}
                  {items.length > 1 ? (
                    <Badge label={`${zoomIndex + 1} / ${items.length}`} tone="muted" mono />
                  ) : null}
                </View>
                {zoomItem.title ? (
                  <Text style={[typography.subhead, { color: '#ffffff', fontWeight: '700', textAlign: 'center' }]}>
                    {zoomItem.title}
                  </Text>
                ) : null}
                <Text
                  style={[
                    typography.caption,
                    { color: 'rgba(255,255,255,0.88)', textAlign: 'center' },
                  ]}
                >
                  {zoomItem.summary}
                </Text>
                <Text style={[typography.caption, { color: 'rgba(255,255,255,0.65)' }]}>
                  {`${resolveActorLabel(zoomItem.actor)}${zoomItem.timestamp ? ` · ${formatRelativeTime(zoomItem.timestamp)}` : ''}`}
                </Text>
              </View>

              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                {items.length > 1 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Previous proof"
                    onPress={() =>
                      setZoomIndex((idx) =>
                        idx === null ? 0 : (idx - 1 + items.length) % items.length,
                      )
                    }
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.md,
                      paddingVertical: 7,
                      borderRadius: radius.full,
                      backgroundColor: 'rgba(255,255,255,0.16)',
                      opacity: pressed ? 0.72 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: '#ffffff', fontWeight: '600' }]}>
                      Prev
                    </Text>
                  </Pressable>
                ) : null}
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close proof preview"
                  onPress={() => setZoomIndex(null)}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.md,
                    paddingVertical: 7,
                    borderRadius: radius.full,
                    backgroundColor: 'rgba(255,255,255,0.22)',
                    opacity: pressed ? 0.72 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: '#ffffff', fontWeight: '700' }]}>
                    Close
                  </Text>
                </Pressable>
                {items.length > 1 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Next proof"
                    onPress={() =>
                      setZoomIndex((idx) => (idx === null ? 0 : (idx + 1) % items.length))
                    }
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.md,
                      paddingVertical: 7,
                      borderRadius: radius.full,
                      backgroundColor: 'rgba(255,255,255,0.16)',
                      opacity: pressed ? 0.72 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: '#ffffff', fontWeight: '600' }]}>
                      Next
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </View>
          </View>
        </Modal>
      ) : null}
    </View>
  );
}
