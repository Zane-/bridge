import React from 'react';
import { Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { buildDefaultBranchFailureBanner } from '@/lib/default-branch-checks';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { DefaultBranchChecks } from '@/types/bridge';

export function DefaultBranchCiBanner({
  checks,
  onCopySha,
}: {
  checks?: DefaultBranchChecks | null;
  onCopySha?: (text: string, label?: string) => Promise<void> | void;
}) {
  const { colors } = useAppTheme();
  const banner = buildDefaultBranchFailureBanner(checks);
  if (!banner) return null;

  const fullSha = checks?.sha?.trim() ?? '';

  return (
    <View
      accessibilityRole="alert"
      style={{
        backgroundColor: colors.dangerSoft,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.dangerBorder,
        paddingHorizontal: spacing.md,
        paddingVertical: spacing.sm + 2,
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
            gap: spacing.xs,
            flex: 1,
            minWidth: 180,
          }}
        >
          <Icon name="alert" size={15} color={colors.danger} />
          <Text
            selectable
            style={[
              typography.subhead,
              { color: colors.danger, fontWeight: '700', flex: 1, minWidth: 0 },
            ]}
          >
            {banner.shortSha ? (
              <>
                {`${banner.branch} CI failing @ `}
                <Text
                  onPress={
                    onCopySha && fullSha
                      ? () => void onCopySha(fullSha, `Copied ${banner.shortSha}`)
                      : undefined
                  }
                  style={[typography.mono, { color: colors.danger, fontWeight: '700' }]}
                >
                  {banner.shortSha}
                </Text>
              </>
            ) : (
              banner.headline
            )}
          </Text>
        </View>
        {banner.checkedAt ? (
          <RelativeTime
            iso={banner.checkedAt}
            style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}
          />
        ) : null}
      </View>

      {banner.failedChecks.length > 0 ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
          {banner.failedChecks.map((name) => (
            <Badge key={name} label={name} tone="danger" mono />
          ))}
          {banner.overflowCount > 0 ? (
            <Badge label={`+${banner.overflowCount} more`} tone="danger" />
          ) : null}
        </View>
      ) : null}

      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
        {banner.pauseNotice}
      </Text>

      {banner.commitSummary ? (
        <Text
          numberOfLines={1}
          style={[typography.mono, { color: colors.textSecondary, fontSize: 11 }]}
        >
          {banner.commitSummary}
        </Text>
      ) : null}
    </View>
  );
}
