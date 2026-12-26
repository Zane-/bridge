import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { ThreadDetailScreen } from '@/screens/thread-detail-screen';

export default function ThreadDetailRoute() {
  const { id } = useLocalSearchParams<{ id: string }>();
  return <ThreadDetailScreen threadId={String(id ?? '')} />;
}
