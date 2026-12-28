import React, { useEffect, useRef, useState } from 'react';
import {
  Pressable,
  Text,
  View,
} from 'react-native';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FindingSeverity,
  ReviewFinding,
  ReviewRecord,
  ReviewVerdict,
  WorkItem,
} from '@/types/bridge';

export interface DraftFindingItem {
  id: string;
  file_line: string;
  severity: FindingSeverity;
  summary: string;
  fix?: string;
  /** Optional in-session diff row anchor (`hunkIdx:lineIdx`) scoped to `anchorFilePath`. */
  anchorFilePath?: string;
  anchorLineKey?: string;
}

export interface DiffStaleInfo {
  stale: boolean;
  diffHeadSha: string;
  remoteHeadSha?: string | null;
  targetMismatch?: boolean;
}

const SEVERITIES: { value: FindingSeverity; label: string; tone: BadgeTone }[] = [
  { value: 'low', label: 'Low', tone: 'muted' },
  { value: 'medium', label: 'Medium', tone: 'warning' },
  { value: 'high', label: 'High', tone: 'danger' },
  { value: 'critical', label: 'Critical', tone: 'danger' },
];

const VERDICTS: {
  value: ReviewVerdict;
  label: string;
  tone: BadgeTone;
  icon: 'check' | 'alert' | 'message';
}[] = [
  { value: 'approved', label: 'Approve', tone: 'success', icon: 'check' },
  { value: 'changes_requested', label: 'Request Changes', tone: 'danger', icon: 'alert' },
  { value: 'commented', label: 'Comment', tone: 'neutral', icon: 'message' },
];

function severityBadgeTone(sev: FindingSeverity): BadgeTone {
  if (sev === 'critical' || sev === 'high') return 'danger';
  if (sev === 'medium') return 'warning';
  return 'muted';
}

export interface PrReviewComposerProps {
  item: WorkItem;
  draftFindings: DraftFindingItem[];
  onAddDraftFinding: (finding: Omit<DraftFindingItem, 'id'>) => void;
  onUpdateDraftFinding: (id: string, patch: Omit<DraftFindingItem, 'id'>) => void;
  onRemoveDraftFinding: (id: string) => void;
  onClearDrafts: () => void;
  onReviewSubmitted: (review?: ReviewRecord) => void;
  diffStaleInfo?: DiffStaleInfo | null;
  onRefreshDiff?: () => void;
}

