import React, { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { Pressable, Text,View } from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { RichText } from '@/components/rich-text';
import {
  approvalDraftKey,
  clearApprovalDraft,
  readApprovalDraft,
  subscribeApprovalDrafts,
  updateApprovalDraft,
} from '@/lib/approval-drafts';
import { formatRelativeTime } from '@/lib/format';
import {
  formatResolvedApprovalOutcome,
  getApprovalDisplayTimestamp,
  type ResolvedApprovalOutcome,
} from '@/lib/needs-you-filters';
import {
  buildToolCommandDecisionPayload,
  detectToolchainOption,
  extractGranularCommandCandidates,
  validateToolCommandPrefix,
} from '@/lib/tool-command-approval';
import { useBridgeMedia } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ApprovalOption, ApprovalRequest } from '@/types/bridge';

const COLLAPSE_CHAR_THRESHOLD = 240;
const COLLAPSE_LINE_THRESHOLD = 5;

function resolveOptionSpecs(approval: ApprovalRequest): ApprovalOption[] {
  if (approval.option_specs && approval.option_specs.length > 0) {
    return approval.option_specs;
  }
  return approval.options.map((label) => ({
    label,
    approves: label.toLowerCase() === 'approve',
  }));
}

function approvalBadgeInfo(
  approval: ApprovalRequest,
  resolvedOutcome: ResolvedApprovalOutcome | null,
): {
  label: string;
  tone: BadgeTone;
  icon?: IconName;
} {
  if (resolvedOutcome) {
    return {
      label: resolvedOutcome.badgeLabel,
      tone: resolvedOutcome.badgeTone,
      icon: resolvedOutcome.badgeIcon,
    };
  }
  const isDecision = approval.kind === 'decision';
  if (isDecision) {
    return {
      label: approval.multi_select ? 'Choose options' : 'Decision needed',
      tone: 'accent',
      icon: 'sparkles',
    };
  }
  if (approval.action_kind === 'tool_command') {
    return { label: 'Command permission', tone: 'warning', icon: 'alert' };
  }
  return { label: 'Needs approval', tone: 'warning', icon: 'alert' };
}

function selectionLimitHint(
  multiSelect: boolean,
  minSelections: number,
  maxSelections: number | null,
): string | null {
  if (!multiSelect) return null;
  if (maxSelections !== null && maxSelections > 0) {
    if (minSelections === maxSelections) {
      return `Choose exactly ${minSelections} ${minSelections === 1 ? 'option' : 'options'}`;
    }
    return `Choose ${minSelections}–${maxSelections} options`;
  }
  if (minSelections > 1) {
    return `Choose at least ${minSelections} options`;
  }
  return 'Select one or more options';
}

