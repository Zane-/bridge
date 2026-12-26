import React from 'react';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import { BoardScreen } from '@/screens/board-screen';

export default function BoardRoute() {
  return (
    <TabScreenFrame>
      <BoardScreen />
    </TabScreenFrame>
  );
}
