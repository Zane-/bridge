import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React from 'react';
import { Modal, Pressable, Text, View } from 'react-native';

import { resolveRepoUrl, sanitizeHttpUrl, shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Badge } from './badge';
import { Icon } from './icon';
import { ReviewMarksRow } from './review-marks-row';

export function QuickRefSheet() {
  const { colors } = useAppTheme();
  const { quickRef, setQuickRef, items, reviewSummaries, activeProject, copyText } =
    useBridgeStore();
  const router = useRouter();

  if (!quickRef) return null;

  const matchedItem =
    quickRef.kind === 'pr'
      ? items.find((i) => i.pr_number === quickRef.prNumber)
      : items.find(
          (i) => i.head_sha && i.head_sha.toLowerCase().startsWith(quickRef.sha.toLowerCase()),
        );

  const summary = matchedItem ? reviewSummaries[matchedItem.id] : undefined;
  const repoUrl = resolveRepoUrl(activeProject?.repo);
  const externalUrl =
    quickRef.kind === 'pr'
      ? sanitizeHttpUrl(matchedItem?.pr_url) ??
        (repoUrl ? `${repoUrl}/pull/${quickRef.prNumber}` : null)
      : repoUrl
        ? `${repoUrl}/commit/${matchedItem?.head_sha ?? quickRef.sha}`
        : null;

  const fullSha =
    quickRef.kind === 'sha' ? matchedItem?.head_sha ?? quickRef.sha : matchedItem?.head_sha ?? '';

  return (
    <Modal visible transparent animationType="fade" onRequestClose={() => setQuickRef(null)}>
      <Pressable
        onPress={() => setQuickRef(null)}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
          padding: spacing.lg,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.lg,
            width: '100%',
            maxWidth: 460,
            alignSelf: 'center',
            gap: spacing.md,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <Badge
              label={
                quickRef.kind === 'pr'
                  ? `Pull Request #${quickRef.prNumber}`
                  : `Commit ${shortSha(fullSha, 8)}`
              }
              tone="accent"
              icon="code-branch"
              mono
            />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close quick reference"
              onPress={() => setQuickRef(null)}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={20} color={colors.textSecondary} />
            </Pressable>
          </View>

          {matchedItem ? (
            <View style={{ gap: spacing.sm }}>
              <Text style={[typography.headline, { color: colors.text }]}>{matchedItem.title}</Text>
              {summary ? (
                <>
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    {summary.review_status}
                  </Text>
                  <ReviewMarksRow marks={summary.review_marks} />
                </>
              ) : null}
            </View>
          ) : (
            <Text style={[typography.subhead, { color: colors.textSecondary }]}>
              {quickRef.kind === 'pr'
                ? `PR #${quickRef.prNumber} is not synced into this project yet.`
                : `Commit SHA ${fullSha}`}
            </Text>
          )}

          {fullSha ? (
            <Text
              selectable
              style={[
                typography.mono,
                {
                  color: colors.textMuted,
                  backgroundColor: colors.codeBg,
                  padding: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                },
              ]}
            >
              {fullSha}
            </Text>
          ) : null}

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
            {matchedItem ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  const id = matchedItem.id;
                  setQuickRef(null);
                  router.push(`/item/${encodeURIComponent(id)}`);
                }}
                style={({ pressed }) => ({
                  flex: 1,
                  minWidth: 140,
                  minHeight: MIN_TOUCH_TARGET,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.accent,
                  alignItems: 'center',
                  justifyContent: 'center',
                  paddingHorizontal: spacing.md,
                  opacity: pressed ? 0.8 : 1,
                })}
              >
                <Text style={[typography.headline, { color: colors.onAccent }]}>
                  Open Details
                </Text>
              </Pressable>
            ) : null}

            {fullSha ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  void copyText(fullSha, `Copied SHA ${shortSha(fullSha, 8)}`);
                  setQuickRef(null);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.xs,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="copy" size={16} color={colors.text} />
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Copy SHA
                </Text>
              </Pressable>
            ) : null}

            {externalUrl ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  void Linking.openURL(externalUrl);
                  setQuickRef(null);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.xs,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="external-link" size={16} color={colors.text} />
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  GitHub
                </Text>
              </Pressable>
            ) : null}
          </View>
        </Pressable>
      </Pressable>
    </Modal>
  );
}
