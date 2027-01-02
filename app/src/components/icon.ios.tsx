import { SymbolView, type SFSymbol } from 'expo-symbols';
import React from 'react';

export type IconName =
  | 'now'
  | 'chat'
  | 'reviews'
  | 'board'
  | 'flows'
  | 'play'
  | 'hub'
  | 'check'
  | 'check-circle'
  | 'x-circle'
  | 'clock'
  | 'alert'
  | 'sparkles'
  | 'code-branch'
  | 'copy'
  | 'external-link'
  | 'send'
  | 'plus'
  | 'pin'
  | 'lock'
  | 'refresh'
  | 'sun'
  | 'moon'
  | 'chevron-right'
  | 'chevron-down'
  | 'chevron-up'
  | 'chevron-left'
  | 'close'
  | 'shield'
  | 'terminal'
  | 'hash'
  | 'message'
  | 'user'
  | 'logout'
  | 'quote'
  | 'reply'
  | 'paperclip'
  | 'photo'
  | 'clipboard'
  | 'file'
  | 'bell'
  | 'search'
  | 'more'
  | 'link'
  | 'select-text'
  | 'settings'
  | 'edit'
  | 'broadcast'
  | 'theme-system'
  | 'archive'
  | 'trash'
  | 'filter'
  | 'sort'
  | 'pause'
  | 'bug'
  | 'layers'
  | 'paperplane'
  | 'mic'
  | 'mic-off'
  | 'phone'
  | 'phone-down'
  | 'waveform'
  | 'ptt'
  | 'stop-square'
  | 'info'
  | 'expand'
  | 'arrow-up'
  | 'share'
  | 'download'
  | 'upload'
  | 'diff';

export interface IconProps {
  name: IconName;
  size?: number;
  color: string;
  filled?: boolean;
}

const SF_MAP: Record<IconName, { default: SFSymbol; filled?: SFSymbol }> = {
  now: { default: 'bolt', filled: 'bolt.fill' },
  chat: { default: 'bubble.left.and.bubble.right', filled: 'bubble.left.and.bubble.right.fill' },
  reviews: { default: 'checkmark.shield', filled: 'checkmark.shield.fill' },
  board: { default: 'rectangle.split.3x1', filled: 'rectangle.split.3x1.fill' },
  flows: { default: 'arrow.triangle.branch', filled: 'arrow.triangle.branch' },
  play: { default: 'play', filled: 'play.fill' },
  hub: { default: 'person.2.circle', filled: 'person.2.circle.fill' },
  check: { default: 'checkmark' },
  'check-circle': { default: 'checkmark.circle.fill' },
  'x-circle': { default: 'xmark.circle.fill' },
  clock: { default: 'clock' },
  alert: { default: 'exclamationmark.triangle.fill' },
  sparkles: { default: 'sparkles' },
  'code-branch': { default: 'arrow.triangle.branch' },
  copy: { default: 'doc.on.doc' },
  'external-link': { default: 'arrow.up.right.square' },
  send: { default: 'arrow.up.circle.fill' },
  plus: { default: 'plus' },
  pin: { default: 'pin', filled: 'pin.fill' },
  lock: { default: 'lock.fill' },
  refresh: { default: 'arrow.clockwise' },
  sun: { default: 'sun.max.fill' },
  moon: { default: 'moon.fill' },
  'chevron-right': { default: 'chevron.right' },
  'chevron-down': { default: 'chevron.down' },
  'chevron-up': { default: 'chevron.up' },
  'chevron-left': { default: 'chevron.left' },
  close: { default: 'xmark' },
  shield: { default: 'checkmark.seal.fill' },
  terminal: { default: 'terminal', filled: 'terminal.fill' },
  hash: { default: 'number' },
  message: { default: 'text.bubble', filled: 'text.bubble.fill' },
  user: { default: 'person.circle' },
  logout: { default: 'rectangle.portrait.and.arrow.right' },
  quote: { default: 'text.quote' },
  reply: { default: 'arrowshape.turn.up.left' },
  paperclip: { default: 'paperclip' },
  photo: { default: 'photo' },
  clipboard: { default: 'doc.on.clipboard', filled: 'doc.on.clipboard.fill' },
  file: { default: 'doc.text' },
  bell: { default: 'bell', filled: 'bell.fill' },
  search: { default: 'magnifyingglass' },
  more: { default: 'ellipsis' },
  link: { default: 'link' },
  'select-text': { default: 'text.cursor' },
  settings: { default: 'gearshape', filled: 'gearshape.fill' },
  edit: { default: 'pencil' },
  broadcast: { default: 'dot.radiowaves.left.and.right' },
  'theme-system': { default: 'circle.lefthalf.filled' },
  archive: { default: 'archivebox', filled: 'archivebox.fill' },
  trash: { default: 'trash', filled: 'trash.fill' },
  filter: { default: 'line.3.horizontal.decrease' },
  sort: { default: 'arrow.up.arrow.down' },
  pause: { default: 'pause.circle.fill' },
  bug: { default: 'ant.fill' },
  layers: { default: 'square.stack.3d.up', filled: 'square.stack.3d.up.fill' },
  paperplane: { default: 'paperplane', filled: 'paperplane.fill' },
  mic: { default: 'mic', filled: 'mic.fill' },
  'mic-off': { default: 'mic.slash', filled: 'mic.slash.fill' },
  phone: { default: 'phone', filled: 'phone.fill' },
  'phone-down': { default: 'phone.down', filled: 'phone.down.fill' },
  waveform: { default: 'waveform' },
  ptt: { default: 'hand.tap', filled: 'hand.tap.fill' },
  'stop-square': { default: 'stop.fill' },
  info: { default: 'info.circle', filled: 'info.circle.fill' },
  expand: { default: 'arrow.up.left.and.arrow.down.right' },
  'arrow-up': { default: 'arrow.up' },
  share: { default: 'square.and.arrow.up' },
  download: { default: 'arrow.down.circle', filled: 'arrow.down.circle.fill' },
  upload: { default: 'arrow.up.circle', filled: 'arrow.up.circle.fill' },
  diff: { default: 'arrow.left.arrow.right' },
};

export function Icon({ name, size = 18, color, filled = false }: IconProps) {
  const entry = SF_MAP[name];
  const sfName = filled && entry.filled ? entry.filled : entry.default;
  return (
    <SymbolView
      name={sfName}
      size={size}
      tintColor={color}
      resizeMode="scaleAspectFit"
      weight={filled ? 'semibold' : 'medium'}
      style={{ width: size, height: size }}
    />
  );
}