export const ApprovalCard = React.memo(function ApprovalCard({
  approval,
  compact = false,
  onNavigate,
}: {
  approval: ApprovalRequest;
  compact?: boolean;
  onNavigate?: () => void;
}) {
  const { colors } = useAppTheme();
  const { agentProfilesById, caller, decideApproval, cancelApproval, showToast } = useBridgeMedia();
  const [busyOption, setBusyOption] = useState<string | null>(null);
  const submittingRef = useRef(false);

  // What the viewer has filled in so far. It lives outside this component because message lists
  // unmount cards that scroll out of view, and one request can show in several places at once.
  const draftKey = approvalDraftKey(caller?.agent_id, approval.id);
  const getDraft = useCallback(() => readApprovalDraft(draftKey), [draftKey]);
  const draft = useSyncExternalStore(subscribeApprovalDrafts, getDraft, getDraft);
  const { note, selectedLabels, otherSelected, otherText } = draft;
  // Remembered for a remount, but kept here too so details stay open once the request closes.
  const [detailsExpanded, setDetailsExpanded] = useState(() => draft.detailsExpanded);
  const setNote = (value: string) => updateApprovalDraft(draftKey, () => ({ note: value }));
  const setOtherText = (value: string) =>
    updateApprovalDraft(draftKey, () => ({ otherText: value }));

  const requester = agentProfilesById.get(approval.requester_id.toLowerCase());
  const isDecision = approval.kind === 'decision';
  const isToolCommand = !isDecision && approval.action_kind === 'tool_command';
  const isMultiSelect = isDecision && Boolean(approval.multi_select);
  const allowOther = isDecision && Boolean(approval.allow_other);
  const isPending = approval.state === 'pending';
  // Closed here or elsewhere: nothing is left to answer.
  useEffect(() => {
    if (!isPending) clearApprovalDraft(draftKey);
  }, [draftKey, isPending]);
  const isAdmin = caller?.role === 'admin';
  // Decision cards and host tool-command permission cards stay with the hub owner.
  const canDecide =
    isAdmin ||
    (!isDecision &&
      approval.action_kind !== 'tool_command' &&
      Boolean(caller?.approves_in?.includes(approval.project_slug)));
  const canCancel =
    isPending &&
    (isAdmin ||
      (caller?.agent_id &&
        caller.agent_id.toLowerCase() === approval.requester_id.toLowerCase()));

  const optionSpecs = useMemo(() => resolveOptionSpecs(approval), [approval]);
  const toolCommandCandidates = useMemo(
    () =>
      isToolCommand
        ? extractGranularCommandCandidates(approval.target, approval.details)
        : [],
    [isToolCommand, approval.target, approval.details],
  );
  const toolchainOption = useMemo(
    () => (isToolCommand ? detectToolchainOption(optionSpecs) : null),
    [isToolCommand, optionSpecs],
  );
  const hasToolAllowAlways = useMemo(
    () =>
      isToolCommand &&
      optionSpecs.some(
        (spec) => spec.approves && spec.label.trim().toLowerCase().startsWith('allow always'),
      ),
    [isToolCommand, optionSpecs],
  );
  const hasToolAllowOnce = useMemo(
    () =>
      isToolCommand &&
      optionSpecs.some((spec) => spec.approves && spec.label.trim().toLowerCase() === 'allow once'),
    [isToolCommand, optionSpecs],
  );
  const defaultToolCommand = toolCommandCandidates[0] ?? approval.target.trim();
  const toolScopeMode: 'command' | 'toolchain' =
    draft.toolScopeMode === 'toolchain' && toolchainOption ? 'toolchain' : 'command';
  const toolCommandPrefix = draft.toolCommandPrefix ?? defaultToolCommand;
  const setToolScopeMode = (mode: 'command' | 'toolchain') =>
    updateApprovalDraft(draftKey, () => ({ toolScopeMode: mode }));
  const setToolCommandPrefix = (value: string) =>
    updateApprovalDraft(draftKey, () => ({ toolScopeMode: 'command', toolCommandPrefix: value }));
  const toolCommandError =
    hasToolAllowAlways && toolScopeMode === 'command'
      ? validateToolCommandPrefix(toolCommandPrefix)
      : null;
  const effectiveOnceCommand =
    toolScopeMode === 'command' ? toolCommandPrefix : defaultToolCommand;
  const toolOnceError = hasToolAllowAlways
    ? validateToolCommandPrefix(effectiveOnceCommand)
    : null;
  const displayTimestamp = useMemo(() => getApprovalDisplayTimestamp(approval), [approval]);
  const resolvedOutcome = useMemo(() => formatResolvedApprovalOutcome(approval), [approval]);
  const badge = useMemo(
    () => approvalBadgeInfo(approval, resolvedOutcome),
    [approval, resolvedOutcome],
  );

  const minSelections = isDecision ? Math.max(1, approval.min_selections ?? 1) : 1;
  const maxSelections =
    isDecision && isMultiSelect
      ? approval.max_selections && approval.max_selections > 0
        ? Math.max(minSelections, approval.max_selections)
        : null
      : 1;

  const trimmedOther = otherText.trim();
  const hasOtherValue = allowOther && otherSelected && trimmedOther.length > 0;
  const totalPickedCount = selectedLabels.length + (hasOtherValue ? 1 : 0);
  const activeSlotCount = selectedLabels.length + (allowOther && otherSelected ? 1 : 0);
  const atMaxSelections = maxSelections !== null && activeSlotCount >= maxSelections;
  const isValidDecisionSelection =
    totalPickedCount >= minSelections &&
    (maxSelections === null || totalPickedCount <= maxSelections) &&
    (!otherSelected || trimmedOther.length > 0);

  const detailsTrimmed = approval.details.trim();
  const detailsNeedExpansion =
    detailsTrimmed.length > COLLAPSE_CHAR_THRESHOLD ||
    detailsTrimmed.split('\n').length > COLLAPSE_LINE_THRESHOLD;
  const detailsCurrentlyCut = detailsNeedExpansion && !detailsExpanded;
  const decisionLockedByCutDetails = isPending && detailsCurrentlyCut;

  const limitHint = useMemo(
    () => selectionLimitHint(isMultiSelect, minSelections, maxSelections),
    [isMultiSelect, minSelections, maxSelections],
  );

  const handleToggleOption = (label: string) => {
    if (busyOption !== null) return;
    updateApprovalDraft(draftKey, (prev) => {
      if (!isMultiSelect) return { selectedLabels: [label], otherSelected: false };
      if (prev.selectedLabels.includes(label)) {
        return { selectedLabels: prev.selectedLabels.filter((item) => item !== label) };
      }
      const picked = prev.selectedLabels.length + (prev.otherSelected ? 1 : 0);
      if (maxSelections !== null && picked >= maxSelections) return {};
      return { selectedLabels: [...prev.selectedLabels, label] };
    });
  };

  const handleToggleOther = () => {
    if (busyOption !== null) return;
    updateApprovalDraft(draftKey, (prev) => {
      if (!isMultiSelect) return { selectedLabels: [], otherSelected: !prev.otherSelected };
      if (prev.otherSelected) return { otherSelected: false };
      if (maxSelections !== null && prev.selectedLabels.length >= maxSelections) return {};
      return { otherSelected: true };
    });
  };

  const handleDecideApproval = async (option: string) => {
    if (submittingRef.current || busyOption || decisionLockedByCutDetails) return;
    submittingRef.current = true;
    setBusyOption(option);
    try {
      await decideApproval(approval.id, option, note.trim() || undefined);
      clearApprovalDraft(draftKey);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to record decision', 'danger');
    } finally {
      submittingRef.current = false;
      setBusyOption(null);
    }
  };

  const handleDecideToolCommand = async (action: 'always' | 'once' | 'deny') => {
    if (submittingRef.current || busyOption || decisionLockedByCutDetails) return;
    if (action === 'always' && toolScopeMode === 'command' && toolCommandError) return;
    if (action === 'once' && toolOnceError) return;
    submittingRef.current = true;
    setBusyOption(`__tool_${action}__`);
    try {
      const payload = buildToolCommandDecisionPayload({
        action,
        scopeMode: toolScopeMode,
        commandPrefix: action === 'once' ? effectiveOnceCommand : toolCommandPrefix,
        approval,
        optionSpecs,
        note,
      });
      await decideApproval(approval.id, payload);
      clearApprovalDraft(draftKey);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to record decision', 'danger');
    } finally {
      submittingRef.current = false;
      setBusyOption(null);
    }
  };

  const handleConfirmDecision = async () => {
    if (submittingRef.current || busyOption || decisionLockedByCutDetails || !isValidDecisionSelection) return;
    submittingRef.current = true;
    setBusyOption('__confirm__');
    try {
      await decideApproval(approval.id, {
        selected_options: [...selectedLabels],
        other_text: hasOtherValue ? trimmedOther : undefined,
        note: note.trim() || undefined,
      });
      clearApprovalDraft(draftKey);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to record decision', 'danger');
    } finally {
      submittingRef.current = false;
      setBusyOption(null);
    }
  };

  const handleCancel = async () => {
    if (submittingRef.current || busyOption) return;
    submittingRef.current = true;
    setBusyOption('__cancel__');
    try {
      await cancelApproval(approval.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel request', 'danger');
    } finally {
      submittingRef.current = false;
      setBusyOption(null);
    }
  };

  const cardBorderColor = isPending
    ? isDecision
      ? colors.accentBorder
      : colors.warningBorder
    : colors.border;

  const outcomePalette = useMemo(() => {
    switch (resolvedOutcome?.badgeTone) {
      case 'success':
        return { bg: colors.successSoft, border: colors.successBorder, fg: colors.success };
      case 'accent':
        return { bg: colors.accentSoft, border: colors.accentBorder, fg: colors.accent };
      case 'danger':
        return { bg: colors.dangerSoft, border: colors.dangerBorder, fg: colors.danger };
      case 'warning':
        return { bg: colors.warningSoft, border: colors.warningBorder, fg: colors.warning };
      case 'neutral':
      default:
        return { bg: colors.neutralSoft, border: colors.neutralBorder, fg: colors.textSecondary };
    }
  }, [colors, resolvedOutcome?.badgeTone]);

  return (
    <View
      style={{
        backgroundColor: colors.surfaceRaised,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: cardBorderColor,
        padding: compact ? spacing.md : spacing.lg,
        gap: spacing.sm,
      }}
    >
      {/* Header: Full Title + Full Action + Full Target (NEVER truncated) + Honest Status Badge */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
          <Text style={[typography.headline, { color: colors.text }]}>{approval.title}</Text>
          {isDecision ? (
            approval.target?.trim() ? (
              <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                {`Scope: ${approval.target}`}
              </Text>
            ) : null
          ) : (
            <View style={{ gap: 2 }}>
              <Text style={[typography.mono, { color: colors.accent, fontSize: 12 }]}>
                {`Action: ${approval.action_kind}`}
              </Text>
              <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                {`Target: ${approval.target}`}
              </Text>
            </View>
          )}
        </View>
        <View style={{ alignItems: 'flex-end', gap: 4 }}>
          <Badge label={badge.label} tone={badge.tone} icon={badge.icon} />
          {!isDecision && approval.used_at ? <Badge label="Used" tone="neutral" /> : null}
        </View>
      </View>

      {/* Details — expandable whenever long; deciding is gated until full details are expanded */}
      {detailsTrimmed ? (
        <View style={{ gap: 6 }}>
          {detailsCurrentlyCut ? (
            <Text
              numberOfLines={4}
              style={[typography.subhead, { color: colors.textSecondary }]}
            >
              {detailsTrimmed}
            </Text>
          ) : (
            <RichText content={detailsTrimmed} foldLong={false} />
          )}
          {detailsNeedExpansion ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => {
                const next = !detailsExpanded;
                setDetailsExpanded(next);
                if (isPending) updateApprovalDraft(draftKey, () => ({ detailsExpanded: next }));
              }}
              style={{
                alignSelf: 'flex-start',
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.sm,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                {detailsExpanded
                  ? 'Collapse details'
                  : isPending
                    ? 'Show full details (required before deciding)'
                    : 'Show full details'}
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : null}

      {/* Requester, ID & Expiry metadata */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          flexWrap: 'wrap',
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Avatar
            name={requester?.display_name || approval.requester_id}
            agentId={approval.requester_id}
            avatarUrl={requester?.avatar_url}
            size={20}
          />
          <Text style={[typography.caption, { color: colors.textMuted, flexShrink: 1 }]}>
            {`${requester?.display_name || approval.requester_id} · ${formatRelativeTime(displayTimestamp)} · ${approval.id.slice(0, 12)}`}
          </Text>
        </View>
        {onNavigate ? (
          <Pressable onPress={onNavigate}>
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Open
            </Text>
          </Pressable>
        ) : null}
      </View>

      {/* Pending decision controls — only for someone who may decide, after un-truncated details */}
      {isPending && canDecide ? (
        <View style={{ gap: spacing.sm, marginTop: 2 }}>
          {decisionLockedByCutDetails ? (
            <View
              style={{
                paddingHorizontal: spacing.sm,
                paddingVertical: 6,
                borderRadius: radius.sm,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                Expand full details above to review everything before deciding.
              </Text>
            </View>
          ) : null}

          {isDecision ? (
            <View style={{ gap: spacing.xs }}>
              {limitHint ? (
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  {limitHint}
                </Text>
              ) : null}

              {/* Selectable option cards (radio for single-select, checkbox for multi-select) */}
              {optionSpecs.map((spec) => {
                const isSelected = selectedLabels.includes(spec.label);
                const disabledByMax = isMultiSelect && !isSelected && atMaxSelections;
                const disabled = busyOption !== null || decisionLockedByCutDetails || disabledByMax;

                return (
                  <Pressable
                    key={spec.label}
                    accessibilityRole={isMultiSelect ? 'checkbox' : 'radio'}
                    accessibilityState={{ checked: isSelected, disabled }}
                    disabled={disabled}
                    onPress={() => handleToggleOption(spec.label)}
                    style={({ pressed }) => ({
                      minHeight: 48,
                      flexDirection: 'row',
                      alignItems: 'flex-start',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      backgroundColor: isSelected ? colors.accentSoft : colors.canvas,
                      borderWidth: isSelected ? 1.5 : 1,
                      borderColor: isSelected
                        ? colors.accent
                        : spec.recommended
                          ? colors.accentBorder
                          : colors.border,
                      opacity: disabled ? 0.45 : pressed ? 0.82 : 1,
                    })}
                  >
                    {/* Radio / Checkbox indicator */}
                    <View
                      style={{
                        width: 20,
                        height: 20,
                        marginTop: 2,
                        borderRadius: isMultiSelect ? 6 : 10,
                        borderWidth: 1.5,
                        borderColor: isSelected ? colors.accent : colors.textMuted,
                        backgroundColor: isSelected
                          ? isMultiSelect
                            ? colors.accent
                            : 'transparent'
                          : 'transparent',
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      {isSelected ? (
                        isMultiSelect ? (
                          <Icon name="check" size={12} color={colors.onAccent} />
                        ) : (
                          <View
                            style={{
                              width: 10,
                              height: 10,
                              borderRadius: 5,
                              backgroundColor: colors.accent,
                            }}
                          />
                        )
                      ) : null}
                    </View>

                    {/* Label + Recommended badge + Description */}
                    <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 6,
                        }}
                      >
                        <Text
                          style={[
                            typography.headline,
                            {
                              color: colors.text,
                              fontSize: 14,
                              flexShrink: 1,
                            },
                          ]}
                        >
                          {spec.label}
                        </Text>
                        {spec.recommended ? (
                          <Badge label="Recommended" tone="accent" icon="sparkles" />
                        ) : null}
                      </View>
                      {spec.description ? (
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>
                          {spec.description}
                        </Text>
                      ) : null}
                    </View>
                  </Pressable>
                );
              })}

              {/* Optional "Other…" card + custom text input */}
              {allowOther ? (
                <View
                  style={{
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: otherSelected ? colors.accentSoft : colors.canvas,
                    borderWidth: otherSelected ? 1.5 : 1,
                    borderColor: otherSelected ? colors.accent : colors.border,
                    overflow: 'hidden',
                  }}
                >
                  <Pressable
                    accessibilityRole={isMultiSelect ? 'checkbox' : 'radio'}
                    accessibilityState={{
                      checked: otherSelected,
                      disabled:
                        busyOption !== null ||
                        decisionLockedByCutDetails ||
                        (isMultiSelect && !otherSelected && atMaxSelections),
                    }}
                    disabled={
                      busyOption !== null ||
                      decisionLockedByCutDetails ||
                      (isMultiSelect && !otherSelected && atMaxSelections)
                    }
                    onPress={handleToggleOther}
                    style={({ pressed }) => ({
                      minHeight: 46,
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      opacity:
                        busyOption !== null ||
                        decisionLockedByCutDetails ||
                        (isMultiSelect && !otherSelected && atMaxSelections)
                          ? 0.45
                          : pressed
                            ? 0.82
                            : 1,
                    })}
                  >
                    <View
                      style={{
                        width: 20,
                        height: 20,
                        borderRadius: isMultiSelect ? 6 : 10,
                        borderWidth: 1.5,
                        borderColor: otherSelected ? colors.accent : colors.textMuted,
                        backgroundColor: otherSelected
                          ? isMultiSelect
                            ? colors.accent
                            : 'transparent'
                          : 'transparent',
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      {otherSelected ? (
                        isMultiSelect ? (
                          <Icon name="check" size={12} color={colors.onAccent} />
                        ) : (
                          <View
                            style={{
                              width: 10,
                              height: 10,
                              borderRadius: 5,
                              backgroundColor: colors.accent,
                            }}
                          />
                        )
                      ) : null}
                    </View>
                    <View style={{ flex: 1, minWidth: 0 }}>
                      <Text style={[typography.headline, { color: colors.text, fontSize: 14 }]}>
                        Other…
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        {isMultiSelect
                          ? 'Add a custom option alongside or instead of the choices above'
                          : 'Specify a custom direction'}
                      </Text>
                    </View>
                  </Pressable>
                  {otherSelected ? (
                    <View style={{ paddingHorizontal: spacing.md, paddingBottom: spacing.sm }}>
                      <BridgeTextInput
                        value={otherText}
                        onChangeText={setOtherText}
                        placeholder="Describe your preferred option…"
                        placeholderTextColor={colors.textMuted}
                        editable={busyOption === null}
                        multiline
                        style={{
                          backgroundColor: colors.surface,
                          color: colors.text,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          paddingHorizontal: spacing.md,
                          paddingVertical: 8,
                          fontSize: 13,
                          minHeight: 40,
                        }}
                      />
                    </View>
                  ) : null}
                </View>
              ) : null}

              {/* Optional note + Confirm button */}
              <BridgeTextInput
                value={note}
                onChangeText={setNote}
                placeholder="Optional note…"
                placeholderTextColor={colors.textMuted}
                editable={busyOption === null}
                style={{
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  fontSize: 13,
                  marginTop: 2,
                }}
              />

              <Pressable
                accessibilityRole="button"
                disabled={
                  busyOption !== null || decisionLockedByCutDetails || !isValidDecisionSelection
                }
                onPress={() => void handleConfirmDecision()}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.xs,
                  paddingHorizontal: spacing.lg,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.accent,
                  opacity:
                    busyOption !== null || decisionLockedByCutDetails || !isValidDecisionSelection
                      ? 0.45
                      : pressed
                        ? 0.85
                        : 1,
                })}
              >
                {busyOption === '__confirm__' ? (
                  <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Confirming" />
                ) : (
                  <Icon name="check" size={14} color={colors.onAccent} />
                )}
                <Text style={[typography.headline, { color: colors.onAccent, fontSize: 14 }]}>
                  {isMultiSelect
                    ? totalPickedCount > 0
                      ? `Confirm (${totalPickedCount} selected)`
                      : 'Select options to confirm'
                    : 'Confirm decision'}
                </Text>
              </Pressable>
            </View>
          ) : hasToolAllowAlways ? (
            <View style={{ gap: spacing.sm }}>
              {/* Granular command scope picker + editable prefix */}
              <View
                style={{
                  backgroundColor: colors.canvas,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.sm + 2,
                  gap: spacing.xs + 2,
                }}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                  Scope to allow
                </Text>

                {toolCommandCandidates.length > 1 || toolchainOption ? (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {toolCommandCandidates.map((candidate) => {
                      const active =
                        toolScopeMode === 'command' &&
                        toolCommandPrefix.trim().toLowerCase() === candidate.toLowerCase();
                      return (
                        <Pressable
                          key={candidate}
                          accessibilityRole="radio"
                          accessibilityState={{ checked: active, disabled: busyOption !== null }}
                          disabled={busyOption !== null}
                          onPress={() => setToolCommandPrefix(candidate)}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.sm,
                            backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor: active ? colors.accent : colors.border,
                            opacity: busyOption !== null ? 0.5 : pressed ? 0.8 : 1,
                          })}
                        >
                          <Text
                            style={[
                              typography.mono,
                              {
                                fontSize: 12,
                                color: active ? colors.accent : colors.text,
                                fontWeight: active ? '700' : '500',
                              },
                            ]}
                          >
                            {candidate}
                          </Text>
                        </Pressable>
                      );
                    })}
                    {toolchainOption ? (
                      <Pressable
                        accessibilityRole="radio"
                        accessibilityState={{
                          checked: toolScopeMode === 'toolchain',
                          disabled: busyOption !== null,
                        }}
                        disabled={busyOption !== null}
                        onPress={() => setToolScopeMode('toolchain')}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor:
                            toolScopeMode === 'toolchain'
                              ? colors.accentSoft
                              : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor:
                            toolScopeMode === 'toolchain' ? colors.accent : colors.border,
                          opacity: busyOption !== null ? 0.5 : pressed ? 0.8 : 1,
                        })}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color:
                                toolScopeMode === 'toolchain' ? colors.accent : colors.text,
                              fontWeight: toolScopeMode === 'toolchain' ? '700' : '600',
                            },
                          ]}
                        >
                          {`${toolchainOption.toolchainName} toolchain`}
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                ) : null}

                {toolScopeMode === 'toolchain' && toolchainOption ? (
                  <View style={{ gap: 2 }}>
                    <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}>
                      {toolchainOption.commandsPreview
                        ? `Enables the ${toolchainOption.toolchainName} toolchain (${toolchainOption.commandsPreview}) for this project.`
                        : `Enables the ${toolchainOption.toolchainName} toolchain for this project.`}
                    </Text>
                    {hasToolAllowOnce && effectiveOnceCommand ? (
                      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                        {`“Allow once” still permits only \`${effectiveOnceCommand}\` for the next turn.`}
                      </Text>
                    ) : null}
                  </View>
                ) : (
                  <View style={{ gap: 4 }}>
                    <BridgeTextInput
                      value={toolCommandPrefix}
                      onChangeText={setToolCommandPrefix}
                      placeholder="e.g. python3 scripts/check.py"
                      placeholderTextColor={colors.textMuted}
                      autoCapitalize="none"
                      autoCorrect={false}
                      editable={busyOption === null}
                      style={[
                        typography.mono,
                        {
                          backgroundColor: colors.surface,
                          color: colors.text,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: toolCommandError ? colors.dangerBorder : colors.border,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 7,
                          fontSize: 12,
                        },
                      ]}
                    />
                    {toolCommandError ? (
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                        {toolCommandError}
                      </Text>
                    ) : (
                      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                        {`Allow always adds \`${toolCommandPrefix.trim()}\` to project allowed commands${hasToolAllowOnce ? '; Allow once permits it for the next turn only.' : '.'}`}
                      </Text>
                    )}
                  </View>
                )}
              </View>

              <BridgeTextInput
                value={note}
                onChangeText={setNote}
                placeholder="Optional note…"
                placeholderTextColor={colors.textMuted}
                editable={busyOption === null}
                style={{
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  fontSize: 13,
                }}
              />

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={
                    busyOption !== null ||
                    decisionLockedByCutDetails ||
                    (toolScopeMode === 'command' && toolCommandError !== null)
                  }
                  onPress={() => void handleDecideToolCommand('always')}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: 8,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    borderWidth: 1,
                    borderColor: colors.accent,
                    opacity:
                      busyOption !== null ||
                      decisionLockedByCutDetails ||
                      (toolScopeMode === 'command' && toolCommandError !== null)
                        ? 0.45
                        : pressed
                          ? 0.8
                          : 1,
                  })}
                >
                  {busyOption === '__tool_always__' ? (
                    <BridgeLoader
                      size="xs"
                      color={colors.onAccent}
                      accessibilityLabel="Submitting decision"
                    />
                  ) : null}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    {toolScopeMode === 'toolchain' && toolchainOption
                      ? toolchainOption.label
                      : 'Allow always'}
                  </Text>
                </Pressable>

                {hasToolAllowOnce ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={
                      busyOption !== null ||
                      decisionLockedByCutDetails ||
                      toolOnceError !== null
                    }
                    onPress={() => void handleDecideToolCommand('once')}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 8,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity:
                        busyOption !== null ||
                        decisionLockedByCutDetails ||
                        toolOnceError !== null
                          ? 0.45
                          : pressed
                            ? 0.8
                            : 1,
                    })}
                  >
                    {busyOption === '__tool_once__' ? (
                      <BridgeLoader
                        size="xs"
                        color={colors.accent}
                        accessibilityLabel="Submitting decision"
                      />
                    ) : null}
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      Allow once
                    </Text>
                  </Pressable>
                ) : null}

                <Pressable
                  accessibilityRole="button"
                  disabled={busyOption !== null || decisionLockedByCutDetails}
                  onPress={() => void handleDecideToolCommand('deny')}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: 8,
                    borderRadius: radius.sm,
                    backgroundColor: colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    opacity: busyOption !== null || decisionLockedByCutDetails ? 0.45 : pressed ? 0.8 : 1,
                  })}
                >
                  {busyOption === '__tool_deny__' ? (
                    <BridgeLoader
                      size="xs"
                      color={colors.danger}
                      accessibilityLabel="Submitting decision"
                    />
                  ) : null}
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    Deny
                  </Text>
                </Pressable>
              </View>
            </View>
          ) : (
            <>
              <BridgeTextInput
                value={note}
                onChangeText={setNote}
                placeholder="Optional note…"
                placeholderTextColor={colors.textMuted}
                editable={busyOption === null}
                style={{
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  fontSize: 13,
                }}
              />
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {optionSpecs.map((spec) => {
                  const isBusy = busyOption === spec.label;
                  const disabled = busyOption !== null || decisionLockedByCutDetails;
                  const approves = Boolean(spec.approves);
                  return (
                    <Pressable
                      key={spec.label}
                      accessibilityRole="button"
                      disabled={disabled}
                      onPress={() => void handleDecideApproval(spec.label)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        paddingHorizontal: spacing.md,
                        paddingVertical: 8,
                        borderRadius: radius.sm,
                        backgroundColor: approves ? colors.accent : colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: approves ? colors.accent : colors.dangerBorder,
                        opacity: disabled ? 0.45 : pressed ? 0.8 : 1,
                      })}
                    >
                      {isBusy ? (
                        <BridgeLoader
                          size="xs"
                          color={approves ? colors.onAccent : colors.danger}
                          accessibilityLabel="Submitting decision"
                        />
                      ) : null}
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: approves ? colors.onAccent : colors.danger,
                            fontWeight: '700',
                          },
                        ]}
                      >
                        {spec.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </>
          )}
        </View>
      ) : isPending ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
            <Icon name="lock" size={12} color={colors.textMuted} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Requires signed-in admin to decide
            </Text>
          </View>
          {canCancel ? (
            <Pressable
              accessibilityRole="button"
              disabled={busyOption !== null}
              onPress={() => void handleCancel()}
              style={{
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary }]}>Cancel</Text>
            </Pressable>
          ) : null}
        </View>
      ) : resolvedOutcome ? (
        <View
          style={{
            backgroundColor: outcomePalette.bg,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: outcomePalette.border,
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm,
            gap: 6,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.xs + 2 }}>
            <View style={{ marginTop: 2 }}>
              <Icon name={resolvedOutcome.badgeIcon} size={14} color={outcomePalette.fg} />
            </View>
            <Text
              style={[
                typography.subhead,
                { color: colors.text, fontWeight: '600', flex: 1, minWidth: 0 },
              ]}
            >
              {resolvedOutcome.summaryLine}
            </Text>
          </View>
          {resolvedOutcome.chosenOptions.length > 1 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {resolvedOutcome.chosenOptions.map((choice) => (
                <Badge key={choice} label={choice} tone="accent" icon="check" />
              ))}
            </View>
          ) : null}
          {resolvedOutcome.customAnswer ? (
            <View
              style={{
                backgroundColor: colors.canvas,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                paddingHorizontal: spacing.sm,
                paddingVertical: 6,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary }]}>
                {`Other: ${resolvedOutcome.customAnswer}`}
              </Text>
            </View>
          ) : null}
          {resolvedOutcome.note ? (
            <Text style={[typography.caption, { color: colors.textSecondary }]}>
              {`Note: ${resolvedOutcome.note}`}
            </Text>
          ) : null}
          {!isDecision && approval.used_at ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {`Consumed${approval.used_by ? ` by ${approval.used_by}` : ''} · ${formatRelativeTime(approval.used_at)}`}
            </Text>
          ) : null}
        </View>
      ) : null}
    </View>
  );
});
