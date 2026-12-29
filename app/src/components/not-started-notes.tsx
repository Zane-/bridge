import React from 'react';
import { Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { notStartedNotes } from '@/lib/not-started';
import { spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, NotStarted } from '@/types/bridge';

/** Says under a message why an agent it names has not started. */
export function NotStartedNotes({
  entries,
  agentsById,
}: {
  entries?: NotStarted[];
  agentsById: Map<string, AgentPresence>;
}) {
  const { colors } = useAppTheme();
  const notes = notStartedNotes(entries, (id) => agentsById.get(id)?.display_name || `@${id}`);
  if (notes.length === 0) return null;
  return (
    <View style={{ gap: 2, marginTop: 2 }}>
      {notes.map((note) => {
        const color = note.waiting ? colors.textSecondary : colors.warning;
        return (
          <View
            key={note.key}
            style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.xs }}
          >
            <Icon name={note.waiting ? 'clock' : 'alert'} size={16} color={color} />
            <Text style={[typography.caption, { color, flex: 1, minWidth: 0 }]}>{note.text}</Text>
          </View>
        );
      })}
    </View>
  );
}