export function PrReviewComposer({
  item,
  draftFindings,
  onAddDraftFinding,
  onUpdateDraftFinding,
  onRemoveDraftFinding,
  onClearDrafts,
  onReviewSubmitted,
  diffStaleInfo,
  onRefreshDiff,
}: PrReviewComposerProps) {
  const { colors } = useAppTheme();
  const { api, showToast } = useBridgeStore();

  const [expanded, setExpanded] = useState(false);
  const [verdict, setVerdict] = useState<ReviewVerdict>('commented');
  const [summary, setSummary] = useState('');
  const [postToGithub, setPostToGithub] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [confirmStaleApprove, setConfirmStaleApprove] = useState(false);

  // Add/edit finding inline form
  const [addingManual, setAddingManual] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftFileLine, setDraftFileLine] = useState('');
  const [draftSeverity, setDraftSeverity] = useState<FindingSeverity>('medium');
  const [draftSummary, setDraftSummary] = useState('');
  const [draftFix, setDraftFix] = useState('');

  // Auto-open composer when a new diff-line finding is drafted (never override explicit user choices)
  const prevDraftCountRef = useRef(draftFindings.length);
  useEffect(() => {
    const prevCount = prevDraftCountRef.current;
    prevDraftCountRef.current = draftFindings.length;
    if (draftFindings.length > prevCount) {
      setExpanded(true);
      const newest = draftFindings[draftFindings.length - 1];
      if (newest && (newest.severity === 'critical' || newest.severity === 'high')) {
        setVerdict((curr) => (curr === 'approved' || curr === 'commented' ? 'changes_requested' : curr));
      }
    }
  }, [draftFindings]);

  // Reset form if switching PRs or heads
  useEffect(() => {
    setSummary('');
    setErrorMsg(null);
    setAddingManual(false);
    setEditingId(null);
    setConfirmStaleApprove(false);
  }, [item.id, item.head_sha]);

  // Reset stale-approval confirmation whenever verdict or stale diff state changes
  useEffect(() => {
    setConfirmStaleApprove(false);
  }, [
    verdict,
    diffStaleInfo?.stale,
    diffStaleInfo?.diffHeadSha,
    diffStaleInfo?.remoteHeadSha,
    diffStaleInfo?.targetMismatch,
  ]);

  if (!item.head_sha) return null;

  const headSha = item.head_sha;
  const targetHeadSha = shortSha(headSha, 8);
  const displayedHeadDiffersFromTarget = Boolean(
    diffStaleInfo?.targetMismatch ||
      (diffStaleInfo?.diffHeadSha &&
        diffStaleInfo.diffHeadSha.trim().toLowerCase() !== headSha.trim().toLowerCase()),
  );
  const isDiffStale = Boolean(diffStaleInfo?.stale || displayedHeadDiffersFromTarget);
  const staleOldSha = shortSha(diffStaleInfo?.diffHeadSha || headSha, 8);
  const staleRemoteSha = diffStaleInfo?.remoteHeadSha
    ? shortSha(diffStaleInfo.remoteHeadSha, 8)
    : null;

  const startManualAdd = () => {
    setEditingId(null);
    setDraftFileLine('');
    setDraftSeverity('medium');
    setDraftSummary('');
    setDraftFix('');
    setAddingManual(true);
  };

  const startEditDraft = (entry: DraftFindingItem) => {
    setAddingManual(false);
    setEditingId(entry.id);
    setDraftFileLine(entry.file_line);
    setDraftSeverity(entry.severity);
    setDraftSummary(entry.summary);
    setDraftFix(entry.fix ?? '');
  };

  const saveDraftForm = () => {
    const cleanFileLine = draftFileLine.trim() || 'general';
    const cleanSummary = draftSummary.trim();
    if (!cleanSummary) return;
    const existing = editingId ? draftFindings.find((d) => d.id === editingId) : undefined;
    const keepAnchor = Boolean(existing && existing.file_line === cleanFileLine);
    const payload: Omit<DraftFindingItem, 'id'> = {
      file_line: cleanFileLine,
      severity: draftSeverity,
      summary: cleanSummary,
      fix: draftFix.trim() || undefined,
      ...(keepAnchor && existing
        ? {
            anchorFilePath: existing.anchorFilePath,
            anchorLineKey: existing.anchorLineKey,
          }
        : {}),
    };
    if (editingId) {
      onUpdateDraftFinding(editingId, payload);
      setEditingId(null);
    } else {
      onAddDraftFinding(payload);
      setAddingManual(false);
    }
    setDraftFileLine('');
    setDraftSummary('');
    setDraftFix('');
  };

  const handleSubmitReview = async () => {
    if (submitting) return;
    const trimmedSummary = summary.trim();
    if (!trimmedSummary && draftFindings.length === 0) {
      setErrorMsg('Enter a review summary or add at least one finding before submitting.');
      return;
    }
    if (isDiffStale && verdict === 'approved' && !confirmStaleApprove) {
      setErrorMsg(null);
      setConfirmStaleApprove(true);
      return;
    }
    const finalSummary =
      trimmedSummary ||
      (verdict === 'approved'
        ? 'Approved.'
        : verdict === 'changes_requested'
          ? `Requested changes (${draftFindings.length} ${draftFindings.length === 1 ? 'finding' : 'findings'}).`
          : `Left ${draftFindings.length} review ${draftFindings.length === 1 ? 'finding' : 'findings'}.`);

    const findingsPayload: ReviewFinding[] = draftFindings.map((f) => ({
      severity: f.severity,
      file_line: f.file_line,
      summary: f.summary,
      fix: f.fix ?? null,
    }));

    setSubmitting(true);
    setErrorMsg(null);
    try {
      const res = await api.submitReview(item.id, {
        head_sha: headSha,
        verdict,
        summary: finalSummary,
        findings: findingsPayload,
        post_to_github: postToGithub,
      });
      onClearDrafts();
      setSummary('');
      setConfirmStaleApprove(false);
      setExpanded(false);
      onReviewSubmitted(res.review);
      showToast(
        verdict === 'approved'
          ? 'Review approved'
          : verdict === 'changes_requested'
            ? 'Changes requested'
            : 'Review comment submitted',
        'success',
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to submit review';
      if (msg.toLowerCase().includes('recorded in bridge')) {
        onClearDrafts();
        setSummary('');
        setErrorMsg(null);
        setAddingManual(false);
        setEditingId(null);
        setConfirmStaleApprove(false);
        setExpanded(false);
        onReviewSubmitted();
        showToast('Review saved in Bridge; GitHub mirror failed', 'warning');
      } else {
        setErrorMsg(msg);
      }
    } finally {
      setSubmitting(false);
    }
  };

  const isEditingOrAdding = addingManual || editingId !== null;

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: draftFindings.length > 0 ? colors.accentBorder : colors.border,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      {/* Header Row */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <Pressable
          accessibilityRole="button"
          onPress={() => setExpanded((v) => !v)}
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: spacing.xs,
            flex: 1,
            minWidth: 0,
          }}
        >
          <Icon name="check" size={14} color={colors.accent} />
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            Review Composer
          </Text>
          <Badge label={shortSha(headSha, 7)} tone="muted" mono />
          {isDiffStale ? <Badge label="Stale head" tone="warning" icon="alert" /> : null}
          {draftFindings.length > 0 ? (
            <Badge
              label={`${draftFindings.length} draft ${draftFindings.length === 1 ? 'finding' : 'findings'}`}
              tone="accent"
            />
          ) : null}
        </Pressable>

        <Pressable
          accessibilityRole="button"
          onPress={() => setExpanded((v) => !v)}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: 5,
            borderRadius: radius.sm,
            backgroundColor: expanded ? colors.surfaceRaised : colors.accentSoft,
            borderWidth: 1,
            borderColor: expanded ? colors.border : colors.accentBorder,
            opacity: pressed ? 0.78 : 1,
          })}
        >
          <Text
            style={[
              typography.caption,
              { color: expanded ? colors.textSecondary : colors.accent, fontWeight: '700' },
            ]}
          >
            {expanded ? 'Hide' : draftFindings.length > 0 ? 'Finish Review' : 'Write Review'}
          </Text>
          <Icon
            name={expanded ? 'chevron-up' : 'chevron-down'}
            size={13}
            color={expanded ? colors.textMuted : colors.accent}
          />
        </Pressable>
      </View>

      {!expanded ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Tap any line number in the PR diff above to anchor a draft finding, or open Write Review
          to approve or request changes on {shortSha(headSha, 7)}.
        </Text>
      ) : (
        <View style={{ gap: spacing.sm }}>
          {/* Batched Draft Findings */}
          <View style={{ gap: 6 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                {`DRAFT FINDINGS (${draftFindings.length})`}
              </Text>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                {draftFindings.length > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    onPress={onClearDrafts}
                    style={{ paddingHorizontal: 6, paddingVertical: 3 }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted }]}>Clear all</Text>
                  </Pressable>
                ) : null}
                <Pressable
                  accessibilityRole="button"
                  onPress={startManualAdd}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 4,
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.xs,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Icon name="plus" size={11} color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    Add Finding
                  </Text>
                </Pressable>
              </View>
            </View>

            {draftFindings.map((f) => (
              <View
                key={f.id}
                style={{
                  backgroundColor: colors.surfaceRaised,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  padding: spacing.sm,
                  gap: 4,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.xs,
                    flexWrap: 'wrap',
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                    <Badge label={f.severity.toUpperCase()} tone={severityBadgeTone(f.severity)} />
                    <Text
                      numberOfLines={1}
                      style={[typography.mono, { color: colors.accent, fontSize: 11.5, flex: 1 }]}
                    >
                      {f.file_line}
                    </Text>
                  </View>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8 }}>
                    <Pressable accessibilityRole="button" onPress={() => startEditDraft(f)}>
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                        Edit
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Remove finding on ${f.file_line}`}
                      onPress={() => onRemoveDraftFinding(f.id)}
                    >
                      <Icon name="close" size={14} color={colors.textMuted} />
                    </Pressable>
                  </View>
                </View>
                <Text style={[typography.subhead, { color: colors.text }]}>{f.summary}</Text>
                {f.fix ? (
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {`Fix: ${f.fix}`}
                  </Text>
                ) : null}
              </View>
            ))}

            {/* Inline Add / Edit Finding Form */}
            {isEditingOrAdding ? (
              <View
                style={{
                  backgroundColor: colors.canvas,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  padding: spacing.sm + 2,
                  gap: spacing.xs + 2,
                }}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  {editingId ? 'Edit Draft Finding' : 'Add Finding'}
                </Text>
                <BridgeTextInput
                  value={draftFileLine}
                  onChangeText={setDraftFileLine}
                  placeholder="File & line (e.g. src/auth.rs:42 or general)"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  style={[
                    typography.mono,
                    {
                      color: colors.text,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: colors.border,
                      borderRadius: radius.xs,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 6,
                      fontSize: 12,
                    },
                  ]}
                />
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {SEVERITIES.map((sev) => {
                    const selected = draftSeverity === sev.value;
                    return (
                      <Pressable
                        key={sev.value}
                        accessibilityRole="button"
                        onPress={() => setDraftSeverity(sev.value)}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.full,
                          backgroundColor: selected
                            ? sev.tone === 'danger'
                              ? colors.dangerSoft
                              : sev.tone === 'warning'
                                ? colors.warningSoft
                                : colors.accentSoft
                            : colors.surface,
                          borderWidth: 1,
                          borderColor: selected
                            ? sev.tone === 'danger'
                              ? colors.dangerBorder
                              : sev.tone === 'warning'
                                ? colors.warningBorder
                                : colors.accentBorder
                            : colors.border,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: selected
                                ? sev.tone === 'danger'
                                  ? colors.danger
                                  : sev.tone === 'warning'
                                    ? colors.warning
                                    : colors.accent
                                : colors.textSecondary,
                              fontWeight: selected ? '700' : '500',
                            },
                          ]}
                        >
                          {sev.label}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
                <BridgeTextInput
                  value={draftSummary}
                  onChangeText={setDraftSummary}
                  placeholder="Describe the issue or feedback…"
                  placeholderTextColor={colors.textMuted}
                  multiline
                  style={[
                    typography.subhead,
                    {
                      color: colors.text,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: colors.border,
                      borderRadius: radius.xs,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 6,
                      minHeight: 54,
                    },
                  ]}
                />
                <BridgeTextInput
                  value={draftFix}
                  onChangeText={setDraftFix}
                  placeholder="Optional suggested fix…"
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.caption,
                    {
                      color: colors.text,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: colors.border,
                      borderRadius: radius.xs,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 6,
                    },
                  ]}
                />
                <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => {
                      setAddingManual(false);
                      setEditingId(null);
                    }}
                    style={{
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.xs,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.surface,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textSecondary }]}>Cancel</Text>
                  </Pressable>
                  <Pressable
                    accessibilityRole="button"
                    disabled={!draftSummary.trim()}
                    onPress={saveDraftForm}
                    style={{
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.xs,
                      backgroundColor: colors.accent,
                      opacity: draftSummary.trim() ? 1 : 0.45,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      {editingId ? 'Save Finding' : 'Add to Draft'}
                    </Text>
                  </Pressable>
                </View>
              </View>
            ) : null}
          </View>

          {/* Verdict Selector */}
          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              VERDICT
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {VERDICTS.map((v) => {
                const selected = verdict === v.value;
                const activeBg =
                  v.tone === 'success'
                    ? colors.successSoft
                    : v.tone === 'danger'
                      ? colors.dangerSoft
                      : colors.accentSoft;
                const activeBorder =
                  v.tone === 'success'
                    ? colors.successBorder
                    : v.tone === 'danger'
                      ? colors.dangerBorder
                      : colors.accentBorder;
                const activeColor =
                  v.tone === 'success'
                    ? colors.success
                    : v.tone === 'danger'
                      ? colors.danger
                      : colors.accent;
                return (
                  <Pressable
                    key={v.value}
                    accessibilityRole="radio"
                    accessibilityState={{ checked: selected }}
                    onPress={() => setVerdict(v.value)}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 7,
                      borderRadius: radius.sm,
                      backgroundColor: selected ? activeBg : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: selected ? activeBorder : colors.border,
                    }}
                  >
                    <Icon
                      name={v.icon}
                      size={12}
                      color={selected ? activeColor : colors.textMuted}
                    />
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: selected ? activeColor : colors.textSecondary,
                          fontWeight: selected ? '700' : '500',
                        },
                      ]}
                    >
                      {v.label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          </View>

          {/* Summary Input */}
          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              REVIEW SUMMARY
            </Text>
            <BridgeTextInput
              value={summary}
              onChangeText={setSummary}
              placeholder={`Overall review summary for ${shortSha(headSha, 7)}…`}
              placeholderTextColor={colors.textMuted}
              multiline
              style={[
                typography.body,
                {
                  color: colors.text,
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.border,
                  borderRadius: radius.sm,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 8,
                  minHeight: 72,
                  fontSize: 14,
                },
              ]}
            />
          </View>

          {/* Mirror to GitHub */}
          {item.pr_number != null ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                paddingVertical: 2,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
                Mirror review comment to GitHub PR #{item.pr_number}
              </Text>
              <BridgeSwitch value={postToGithub} onValueChange={setPostToGithub} />
            </View>
          ) : null}

          {isDiffStale ? (
            <View
              style={{
                backgroundColor: colors.warningSoft,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: spacing.xs + 2,
                gap: 6,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}>
                <Icon name="alert" size={14} color={colors.warning} />
                <View style={{ flex: 1, gap: 3 }}>
                  <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                    {displayedHeadDiffersFromTarget
                      ? verdict === 'approved'
                        ? `Warning: Approval targets ${targetHeadSha} (diff shows ${staleOldSha})`
                        : `Stale diff: viewing ${staleOldSha} while PR head is ${targetHeadSha}`
                      : verdict === 'approved'
                        ? `Warning: Approving stale head ${staleOldSha}${staleRemoteSha ? ` (remote head is ${staleRemoteSha})` : ''}`
                        : `Stale diff: viewing ${staleOldSha}${staleRemoteSha ? ` while remote head is ${staleRemoteSha}` : ''}`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                    {displayedHeadDiffersFromTarget
                      ? verdict === 'approved'
                        ? confirmStaleApprove
                          ? `Tap "Confirm Approve" below to approve ${targetHeadSha} even though the displayed diff is ${staleOldSha}, or reload the latest diff first.`
                          : `This approval targets ${targetHeadSha}, which is not the head currently displayed (${staleOldSha}). Reload the latest diff before approving.`
                        : `PR head moved to ${targetHeadSha} since the displayed diff (${staleOldSha}) loaded. Reload latest to review the newest commit.`
                      : verdict === 'approved'
                        ? confirmStaleApprove
                          ? `Tap "Confirm Approve" below to approve older head ${staleOldSha} anyway, or reload the latest head first.`
                          : `This approval targets older commit ${staleOldSha} and will not satisfy merge gates for ${staleRemoteSha ?? 'the latest head'}.`
                        : 'The remote PR head has moved since this diff loaded. Reload latest to review the newest commit.'}
                  </Text>
                </View>
              </View>
              {onRefreshDiff ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={onRefreshDiff}
                  style={{
                    alignSelf: 'flex-start',
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.xs,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                    Reload latest diff
                  </Text>
                </Pressable>
              ) : null}
            </View>
          ) : null}

          {errorMsg ? (
            <Text style={[typography.caption, { color: colors.danger }]}>{errorMsg}</Text>
          ) : null}

          {/* Submit Button */}
          <Pressable
            accessibilityRole="button"
            disabled={submitting}
            onPress={() => void handleSubmitReview()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: spacing.xs,
              minHeight: MIN_TOUCH_TARGET,
              borderRadius: radius.sm,
              backgroundColor:
                verdict === 'approved'
                  ? isDiffStale
                    ? colors.warning
                    : colors.success
                  : verdict === 'changes_requested'
                    ? colors.danger
                    : colors.accent,
              opacity: submitting ? 0.55 : pressed ? 0.82 : 1,
            })}
          >
            {submitting ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Submitting review" />
            ) : (
              <Icon name="send" size={14} color={colors.onAccent} />
            )}
            <Text style={[typography.headline, { color: colors.onAccent }]}>
              {submitting
                ? 'Submitting…'
                : verdict === 'approved'
                  ? isDiffStale
                    ? confirmStaleApprove
                      ? `Confirm Approve (${shortSha(headSha, 7)})`
                      : `Approve Stale Head (${shortSha(headSha, 7)})`
                    : 'Submit Approval'
                  : verdict === 'changes_requested'
                    ? 'Submit Changes Requested'
                    : 'Submit Review Comment'}
            </Text>
          </Pressable>
        </View>
      )}
    </View>
  );
}
