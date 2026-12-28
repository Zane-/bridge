import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { Icon } from '@/components/icon';
import {
  buildInviteLink,
  hubOrigin,
  isLoopbackOrigin,
  ROLE_LABELS,
  ROLE_SUMMARIES,
  WRAP_ANYWHERE,
} from '@/lib/invite-link';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { MemberRole, MemberSummary, Project, ProjectInvite } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

/** A link can be passed on, so invites never make someone an Admin. */
const INVITE_ROLES: MemberRole[] = ['contributor', 'viewer'];
const MEMBER_ROLES: MemberRole[] = ['admin', ...INVITE_ROLES];

const TURN_LIMITS = [10, 25, 50, 100];

/** The choices for a member, keeping a limit set through the API selectable. */
function turnLimitChoices(current: number | null): (number | null)[] {
  const limits =
    current === null || TURN_LIMITS.includes(current)
      ? TURN_LIMITS
      : [...TURN_LIMITS, current].sort((a, b) => a - b);
  return [null, ...limits];
}

const LIFETIMES = [
  { label: '1 day', secs: 24 * 60 * 60 },
  { label: '7 days', secs: 7 * 24 * 60 * 60 },
  { label: '30 days', secs: 30 * 24 * 60 * 60 },
];

function Pill({
  label,
  selected,
  disabled,
  tone = 'accent',
  onPress,
}: {
  label: string;
  selected?: boolean;
  disabled?: boolean;
  tone?: 'accent' | 'danger';
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  const color = tone === 'danger' ? colors.danger : selected ? colors.accent : colors.textSecondary;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ selected, disabled }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: MIN_TOUCH_TARGET,
        justifyContent: 'center',
        paddingHorizontal: spacing.md,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor:
          tone === 'danger'
            ? colors.dangerBorder
            : selected
              ? colors.accentBorder
              : colors.border,
        backgroundColor: selected ? colors.accentSoft : pressed ? colors.surfaceRaised : colors.canvas,
        opacity: disabled ? 0.5 : 1,
      })}
    >
      <Text style={[typography.caption, { color, fontWeight: selected ? '700' : '600' }]}>
        {label}
      </Text>
    </Pressable>
  );
}

