import * as Haptics from 'expo-haptics';
import React, { useEffect, useRef, useState } from 'react';
import { KeyboardAvoidingView, Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import {
  buildSkillTriggerTestRequest,
  formatCosineScore,
  formatEmbeddingModeLabel,
  formatSkillTurnModeLabel,
  normalizeSkillTriggerTestResponse,
  SKILL_TURN_MODES,
  summarizeSkillTriggerTest,
} from '@/lib/skill-triggers';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { SkillMode, SkillTriggerMatch, SkillTriggerTestResponse } from '@/types/bridge';

import { SkillActivationBadge, SkillChoicePill, SkillSourceBadge } from './project-skills-primitives';

function isAbortError(err: unknown): boolean {
  return err instanceof Error && (err.name === 'AbortError' || /aborted/i.test(err.message));
}

function MatchList({ label, values, mono = true }: { label: string; values: string[]; mono?: boolean }) {
  const { colors } = useAppTheme();
  if (values.length === 0) return null;
  return (
    <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 4 }}>
      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700', fontSize: 11 }]}>{label}</Text>
      {values.map((v) => (
        <Badge key={`${label}:${v}`} label={v} tone="success" mono={mono} />
      ))}
    </View>
  );
}

function MatchCard({ match }: { match: SkillTriggerMatch }) {
  const { colors } = useAppTheme();
  const cosine = formatCosineScore(match.cosine_score);
  return (
    <View
      style={{
        gap: 6,
        padding: spacing.sm + 2,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: colors.border,
        backgroundColor: colors.canvas,
      }}
    >
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 6 }}>
        <Text selectable style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
          {match.name}
        </Text>
        <SkillSourceBadge source={match.source} />
        <SkillActivationBadge mode={match.activation_mode} />
      </View>
      {match.description ? (
        <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>{match.description}</Text>
      ) : null}
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
        <Badge label={`score ${match.score.toFixed(2)}`} tone="accent" mono />
        {cosine ? <Badge label={cosine} tone="neutral" mono /> : null}
        <Badge label={`P${match.priority}`} tone="muted" mono />
        <Badge label={`~${match.estimated_chars.toLocaleString()} chars`} tone="muted" />
      </View>
      <MatchList label="PATHS" values={match.matched_paths} />
      <MatchList label="KEYWORDS" values={match.matched_keywords} />
      <MatchList label="ERRORS" values={match.matched_errors} />
      {match.reason ? (
        <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11.5, lineHeight: 16 }]}>
          {match.reason}
        </Text>
      ) : null}
    </View>
  );
}

