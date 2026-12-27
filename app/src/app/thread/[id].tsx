import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { ThreadDetailScreen } from '@/screens/thread-detail-screen';

export default function ThreadDetailRoute() {
  const { id, highlightSeq, seq } = useLocalSearchParams<{
    id: string;
    highlightSeq?: string;
    seq?: string;
  }>();
  const rawSeq = highlightSeq ?? seq;
  const parsedSeq = rawSeq ? Number.parseInt(String(rawSeq), 10) : Number.NaN;
  const focusSeq = Number.isFinite(parsedSeq) && parsedSeq > 0 ? parsedSeq : undefined;
  return <ThreadDetailScreen threadId={String(id ?? '')} initialHighlightSeq={focusSeq} />;
}
