import React from 'react';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import { ReviewsScreen } from '@/screens/reviews-screen';

export default function ReviewsRoute() {
  return (
    <TabScreenFrame>
      <ReviewsScreen />
    </TabScreenFrame>
  );
}
