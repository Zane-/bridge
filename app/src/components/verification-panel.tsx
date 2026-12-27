import React, { useEffect, useMemo, useRef, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { formatRunDuration } from '@/components/live-run-card';
import { RelativeTime } from '@/components/relative-time';
import { shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { VerificationRun, VerificationState, VerifySuite } from '@/types/bridge';

const FULL_SHA_RE = /^[0-9a-f]{40}$/i;

export function isFullCommitSha(sha?: string | null): sha is string {
  return Boolean(sha && FULL_SHA_RE.test(sha.trim()));
}

export type VerificationOverallStatus =
  | 'verified'
  | 'running'
  | 'failed'
  | 'advisory_failed'
  | 'pending'
  | 'unconfigured';

export interface SuiteVerificationRow {
  suite: string;
  required: boolean;
  command: string[];
  /** Current path filters of a configured suite. */
  paths?: string[];
  latestRun: VerificationRun | null;
  staleRun: VerificationRun | null;
}

export interface VerificationSummaryForSha {
  status: VerificationOverallStatus;
  rows: SuiteVerificationRow[];
  passedCount: number;
  requiredCount: number;
  requiredPassedCount: number;
  runningCount: number;
  failedRequiredCount: number;
  failedAdvisoryCount: number;
  staleCount: number;
}

function commandsEqual(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function isRunStateActive(state: VerificationState): boolean {
  return state === 'queued' || state === 'running';
}

function isRunStateFailed(state: VerificationState): boolean {
  return state === 'failed' || state === 'timed_out' || state === 'error';
}

/** Mirrors hub `VerifySuite::satisfied_by`: a skip only counts under the current path filters. */
function runSatisfiesSuite(run: VerificationRun, paths?: string[]): boolean {
  if (run.state === 'passed') return true;
  if (run.state !== 'skipped' || !paths?.length) return false;
  return run.log_tail === `[bridge] skipped: no changes match ${paths.join(', ')}`;
}

export function verificationStateBadge(state: VerificationState): {
  label: string;
  tone: BadgeTone;
  icon: IconName;
} {
  switch (state) {
    case 'passed':
      return { label: 'Passed', tone: 'success', icon: 'check-circle' };
    case 'running':
      return { label: 'Running', tone: 'accent', icon: 'refresh' };
    case 'queued':
      return { label: 'Queued', tone: 'neutral', icon: 'clock' };
    case 'failed':
      return { label: 'Failed', tone: 'danger', icon: 'x-circle' };
    case 'timed_out':
      return { label: 'Timed out', tone: 'warning', icon: 'clock' };
    case 'skipped':
      return { label: 'Skipped', tone: 'muted', icon: 'check' };
    case 'error':
    default:
      return { label: 'Error', tone: 'danger', icon: 'alert' };
  }
}

/**
 * Combines a project's configured `verify_suites` with recorded hub `VerificationRun` rows
 * for a single exact commit SHA (newest run wins per suite).
 */
export function summarizeVerificationsForSha(
  allRuns: VerificationRun[],
  configuredSuites: VerifySuite[],
  projectSlug: string,
  sha?: string | null,
): VerificationSummaryForSha {
  const cleanSha = sha?.trim().toLowerCase() ?? '';
  const cleanProject = projectSlug.trim().toLowerCase();

  const matchingRuns = cleanSha
    ? allRuns.filter(
        (r) =>
          r.project_slug.toLowerCase() === cleanProject &&
          r.sha.toLowerCase() === cleanSha,
      )
    : [];

  // Group runs by suite name, newest-first.
  const runsBySuite = new Map<string, VerificationRun[]>();
  for (const run of matchingRuns) {
    const key = run.suite.toLowerCase();
    const list = runsBySuite.get(key);
    if (list) list.push(run);
    else runsBySuite.set(key, [run]);
  }
  for (const list of runsBySuite.values()) {
    list.sort((a, b) => b.created_at.localeCompare(a.created_at));
  }

  const rows: SuiteVerificationRow[] = [];
  const seenSuites = new Set<string>();

  for (const suite of configuredSuites) {
    const key = suite.name.toLowerCase();
    seenSuites.add(key);
    const suiteRuns = runsBySuite.get(key) ?? [];
    // Mirror hub `check_verification_gate`: only runs matching the current suite argv qualify.
    const newestRun = suiteRuns.find((r) => commandsEqual(r.command, suite.command)) ?? null;
    // A skip recorded under other path filters no longer counts.
    const matchingRun =
      newestRun?.state === 'skipped' && !runSatisfiesSuite(newestRun, suite.paths)
        ? null
        : newestRun;
    const staleRun = matchingRun ? null : (newestRun ?? suiteRuns[0] ?? null);
    rows.push({
      suite: suite.name,
      required: suite.required,
      command: suite.command,
      paths: suite.paths,
      latestRun: matchingRun,
      staleRun,
    });
  }

  for (const [key, suiteRuns] of runsBySuite.entries()) {
    if (seenSuites.has(key)) continue;
    const newest = suiteRuns[0];
    if (!newest) continue;
    rows.push({
      suite: newest.suite,
      required: newest.required,
      command: newest.command,
      latestRun: newest,
      staleRun: null,
    });
  }

  if (rows.length === 0) {
    return {
      status: 'unconfigured',
      rows: [],
      passedCount: 0,
      requiredCount: 0,
      requiredPassedCount: 0,
      runningCount: 0,
      failedRequiredCount: 0,
      failedAdvisoryCount: 0,
      staleCount: 0,
    };
  }

  let passedCount = 0;
  let requiredCount = 0;
  let requiredPassedCount = 0;
  let runningCount = 0;
  let failedRequiredCount = 0;
  let failedAdvisoryCount = 0;
  let staleCount = 0;

  for (const row of rows) {
    if (row.required) requiredCount += 1;
    if (!row.latestRun && row.staleRun) {
      staleCount += 1;
    }
    const run = row.latestRun;
    if (!run) continue;
    const st = run.state;
    if (runSatisfiesSuite(run, row.paths)) {
      passedCount += 1;
      if (row.required) requiredPassedCount += 1;
    } else if (isRunStateActive(st)) {
      runningCount += 1;
    } else if (isRunStateFailed(st)) {
      if (row.required) failedRequiredCount += 1;
      else failedAdvisoryCount += 1;
    }
  }

  let status: VerificationOverallStatus;
  if (failedRequiredCount > 0) {
    status = 'failed';
  } else if (runningCount > 0) {
    status = 'running';
  } else if (requiredCount > 0) {
    if (requiredPassedCount === requiredCount) {
      status = failedAdvisoryCount > 0 ? 'advisory_failed' : 'verified';
    } else {
      status = 'pending';
    }
  } else if (failedAdvisoryCount > 0) {
    status = 'advisory_failed';
  } else if (passedCount === rows.length) {
    status = 'verified';
  } else {
    status = 'pending';
  }

  return {
    status,
    rows,
    passedCount,
    requiredCount,
    requiredPassedCount,
    runningCount,
    failedRequiredCount,
    failedAdvisoryCount,
    staleCount,
  };
}

/**
 * Compact hub-verification proof chip rendered on ReviewsScreen PR rows.
 */
export function VerificationBadge({
  projectSlug,
  sha,
}: {
  projectSlug: string;
  sha?: string | null;
}) {
  const { verifications, projectDispatchSettings } = useBridgeStore();

  const configuredSuites = useMemo(() => {
    const settings = projectDispatchSettings.find(
      (s) => s.project_slug.toLowerCase() === projectSlug.toLowerCase(),
    );
    return settings?.verify_suites ?? [];
  }, [projectDispatchSettings, projectSlug]);

  const summary = useMemo(
    () => summarizeVerificationsForSha(verifications, configuredSuites, projectSlug, sha),
    [configuredSuites, projectSlug, sha, verifications],
  );

  if (!isFullCommitSha(sha) || summary.status === 'unconfigured') {
    return null;
  }

  const sha7 = shortSha(sha, 7);

  switch (summary.status) {
    case 'verified':
      return (
        <Badge
          label={`Verified by hub @ ${sha7}`}
          tone="success"
          icon="shield"
          mono
        />
      );
    case 'advisory_failed':
      return (
        <Badge
          label={`Hub verified @ ${sha7} · advisory failed`}
          tone="warning"
          icon="shield"
        />
      );
    case 'running':
      return (
        <Badge
          label={`Hub verifying ${summary.passedCount}/${summary.rows.length}…`}
          tone="accent"
          icon="refresh"
        />
      );
    case 'failed':
      return (
        <Badge
          label={`Hub check failed (${summary.failedRequiredCount})`}
          tone="danger"
          icon="x-circle"
        />
      );
    case 'pending':
    default:
      return summary.staleCount > 0 ? (
        <Badge
          label={`Hub checks stale @ ${sha7}`}
          tone="warning"
          icon="alert"
        />
      ) : (
        <Badge
          label={`Hub checks not run @ ${sha7}`}
          tone="muted"
          icon="clock"
        />
      );
  }
}

/**
 * Full Hub Verified Runs panel for ItemDetailScreen: shows per-suite status, duration,
 * exit code, expandable sanitized log tail, and Verify / Re-run triggers.
 */
export function VerificationPanel({
  projectSlug,
  sha,
}: {
  projectSlug: string;
  sha?: string | null;
}) {
  const { colors } = useAppTheme();
  const {
    caller,
    verifications,
    projectDispatchSettings,
    loadVerifications,
    triggerVerifications,
    copyText,
    showToast,
  } = useBridgeStore();

  const [triggering, setTriggering] = useState(false);
  const [expandedSuite, setExpandedSuite] = useState<string | null>(null);

  const validSha = isFullCommitSha(sha) ? sha.trim() : null;

  const configuredSuites = useMemo(() => {
    const settings = projectDispatchSettings.find(
      (s) => s.project_slug.toLowerCase() === projectSlug.toLowerCase(),
    );
    return settings?.verify_suites ?? [];
  }, [projectDispatchSettings, projectSlug]);

  useEffect(() => {
    if (!validSha) return;
    void loadVerifications({ project_slug: projectSlug, sha: validSha, limit: 50 });
  }, [loadVerifications, projectSlug, validSha]);

  const summary = useMemo(
    () => summarizeVerificationsForSha(verifications, configuredSuites, projectSlug, validSha),
    [configuredSuites, projectSlug, validSha, verifications],
  );

  // Poll lightly while any suite for this SHA is still queued/running (helps native iOS too).
  useEffect(() => {
    if (!validSha || summary.runningCount === 0) return undefined;
    const timer = setInterval(() => {
      void loadVerifications({ project_slug: projectSlug, sha: validSha, limit: 50 });
    }, 3000);
    return () => clearInterval(timer);
  }, [loadVerifications, projectSlug, summary.runningCount, validSha]);

  if (!validSha) return null;

  const sha8 = shortSha(validSha, 8);
  const canTrigger = caller?.role !== 'read_only' && configuredSuites.length > 0;
  const allVerified = summary.status === 'verified';
  const hasAnyRun = summary.rows.some((r) => r.latestRun !== null);
  const mainForce = allVerified;
  const mainLabel = allVerified
    ? 'Re-run all'
    : hasAnyRun
      ? 'Verify remaining'
      : 'Verify head';

  const handleRun = async (opts?: { suites?: string[]; force?: boolean }) => {
    if (!canTrigger || triggering) return;
    setTriggering(true);
    try {
      await triggerVerifications({
        project_slug: projectSlug,
        sha: validSha,
        suites: opts?.suites,
        force: opts?.force,
      });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to start verification', 'danger');
    } finally {
      setTriggering(false);
    }
  };

  const borderColor =
    summary.status === 'verified'
      ? colors.successBorder
      : summary.status === 'failed'
        ? colors.dangerBorder
        : summary.status === 'running'
          ? colors.accentBorder
          : colors.border;

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      {/* Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
          <Icon
            name="shield"
            size={15}
            color={
              summary.status === 'verified'
                ? colors.success
                : summary.status === 'failed'
                  ? colors.danger
                  : colors.accent
            }
          />
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            {`Hub Verified Runs @ ${sha8}`}
          </Text>
          {summary.status === 'verified' ? (
            <Badge label="Verified by hub" tone="success" icon="check" />
          ) : summary.status === 'running' ? (
            <Badge label={`${summary.runningCount} running`} tone="accent" icon="refresh" />
          ) : summary.status === 'failed' ? (
            <Badge label={`${summary.failedRequiredCount} failed`} tone="danger" icon="x-circle" />
          ) : summary.status === 'advisory_failed' ? (
            <Badge label="Required passed" tone="warning" icon="check" />
          ) : null}
        </View>

        {canTrigger ? (
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Pressable
              accessibilityRole="button"
              disabled={triggering}
              onPress={() => void handleRun({ force: mainForce })}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.md,
                borderRadius: radius.full,
                backgroundColor: allVerified ? colors.surfaceRaised : colors.accent,
                borderWidth: allVerified ? 1 : 0,
                borderColor: colors.border,
                opacity: triggering ? 0.55 : pressed ? 0.8 : 1,
              })}
            >
              {triggering ? (
                <BridgeLoader
                  size="xs"
                  color={allVerified ? colors.accent : colors.onAccent}
                  accessibilityLabel="Triggering verification"
                />
              ) : (
                <Icon
                  name="refresh"
                  size={12}
                  color={allVerified ? colors.accent : colors.onAccent}
                />
              )}
              <Text
                style={[
                  typography.caption,
                  {
                    color: allVerified ? colors.text : colors.onAccent,
                    fontWeight: '700',
                  },
                ]}
              >
                {mainLabel}
              </Text>
            </Pressable>
          </View>
        ) : null}
      </View>

      {/* Suite rows or empty unconfigured notice */}
      {summary.rows.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
          No hub verification suites configured for this project yet. An admin can define check suites under Settings → Projects to verify exact commits and gate auto-merge.
        </Text>
      ) : (
        <View style={{ gap: spacing.xs }}>
          {summary.rows.map((row) => {
            const run = row.latestRun;
            const isStale = !run && row.staleRun !== null;
            const displayRun = run ?? row.staleRun;
            const badge = run
              ? verificationStateBadge(run.state)
              : isStale
                ? { label: 'Stale (suite changed)', tone: 'warning' as BadgeTone, icon: 'alert' as IconName }
                : { label: 'Not run', tone: 'muted' as BadgeTone, icon: 'clock' as IconName };
            const isExpanded = expandedSuite === row.suite;
            const hasLogs = Boolean(displayRun?.log_tail && displayRun.log_tail.trim().length > 0);
            const durationText = formatRunDuration(displayRun?.duration_ms);
            const cmdLine = row.command.join(' ');

            return (
              <View
                key={row.suite}
                style={{
                  backgroundColor: colors.surfaceRaised,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor:
                    run?.state === 'failed' || run?.state === 'error'
                      ? colors.dangerBorder
                      : run?.state === 'passed'
                        ? colors.successBorder
                        : isStale
                          ? colors.warningBorder
                          : colors.borderSubtle,
                  padding: spacing.sm,
                  gap: 6,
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
                      gap: spacing.xs,
                      flexWrap: 'wrap',
                      flex: 1,
                      minWidth: 0,
                    }}
                  >
                    <Text style={[typography.mono, { color: colors.text, fontWeight: '700', fontSize: 13 }]}>
                      {row.suite}
                    </Text>
                    <Badge label={badge.label} tone={badge.tone} icon={badge.icon} />
                    <Badge
                      label={row.required ? 'Required' : 'Advisory'}
                      tone={row.required ? 'neutral' : 'muted'}
                    />
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                    {durationText ? (
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {durationText}
                      </Text>
                    ) : null}
                    {run?.exit_code != null && run.exit_code !== 0 ? (
                      <Text style={[typography.mono, { color: colors.danger, fontSize: 11 }]}>
                        {`exit ${run.exit_code}`}
                      </Text>
                    ) : null}
                    {canTrigger ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={triggering}
                        onPress={() => void handleRun({ suites: [row.suite], force: true })}
                        style={({ pressed }) => ({
                          paddingHorizontal: 8,
                          paddingVertical: 3,
                          borderRadius: radius.xs,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          opacity: triggering ? 0.5 : pressed ? 0.75 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          Run
                        </Text>
                      </Pressable>
                    ) : null}
                    {hasLogs ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setExpandedSuite(isExpanded ? null : row.suite)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 3,
                          paddingHorizontal: 8,
                          paddingVertical: 3,
                          borderRadius: radius.xs,
                          backgroundColor: isExpanded ? colors.accentSoft : colors.surface,
                          borderWidth: 1,
                          borderColor: isExpanded ? colors.accentBorder : colors.border,
                          opacity: pressed ? 0.75 : 1,
                        })}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: isExpanded ? colors.accent : colors.textSecondary,
                              fontWeight: '600',
                            },
                          ]}
                        >
                          {isExpanded ? 'Hide log' : 'Log'}
                        </Text>
                        <Icon
                          name={isExpanded ? 'chevron-up' : 'chevron-down'}
                          size={12}
                          color={isExpanded ? colors.accent : colors.textMuted}
                        />
                      </Pressable>
                    ) : null}
                  </View>
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text
                    numberOfLines={1}
                    selectable
                    style={[typography.mono, { color: colors.textMuted, fontSize: 11, flex: 1 }]}
                  >
                    {cmdLine}
                  </Text>
                  {run ? (
                    <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                      {`by ${run.requested_by} · `}
                      <RelativeTime iso={run.finished_at ?? run.started_at ?? run.created_at} />
                    </Text>
                  ) : null}
                </View>

                {isExpanded && hasLogs && displayRun ? (
                  <VerificationLogDrawer
                    suite={row.suite}
                    isStale={isStale}
                    logTail={displayRun.log_tail}
                    onCopy={() => void copyText(displayRun.log_tail, `Copied ${row.suite} log`)}
                  />
                ) : null}
              </View>
            );
          })}
        </View>
      )}
    </View>
  );
}

