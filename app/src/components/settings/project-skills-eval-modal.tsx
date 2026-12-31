import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { KeyboardAvoidingView, Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import {
  evalStatusTone,
  formatEvalSummary,
  formatPercent,
  normalizeProjectSkillEvalReport,
} from '@/lib/skill-evals';
import {
  formatCosineScore,
  formatEmbeddingModeLabel,
  formatSkillTurnModeLabel,
} from '@/lib/skill-triggers';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  ProjectSkill,
  ProjectSkillEvalReport,
  SkillEvalCaseResult,
  SkillEvalResult,
} from '@/types/bridge';

import { SkillActivationBadge, SkillSourceBadge } from './project-skills-primitives';

function isAbortError(err: unknown): boolean {
  return err instanceof Error && (err.name === 'AbortError' || /aborted/i.test(err.message));
}

function MetricPill({
  label,
  value,
  tone,
}: {
  label: string;
  value: string;
  tone: 'success' | 'danger' | 'neutral';
}) {
  const { colors } = useAppTheme();
  const palette = {
    success: { border: colors.successBorder, bg: colors.successSoft, fg: colors.success },
    danger: { border: colors.dangerBorder, bg: colors.dangerSoft, fg: colors.danger },
    neutral: { border: colors.border, bg: colors.canvas, fg: colors.text },
  }[tone];
  return (
    <View
      style={{
        flex: 1,
        minWidth: 105,
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: spacing.sm,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: palette.border,
        backgroundColor: palette.bg,
        gap: 2,
      }}
    >
      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11, fontWeight: '600' }]}>
        {label}
      </Text>
      <Text style={[typography.headline, typography.tabular, { color: palette.fg, fontSize: 17 }]}>
        {value}
      </Text>
    </View>
  );
}

function EvalCaseRow({ item }: { item: SkillEvalCaseResult }) {
  const { colors } = useAppTheme();
  const cosine = formatCosineScore(item.cosine_score);
  return (
    <View
      style={{
        padding: spacing.sm,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: item.passed ? colors.borderSubtle : colors.dangerBorder,
        backgroundColor: item.passed ? colors.surface : colors.dangerSoft,
        gap: 5,
      }}
    >
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 5 }}>
        <Badge
          label={item.expected_fire ? 'Should Fire' : 'Must Not Fire'}
          tone={item.expected_fire ? 'accent' : 'neutral'}
        />
        <Badge
          label={item.passed ? 'Pass' : 'Fail'}
          tone={item.passed ? 'success' : 'danger'}
          icon={item.passed ? 'check-circle' : 'x-circle'}
        />
        <Badge
          label={item.actual_fire ? 'Fired' : 'Silent'}
          tone={item.actual_fire ? 'warning' : 'muted'}
        />
        {item.mode ? <Badge label={formatSkillTurnModeLabel(item.mode)} tone="muted" /> : null}
        <Badge label={`score ${item.score.toFixed(2)}`} tone="muted" mono />
        {cosine ? <Badge label={cosine} tone="muted" mono /> : null}
      </View>

      <Text selectable style={[typography.caption, { color: colors.text, lineHeight: 17 }]}>
        {item.query}
      </Text>

      {item.touched_paths.length > 0 ? (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4 }}>
          {item.touched_paths.map((p) => (
            <Badge key={p} label={p} tone="muted" icon="file" mono />
          ))}
        </View>
      ) : null}

      {item.reason ? (
        <Text
          selectable
          style={[
            typography.mono,
            { color: item.passed ? colors.textMuted : colors.danger, fontSize: 11.5, lineHeight: 16 },
          ]}
        >
          {item.reason}
        </Text>
      ) : null}
    </View>
  );
}

