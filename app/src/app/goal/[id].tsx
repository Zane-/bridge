import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { GoalDetailScreen, type GoalDetailTab } from '@/screens/goal-detail-screen';

const VALID_TABS = new Set<GoalDetailTab>(['overview', 'work', 'meetings', 'experiments']);

export default function GoalDetailRoute() {
  const { id, tab } = useLocalSearchParams<{ id: string; tab?: string }>();
  const rawTab = typeof tab === 'string' ? tab.trim().toLowerCase() : '';
  const initialTab: GoalDetailTab = VALID_TABS.has(rawTab as GoalDetailTab)
    ? (rawTab as GoalDetailTab)
    : 'overview';
  return <GoalDetailScreen goalId={String(id ?? '')} initialTab={initialTab} />;
}
