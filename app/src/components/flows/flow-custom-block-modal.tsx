import React, { useEffect, useState } from 'react';
import { Modal, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { generateBlockYamlMarkdown } from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  CrystallizeReadiness,
  CrystallizeResult,
  FlowBlockDefinition,
  FlowBlockKind,
  TestFlowBlockResponse,
} from '@/types/flows';

const PRESET_BLOCKS: readonly {
  label: string;
  kind: FlowBlockKind;
  prompt: string;
  markdown: string;
}[] = [
  {
    label: 'Playwright Flake Detector',
    kind: 'action',
    prompt: 'Detect flaky Playwright tests from trace artifacts',
    markdown: `---
schema: bridge-flow-action/v1
id: custom.playwright_flake_detector
version: 1.0.0
kind: action
name: "Detect Flaky Playwright Traces"
description: "Analyzes Playwright trace artifacts and classifies timing vs selector flakiness."
category: custom
icon: layers
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Inspect Playwright trace zip artifacts for timing flakes (read-only)"
inputs:
  trace_path:
    type: filepath
    default: "artifacts/playwright-traces"
    ui:
      widget: text
      supports_magic_vars: true
  min_confidence:
    type: number
    default: 0.85
    ui:
      widget: number
outputs:
  is_flaky:
    type: boolean
  flaky_tests:
    type: string[]
  confidence:
    type: number
---

## Purpose

Analyzes failing Playwright check logs and trace files to distinguish transient flakes from deterministic regressions.

## Execution Prompt

Inspect the trace artifacts at \`{{inputs.trace_path}}\`. Flag \`is_flaky: true\` only when timeout/network retries dominate with confidence >= \`{{inputs.min_confidence}}\`. Return strict JSON matching \`outputs\`.

## Dry-Run Behavior

Mode \`execute_readonly\`: reads trace artifacts without mutating workspace or external services.

## Error Handling

Fails closed (\`is_flaky: false\`) on schema violation or missing trace artifacts.

## Examples

\`\`\`yaml
- id: detect_flake
  use: custom.playwright_flake_detector
  with:
    trace_path: "artifacts/playwright-traces"
\`\`\`
`,
  },
  {
    label: 'Slack #releases Poster',
    kind: 'action',
    prompt: 'Post formatted release summary to Slack #releases',
    markdown: `---
schema: bridge-flow-action/v1
id: custom.slack_release_notify
version: 1.0.0
kind: action
name: "Post Summary to Slack #releases"
description: "Posts a formatted release digest to Slack via a secret-redacted webhook."
category: custom
icon: layers
color: "#38bdf8"
runtime: deterministic
handler: "http://POST/{{inputs.webhook_secret}}"
side_effects: external_write
dry_run:
  mode: simulate
  summary_template: "Would post release summary to Slack {{inputs.channel}} (NOT sent)"
inputs:
  channel:
    type: string
    default: "#releases"
    ui:
      widget: text
  summary:
    type: markdown
    required: true
    default: "{{steps.digest.output.digest_md}}"
    ui:
      widget: textarea
      supports_magic_vars: true
  webhook_secret:
    type: secret
    default: "{{secrets.SLACK_RELEASES_WEBHOOK}}"
    ui:
      widget: secret_picker
      secret: true
outputs:
  ok:
    type: boolean
  slack_ts:
    type: string
---

## Purpose

Publishes concise release summaries to Slack with strict secret redaction and dry-run simulation.

## Deterministic Binding

Executes an outbound HTTP POST to the resolved \`inputs.webhook_secret\` URL; webhook credentials are never logged.

## Dry-Run Behavior

Mode \`simulate\`: validates payload and records a Mutation Plan entry without sending an HTTP request.

## Error Handling

Retries HTTP 429/5xx up to 2 times with exponential backoff.

## Examples

\`\`\`yaml
- id: post_slack
  use: custom.slack_release_notify
  with:
    channel: "#releases"
    summary: "{{steps.digest.output.digest_md}}"
\`\`\`
`,
  },
  {
    label: 'Security TODO Watch',
    kind: 'trigger',
    prompt: 'Watch PR diffs for new TODO(security) markers',
    markdown: `---
schema: bridge-flow-trigger/v1
id: custom.security_todo_watch
version: 1.0.0
kind: trigger
name: "Security TODO Watch"
description: "Fires when a PR diff introduces TODO(security) or FIXME(auth) annotations."
category: custom
icon: shield
color: "#38bdf8"
runtime: hybrid
handler: "builtin://flows/trigger/condition_watch"
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Scan latest PR diff for security TODO markers (read-only)"
inputs:
  pattern:
    type: string
    default: "TODO(security)|FIXME(auth)"
    ui:
      widget: text
outputs:
  matched:
    type: boolean
  locations:
    type: filepath[]
---

## Purpose

Detects newly added security-sensitive TODO/FIXME markers in pull requests before merge.

## Deterministic Binding

Runs regex match \`{{inputs.pattern}}\` across added diff hunks via \`builtin://flows/trigger/condition_watch\`.

## Execution Prompt

Verify matched comments represent actionable security work rather than documentation examples.

## Dry-Run Behavior

Mode \`execute_readonly\`: scans latest PR fixture without triggering writes.

## Error Handling

Emits \`matched: false\` if diff payload is empty.

## Examples

\`\`\`yaml
trigger:
  use: custom.security_todo_watch
  with:
    pattern: "TODO(security)|FIXME(auth)"
\`\`\`
`,
  },
];

