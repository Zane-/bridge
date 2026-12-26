import React from 'react';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import { NowScreen } from '@/screens/now-screen';

export default function NowRoute() {
  return (
    <TabScreenFrame>
      <NowScreen />
    </TabScreenFrame>
  );
}