/** The hub owner's page for inviting people to a project and managing who is in it. */
export function ProjectMembersView({ project, onBack }: { project: Project; onBack: () => void }) {
  const { colors } = useAppTheme();
  const { api, serverUrl, copyText, showToast } = useBridgeStore();
  const slug = project.slug;

  const [members, setMembers] = useState<MemberSummary[] | null>(null);
  const [elsewhere, setElsewhere] = useState<MemberSummary[]>([]);
  const [invites, setInvites] = useState<ProjectInvite[]>([]);
  const [workAllowed, setWorkAllowed] = useState<Set<string>>(new Set());
  const [role, setRole] = useState<MemberRole>('contributor');
  const [lifetime, setLifetime] = useState(LIFETIMES[1].secs);
  const [newLink, setNewLink] = useState<string | null>(null);
  const [confirmRevoke, setConfirmRevoke] = useState<string | null>(null);
  const [confirmAdmin, setConfirmAdmin] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    const [everyone, nextInvites, grants] = await Promise.all([
      api.listMembers(),
      api.listInvites(slug),
      api.listWorkGrants(slug),
    ]);
    const active = everyone.filter((m) => !m.revoked_at);
    const inProject = (m: MemberSummary) => m.projects.some((p) => p.project_slug === slug);
    setMembers(active.filter(inProject));
    setElsewhere(active.filter((m) => !inProject(m)));
    setInvites(nextInvites);
    setWorkAllowed(new Set(grants.map((g) => g.member_id)));
  }, [api, slug]);

  useEffect(() => {
    load().catch((err) => setError(err instanceof Error ? err.message : 'Could not load members'));
  }, [load]);

  /** Runs a change, then reloads so the page shows what the hub actually holds. */
  const change = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      await load();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'That change did not go through', 'danger');
    } finally {
      setBusy(false);
      setConfirmRevoke(null);
    }
  };

  const origin = hubOrigin(serverUrl);
  const createLink = () =>
    change(async () => {
      const created = await api.createInvite(slug, role, lifetime);
      setNewLink(buildInviteLink(origin, created.code));
    });

  const now = Date.now();
  const openInvites = invites.filter(
    (i) => !i.revoked_at && !i.redeemed_at && Date.parse(i.expires_at) > now,
  );

  const heading = (text: string) => (
    <Text style={[typography.headline, { color: colors.text }]}>{text}</Text>
  );
  const note = (text: string) => (
    <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>{text}</Text>
  );
  const row = { flexDirection: 'row' as const, flexWrap: 'wrap' as const, gap: spacing.xs };

  return (
    <View style={{ gap: spacing.md }}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`Back to ${project.name}`}
        onPress={onBack}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          alignSelf: 'flex-start',
          gap: 4,
          minHeight: MIN_TOUCH_TARGET,
          paddingRight: spacing.md,
          opacity: pressed ? 0.7 : 1,
        })}
      >
        <Icon name="chevron-left" size={18} color={colors.accent} />
        <Text style={[typography.headline, { color: colors.accent }]}>{project.name}</Text>
      </Pressable>

      <SettingsSectionCard>
        {heading('Invite someone')}
        <View style={row}>
          {INVITE_ROLES.map((option) => (
            <Pill
              key={option}
              label={ROLE_LABELS[option]}
              selected={role === option}
              onPress={() => setRole(option)}
            />
          ))}
        </View>
        {note(ROLE_SUMMARIES[role])}
        <View style={row}>
          {LIFETIMES.map((option) => (
            <Pill
              key={option.label}
              label={`Valid ${option.label}`}
              selected={lifetime === option.secs}
              onPress={() => setLifetime(option.secs)}
            />
          ))}
        </View>
        <Pressable
          accessibilityRole="button"
          disabled={busy}
          onPress={() => void createLink()}
          style={({ pressed }) => ({
            minHeight: MIN_TOUCH_TARGET,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.sm,
            borderRadius: radius.md,
            backgroundColor: colors.accent,
            opacity: busy ? 0.55 : pressed ? 0.85 : 1,
          })}
        >
          <Icon name="plus" size={16} color={colors.onAccent} />
          <Text style={[typography.headline, { color: colors.onAccent }]}>Create invite link</Text>
        </Pressable>

        {newLink ? (
          <View style={{ gap: spacing.xs }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Copy invite link"
              onPress={() => void copyText(newLink, 'Copied invite link')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm,
                padding: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.codeBg,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text
                selectable
                style={[typography.mono, WRAP_ANYWHERE, { color: colors.text, flex: 1, fontSize: 12 }]}
              >
                {newLink}
              </Text>
              <Icon name="copy" size={16} color={colors.accent} />
            </Pressable>
            {note('Works for one person, once. It is shown only now.')}
            {isLoopbackOrigin(origin) ? (
              <Text style={[typography.caption, { color: colors.warning }]}>
                This link points at this computer only. Open Bridge through an address others can
                reach, such as your Tailscale name, and create the link there.
              </Text>
            ) : null}
          </View>
        ) : null}
      </SettingsSectionCard>

      <SettingsSectionCard>
        {heading(members ? `People (${members.length})` : 'People')}
        {error ? (
          <Text selectable style={[typography.subhead, { color: colors.danger }]}>
            {error}
          </Text>
        ) : null}
        {!members && !error ? <BridgeLoader size="sm" accessibilityLabel="Loading members" /> : null}
        {members?.length === 0 ? note('Only you so far.') : null}
        {members?.map((member) => {
          const current = member.projects.find((p) => p.project_slug === slug)?.role;
          return (
            <View
              key={member.id}
              style={{
                gap: spacing.sm,
                paddingTop: spacing.sm,
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
              }}
            >
              <View style={{ gap: 2 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                  {member.display_name}
                </Text>
                {note(member.agent_ids.map((id) => `@${id}`).join('  '))}
              </View>
              <View style={row}>
                {MEMBER_ROLES.map((option) => (
                  <Pill
                    key={option}
                    label={
                      option === 'admin' && confirmAdmin === member.id
                        ? 'Tap again to let them approve merges'
                        : ROLE_LABELS[option]
                    }
                    selected={current === option}
                    disabled={busy}
                    onPress={() => {
                      if (option === 'admin' && current !== 'admin' && confirmAdmin !== member.id) {
                        setConfirmAdmin(member.id);
                        return;
                      }
                      setConfirmAdmin(null);
                      void change(() => api.setMemberRole(slug, member.id, option));
                    }}
                  />
                ))}
              </View>
              {current === 'admin' ? note(ROLE_SUMMARIES.admin) : null}
              {current !== 'viewer' ? (
                <>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md }}>
                    <View style={{ flex: 1, gap: 2 }}>
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                        Can give my agents work
                      </Text>
                      {note('Off: they can talk to your agents, which reply but do not edit code.')}
                    </View>
                    <BridgeSwitch
                      value={workAllowed.has(member.id)}
                      disabled={busy}
                      onValueChange={(next) =>
                        void change(() => api.setWorkGrant(slug, member.id, next))
                      }
                    />
                  </View>
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                      Turns a day on my agents
                    </Text>
                    <View style={row}>
                      {turnLimitChoices(member.daily_turn_limit ?? null).map((limit) => (
                        <Pill
                          key={limit ?? 'none'}
                          label={limit === null ? 'No limit' : String(limit)}
                          selected={(member.daily_turn_limit ?? null) === limit}
                          disabled={busy}
                          onPress={() =>
                            void change(() => api.setDailyTurnLimit(member.id, limit))
                          }
                        />
                      ))}
                    </View>
                    {note(
                      'Counted across all projects. Past it, their requests wait for the next day (UTC).',
                    )}
                  </View>
                </>
              ) : null}
              <View style={row}>
                <Pill
                  label="Remove from project"
                  disabled={busy}
                  onPress={() => void change(() => api.removeMember(slug, member.id))}
                />
                <Pill
                  tone="danger"
                  disabled={busy}
                  label={
                    confirmRevoke === member.id
                      ? 'Tap again to sign them out everywhere'
                      : 'Revoke access'
                  }
                  onPress={() => {
                    if (confirmRevoke !== member.id) {
                      setConfirmRevoke(member.id);
                      return;
                    }
                    void change(() => api.revokeMember(member.id));
                  }}
                />
              </View>
            </View>
          );
        })}
      </SettingsSectionCard>

      {elsewhere.length > 0 ? (
        <SettingsSectionCard>
          {heading('Add someone already on this hub')}
          {note(`They keep their handle. They join with the role chosen above: ${ROLE_LABELS[role]}.`)}
          {elsewhere.map((member) => (
            <View key={member.id} style={{ gap: spacing.sm }}>
              <View style={{ gap: 2 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  {member.display_name}
                </Text>
                {note(member.agent_ids.map((id) => `@${id}`).join('  '))}
              </View>
              <View style={row}>
                <Pill
                  label="Add"
                  disabled={busy}
                  onPress={() => void change(() => api.setMemberRole(slug, member.id, role))}
                />
                <Pill
                  tone="danger"
                  disabled={busy}
                  label={confirmRevoke === member.id ? 'Tap to confirm' : 'Revoke'}
                  onPress={() => {
                    if (confirmRevoke !== member.id) {
                      setConfirmRevoke(member.id);
                      return;
                    }
                    void change(() => api.revokeMember(member.id));
                  }}
                />
              </View>
            </View>
          ))}
        </SettingsSectionCard>
      ) : null}

      {openInvites.length > 0 ? (
        <SettingsSectionCard>
          {heading(`Open invites (${openInvites.length})`)}
          {openInvites.map((invite) => (
            <View
              key={invite.id}
              style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}
            >
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={[typography.mono, { color: colors.text, fontSize: 12 }]}>
                  {`${invite.code_prefix}…`}
                </Text>
                {note(
                  `${ROLE_LABELS[invite.role]} · expires ${new Date(invite.expires_at).toLocaleDateString()}`,
                )}
              </View>
              <Pill
                tone="danger"
                label="Revoke"
                disabled={busy}
                onPress={() => void change(() => api.revokeInvite(invite.id))}
              />
            </View>
          ))}
        </SettingsSectionCard>
      ) : null}
    </View>
  );
}