function synthesizeTemplateMarkdown(prompt: string, kind: FlowBlockKind): string {
  const lower = prompt.toLowerCase();
  if (lower.includes('slack') || lower.includes('release')) {
    return PRESET_BLOCKS[1].markdown;
  }
  if (lower.includes('todo') || lower.includes('watch')) {
    return PRESET_BLOCKS[2].markdown;
  }
  if (lower.includes('playwright') || lower.includes('flake') || lower.includes('trace')) {
    return PRESET_BLOCKS[0].markdown;
  }
  const slug =
    prompt
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '_')
      .replace(/^_+|_+$/g, '')
      .slice(0, 32) || 'custom_block';
  const title = prompt.trim().slice(0, 56) || 'Custom Flow Block';
  const schema = kind === 'trigger' ? 'bridge-flow-trigger/v1' : 'bridge-flow-action/v1';
  return `---
schema: ${schema}
id: custom.${slug}
version: 1.0.0
kind: ${kind}
name: ${JSON.stringify(title)}
description: ${JSON.stringify(prompt.trim() || 'Custom agentic YAML+Markdown block.')}
category: custom
icon: sparkles
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Run custom block in read-only dry-run mode"
inputs:
  context:
    type: string
    default: "{{trigger.pr.title}}"
    ui:
      widget: textarea
      supports_magic_vars: true
outputs:
  summary:
    type: markdown
  passed:
    type: boolean
---

## Purpose

${prompt.trim() || 'Custom YAML+Markdown block authored in Bridge Flows.'}

## Execution Prompt

Given \`{{inputs.context}}\`, perform the requested analysis and return strict JSON with \`summary\` and \`passed\`.

## Dry-Run Behavior

Mode \`execute_readonly\`: evaluates safely without external mutations.

## Error Handling

Returns structured error details on invalid input or schema violation.

## Examples

\`\`\`yaml
- id: ${slug}
  use: custom.${slug}
  with:
    context: "{{trigger.pr.title}}"
\`\`\`
`;
}

export interface FlowCustomBlockModalProps {
  visible: boolean;
  /** When set, opens in Inspect / Edit mode for this block; otherwise Create mode. */
  editingBlock?: FlowBlockDefinition | null;
  canInsertIntoFlow?: boolean;
  onClose: () => void;
  onTestBlock: (markdown: string) => Promise<TestFlowBlockResponse>;
  onSaveBlock: (
    markdown: string,
    kind: FlowBlockKind,
    insertIntoFlow: boolean,
  ) => Promise<void>;
}

