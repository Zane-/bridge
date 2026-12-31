import { useRouter } from 'expo-router';
import React, { useEffect, useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { ApiError } from '@/lib/api';
import {
  hasProposalVersionDrift,
  isCallParticipantPresent,
  isProposalOpen,
  MAX_PROPOSAL_DESCRIPTION_CHARS,
  MAX_PROPOSAL_FEEDBACK_CHARS,
  MAX_PROPOSAL_TITLE_CHARS,
} from '@/lib/voice';
import { useBridgeStore } from '@/state/bridge-store';
import { useVoiceStore } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call, CallProposal, ProposalKind } from '@/types/bridge';

import { CallScreenshots, ScreenshotPicker } from './call-screenshots';

type ProposalFilter = 'all' | 'open' | 'decided';

const PROPOSAL_FILTERS: { key: ProposalFilter; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'open', label: 'Open' },
  { key: 'decided', label: 'Decided' },
];

export interface ProposalDraftSeed {
  kind?: ProposalKind;
  title?: string;
  description?: string;
  screenshots?: string[];
  nonce: number;
}

function KindPicker({
  value,
  onChange,
}: {
  value: ProposalKind;
  onChange: (next: ProposalKind) => void;
}) {
  const { colors } = useAppTheme();
  return (
    <View style={{ flexDirection: 'row', gap: 6 }}>
      {(['task', 'bug'] as const).map((kind) => {
        const active = value === kind;
        return (
          <Pressable
            key={kind}
            accessibilityRole="button"
            accessibilityState={{ selected: active }}
            onPress={() => onChange(kind)}
            style={({ pressed }) => ({
              paddingHorizontal: 10,
              paddingVertical: 6,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: active
                ? kind === 'bug'
                  ? colors.dangerBorder
                  : colors.accentBorder
                : colors.border,
              backgroundColor: active
                ? kind === 'bug'
                  ? colors.dangerSoft
                  : colors.accentSoft
                : colors.surfaceMuted,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text
              style={[
                typography.caption,
                {
                  color: active
                    ? kind === 'bug'
                      ? colors.danger
                      : colors.accent
                    : colors.textMuted,
                  fontWeight: '700',
                },
              ]}
            >
              {kind === 'bug' ? 'Bug' : 'Task'}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}

export function CallProposalsTab({
  call,
  proposals,
  draftSeed,
  onClearDraftSeed,
  sharedScreenshots,
}: {
  call: Call;
  proposals: CallProposal[];
  /** Attachment IDs a proposal in this call may carry. */
  sharedScreenshots: string[];
  draftSeed?: ProposalDraftSeed | null;
  onClearDraftSeed?: () => void;
}) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { caller, showToast } = useBridgeStore();
  const {
    createProposal,
    editProposal,
    sendProposalFeedback,
    approveProposal,
    denyProposal,
  } = useVoiceStore();

  const [filter, setFilter] = useState<ProposalFilter>('all');
  const [formOpen, setFormOpen] = useState(false);
  const [newKind, setNewKind] = useState<ProposalKind>('task');
  const [newTitle, setNewTitle] = useState('');
  const [newDescription, setNewDescription] = useState('');
  const [newScreenshots, setNewScreenshots] = useState<string[]>([]);

  const [editingId, setEditingId] = useState<string | null>(null);
  const [editBaseVersion, setEditBaseVersion] = useState<number | null>(null);
  const [editKind, setEditKind] = useState<ProposalKind>('task');
  const [editTitle, setEditTitle] = useState('');
  const [editDescription, setEditDescription] = useState('');
  const [editScreenshots, setEditScreenshots] = useState<string[]>([]);

  const [feedbackId, setFeedbackId] = useState<string | null>(null);
  const [feedbackBaseVersion, setFeedbackBaseVersion] = useState<number | null>(null);
  const [feedbackText, setFeedbackText] = useState('');

  const [busyKey, setBusyKey] = useState<string | null>(null);

  const isCallActive = call.ended_at === null;
  const isContributor = caller?.role !== 'read_only';
  const callerInCall = Boolean(
    caller?.agent_id && isCallParticipantPresent(call, caller.agent_id, 'human'),
  );
  const canCreate = isCallActive && isContributor && callerInCall;

  useEffect(() => {
    if (!draftSeed) return;
    if (draftSeed.kind) setNewKind(draftSeed.kind);
    if (draftSeed.title !== undefined) setNewTitle(draftSeed.title);
    if (draftSeed.description !== undefined) setNewDescription(draftSeed.description);
    setNewScreenshots(draftSeed.screenshots ?? []);
    setFormOpen(true);
    onClearDraftSeed?.();
  }, [draftSeed, onClearDraftSeed]);

  const filtered = useMemo(
    () =>
      proposals.filter((p) => {
        if (filter === 'open') return isProposalOpen(p);
        if (filter === 'decided') return !isProposalOpen(p);
        return true;
      }),
    [filter, proposals],
  );

  const inputStyle = {
    minHeight: 38,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.surfaceMuted,
    color: colors.text,
    fontSize: 13,
  };

  const handleCreate = async () => {
    const title = newTitle.trim();
    if (!title) {
      showToast('Enter a title for the proposal', 'warning');
      return;
    }
    setBusyKey('create');
    try {
      await createProposal(call.id, {
        kind: newKind,
        title,
        description: newDescription.trim(),
        screenshots: newScreenshots,
      });
      setNewTitle('');
      setNewDescription('');
      setNewScreenshots([]);
      setNewKind('task');
      setFormOpen(false);
      showToast('Added proposal (v1)', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not add proposal', 'danger');
    } finally {
      setBusyKey(null);
    }
  };

  const openEdit = (proposal: CallProposal) => {
    setFeedbackId(null);
    setFeedbackBaseVersion(null);
    setEditingId(proposal.id);
    setEditBaseVersion(proposal.version);
    setEditKind(proposal.kind);
    setEditTitle(proposal.title);
    setEditDescription(proposal.description);
    setEditScreenshots(proposal.screenshots ?? []);
  };

  const closeEdit = () => {
    setEditingId(null);
    setEditBaseVersion(null);
  };

  const handleSaveEdit = async (proposal: CallProposal) => {
    const title = editTitle.trim();
    if (!title) {
      showToast('Title cannot be empty', 'warning');
      return;
    }
    const baseVersion = editBaseVersion ?? proposal.version;
    setBusyKey(`edit:${proposal.id}`);
    try {
      const updated = await editProposal(call.id, proposal.id, {
        version: baseVersion,
        kind: editKind,
        title,
        description: editDescription.trim(),
        screenshots: editScreenshots,
      });
      closeEdit();
      showToast(`Saved v${updated.version}`, 'success');
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        // Keep the form open and preserve typed text so the user can review the latest version.
        showToast(
          'This proposal changed while you were editing. Your draft was kept — review the latest version or tap Load latest.',
          'warning',
        );
      } else {
        showToast(err instanceof Error ? err.message : 'Could not save proposal', 'danger');
      }
    } finally {
      setBusyKey(null);
    }
  };

  const handleSendFeedback = async (proposal: CallProposal) => {
    const text = feedbackText.trim();
    if (!text) {
      showToast('Enter feedback before sending', 'warning');
      return;
    }
    const baseVersion = feedbackBaseVersion ?? proposal.version;
    setBusyKey(`fb:${proposal.id}`);
    try {
      const updated = await sendProposalFeedback(call.id, proposal.id, baseVersion, text);
      setFeedbackId(null);
      setFeedbackBaseVersion(null);
      setFeedbackText('');
      showToast(`Sent feedback to ${updated.proposed_by}`, 'info');
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        // Preserve typed feedback on conflict so nothing is lost.
        showToast(
          'This proposal changed while you were writing feedback. Your draft was kept.',
          'warning',
        );
      } else {
        showToast(err instanceof Error ? err.message : 'Could not send feedback', 'danger');
      }
    } finally {
      setBusyKey(null);
    }
  };

  const handleApprove = async (proposal: CallProposal) => {
    setBusyKey(`approve:${proposal.id}`);
    try {
      const updated = await approveProposal(call.id, proposal.id, proposal.version);
      const shortId = updated.item_id ? updated.item_id.slice(0, 8) : '';
      showToast(
        shortId
          ? `Filed to Backlog (${shortId}) — no agent started`
          : 'Approved and filed to Backlog',
        'success',
      );
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        showToast(err.message || 'Proposal changed — refreshed to the latest version', 'warning');
      } else {
        showToast(err instanceof Error ? err.message : 'Could not approve proposal', 'danger');
      }
    } finally {
      setBusyKey(null);
    }
  };

  const handleDeny = async (proposal: CallProposal) => {
    setBusyKey(`deny:${proposal.id}`);
    try {
      await denyProposal(call.id, proposal.id, proposal.version);
      if (editingId === proposal.id) closeEdit();
      if (feedbackId === proposal.id) {
        setFeedbackId(null);
        setFeedbackBaseVersion(null);
      }
      showToast('Proposal denied', 'info');
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        showToast(err.message || 'Proposal changed — refreshed to the latest version', 'warning');
      } else {
        showToast(err instanceof Error ? err.message : 'Could not deny proposal', 'danger');
      }
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <View style={{ gap: spacing.md }}>
      {/* Tap-only decision rule callout */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm + 1,
          borderRadius: radius.md,
          backgroundColor: colors.surfaceMuted,
          borderWidth: 1,
          borderColor: colors.border,
        }}
      >
        <Text
          style={[
            typography.caption,
            { color: colors.textSecondary, flex: 1, minWidth: 200, lineHeight: 18 },
          ]}
        >
          <Text style={{ color: colors.text, fontWeight: '700' }}>Tap only decides. </Text>
          Saying &quot;yes&quot; never approves a card. Approved items file into{' '}
          <Text style={{ color: colors.text, fontWeight: '700' }}>Backlog</Text> (no agent
          auto-starts).
        </Text>

        {canCreate ? (
          <Pressable
            accessibilityRole="button"
            onPress={() => setFormOpen((open) => !open)}
            style={({ pressed }) => ({
              paddingHorizontal: spacing.md,
              paddingVertical: 7,
              borderRadius: radius.sm,
              backgroundColor: colors.accent,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              {formOpen ? 'Close form' : '+ New proposal'}
            </Text>
          </Pressable>
        ) : isCallActive && isContributor ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Join the call to add proposals
          </Text>
        ) : null}
      </View>

      {formOpen && canCreate ? (
        <View
          style={{
            gap: spacing.sm,
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Kind
            </Text>
            <KindPicker value={newKind} onChange={setNewKind} />
          </View>

          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Title
            </Text>
            <BridgeTextInput
              value={newTitle}
              onChangeText={setNewTitle}
              placeholder="Short actionable title…"
              placeholderTextColor={colors.textMuted}
              maxLength={MAX_PROPOSAL_TITLE_CHARS}
              style={inputStyle}
            />
          </View>

          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Description
            </Text>
            <BridgeTextInput
              value={newDescription}
              onChangeText={setNewDescription}
              placeholder="Context from the call…"
              placeholderTextColor={colors.textMuted}
              multiline
              maxLength={MAX_PROPOSAL_DESCRIPTION_CHARS}
              style={[inputStyle, { minHeight: 72 }]}
            />
          </View>

          <ScreenshotPicker
            available={sharedScreenshots}
            selected={newScreenshots}
            onChange={setNewScreenshots}
          />

          <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
            <Pressable
              accessibilityRole="button"
              onPress={() => setFormOpen(false)}
              style={({ pressed }) => ({
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surface,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Cancel
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={busyKey === 'create'}
              onPress={() => void handleCreate()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: busyKey === 'create' ? 0.6 : pressed ? 0.8 : 1,
              })}
            >
              {busyKey === 'create' ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Adding" />
              ) : null}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Add proposal (v1)
              </Text>
            </Pressable>
          </View>
        </View>
      ) : null}

      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
          {PROPOSAL_FILTERS.map((item) => {
            const active = filter === item.key;
            return (
              <Pressable
                key={item.key}
                accessibilityRole="button"
                accessibilityState={{ selected: active }}
                onPress={() => setFilter(item.key)}
                style={({ pressed }) => ({
                  paddingHorizontal: 10,
                  paddingVertical: 5,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.border,
                  backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textMuted,
                      fontWeight: '600',
                    },
                  ]}
                >
                  {item.label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Undecided proposals stay available after the call ends
        </Text>
      </View>

      {filtered.length === 0 ? (
        <View
          style={{
            padding: spacing.lg,
            borderRadius: radius.md,
            borderWidth: 1,
            borderStyle: 'dashed',
            borderColor: colors.border,
            alignItems: 'center',
          }}
        >
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            {proposals.length === 0
              ? 'No proposals yet. Nothing is filed until a person taps Approve.'
              : 'No proposals in this view.'}
          </Text>
        </View>
      ) : (
        <View style={{ gap: spacing.sm + 2 }}>
          {filtered.map((p) => {
            const open = isProposalOpen(p);
            const isEditing = editingId === p.id;
            const isFeedback = feedbackId === p.id;
            const agentStillInCall =
              p.proposed_by_kind === 'agent' &&
              isCallActive &&
              isCallParticipantPresent(call, p.proposed_by, 'agent');
            const cardBorder =
              p.state === 'proposed'
                ? colors.accentBorder
                : p.state === 'revising'
                  ? colors.warningBorder
                  : p.state === 'approved'
                    ? colors.successBorder
                    : colors.border;

            const stateTone =
              p.state === 'proposed'
                ? 'accent'
                : p.state === 'revising'
                  ? 'warning'
                  : p.state === 'approved'
                    ? 'success'
                    : 'danger';
            const stateLabel =
              p.state === 'proposed'
                ? 'Proposed'
                : p.state === 'revising'
                  ? 'Revising…'
                  : p.state === 'approved'
                    ? 'Approved'
                    : 'Denied';

            return (
              <View
                key={p.id}
                style={{
                  padding: spacing.md,
                  borderRadius: radius.lg,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: cardBorder,
                  gap: spacing.sm,
                  opacity: p.state === 'denied' ? 0.78 : 1,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 6,
                    }}
                  >
                    <Badge
                      label={p.kind === 'bug' ? 'Bug' : 'Task'}
                      tone={p.kind === 'bug' ? 'danger' : 'neutral'}
                    />
                    <Badge label={stateLabel} tone={stateTone} />
                    <Badge label={`v${p.version}`} tone="muted" mono />
                  </View>

                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {'proposed by '}
                    <Text style={{ color: colors.textSecondary, fontWeight: '700' }}>
                      {p.proposed_by}
                    </Text>
                  </Text>
                </View>

                {isEditing ? (
                  <View
                    style={{
                      gap: spacing.sm,
                      padding: spacing.sm + 2,
                      borderRadius: radius.md,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: hasProposalVersionDrift(editBaseVersion, p.version)
                        ? colors.warningBorder
                        : colors.border,
                    }}
                  >
                    {hasProposalVersionDrift(editBaseVersion, p.version) ? (
                      <View
                        style={{
                          padding: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.warningSoft,
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                          gap: 6,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                          {`Updated to v${p.version} while you were editing v${editBaseVersion}.`}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>
                          {`Latest title: ${p.title}`}
                        </Text>
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => openEdit(p)}
                          style={{
                            alignSelf: 'flex-start',
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.sm,
                            backgroundColor: colors.surface,
                            borderWidth: 1,
                            borderColor: colors.warningBorder,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                            {`Load latest (v${p.version})`}
                          </Text>
                        </Pressable>
                      </View>
                    ) : null}
                    <KindPicker value={editKind} onChange={setEditKind} />
                    <View style={{ gap: 4 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                        {`Edit title (opened at v${editBaseVersion ?? p.version})`}
                      </Text>
                      <BridgeTextInput
                        value={editTitle}
                        onChangeText={setEditTitle}
                        maxLength={MAX_PROPOSAL_TITLE_CHARS}
                        style={inputStyle}
                      />
                    </View>
                    <View style={{ gap: 4 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                        Edit description
                      </Text>
                      <BridgeTextInput
                        value={editDescription}
                        onChangeText={setEditDescription}
                        multiline
                        maxLength={MAX_PROPOSAL_DESCRIPTION_CHARS}
                        style={[inputStyle, { minHeight: 72 }]}
                      />
                    </View>
                    <ScreenshotPicker
                      available={sharedScreenshots}
                      selected={editScreenshots}
                      onChange={setEditScreenshots}
                    />
                    <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs }}>
                      <Pressable
                        accessibilityRole="button"
                        onPress={closeEdit}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surfaceRaised,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                          Cancel
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        disabled={busyKey === `edit:${p.id}`}
                        onPress={() => void handleSaveEdit(p)}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          backgroundColor: colors.accent,
                          opacity: busyKey === `edit:${p.id}` ? 0.6 : 1,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                          {`Save v${(editBaseVersion ?? p.version) + 1}`}
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : (
                  <View style={{ gap: 4 }}>
                    <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
                      {p.title}
                    </Text>
                    {p.description ? (
                      <Text style={[typography.subhead, { color: colors.textSecondary, fontSize: 13 }]}>
                        {p.description}
                      </Text>
                    ) : null}
                    <CallScreenshots ids={p.screenshots ?? []} />
                    {p.feedback ? (
                      <View
                        style={{
                          marginTop: 4,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.warningSoft,
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                          <Text style={{ color: colors.warning, fontWeight: '700' }}>
                            {p.state === 'revising'
                              ? `Feedback sent to ${p.proposed_by}: `
                              : `${p.feedback_by ? `Note from ${p.feedback_by}` : 'Note'}: `}
                          </Text>
                          {p.feedback}
                        </Text>
                      </View>
                    ) : null}
                  </View>
                )}

                {!isEditing && isFeedback ? (
                  <View
                    style={{
                      gap: spacing.sm,
                      padding: spacing.sm + 2,
                      borderRadius: radius.md,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: colors.warningBorder,
                    }}
                  >
                    {hasProposalVersionDrift(feedbackBaseVersion, p.version) ? (
                      <View
                        style={{
                          padding: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.warningSoft,
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                          gap: 6,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                          {`Updated to v${p.version} while you were writing feedback on v${feedbackBaseVersion}.`}
                        </Text>
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => setFeedbackBaseVersion(p.version)}
                          style={{
                            alignSelf: 'flex-start',
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.sm,
                            backgroundColor: colors.surface,
                            borderWidth: 1,
                            borderColor: colors.warningBorder,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                            {`Switch to v${p.version}`}
                          </Text>
                        </Pressable>
                      </View>
                    ) : null}
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                      {`Feedback for ${p.proposed_by} on v${feedbackBaseVersion ?? p.version} (posts v${(feedbackBaseVersion ?? p.version) + 1} on this card)`}
                    </Text>
                    <BridgeTextInput
                      value={feedbackText}
                      onChangeText={setFeedbackText}
                      placeholder="e.g. Narrow scope to networking fallback only…"
                      placeholderTextColor={colors.textMuted}
                      maxLength={MAX_PROPOSAL_FEEDBACK_CHARS}
                      style={inputStyle}
                    />
                    <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs }}>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => {
                          setFeedbackId(null);
                          setFeedbackBaseVersion(null);
                          setFeedbackText('');
                        }}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surfaceRaised,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                          Cancel
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        disabled={busyKey === `fb:${p.id}`}
                        onPress={() => void handleSendFeedback(p)}
                        style={{
                          paddingHorizontal: spacing.md,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          backgroundColor: colors.warningSoft,
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                          opacity: busyKey === `fb:${p.id}` ? 0.6 : 1,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                          Send for revision
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : null}

                {!isEditing && !isFeedback && open && isContributor ? (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 7 }}>
                    <Pressable
                      accessibilityRole="button"
                      disabled={busyKey === `approve:${p.id}`}
                      onPress={() => void handleApprove(p)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 6,
                        borderRadius: radius.sm,
                        backgroundColor: colors.successSoft,
                        borderWidth: 1,
                        borderColor: colors.successBorder,
                        opacity: busyKey === `approve:${p.id}` ? 0.55 : pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                        Approve → Backlog
                      </Text>
                    </Pressable>

                    <Pressable
                      accessibilityRole="button"
                      onPress={() => openEdit(p)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 6,
                        borderRadius: radius.sm,
                        backgroundColor: colors.surface,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                        {p.state === 'revising' ? 'Edit yourself' : 'Edit'}
                      </Text>
                    </Pressable>

                    {agentStillInCall ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => {
                          closeEdit();
                          setFeedbackId(p.id);
                          setFeedbackBaseVersion(p.version);
                          setFeedbackText('');
                        }}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          backgroundColor: colors.warningSoft,
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                          Ask agent to revise
                        </Text>
                      </Pressable>
                    ) : null}

                    <Pressable
                      accessibilityRole="button"
                      disabled={busyKey === `deny:${p.id}`}
                      onPress={() => void handleDeny(p)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 6,
                        borderRadius: radius.sm,
                        backgroundColor: colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: busyKey === `deny:${p.id}` ? 0.55 : pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                        Deny
                      </Text>
                    </Pressable>
                  </View>
                ) : null}

                {p.state === 'approved' ? (
                  <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
                    {p.item_id ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Open backlog item ${p.item_id.slice(0, 8)}`}
                        onPress={() => router.push(`/item/${encodeURIComponent(p.item_id!)}` as never)}
                        style={({ pressed }) => ({
                          paddingHorizontal: 10,
                          paddingVertical: 4,
                          borderRadius: radius.full,
                          backgroundColor: colors.successSoft,
                          borderWidth: 1,
                          borderColor: colors.successBorder,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Text
                          style={[
                            typography.mono,
                            { color: colors.success, fontSize: 11.5, fontWeight: '700' },
                          ]}
                        >
                          {`backlog · ${p.item_id.slice(0, 8)} ↗`}
                        </Text>
                      </Pressable>
                    ) : null}
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {`Approved by ${p.decided_by || 'person'} (tap) · v${p.version}`}
                    </Text>
                  </View>
                ) : null}

                {p.state === 'denied' ? (
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {`Denied by ${p.decided_by || 'person'} · v${p.version}`}
                  </Text>
                ) : null}
              </View>
            );
          })}
        </View>
      )}
    </View>
  );
}
