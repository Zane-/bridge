import React from 'react';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import { ChatScreen } from '@/screens/chat-screen';

export default function ChatRoute() {
  return (
    <TabScreenFrame showChatSearch>
      <ChatScreen />
    </TabScreenFrame>
  );
}