export function FlowCustomBlockModal({
  visible,
  editingBlock = null,
  canInsertIntoFlow = false,
  onClose,
  onTestBlock,
  onSaveBlock,
}: FlowCustomBlockModalProps) {
  const { colors } = useAppTheme();
  const [kind, setKind] = useState<FlowBlockKind>('action');
  const [prompt, setPrompt] = useState('');
  const [markdown, setMarkdown] = useState(PRESET_BLOCKS[0].markdown);
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testResult, setTestResult] = useState<TestFlowBlockResponse | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!visible) return;
    setTestResult(null);
    setErrorMsg(null);
    if (editingBlock) {
      setKind(editingBlock.kind);
      setPrompt('');
      setMarkdown(generateBlockYamlMarkdown(editingBlock));
    } else {
      setKind('action');
      setPrompt(PRESET_BLOCKS[0].prompt);
      setMarkdown(PRESET_BLOCKS[0].markdown);
    }
  }, [visible, editingBlock]);

  const handleSynthesize = () => {
    setErrorMsg(null);
    setTestResult(null);
    setMarkdown(synthesizeTemplateMarkdown(prompt, kind));
  };

  const handleTest = async () => {
    if (testing) return;
    setTesting(true);
    setErrorMsg(null);
    try {
      const res = await onTestBlock(markdown);
      setTestResult(res);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Block validation failed');
    } finally {
      setTesting(false);
    }
  };

  const handleSave = async (insertIntoFlow: boolean) => {
    if (saving) return;
    if (!markdown.trim().startsWith('---')) {
      setErrorMsg('Block definition must start with YAML frontmatter (---).');
      return;
    }
    setSaving(true);
    setErrorMsg(null);
    try {
      await onSaveBlock(markdown, kind, insertIntoFlow);
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not save custom block');
    } finally {
      setSaving(false);
    }
  };

  const isEditingBuiltin = Boolean(editingBlock && editingBlock.source === 'builtin');

  return (
    <Modal visible={visible} transparent animationType="fade" onRequestClose={onClose}>
      <Pressable
        onPress={onClose}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
          padding: spacing.md,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            maxHeight: '88%',
            width: '100%',
            maxWidth: 680,
            alignSelf: 'center',
            overflow: 'hidden',
          }}
        >
          {/* Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
              <Icon name={editingBlock ? 'file' : 'sparkles'} size={16} color={colors.accent} />
              <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flexShrink: 1 }]}>
                {editingBlock ? `${editingBlock.id}.md` : 'Create Custom Block (YAML+MD)'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close block editor"
              onPress={onClose}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={18} color={colors.textSecondary} />
            </Pressable>
          </View>

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}>
            {!editingBlock ? (
              <>
                {/* Kind Switcher */}
                <View
                  accessibilityRole="tablist"
                  style={{
                    flexDirection: 'row',
                    backgroundColor: colors.canvas,
                    borderRadius: radius.md,
                    padding: 3,
                    gap: 3,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  {(['action', 'trigger'] as const).map((k) => {
                    const active = kind === k;
                    return (
                      <Pressable
                        key={k}
                        accessibilityRole="tab"
                        accessibilityState={{ selected: active }}
                        onPress={() => setKind(k)}
                        style={{
                          flex: 1,
                          minHeight: 34,
                          borderRadius: radius.sm,
                          alignItems: 'center',
                          justifyContent: 'center',
                          backgroundColor: active ? colors.accentSoft : 'transparent',
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : 'transparent',
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: active ? colors.accent : colors.textSecondary,
                              fontWeight: active ? '700' : '500',
                            },
                          ]}
                        >
                          {k === 'action' ? 'Action Block' : 'Trigger Block'}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>

                {/* Natural Language Synthesizer */}
                <View style={{ gap: spacing.xs }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Describe the {kind} you need
                  </Text>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                    <View style={{ flex: 1, minWidth: 0 }}>
                      <BridgeTextInput
                        value={prompt}
                        onChangeText={setPrompt}
                        placeholder="e.g. Detect flaky Playwright tests from trace artifacts"
                        placeholderTextColor={colors.textMuted}
                        style={[
                          typography.subhead,
                          {
                            minHeight: 38,
                            paddingHorizontal: spacing.sm + 2,
                            borderRadius: radius.sm,
                            borderWidth: 1,
                            borderColor: colors.border,
                            backgroundColor: colors.canvas,
                            color: colors.text,
                          },
                        ]}
                      />
                    </View>
                    <Pressable
                      accessibilityRole="button"
                      onPress={handleSynthesize}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        minHeight: 38,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon name="sparkles" size={13} color={colors.accent} />
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        Synthesize
                      </Text>
                    </Pressable>
                  </View>

                  <ScrollView
                    horizontal
                    showsHorizontalScrollIndicator={false}
                    contentContainerStyle={{ gap: 6, paddingTop: 2 }}
                  >
                    {PRESET_BLOCKS.map((preset) => (
                      <Pressable
                        key={preset.label}
                        accessibilityRole="button"
                        onPress={() => {
                          setKind(preset.kind);
                          setPrompt(preset.prompt);
                          setMarkdown(preset.markdown);
                          setTestResult(null);
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.accentSoft : colors.surfaceRaised,
                        })}
                      >
                        <Icon name="sparkles" size={11} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                          {preset.label}
                        </Text>
                      </Pressable>
                    ))}
                  </ScrollView>
                </View>
              </>
            ) : (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                <Badge
                  label={`schema: ${editingBlock.kind === 'trigger' ? 'bridge-flow-trigger/v1' : 'bridge-flow-action/v1'}`}
                  tone="accent"
                  mono
                />
                <Badge label={editingBlock.runtime} tone="warning" />
                <Badge label={editingBlock.side_effects} tone="neutral" />
                {isEditingBuiltin ? <Badge label="Built-in (saving creates project override)" tone="muted" /> : null}
              </View>
            )}

            {/* YAML + Markdown Editor */}
            <View style={{ gap: spacing.xs }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  YAML Frontmatter + Markdown Definition
                </Text>
                <Pressable
                  accessibilityRole="button"
                  disabled={testing}
                  onPress={() => void handleTest()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 28,
                    paddingHorizontal: spacing.sm + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: testing ? 0.6 : pressed ? 0.8 : 1,
                  })}
                >
                  {testing ? (
                    <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Testing block" />
                  ) : (
                    <Icon name="shield" size={12} color={colors.accent} />
                  )}
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    {testing ? 'Validating…' : 'Test & Validate'}
                  </Text>
                </Pressable>
              </View>

              <BridgeTextInput
                value={markdown}
                onChangeText={setMarkdown}
                multiline
                numberOfLines={14}
                style={[
                  typography.mono,
                  {
                    minHeight: 250,
                    padding: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.codeBg,
                    color: colors.text,
                    fontSize: 12,
                    lineHeight: 18,
                    textAlignVertical: 'top',
                  },
                ]}
              />
            </View>

            {/* Validation Result */}
            {testResult ? (
              <View
                style={{
                  padding: spacing.sm + 2,
                  borderRadius: radius.sm,
                  backgroundColor: testResult.valid ? colors.successSoft : colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: testResult.valid ? colors.successBorder : colors.dangerBorder,
                  gap: 4,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                  <Icon
                    name={testResult.valid ? 'check-circle' : 'x-circle'}
                    size={14}
                    color={testResult.valid ? colors.success : colors.danger}
                  />
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: testResult.valid ? colors.success : colors.danger,
                        fontWeight: '700',
                      },
                    ]}
                  >
                    {testResult.valid
                      ? `Schema valid · ${testResult.block?.id ?? 'ready to save'}`
                      : 'Validation failed'}
                  </Text>
                </View>
                {(testResult.errors ?? []).map((e, i) => (
                  <Text key={i} style={[typography.caption, { color: colors.danger }]}>
                    • {e}
                  </Text>
                ))}
                {(testResult.diagnostics ?? []).map((d, i) => (
                  <Text key={i} style={[typography.caption, { color: colors.textSecondary }]}>
                    • {typeof d === 'string' ? d : d.message}
                  </Text>
                ))}
              </View>
            ) : null}

            {errorMsg ? (
              <View
                style={{
                  padding: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  {errorMsg}
                </Text>
              </View>
            ) : null}
          </ScrollView>

          {/* Footer */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              flexWrap: 'wrap',
              gap: spacing.sm,
              padding: spacing.md,
              borderTopWidth: 1,
              borderTopColor: colors.border,
              backgroundColor: colors.surfaceRaised,
            }}
          >
            <Pressable
              accessibilityRole="button"
              onPress={onClose}
              style={({ pressed }) => ({
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                justifyContent: 'center',
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surface,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Cancel
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => void handleSave(false)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: canInsertIntoFlow ? colors.accentSoft : colors.accent,
                opacity: saving ? 0.5 : pressed ? 0.82 : 1,
              })}
            >
              <Icon
                name="layers"
                size={13}
                color={canInsertIntoFlow ? colors.accent : colors.onAccent}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    color: canInsertIntoFlow ? colors.accent : colors.onAccent,
                    fontWeight: '700',
                  },
                ]}
              >
                {saving ? 'Saving…' : 'Save to Library'}
              </Text>
            </Pressable>

            {canInsertIntoFlow && kind === 'action' ? (
              <Pressable
                accessibilityRole="button"
                disabled={saving}
                onPress={() => void handleSave(true)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: saving ? 0.5 : pressed ? 0.82 : 1,
                })}
              >
                <Icon name="plus" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Save &amp; Insert
                </Text>
              </Pressable>
            ) : null}
          </View>
        </Pressable>
      </Pressable>
    </Modal>
  );
}

