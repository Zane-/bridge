import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View, useWindowDimensions } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ApiError } from '@/lib/api';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { DispatchConfigDocumentResponse, DispatchConfigValidation } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';
import { TomlEditorModal } from './toml-editor-modal';

const PROJECT_SNIPPET = `
[projects.my-project]
enabled = true
cwd = "~/Projects/my-project"
allow_agent_worktree_edit = true
allow_approval_gated_merge = false
# lead_agent = "opus-mac"
`;

const AGENT_SNIPPET = `
[[agents]]
agent_id = "new-agent"
display_name = "New Agent"
runtime = "claude" # "claude" | "agy" | "mock"
enabled = false
# binary = "/Users/you/.local/bin/claude"
token_file = "~/.local/share/bridge/agent.token"
allowed_projects = ["bridge"]
permission_profile = "read_review_reply" # "read_review_reply" | "worktree_edit"
# model = "claude-opus-5-6"
max_concurrent = 0
turn_timeout_secs = 1800
daily_turn_cap = 0
rotate_after_turns = 25
rotate_after_idle_secs = 14400
max_agent_bounces = 16
# allowed_tools = []
# extra_args = []
`;

const SCHEMA_REFERENCE_GROUPS: { title: string; items: { key: string; desc: string }[] }[] = [
  {
    title: 'Global keys',
    items: [
      { key: 'enabled', desc: 'Global kill switch (true/false).' },
      { key: 'hub_url', desc: 'Bridge Hub HTTP base URL (e.g. "http://127.0.0.1:7777").' },
      { key: 'worker_id', desc: 'Optional stable dispatcher worker ID.' },
      { key: 'token_file', desc: 'Fallback Hub bearer token path (never stores raw tokens).' },
      { key: 'poll_interval_secs', desc: 'Catch-up poll interval in seconds (>= 3).' },
      { key: 'waiter_grace_secs', desc: 'Interactive waiter stand-down grace window in seconds.' },
    ],
  },
  {
    title: '[projects.<slug>]',
    items: [
      { key: 'enabled', desc: 'Allow auto-routing on this project.' },
      { key: 'cwd', desc: 'Local git repository path on the Hub machine.' },
      {
        key: 'allow_agent_worktree_edit',
        desc: 'Enable Autonomous mode (verified peer agent turns may edit isolated worktrees).',
      },
      {
        key: 'allow_approval_gated_merge',
        desc: 'Allow approval-card-gated hub PR merge for this project.',
      },
      { key: 'lead_agent', desc: 'Optional @all triage lead agent handle.' },
    ],
  },
  {
    title: '[[agents]]',
    items: [
      { key: 'agent_id / display_name', desc: 'Registered Bridge handle & mention display name.' },
      { key: 'runtime / binary', desc: '"claude" | "agy" | "mock", plus optional CLI path.' },
      { key: 'enabled', desc: 'Opt-in toggle for this agent.' },
      { key: 'permission_profile', desc: '"read_review_reply" or "worktree_edit".' },
      { key: 'allowed_projects', desc: 'Array of project slugs this agent may run on.' },
      { key: 'model / extra_args', desc: 'Default CLI model & safe extra flags.' },
      { key: 'allowed_tools', desc: 'Optional explicit --allowedTools override (validated).' },
      {
        key: 'max_concurrent / daily_turn_cap / turn_timeout_secs',
        desc: '0 = unlimited; finite values enforce per-agent limits.',
      },
      {
        key: 'rotate_after_turns / rotate_after_idle_secs / max_agent_bounces',
        desc: 'Session rotation thresholds and agent-to-agent bounce cap.',
      },
      { key: 'token_file', desc: 'Path to this agent’s scoped Hub bearer token file.' },
    ],
  },
];

function hasSmartQuotes(text: string): boolean {
  return /[\u201C\u201D\u2018\u2019]/.test(text);
}

function normalizeSmartQuotes(text: string): string {
  return text.replace(/[\u201C\u201D]/g, '"').replace(/[\u2018\u2019]/g, "'");
}

