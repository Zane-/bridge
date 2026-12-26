import { useLocalSearchParams } from 'expo-router';
import React from 'react';

import { ItemDetailScreen } from '@/screens/item-detail-screen';

export default function ItemDetailRoute() {
  const { id } = useLocalSearchParams<{ id: string }>();
  return <ItemDetailScreen itemId={String(id ?? '')} />;
}
