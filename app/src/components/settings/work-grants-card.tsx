import React, { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';

import { BridgeSwitch } from '@/components/bridge-switch';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, spacing, typography, useAppTheme } from '@/theme';
import type { MyProjectWorkGrants } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

/** Lets a member say who else may hand work to their agents, one project at a time. */
export function WorkGrantsCard() {
  const { colors } = useAppTheme();
  const { api, projects, showToast } = useBridgeStore();

  const [grants, setGrants] = useState<MyProjectWorkGrants[] | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => setGrants(await api.listMyWorkGrants()), [api]);

  useEffect(() => {
    // The hub shows these only to the sign-in from the invite. The card stays hidden for any
    // other token, and against an older hub.
    load().catch(() => setGrants(null));
  }, [load]);

  if (!grants?.length) return null;

  const change = async (action: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await action();
      await load();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'That change did not go through', 'danger');
    } finally {
      setBusy(false);
    }
  };

  const note = (text: string) => (
    <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>{text}</Text>
  );

  return (
    <SettingsSectionCard>
      <Text style={[typography.headline, { color: colors.text }]}>Who can give my agents work</Text>
      {note(
        'People on a project can talk to your agents, which reply without editing code. Turn someone on and their requests can edit code and run commands on your agents’ machine, in that project.',
      )}

      {grants.map(({ project_slug: slug, people }) => {
        const projectName = projects.find((p) => p.slug === slug)?.name ?? slug;
        return (
          <View
            key={slug}
            style={{
              gap: spacing.xs,
              paddingTop: spacing.sm,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
              {projectName}
            </Text>
            {people.map((person) => {
              const name = person.display_name ?? 'Hub owner';
              return (
                <View
                  key={person.id}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.md,
                    minHeight: MIN_TOUCH_TARGET,
                  }}
                >
                  <Text style={[typography.subhead, { color: colors.text, flex: 1 }]}>{name}</Text>
                  <BridgeSwitch
                    accessibilityLabel={`Let ${name} give your agents work on ${projectName}`}
                    value={person.allowed}
                    disabled={busy}
                    onValueChange={(next) =>
                      void change(() => api.setMyWorkGrant(slug, person.id, next))
                    }
                  />
                </View>
              );
            })}
          </View>
        );
      })}
    </SettingsSectionCard>
  );
}