export function DispatchConfigEditorSection() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const { api, caller, copyText, refreshAll, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const [doc, setDoc] = useState<DispatchConfigDocumentResponse | null>(null);
  const [draft, setDraft] = useState('');
  const [validation, setValidation] = useState<DispatchConfigValidation | null>(null);
  const [loading, setLoading] = useState(true);
  const [validating, setValidating] = useState(false);
  const [saving, setSaving] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveNotice, setSaveNotice] = useState<{
    tone: 'success' | 'warning' | 'danger';
    message: string;
  } | null>(null);
  const [conflictActive, setConflictActive] = useState(false);
  const [showReference, setShowReference] = useState(false);
  const [editorOpen, setEditorOpen] = useState(false);

  const validateTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const loadConfig = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    setConflictActive(false);
    try {
      const loaded = await api.getDispatchConfig();
      setDoc(loaded);
      setDraft(loaded.content);
      setValidation(loaded.validation);
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : 'Failed to load dispatch.toml');
    } finally {
      setLoading(false);
    }
  }, [api]);

  useEffect(() => {
    if (isAdmin) {
      void loadConfig();
    } else {
      setLoading(false);
    }
  }, [isAdmin, loadConfig]);

  const runValidate = useCallback(
    async (text: string, announce = false) => {
      setValidating(true);
      try {
        const result = await api.validateDispatchConfig(text);
        setValidation(result);
        if (announce) {
          showToast(
            result.valid ? 'dispatch.toml is valid' : result.error || 'Validation failed',
            result.valid ? 'success' : 'danger',
          );
        }
      } catch (err) {
        if (announce) {
          showToast(err instanceof Error ? err.message : 'Validation request failed', 'danger');
        }
      } finally {
        setValidating(false);
      }
    },
    [api, showToast],
  );

  // Debounced live server validation while typing so syntax/schema errors surface immediately.
  const handleChangeDraft = useCallback(
    (next: string) => {
      setDraft(next);
      setConflictActive(false);
      if (validateTimerRef.current) {
        clearTimeout(validateTimerRef.current);
      }
      validateTimerRef.current = setTimeout(() => {
        void runValidate(next, false);
      }, 450);
    },
    [runValidate],
  );

  useEffect(() => {
    return () => {
      if (validateTimerRef.current) clearTimeout(validateTimerRef.current);
    };
  }, []);

  const isDirty = doc !== null && draft !== doc.content;
  const smartQuotesPresent = useMemo(() => hasSmartQuotes(draft), [draft]);
  const lineCount = useMemo(() => (draft ? draft.split('\n').length : 1), [draft]);

  const handleSave = useCallback(
    async (force = false): Promise<boolean> => {
      if (!doc || saving) return false;
      if (Platform.OS !== 'web') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
      }
      setSaving(true);
      setSaveNotice(null);
      setConflictActive(false);
      try {
        const saved = await api.saveDispatchConfig({
          content: draft,
          expected_sha256: doc.sha256,
          force,
        });
        setDoc((prev) =>
          prev
            ? {
                ...prev,
                exists: true,
                path: saved.path,
                content: saved.content,
                sha256: saved.sha256,
                dispatcher_active: saved.dispatcher_active,
                validation: saved.validation,
              }
            : null,
        );
        setDraft(saved.content);
        setValidation(saved.validation);
        setSaveNotice({
          tone: saved.restart_required ? 'warning' : 'success',
          message: saved.reload_note,
        });
        showToast(
          saved.reloaded ? 'Saved & hot-reloaded dispatch.toml' : 'Saved dispatch.toml',
          'success',
        );
        // Refresh bootstrap snapshot so Project Settings & Agent Roster immediately reflect changes.
        void refreshAll();
        return true;
      } catch (err) {
        if (err instanceof ApiError && err.status === 409) {
          setConflictActive(true);
          const conflictMsg =
            'dispatch.toml was modified on disk since you loaded it. Reload to view disk changes or force overwrite.';
          setSaveNotice({
            tone: 'warning',
            message: conflictMsg,
          });
          showToast(conflictMsg, 'warning');
        } else {
          const msg = err instanceof Error ? err.message : 'Failed to save dispatch.toml';
          setSaveNotice({ tone: 'danger', message: msg });
          showToast(msg, 'danger');
        }
        return false;
      } finally {
        setSaving(false);
      }
    },
    [api, doc, draft, refreshAll, saving, showToast],
  );

  const appendSnippet = useCallback(
    (snippet: string, label: string) => {
      const sep = draft.endsWith('\n') || draft.length === 0 ? '' : '\n';
      const next = `${draft}${sep}${snippet.trimStart()}`;
      handleChangeDraft(next);
      showToast(`Appended ${label} template`, 'info');
    },
    [draft, handleChangeDraft, showToast],
  );

  if (!isAdmin) {
    return (
      <SettingsSectionCard>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <Icon name="lock" size={16} color={colors.textMuted} />
          <Text style={[typography.headline, { color: colors.text }]}>Admin Access Required</Text>
        </View>
        <Text style={[typography.subhead, { color: colors.textMuted }]}>
          Sign in with an admin token to inspect or edit dispatch.toml.
        </Text>
      </SettingsSectionCard>
    );
  }

  if (loading && !doc) {
    return (
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.sm,
            paddingVertical: spacing.xl,
          }}
        >
          <BridgeLoader size="md" color={colors.accent} accessibilityLabel="Loading dispatch.toml" />
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            Loading dispatch.toml…
          </Text>
        </View>
      </SettingsSectionCard>
    );
  }

  if (loadError) {
    return (
      <SettingsSectionCard>
        <Text style={[typography.headline, { color: colors.danger }]}>Could not load config</Text>
        <Text style={[typography.subhead, { color: colors.textSecondary }]}>{loadError}</Text>
        <Pressable
          accessibilityRole="button"
          onPress={() => void loadConfig()}
          style={({ pressed }) => ({
            alignSelf: 'flex-start',
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: spacing.md,
            minHeight: 38,
            borderRadius: radius.sm,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            opacity: pressed ? 0.75 : 1,
          })}
        >
          <Icon name="refresh" size={14} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
            Retry
          </Text>
        </Pressable>
      </SettingsSectionCard>
    );
  }

  const summary = validation?.summary;

  return (
    <View style={{ gap: spacing.md }}>
      {/* File path & live status header */}
      <SettingsSectionCard>
        <View style={{ gap: spacing.sm }}>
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
              <Badge
                label={doc?.dispatcher_active ? 'Hot-Reload Active' : 'Restart on Start'}
                tone={doc?.dispatcher_active ? 'success' : 'warning'}
              />
              {validation ? (
                <Badge
                  label={validation.valid ? 'Valid TOML' : 'Syntax / Schema Error'}
                  tone={validation.valid ? 'success' : 'danger'}
                />
              ) : null}
              {isDirty ? <Badge label="Unsaved" tone="warning" /> : null}
              {!doc?.exists ? <Badge label="New File" tone="accent" /> : null}
            </View>
            {validating ? (
              <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Validating TOML" />
            ) : null}
          </View>

          {doc?.path ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => void copyText(doc.path, 'Copied dispatch.toml path')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.sm,
                backgroundColor: colors.codeBg,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text
                selectable
                numberOfLines={1}
                style={[typography.mono, { color: colors.textSecondary, flex: 1, fontSize: 12 }]}
              >
                {doc.path}
              </Text>
              <Icon name="copy" size={13} color={colors.textMuted} />
            </Pressable>
          ) : null}

          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
            Full local dispatcher configuration. Saving validates every rule, writes atomically
            with a `.bak` backup, and hot-reloads projects, permissions, and agents without
            interrupting in-flight turns.
          </Text>
        </View>

        {/* Live parsed summary chips */}
        {summary ? (
          <View
            style={{
              gap: spacing.xs,
              paddingTop: spacing.sm,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Badge
                label={summary.enabled ? 'Global: Enabled' : 'Global: Disabled'}
                tone={summary.enabled ? 'success' : 'muted'}
              />
              <Badge
                label={`${summary.projects.length} project${summary.projects.length === 1 ? '' : 's'}`}
                tone="neutral"
              />
              <Badge
                label={`${summary.agents.length} agent${summary.agents.length === 1 ? '' : 's'}`}
                tone="neutral"
              />
              <Badge label={`Poll ${summary.poll_interval_secs}s`} tone="muted" />
            </View>
            {summary.projects.length > 0 ? (
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                {summary.projects.map((p) => (
                  <Badge
                    key={p.slug}
                    label={`${p.slug}${p.allow_agent_worktree_edit ? ' · Auto' : ''}${p.allow_approval_gated_merge ? ' · CardMerge' : ''}${!p.enabled ? ' · Off' : ''}`}
                    tone={p.enabled ? (p.allow_agent_worktree_edit ? 'accent' : 'neutral') : 'muted'}
                  />
                ))}
              </View>
            ) : null}
          </View>
        ) : null}
      </SettingsSectionCard>

      {/* Snippet Toolbar + Raw TOML Editor */}
      <SettingsSectionCard>
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{ gap: spacing.xs, alignItems: 'center' }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={() => appendSnippet(PROJECT_SNIPPET, 'project')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="plus" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Project Block
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            onPress={() => appendSnippet(AGENT_SNIPPET, 'agent')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="plus" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Agent Block
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            onPress={() => setShowReference((prev) => !prev)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: showReference ? colors.accentSoft : colors.surfaceRaised,
              borderWidth: 1,
              borderColor: showReference ? colors.accentBorder : colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="file" size={12} color={showReference ? colors.accent : colors.textSecondary} />
            <Text
              style={[
                typography.caption,
                { color: showReference ? colors.accent : colors.text, fontWeight: '600' },
              ]}
            >
              {showReference ? 'Hide Reference' : 'Schema Reference'}
            </Text>
          </Pressable>

          {smartQuotesPresent ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => {
                handleChangeDraft(normalizeSmartQuotes(draft));
                showToast('Converted smart quotes to ASCII quotes', 'info');
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 6,
                borderRadius: radius.sm,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="alert" size={12} color={colors.warning} />
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                Fix Smart Quotes
              </Text>
            </Pressable>
          ) : null}

          <Pressable
            accessibilityRole="button"
            onPress={() => void copyText(draft, 'Copied dispatch.toml')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name="copy" size={12} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Copy
            </Text>
          </Pressable>
        </ScrollView>

        {showReference ? (
          <View
            style={{
              gap: spacing.sm,
              padding: spacing.md,
              borderRadius: radius.sm,
              backgroundColor: colors.codeBg,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            }}
          >
            {SCHEMA_REFERENCE_GROUPS.map((group) => (
              <View key={group.title} style={{ gap: 4 }}>
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  {group.title}
                </Text>
                {group.items.map((item) => (
                  <Text
                    key={item.key}
                    style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}
                  >
                    <Text style={[typography.mono, { color: colors.text, fontSize: 11.5 }]}>
                      {item.key}
                    </Text>
                    {` — ${item.desc}`}
                  </Text>
                ))}
              </View>
            ))}
          </View>
        ) : null}

        {/* Read-only preview box + Popout Edit button */}
        <View style={{ gap: 8 }}>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ gap: 2 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                DISPATCH.TOML
              </Text>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted, fontSize: 11.5 }]}>
                {`${lineCount} lines · ${draft.length} chars`}
              </Text>
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Edit dispatch.toml in full-screen modal"
              onPress={() => setEditorOpen(true)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon name="external-link" size={14} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Edit
              </Text>
            </Pressable>
          </View>

          <ScrollView
            nestedScrollEnabled
            style={{
              maxHeight: isDesktop ? 420 : 280,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor:
                validation && !validation.valid
                  ? colors.dangerBorder
                  : isDirty
                    ? colors.accentBorder
                    : colors.border,
              backgroundColor: colors.codeBg,
            }}
            contentContainerStyle={{
              padding: spacing.md,
            }}
          >
            <Text
              selectable
              style={[
                typography.mono,
                {
                  color: draft ? colors.text : colors.textMuted,
                  fontSize: isDesktop ? 13 : 12.5,
                  lineHeight: 19,
                },
              ]}
            >
              {draft || 'enabled = true'}
            </Text>
          </ScrollView>
        </View>

        {/* Validation error callout */}
        {validation && !validation.valid && validation.error ? (
          <View
            style={{
              gap: 4,
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="alert" size={14} color={colors.danger} />
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                {validation.line
                  ? `TOML Error (Line ${validation.line}${validation.column ? `, Col ${validation.column}` : ''})`
                  : 'Validation Error'}
              </Text>
            </View>
            <Text selectable style={[typography.mono, { color: colors.danger, fontSize: 12 }]}>
              {validation.error}
            </Text>
          </View>
        ) : null}

        {/* Non-blocking warnings */}
        {validation && validation.warnings.length > 0 ? (
          <View
            style={{
              gap: 4,
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
            }}
          >
            {validation.warnings.map((w, idx) => (
              <Text
                key={idx}
                style={[typography.caption, { color: colors.warning, lineHeight: 17 }]}
              >
                {`• ${w}`}
              </Text>
            ))}
          </View>
        ) : null}

        {/* Save / Reload feedback */}
        {saveNotice ? (
          <View
            style={{
              gap: spacing.xs,
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor:
                saveNotice.tone === 'success'
                  ? colors.successSoft
                  : saveNotice.tone === 'warning'
                    ? colors.warningSoft
                    : colors.dangerSoft,
              borderWidth: 1,
              borderColor:
                saveNotice.tone === 'success'
                  ? colors.successBorder
                  : saveNotice.tone === 'warning'
                    ? colors.warningBorder
                    : colors.dangerBorder,
            }}
          >
            <Text
              style={[
                typography.caption,
                {
                  color:
                    saveNotice.tone === 'success'
                      ? colors.success
                      : saveNotice.tone === 'warning'
                        ? colors.warning
                        : colors.danger,
                  fontWeight: '600',
                  lineHeight: 17,
                },
              ]}
            >
              {saveNotice.message}
            </Text>
            {conflictActive ? (
              <View style={{ flexDirection: 'row', gap: spacing.xs, flexWrap: 'wrap', marginTop: 4 }}>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => void loadConfig()}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    Reload from Disk
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => void handleSave(true)}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    Force Overwrite
                  </Text>
                </Pressable>
              </View>
            ) : null}
          </View>
        ) : null}

        {/* Action bar */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
            paddingTop: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Pressable
              accessibilityRole="button"
              disabled={validating}
              onPress={() => void runValidate(draft, true)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: validating ? 0.5 : pressed ? 0.75 : 1,
              })}
            >
              <Icon name="check" size={14} color={colors.text} />
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Validate
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              disabled={!isDirty}
              onPress={() => {
                if (doc) {
                  setDraft(doc.content);
                  setValidation(doc.validation);
                  setSaveNotice(null);
                  setConflictActive(false);
                }
              }}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                justifyContent: 'center',
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: !isDirty ? 0.45 : pressed ? 0.75 : 1,
              })}
            >
              <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
                Revert
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              disabled={loading}
              onPress={() => void loadConfig()}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: loading ? 0.5 : pressed ? 0.75 : 1,
              })}
            >
              <Icon name="refresh" size={14} color={colors.textSecondary} />
              <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
                Reload
              </Text>
            </Pressable>
          </View>

          <Pressable
            accessibilityRole="button"
            disabled={saving || (validation !== null && !validation.valid)}
            onPress={() => void handleSave(false)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: spacing.xs,
              minHeight: MIN_TOUCH_TARGET,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.accent,
              opacity:
                saving || (validation !== null && !validation.valid)
                  ? 0.45
                  : pressed
                    ? 0.82
                    : 1,
            })}
          >
            {saving ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving dispatch.toml" />
            ) : (
              <Icon name="check" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.headline, { color: colors.onAccent, fontSize: 15 }]}>
              {doc?.dispatcher_active ? 'Save & Apply Live' : 'Save dispatch.toml'}
            </Text>
          </Pressable>
        </View>
      </SettingsSectionCard>

      <TomlEditorModal
        visible={editorOpen}
        onClose={() => setEditorOpen(false)}
        draft={draft}
        onChangeDraft={handleChangeDraft}
        validation={validation}
        validating={validating}
        saving={saving}
        isDirty={isDirty}
        dispatcherActive={Boolean(doc?.dispatcher_active)}
        smartQuotesPresent={smartQuotesPresent}
        onAppendProject={() => appendSnippet(PROJECT_SNIPPET, 'project')}
        onAppendAgent={() => appendSnippet(AGENT_SNIPPET, 'agent')}
        onFixSmartQuotes={() => {
          handleChangeDraft(normalizeSmartQuotes(draft));
          showToast('Converted smart quotes to ASCII quotes', 'info');
        }}
        onValidate={() => void runValidate(draft, true)}
        onRevert={() => {
          if (doc) {
            setDraft(doc.content);
            setValidation(doc.validation);
            setSaveNotice(null);
            setConflictActive(false);
          }
        }}
        onCopy={() => void copyText(draft, 'Copied dispatch.toml')}
        onSave={() => handleSave(false)}
      />
    </View>
  );
}