export interface FlowCrystallizeModalProps {
  visible: boolean;
  block: FlowBlockDefinition | null;
  readiness: CrystallizeReadiness | null;
  loading?: boolean;
  onClose: () => void;
  onVerify: (handler?: string) => Promise<CrystallizeResult>;
  onPromote: (handler?: string) => Promise<CrystallizeResult>;
  onRollback: () => Promise<FlowBlockDefinition>;
}

/**
 * Interactive One-Tap Crystallize modal: inspects historical execution samples for a block,
 * verifies a fast native handler against past runs, and lets the user promote or rollback in 1 tap.
 */
export function FlowCrystallizeModal({
  visible,
  block,
  readiness,
  loading = false,
  onClose,
  onVerify,
  onPromote,
  onRollback,
}: FlowCrystallizeModalProps) {
  const { colors } = useAppTheme();
  const [handlerUri, setHandlerUri] = useState('');
  const [busyMode, setBusyMode] = useState<'verify' | 'promote' | 'rollback' | null>(null);
  const [result, setResult] = useState<CrystallizeResult | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!visible) return;
    setHandlerUri(block?.handler || `builtin://flows/crystallized/${block?.id || 'block'}`);
    setResult(null);
    setErrorMsg(null);
    setBusyMode(null);
  }, [visible, block?.id, block?.handler]);

  const handleAction = async (mode: 'verify' | 'promote' | 'rollback') => {
    if (busyMode) return;
    setBusyMode(mode);
    setErrorMsg(null);
    try {
      const cleaned = handlerUri.trim() || undefined;
      if (mode === 'verify') {
        const res = await onVerify(cleaned);
        setResult(res);
      } else if (mode === 'promote') {
        const res = await onPromote(cleaned);
        setResult(res);
      } else {
        await onRollback();
        setResult(null);
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Crystallize operation failed');
    } finally {
      setBusyMode(null);
    }
  };

  const isCrystallized = Boolean(readiness?.already_crystallized || block?.crystallized_from);

  return (
    <Modal visible={visible} transparent animationType="fade" onRequestClose={onClose}>
      <Pressable
        onPress={onClose}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
          padding: spacing.md,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          testID="flow-crystallize-modal"
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            maxHeight: '88%',
            width: '100%',
            maxWidth: 640,
            alignSelf: 'center',
            overflow: 'hidden',
          }}
        >
          {/* Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
              <Icon name="sparkles" size={16} color={colors.accent} />
              <Text
                numberOfLines={1}
                style={[typography.headline, { color: colors.text, flexShrink: 1 }]}
              >
                {block ? `Crystallize · ${block.name}` : 'Crystallize Block'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close crystallize modal"
              onPress={onClose}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={18} color={colors.textSecondary} />
            </Pressable>
          </View>

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}>
            {loading ? (
              <View style={{ paddingVertical: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                <BridgeLoader size="md" color={colors.accent} accessibilityLabel="Checking sample readiness" />
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Inspecting historical execution samples…
                </Text>
              </View>
            ) : (
              <>
                {/* Readiness KPI Summary */}
                <View
                  style={{
                    backgroundColor: colors.surfaceMuted,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: isCrystallized ? colors.successBorder : colors.border,
                    padding: spacing.md,
                    gap: spacing.xs + 2,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                    <Badge
                      label={
                        isCrystallized
                          ? 'Crystallized'
                          : readiness?.eligible
                            ? 'Ready to Crystallize'
                            : 'Collecting Samples'
                      }
                      tone={isCrystallized || readiness?.eligible ? 'success' : 'warning'}
                    />
                    <Badge
                      label={`${readiness?.sample_count ?? 0}/${readiness?.min_samples ?? 3} samples`}
                      tone="muted"
                    />
                    {readiness && readiness.avg_duration_ms > 0 ? (
                      <Badge
                        label={`Avg ${Math.round(readiness.avg_duration_ms)}ms · $${readiness.avg_cost_usd.toFixed(3)}/run`}
                        tone="accent"
                      />
                    ) : null}
                  </View>
                  <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                    {isCrystallized
                      ? 'This block currently runs via a verified fast native handler. You can re-verify or roll back to the original YAML+MD prompt anytime.'
                      : 'Lock this block into a fast, zero-token native handler verified against real historical inputs & outputs.'}
                  </Text>
                </View>

                {/* Candidate Handler Binding */}
                <View style={{ gap: 6 }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                    Fast Handler Binding
                  </Text>
                  <BridgeTextInput
                    testID="crystallize-handler-input"
                    value={handlerUri}
                    onChangeText={setHandlerUri}
                    placeholder="builtin://flows/crystallized/..."
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[
                      typography.mono,
                      {
                        minHeight: 38,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        fontSize: 12.5,
                      },
                    ]}
                  />
                </View>

                {/* Verification Matrix */}
                {result ? (
                  <View
                    style={{
                      backgroundColor: result.match_rate >= 1 ? colors.successSoft : colors.warningSoft,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: result.match_rate >= 1 ? colors.successBorder : colors.warningBorder,
                      padding: spacing.md,
                      gap: spacing.xs + 2,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <Icon
                        name={result.match_rate >= 1 ? 'check-circle' : 'alert'}
                        size={15}
                        color={result.match_rate >= 1 ? colors.success : colors.warning}
                      />
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {`Sample Verification: ${Math.round(result.match_rate * 100)}% match (${result.verified_cases.filter((c) => c.matched).length}/${result.verified_cases.length})`}
                      </Text>
                      {result.promoted ? <Badge label="Promoted" tone="success" /> : null}
                    </View>
                    {result.verified_cases.map((vc, idx) => (
                      <View
                        key={`${vc.run_id}_${idx}`}
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: 6,
                          paddingTop: 4,
                          borderTopWidth: idx > 0 ? 1 : 0,
                          borderTopColor: colors.borderSubtle,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 140 }}>
                          <Icon
                            name={vc.matched ? 'check-circle' : 'x-circle'}
                            size={13}
                            color={vc.matched ? colors.success : colors.danger}
                          />
                          <Text style={[typography.mono, { fontSize: 11.5, color: colors.text }]}>
                            {vc.run_id}
                          </Text>
                        </View>
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textSecondary, flexShrink: 1 }]}
                        >
                          {vc.matched ? 'Output matched' : vc.diff_summary || 'Output differed'}
                        </Text>
                      </View>
                    ))}
                  </View>
                ) : null}

                {/* Recent Samples Preview */}
                {readiness && readiness.samples.length > 0 ? (
                  <View style={{ gap: 6 }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`Historical Samples (${readiness.samples.length})`}
                    </Text>
                    {readiness.samples.slice(0, 5).map((sample, idx) => (
                      <View
                        key={`${sample.run_id}_${sample.step_id}_${idx}`}
                        style={{
                          backgroundColor: colors.canvas,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          padding: spacing.sm,
                          gap: 4,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: 4 }}>
                          <Text style={[typography.mono, { fontSize: 11, color: colors.accent }]}>
                            {`${sample.run_id} · ${sample.step_id}`}
                          </Text>
                          <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                            {`${sample.duration_ms}ms · $${sample.cost_usd.toFixed(3)}`}
                          </Text>
                        </View>
                        <Text
                          numberOfLines={2}
                          style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}
                        >
                          {`out: ${JSON.stringify(sample.output ?? {})}`}
                        </Text>
                      </View>
                    ))}
                  </View>
                ) : null}

                {errorMsg ? (
                  <View
                    style={{
                      padding: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.danger }]}>{errorMsg}</Text>
                  </View>
                ) : null}
              </>
            )}
          </ScrollView>

          {/* Footer */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              flexWrap: 'wrap',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              borderTopWidth: 1,
              borderTopColor: colors.border,
              backgroundColor: colors.surfaceMuted,
            }}
          >
            {isCrystallized ? (
              <Pressable
                accessibilityRole="button"
                testID="crystallize-rollback-btn"
                disabled={busyMode !== null}
                onPress={() => void handleAction('rollback')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.dangerSoft,
                  marginRight: 'auto',
                  opacity: busyMode !== null ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                <Icon name="refresh" size={13} color={colors.danger} />
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                  {busyMode === 'rollback' ? 'Rolling back…' : 'Rollback'}
                </Text>
              </Pressable>
            ) : null}

            <Pressable
              accessibilityRole="button"
              testID="crystallize-verify-btn"
              disabled={busyMode !== null || loading}
              onPress={() => void handleAction('verify')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                opacity: busyMode !== null || loading ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Icon name="shield" size={13} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                {busyMode === 'verify' ? 'Verifying…' : 'Verify Samples'}
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              testID="crystallize-promote-btn"
              disabled={busyMode !== null || loading}
              onPress={() => void handleAction('promote')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: busyMode !== null || loading ? 0.5 : pressed ? 0.82 : 1,
              })}
            >
              <Icon name="check-circle" size={13} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                {busyMode === 'promote' ? 'Promoting…' : 'Promote Handler'}
              </Text>
            </Pressable>
          </View>
        </Pressable>
      </Pressable>
    </Modal>
  );
}
