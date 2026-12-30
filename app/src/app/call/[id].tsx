import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { CallScreen } from '@/screens/call-screen';

export default function CallDetailRoute() {
  const { id } = useLocalSearchParams<{ id: string }>();
  return <CallScreen callId={String(id ?? '')} />;
}