function SkillEvalCard({
  result,
  expanded,
  onToggle,
}: {
  result: SkillEvalResult;
  expanded: boolean;
  onToggle: () => void;
}) {
  const { colors } = useAppTheme();
  const statusTone = evalStatusTone(result.passed, result.total_cases);
  const statusLabel =
    result.total_cases === 0
      ? 'No cases'
      : result.passed
        ? `${result.passed_cases}/${result.total_cases} passed`
        : `${result.failed_cases} failed`;
  return (
    <View
      style={{
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: !result.passed && result.total_cases > 0 ? colors.dangerBorder : colors.border,
        backgroundColor: colors.canvas,
        overflow: 'hidden',
      }}
    >
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`${expanded ? 'Collapse' : 'Expand'} eval details for ${result.skill_name}`}
        onPress={onToggle}
        style={({ pressed }) => ({
          padding: spacing.sm + 2,
          gap: 6,
          opacity: pressed ? 0.85 : 1,
        })}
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
          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6, flex: 1, minWidth: 160 }}>
            <Text selectable style={[typography.headline, { color: colors.text, fontSize: 14.5 }]}>
              {result.skill_name}
            </Text>
            <SkillSourceBadge source={result.source} />
            <SkillActivationBadge mode={result.activation_mode} />
            <Badge
              label={statusLabel}
              tone={statusTone}
              icon={result.total_cases === 0 ? 'info' : result.passed ? 'check-circle' : 'x-circle'}
            />
          </View>
          <Icon name={expanded ? 'chevron-up' : 'chevron-down'} size={15} color={colors.textMuted} />
        </View>

        {result.total_cases > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            <Badge label={`Precision ${formatPercent(result.precision)}`} tone="neutral" mono />
            <Badge label={`Recall ${formatPercent(result.recall)}`} tone="neutral" mono />
            <Badge
              label={`False Fire ${formatPercent(result.false_fire_rate)}`}
              tone={result.false_fire_rate > 0 ? 'danger' : 'muted'}
              mono
            />
          </View>
        ) : null}
      </Pressable>

      {expanded ? (
        <View
          style={{
            paddingHorizontal: spacing.sm + 2,
            paddingBottom: spacing.sm + 2,
            paddingTop: spacing.xs,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
            gap: spacing.xs,
          }}
        >
          {result.cases.length === 0 ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              This skill has no `should_fire` or `must_not_fire` eval cases configured yet.
            </Text>
          ) : (
            result.cases.map((c, idx) => <EvalCaseRow key={`${result.skill_id}:${idx}:${c.query}`} item={c} />)
          )}
        </View>
      ) : null}
    </View>
  );
}