/** Live Skill Trigger Tester: dry-runs the SkillTriggerHook for a sample turn without injecting anything. */
export function SkillTriggerTestModal({
  visible,
  projectSlug,
  onClose,
}: {
  visible: boolean;
  projectSlug: string;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, copyText } = useBridgeStore();

  const [query, setQuery] = useState('');
  const [mode, setMode] = useState<SkillMode | null>('build');
  const [touchedText, setTouchedText] = useState('');
  const [includeAlways, setIncludeAlways] = useState(true);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<SkillTriggerTestResponse | null>(null);
  const [showPrompt, setShowPrompt] = useState(false);

  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  const cancelInFlight = () => {
    reqSeqRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    setRunning(false);
  };

  useEffect(() => {
    cancelInFlight();
    setError(null);
    setResult(null);
    setShowPrompt(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectSlug]);

  useEffect(() => {
    if (!visible) cancelInFlight();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible]);

  useEffect(() => () => abortRef.current?.abort(), []);

  const handleRun = async () => {
    const requestSlug = projectSlug;
    if (running || !requestSlug.trim()) return;
    const built = buildSkillTriggerTestRequest({
      query,
      mode,
      touchedPathsText: touchedText,
      includeAlways,
    });
    if (!built.ok) {
      setError(built.error);
      return;
    }
    if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    const isCurrent = () =>
      reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug && !controller.signal.aborted;
    setRunning(true);
    setError(null);
    try {
      const raw = await api.testProjectSkillTriggers(requestSlug, built.value, { signal: controller.signal });
      if (!isCurrent()) return;
      setResult(normalizeSkillTriggerTestResponse(raw, requestSlug));
      setShowPrompt(false);
    } catch (err) {
      if (!isCurrent() || isAbortError(err)) return;
      setError(err instanceof Error ? err.message : 'Skill trigger test failed');
    } finally {
      if (reqSeqRef.current === seq) {
        if (abortRef.current === controller) abortRef.current = null;
        if (activeProjectSlugRef.current === requestSlug) setRunning(false);
      }
    }
  };

  const summary = result ? summarizeSkillTriggerTest(result) : null;
  const inputBase = {
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
    textAlignVertical: 'top' as const,
  };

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
            maxWidth: Platform.OS === 'ios' ? undefined : 640,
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
            title="Test Skill Triggers"
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Skill Trigger Tester"
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingLeft: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>Done</Text>
              </Pressable>
            }
          />

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }} keyboardShouldPersistTaps="handled">
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Dry-run the skill trigger engine for a sample turn: see which skills fire, the exact paths,
              keywords, and error patterns that matched, the skill-only cosine score, and why.
            </Text>

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>SAMPLE QUERY</Text>
              <BridgeTextInput
                value={query}
                onChangeText={setQuery}
                multiline
                placeholder="e.g. xcodebuild archive failed with errSecInternalComponent"
                placeholderTextColor={colors.textMuted}
                style={[typography.body, inputBase, { minHeight: 74 }]}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>TURN MODE</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                <SkillChoicePill label="Any mode" selected={mode === null} onPress={() => setMode(null)} />
                {SKILL_TURN_MODES.map((m) => (
                  <SkillChoicePill
                    key={m}
                    label={formatSkillTurnModeLabel(m)}
                    selected={mode === m}
                    onPress={() => setMode(m)}
                  />
                ))}
              </View>
            </View>

            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                TOUCHED FILE PATHS (OPTIONAL)
              </Text>
              <BridgeTextInput
                value={touchedText}
                onChangeText={setTouchedText}
                multiline
                autoCapitalize="none"
                autoCorrect={false}
                placeholder={'ios/App.xcodeproj/project.pbxproj\ndb/migrations/0042_add_index.sql'}
                placeholderTextColor={colors.textMuted}
                style={[typography.mono, inputBase, { minHeight: 60, fontSize: 12.5 }]}
              />
            </View>

            <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.md }}>
              <View style={{ flex: 1, minWidth: 160 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Include Always-On skills
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Show mode-matched always skills alongside triggered ones.
                </Text>
              </View>
              <BridgeSwitch value={includeAlways} onValueChange={setIncludeAlways} />
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Run skill trigger test"
              disabled={running || !query.trim()}
              onPress={() => void handleRun()}
              style={({ pressed }) => ({
                minHeight: 42,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 6,
                backgroundColor: colors.accent,
                opacity: running || !query.trim() ? 0.5 : pressed ? 0.82 : 1,
              })}
            >
              {running ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Testing skill triggers" />
              ) : (
                <Icon name="now" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                {running ? 'Testing…' : 'Run Trigger Test'}
              </Text>
            </Pressable>

            {error ? (
              <View
                style={{
                  padding: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.danger }]}>{error}</Text>
              </View>
            ) : null}

            {result && summary ? (
              <View style={{ gap: spacing.sm }}>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  <Badge label={`${result.evaluated_count} evaluated`} tone="neutral" />
                  <Badge label={`${result.triggered_count} triggered`} tone={result.triggered_count > 0 ? 'warning' : 'muted'} icon="now" />
                  <Badge label={`${result.always_count} always-on`} tone="muted" />
                  <Badge label={formatEmbeddingModeLabel(result.embedding_mode)} tone="accent" icon="sparkles" />
                </View>

                {summary.emptyState ? (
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
                    <Icon name="x-circle" size={22} color={colors.textMuted} />
                    <Text style={[typography.headline, { color: colors.text }]}>No skills fired</Text>
                    <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 17 }]}>
                      {`${result.evaluated_count} skills were evaluated and none cleared a path, keyword, error, or similarity trigger for this turn.`}
                    </Text>
                  </View>
                ) : (
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>{summary.headline}</Text>
                    {result.active_skills.map((m) => (
                      <MatchCard key={m.skill_id} match={m} />
                    ))}
                  </View>
                )}

                {result.prompt_section ? (
                  <View style={{ gap: 6 }}>
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setShowPrompt((v) => !v)}
                        style={{ flexDirection: 'row', alignItems: 'center', gap: 4, minHeight: 32, flex: 1 }}
                      >
                        <Icon name={showPrompt ? 'chevron-up' : 'chevron-down'} size={14} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          {showPrompt ? 'Hide rendered prompt section' : 'Show rendered prompt section'}
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel="Copy rendered skills prompt section"
                        onPress={() => void copyText(result.prompt_section ?? '', 'Copied skills prompt section')}
                        style={{ flexDirection: 'row', alignItems: 'center', gap: 4, minHeight: 32 }}
                      >
                        <Icon name="copy" size={12} color={colors.textSecondary} />
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Copy</Text>
                      </Pressable>
                    </View>
                    {showPrompt ? (
                      <View
                        style={{
                          padding: spacing.sm + 2,
                          borderRadius: radius.sm,
                          backgroundColor: colors.codeBg,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                        }}
                      >
                        <Text selectable style={[typography.mono, { color: colors.text, fontSize: 12, lineHeight: 18 }]}>
                          {result.prompt_section}
                        </Text>
                      </View>
                    ) : null}
                  </View>
                ) : null}
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
