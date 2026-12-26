import React, { useSyncExternalStore } from 'react';
import { type StyleProp, Text, type TextStyle } from 'react-native';

import { formatRelativeTime } from '@/lib/format';

const TICK_INTERVAL_MS = 15_000;

let clockNow = Date.now();
let timer: ReturnType<typeof setInterval> | null = null;
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (timer === null) {
    clockNow = Date.now();
    timer = setInterval(() => {
      clockNow = Date.now();
      for (const fn of listeners) {
        fn();
      }
    }, TICK_INTERVAL_MS);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  };
}

function getSnapshot(): number {
  return clockNow;
}

export interface RelativeTimeProps {
  iso?: string | null;
  prefix?: string;
  style?: StyleProp<TextStyle>;
  numberOfLines?: number;
}

/**
 * Lightweight leaf timestamp component backed by one shared 15-second ticker so
 * relative timestamps ("just now" -> "30s ago" -> "2m ago") stay fresh without
 * re-rendering memoized message rows or virtualized lists.
 */
export const RelativeTime = React.memo(function RelativeTime({
  iso,
  prefix = '',
  style,
  numberOfLines,
}: RelativeTimeProps) {
  const nowMs = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const formatted = formatRelativeTime(iso, nowMs);
  return (
    <Text numberOfLines={numberOfLines} style={style}>
      {`${prefix}${formatted}`}
    </Text>
  );
});