/** Deterministic Skill Eval Runner modal: runs should_fire / must_not_fire eval cases across a skill or project. */
export function SkillEvalModal({
  visible,
  projectSlug,
  targetSkill,
  onClose,
}: {
  visible: boolean;
  projectSlug: string;
  targetSkill?: ProjectSkill | null;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const { api } = useBridgeStore();

  const [includeUntested, setIncludeUntested] = useState(false);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<ProjectSkillEvalReport | null>(null);
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});

  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  const cancelInFlight = useCallback(() => {
    reqSeqRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    setRunning(false);
  }, []);

  const runEvals = useCallback(
    async (opts?: { includeUntestedOverride?: boolean }) => {
      const requestSlug = projectSlug;
      if (!requestSlug.trim()) return;
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      const seq = reqSeqRef.current + 1;
      reqSeqRef.current = seq;
      const isCurrent = () =>
        reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug && !controller.signal.aborted;

      const incUntested = opts?.includeUntestedOverride ?? includeUntested;
      const payload = targetSkill
        ? { skill_id: targetSkill.id, include_untested: true }
        : { include_untested: incUntested };

      setRunning(true);
      setError(null);
      try {
        const raw = await api.runProjectSkillEvals(requestSlug, payload, { signal: controller.signal });
        if (!isCurrent()) return;
        const normalized = normalizeProjectSkillEvalReport(raw, requestSlug);
        setReport(normalized);
        const autoExpanded: Record<string, boolean> = {};
        for (const s of normalized.skills) {
          if (!s.passed || normalized.skills.length === 1) {
            autoExpanded[s.skill_id] = true;
          }
        }
        setExpandedIds(autoExpanded);
      } catch (err) {
        if (!isCurrent() || isAbortError(err)) return;
        setError(err instanceof Error ? err.message : 'Failed to run skill evals');
      } finally {
        if (reqSeqRef.current === seq) {
          if (abortRef.current === controller) abortRef.current = null;
          if (activeProjectSlugRef.current === requestSlug) setRunning(false);
        }
      }
    },
    [api, includeUntested, projectSlug, targetSkill],
  );

  useEffect(() => {
    cancelInFlight();
    setError(null);
    setReport(null);
    setExpandedIds({});
  }, [projectSlug, targetSkill?.id, cancelInFlight]);

  useEffect(() => {
    if (!visible) {
      cancelInFlight();
      return;
    }
    void runEvals();
  }, [visible, runEvals, cancelInFlight]);

  useEffect(() => () => abortRef.current?.abort(), []);

  const summary = report ? formatEvalSummary(report) : null;

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.md,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 680,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.surface,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title={targetSkill ? `Eval · ${targetSkill.name}` : 'Skill Evals'}
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Skill Evals"
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingLeft: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>Done</Text>
              </Pressable>
            }
          />

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}>
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Evaluates each skill&apos;s deterministic <Text style={typography.mono}>should_fire</Text> and{' '}
              <Text style={typography.mono}>must_not_fire</Text> matrix against the live skill trigger engine.
            </Text>

            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
              }}
            >
              {!targetSkill ? (
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 180 }}>
                  <BridgeSwitch
                    value={includeUntested}
                    disabled={running}
                    onValueChange={(next) => {
                      setIncludeUntested(next);
                      void runEvals({ includeUntestedOverride: next });
                    }}
                  />
                  <Text style={[typography.caption, { color: colors.textSecondary, flexShrink: 1 }]}>
                    Include skills without evals
                  </Text>
                </View>
              ) : (
                <View style={{ flex: 1 }} />
              )}

              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Re-run skill evals"
                disabled={running}
                onPress={() => {
                  if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
                  void runEvals();
                }}
                style={({ pressed }) => ({
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  backgroundColor: colors.accent,
                  opacity: running ? 0.55 : pressed ? 0.82 : 1,
                })}
              >
                {running ? (
                  <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Running skill evals" />
                ) : (
                  <Icon name="refresh" size={13} color={colors.onAccent} />
                )}
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {running ? 'Running…' : 'Run Evals'}
                </Text>
              </Pressable>
            </View>

            {error ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={15} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, flex: 1, lineHeight: 17 }]}>
                  {error}
                </Text>
              </View>
            ) : null}

            {running && !report ? (
              <View style={{ paddingVertical: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                <BridgeLoader size="md" framed label="Running deterministic skill evals…" />
              </View>
            ) : null}

            {report && summary ? (
              <View style={{ gap: spacing.md }}>
                {/* Overall Summary Strip */}
                <View
                  style={{
                    padding: spacing.md,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: summary.empty
                      ? colors.border
                      : summary.passed
                        ? colors.successBorder
                        : colors.dangerBorder,
                    backgroundColor: summary.empty
                      ? colors.canvas
                      : summary.passed
                        ? colors.successSoft
                        : colors.dangerSoft,
                    gap: spacing.xs,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                    <Badge
                      label={summary.label}
                      tone={summary.tone}
                      icon={summary.empty ? 'info' : summary.passed ? 'check-circle' : 'x-circle'}
                    />
                    <Badge label={formatEmbeddingModeLabel(report.embedding_mode)} tone="accent" icon="sparkles" />
                    <Badge label={`${report.duration_ms} ms`} tone="muted" mono />
                  </View>
                  <Text
                    style={[
                      typography.subhead,
                      {
                        color: summary.empty
                          ? colors.text
                          : summary.passed
                            ? colors.success
                            : colors.danger,
                        fontWeight: '700',
                      },
                    ]}
                  >
                    {summary.headline}
                  </Text>
                </View>

                {/* Overall Precision / Recall / False-Fire Metrics */}
                {!summary.empty ? (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                    <MetricPill
                      label="Precision"
                      value={formatPercent(report.overall_precision)}
                      tone={report.overall_precision >= 0.95 ? 'success' : 'danger'}
                    />
                    <MetricPill
                      label="Recall"
                      value={formatPercent(report.overall_recall)}
                      tone={report.overall_recall >= 0.9 ? 'success' : 'danger'}
                    />
                    <MetricPill
                      label="False-Fire Rate"
                      value={formatPercent(report.overall_false_fire_rate)}
                      tone={report.overall_false_fire_rate <= 0.02 ? 'success' : 'danger'}
                    />
                  </View>
                ) : null}

                {/* Per-Skill Results */}
                {report.skills.length === 0 ? (
                  <View
                    style={{
                      alignItems: 'center',
                      gap: spacing.xs,
                      padding: spacing.lg,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      backgroundColor: colors.surfaceMuted,
                    }}
                  >
                    <Icon name="check-circle" size={22} color={colors.textMuted} />
                    <Text style={[typography.headline, { color: colors.text }]}>No eval cases configured</Text>
                    <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 17 }]}>
                      Add `evals.should_fire` and `evals.must_not_fire` entries in SKILL.md v2 or promote a Playbook memory to generate starter evals.
                    </Text>
                  </View>
                ) : (
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`EVALUATED SKILLS (${report.skills.length})`}
                    </Text>
                    {report.skills.map((s) => (
                      <SkillEvalCard
                        key={s.skill_id}
                        result={s}
                        expanded={Boolean(expandedIds[s.skill_id])}
                        onToggle={() =>
                          setExpandedIds((prev) => ({ ...prev, [s.skill_id]: !prev[s.skill_id] }))
                        }
                      />
                    ))}
                  </View>
                )}
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
