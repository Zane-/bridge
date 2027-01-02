import React from 'react';
import { Text } from 'react-native';

import type { IconName, IconProps } from './icon.ios';

export type { IconName, IconProps };

const FALLBACK_GLYPH: Record<IconName, string> = {
  now: '⚡',
  chat: '●',
  reviews: '✓',
  board: '▤',
  flows: '⎇',
  play: '▶',
  hub: '◉',
  check: '✓',
  'check-circle': '✓',
  'x-circle': '✕',
  clock: '◷',
  alert: '!',
  sparkles: '✦',
  'code-branch': '⎇',
  copy: '❐',
  'external-link': '↗',
  send: '↑',
  plus: '+',
  pin: '▪',
  lock: '▪',
  refresh: '↻',
  sun: '☀',
  moon: '☾',
  'chevron-right': '›',
  'chevron-down': '⌄',
  'chevron-up': '⌃',
  'chevron-left': '‹',
  close: '✕',
  shield: '✓',
  terminal: '>_',
  hash: '#',
  message: '○',
  user: '○',
  logout: '→',
  quote: '❝',
  reply: '↩',
  paperclip: '📎',
  photo: '▣',
  clipboard: '📋',
  file: '▤',
  bell: '🔔',
  search: '⌕',
  more: '⋯',
  link: '🔗',
  'select-text': 'I',
  settings: '⚙',
  edit: '✎',
  broadcast: '◉',
  'theme-system': '◐',
  archive: '▤',
  trash: '✕',
  filter: '≡',
  sort: '⇅',
  pause: '⏸',
  bug: '◈',
  layers: '⧉',
  paperplane: '➤',
  mic: '🎙',
  'mic-off': '🔇',
  phone: '📞',
  'phone-down': '☎',
  waveform: '∿',
  ptt: '⎵',
  'stop-square': '■',
  info: 'ⓘ',
  expand: '⤢',
  'arrow-up': '↑',
  share: '⤴',
  download: '↓',
  upload: '↑',
  diff: '⇄',
};

export function Icon({ name, size = 18, color }: IconProps) {
  return (
    <Text
      style={{
        fontSize: Math.round(size * 0.85),
        lineHeight: size,
        color,
        fontWeight: '600',
        textAlign: 'center',
        width: size,
      }}
    >
      {FALLBACK_GLYPH[name]}
    </Text>
  );
}
