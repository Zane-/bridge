import React from 'react';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import { FlowsScreen } from '@/screens/flows-screen';

export default function FlowsRoute() {
  return (
    <TabScreenFrame>
      <FlowsScreen />
    </TabScreenFrame>
  );
}
