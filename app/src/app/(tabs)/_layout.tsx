import { NativeTabs } from 'expo-router/native-tabs';
import React from 'react';

import { useBridgeStore } from '@/state/bridge-store';
import { useNeedsYouCounts } from '@/state/use-needs-you-counts';
import { useAppTheme } from '@/theme';

function formatBadge(count: number): string {
  return count > 99 ? '99+' : String(count);
}

export default function NativeTabLayout() {
  const { colors } = useAppTheme();
  const { totalUnread, flowsNeedsYouCount } = useBridgeStore();
  const needsYou = useNeedsYouCounts();

  return (
    <NativeTabs
      backgroundColor={colors.surface}
      tintColor={colors.accent}
      labelStyle={{
        default: { color: colors.textMuted },
        selected: { color: colors.accent },
      }}
    >
      <NativeTabs.Trigger name="index">
        <NativeTabs.Trigger.Icon sf={{ default: 'bolt', selected: 'bolt.fill' }} md="bolt" />
        <NativeTabs.Trigger.Label>Activity</NativeTabs.Trigger.Label>
        {needsYou.activity > 0 ? (
          <NativeTabs.Trigger.Badge>{formatBadge(needsYou.activity)}</NativeTabs.Trigger.Badge>
        ) : null}
      </NativeTabs.Trigger>

      <NativeTabs.Trigger name="chat">
        <NativeTabs.Trigger.Icon
          sf={{
            default: 'bubble.left.and.bubble.right',
            selected: 'bubble.left.and.bubble.right.fill',
          }}
          md="forum"
        />
        <NativeTabs.Trigger.Label>Chat</NativeTabs.Trigger.Label>
        {totalUnread > 0 ? (
          <NativeTabs.Trigger.Badge>{formatBadge(totalUnread)}</NativeTabs.Trigger.Badge>
        ) : null}
      </NativeTabs.Trigger>

      <NativeTabs.Trigger name="reviews">
        <NativeTabs.Trigger.Icon
          sf={{ default: 'checkmark.shield', selected: 'checkmark.shield.fill' }}
          md="verified_user"
        />
        <NativeTabs.Trigger.Label>Reviews</NativeTabs.Trigger.Label>
        {needsYou.reviews > 0 ? (
          <NativeTabs.Trigger.Badge>{formatBadge(needsYou.reviews)}</NativeTabs.Trigger.Badge>
        ) : null}
      </NativeTabs.Trigger>

      <NativeTabs.Trigger name="board">
        <NativeTabs.Trigger.Icon
          sf={{ default: 'list.bullet.rectangle', selected: 'list.bullet.rectangle.fill' }}
          md="assignment"
        />
        <NativeTabs.Trigger.Label>Work</NativeTabs.Trigger.Label>
      </NativeTabs.Trigger>

      <NativeTabs.Trigger name="flows">
        <NativeTabs.Trigger.Icon
          sf={{ default: 'arrow.triangle.branch', selected: 'arrow.triangle.branch' }}
          md="account_tree"
        />
        <NativeTabs.Trigger.Label>Flows</NativeTabs.Trigger.Label>
        {flowsNeedsYouCount > 0 ? (
          <NativeTabs.Trigger.Badge>{formatBadge(flowsNeedsYouCount)}</NativeTabs.Trigger.Badge>
        ) : null}
      </NativeTabs.Trigger>
    </NativeTabs>
  );
}