function VerificationLogDrawer({
  suite,
  isStale,
  logTail,
  onCopy,
}: {
  suite: string;
  isStale: boolean;
  logTail: string;
  onCopy: () => void;
}) {
  const { colors } = useAppTheme();
  const verticalScrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);

  useEffect(() => {
    const timer = setTimeout(() => {
      verticalScrollRef.current?.scrollToEnd({ animated: false });
    }, 0);
    return () => clearTimeout(timer);
  }, [logTail]);

  return (
    <View
      style={{
        backgroundColor: colors.codeBg,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: colors.borderSubtle,
        padding: spacing.sm,
        gap: spacing.xs,
      }}
    >
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
        }}
      >
        <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
          {isStale
            ? `Previous ${suite} output tail (suite changed)`
            : 'Sanitized hub output tail'}
        </Text>
        <Pressable
          accessibilityRole="button"
          onPress={onCopy}
          style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
        >
          <Icon name="copy" size={12} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
            Copy
          </Text>
        </Pressable>
      </View>
      <ScrollView
        ref={verticalScrollRef}
        style={{ maxHeight: 240 }}
        nestedScrollEnabled
        onContentSizeChange={() => verticalScrollRef.current?.scrollToEnd({ animated: false })}
      >
        <ScrollView horizontal nestedScrollEnabled>
          <Text
            selectable
            style={[
              typography.mono,
              {
                color: colors.textSecondary,
                fontSize: 11.5,
                lineHeight: 16,
              },
            ]}
          >
            {logTail}
          </Text>
        </ScrollView>
      </ScrollView>
    </View>
  );
}
