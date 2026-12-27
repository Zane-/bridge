import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { ThreadDetailScreen } from '@/screens/thread-detail-screen';

export default function ThreadDetailRoute() {
  const { id, highlightSeq } = useLocalSearchParams<{ id: string; highlightSeq?: string }>();
  const parsedSeq = highlightSeq ? Number.parseInt(String(highlightSeq), 10) : Number.NaN;
  return (
    <ThreadDetailScreen
      threadId={String(id ?? '')}
      initialHighlightSeq={Number.isFinite(parsedSeq) && parsedSeq > 0 ? parsedSeq : undefined}
    />
  );
}
