import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon, type IconName } from '@/components/icon';
import { sortSelectableAgents } from '@/lib/agent-prompt-creators';
import {
  FLOW_CATEGORY_META,
  FLOW_RUNTIME_META,
  FLOW_SIDE_EFFECT_META,
  findFlowStep,
  flattenFlowSteps,
  getStepLanes,
  getUpstreamMagicVariables,
  insertMagicVariableValue,
  validateFlowSpec,
} from '@/lib/flows-helpers';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowBlockDefinition,
  FlowCategory,
  FlowInputFieldSpec,
  FlowInputWidget,
  FlowSpec,
  FlowStepSpec,
  MagicVariableGroup,
} from '@/types/flows';

export interface FlowStepConfigSheetProps {
  visible: boolean;
  inline?: boolean;
  spec: FlowSpec;
  stepId: string | null;
  blocks: FlowBlockDefinition[];
  isReadOnly?: boolean;
  onClose: () => void;
  onUpdateTrigger: (withInputs: Record<string, unknown>) => void;
  onUpdateStep: (stepId: string, patch: { name?: string; with?: Record<string, unknown> }) => void;
  onDeleteStep: (stepId: string) => void;
  onOpenBlockYaml: (block: FlowBlockDefinition) => void;
}

const DEFAULT_SECRET_OPTIONS = [
  { key: 'GITHUB_TOKEN', desc: 'GitHub API credential' },
  { key: 'SLACK_WEBHOOK_URL', desc: 'Outbound Slack webhook' },
  { key: 'WEBHOOK_SECRET', desc: 'HMAC webhook signing key' },
  { key: 'ANTHROPIC_API_KEY', desc: 'Anthropic API key' },
  { key: 'OPENAI_API_KEY', desc: 'OpenAI API key' },
];

const CRON_PRESETS = [
  { label: 'Every 15m', expr: '*/15 * * * *' },
  { label: 'Hourly', expr: '0 * * * *' },
  { label: 'Every 2h', expr: '0 */2 * * *' },
  { label: 'Weekdays 9am', expr: '0 9 * * 1-5' },
  { label: 'Daily 2am', expr: '0 2 * * *' },
];

const DEFAULT_CHANNELS = ['general', 'reviews', 'merges', 'item'];

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function resolveCategoryIcon(raw?: string, category?: FlowCategory): IconName {
  switch (raw) {
    case 'now':
    case 'zap':
      return 'now';
    case 'code-branch':
    case 'git-branch':
    case 'git-pull-request':
    case 'flows':
      return 'code-branch';
    case 'terminal':
      return 'terminal';
    case 'sparkles':
    case 'scan-search':
      return 'sparkles';
    case 'shield':
      return 'shield';
    case 'clock':
      return 'clock';
    case 'bug':
      return 'bug';
    case 'layers':
      return 'layers';
    case 'bell':
      return 'bell';
    case 'lock':
      return 'lock';
    case 'file':
      return 'file';
    case 'message':
      return 'message';
    case 'check-circle':
      return 'check-circle';
    default: {
      const catIcon = category ? FLOW_CATEGORY_META[category]?.icon : undefined;
      if (catIcon === 'now' || catIcon === 'code-branch' || catIcon === 'terminal' || catIcon === 'sparkles' || catIcon === 'layers') {
        return catIcon;
      }
      return 'layers';
    }
  }
}

function parseEnumOptions(typeStr: string): string[] {
  const match = typeStr.match(/enum<([^>]+)>/i);
  if (!match?.[1]) return [];
  return match[1]
    .split('|')
    .map((s) => s.trim())
    .filter(Boolean);
}

function inferWidget(fieldKey: string, schema: FlowInputFieldSpec): FlowInputWidget {
  if (schema.ui?.widget) return schema.ui.widget;
  const t = (schema.type ?? 'string').trim().toLowerCase();
  if (schema.ui?.secret || t === 'secret') return 'secret_picker';
  if (t === 'boolean' || t === 'boolean?') return 'toggle';
  if (t === 'integer' || t === 'integer?' || t === 'number' || t === 'number?') return 'number';
  if (t.startsWith('enum<') && t.endsWith('[]')) return 'multiselect';
  if (t.startsWith('enum<')) return 'select';
  if (fieldKey.toLowerCase().includes('cron')) return 'cron';
  if (t === 'markdown' || t === 'markdown?') return 'textarea';
  if (t === 'json' || t === 'json?' || t === 'object' || t.startsWith('map<')) return 'json_schema';
  if (t.endsWith('[]') && schema.ui?.options?.length) return 'multiselect';
  if (schema.ui?.options?.length) return 'select';
  return 'text';
}

function formatFieldLabel(key: string): string {
  return key
    .replace(/_/g, ' ')
    .replace(/\b\w/g, (ch) => ch.toUpperCase());
}

function formatInputTextValue(val: unknown): string {
  if (val === undefined || val === null) return '';
  if (typeof val === 'string') return val;
  if (typeof val === 'number' || typeof val === 'boolean') return String(val);
  try {
    return JSON.stringify(val, null, 2);
  } catch {
    return String(val);
  }
}

function collectDeclaredVarsBefore(steps: readonly FlowStepSpec[], targetStepId: string): string[] {
  const vars: string[] = [];
  const walk = (list: readonly FlowStepSpec[]): boolean => {
    for (const s of list) {
      if (s.id === targetStepId) return true;
      if (s.use === 'logic.set_var') {
        const varName =
          typeof s.with?.name === 'string'
            ? s.with.name.trim()
            : typeof s.with?.key === 'string'
              ? s.with.key.trim()
              : '';
        if (varName && !vars.includes(varName)) {
          vars.push(varName);
        }
      }
      for (const lane of getStepLanes(s)) {
        if (walk(lane.steps)) return true;
      }
    }
    return false;
  };
  walk(steps);
  return vars;
}

function findAncestorLaneKinds(spec: FlowSpec, targetStepId: string): Set<string> {
  const kinds = new Set<string>();
  const walk = (list: readonly FlowStepSpec[], stack: string[]): boolean => {
    for (const s of list) {
      if (s.id === targetStepId) {
        for (const k of stack) kinds.add(k);
        return true;
      }
      for (const lane of getStepLanes(s)) {
        if (walk(lane.steps, [...stack, lane.kind])) return true;
      }
    }
    return false;
  };
  walk(spec.steps, []);
  return kinds;
}

export function FlowStepConfigSheet({
  visible,
  inline = false,
  spec,
  stepId,
  blocks,
  isReadOnly = false,
  onClose,
  onUpdateTrigger,
  onUpdateStep,
  onDeleteStep,
  onOpenBlockYaml,
}: FlowStepConfigSheetProps) {
  const { colors, mode } = useAppTheme();
  const { agents, customChannels, humanMembersById } = useBridgeStore();
  const [magicPickerField, setMagicPickerField] = useState<string | null>(null);
  const [jsonDrafts, setJsonDrafts] = useState<Record<string, string>>({});
  const [jsonErrors, setJsonErrors] = useState<Record<string, string>>({});

  // Reset transient pickers whenever selection switches.
  useEffect(() => {
    setMagicPickerField(null);
    setJsonDrafts({});
    setJsonErrors({});
  }, [stepId, spec.id]);

  const blocksById = useMemo(() => {
    const map = new Map<string, FlowBlockDefinition>();
    for (const b of blocks) map.set(b.id, b);
    return map;
  }, [blocks]);

  const selectableAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  const channelOptions = useMemo(() => {
    const set = new Set<string>(DEFAULT_CHANNELS);
    for (const ch of customChannels ?? []) {
      if (ch.trim()) set.add(ch.trim());
    }
    return Array.from(set);
  }, [customChannels]);

  const isTrigger = stepId === '__trigger__';
  const foundEntry = useMemo(
    () => (stepId && !isTrigger ? findFlowStep(spec, stepId) : null),
    [isTrigger, spec, stepId],
  );
  const stepObj = foundEntry?.step ?? null;
  const blockId = isTrigger ? spec.trigger.use : stepObj?.use ?? '';
  const block = blockId ? blocksById.get(blockId) ?? null : null;
  const currentInputs: Record<string, unknown> = isTrigger
    ? spec.trigger.with ?? {}
    : stepObj?.with ?? {};

  const validationIssues = useMemo(() => {
    if (!stepId) return [];
    return validateFlowSpec(spec, blocksById).filter((issue) => issue.step_id === stepId);
  }, [blocksById, spec, stepId]);

  const issuesByField = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const issue of validationIssues) {
      if (!issue.field) continue;
      const list = map.get(issue.field) ?? [];
      list.push(issue.message);
      map.set(issue.field, list);
    }
    return map;
  }, [validationIssues]);

  const upstreamGroups = useMemo<MagicVariableGroup[]>(() => {
    if (!stepId) return [];
    const base = getUpstreamMagicVariables(spec, stepId, blocksById);
    const groups: MagicVariableGroup[] = [...base];

    if (!isTrigger) {
      const ancestorKinds = findAncestorLaneKinds(spec, stepId);
      if (ancestorKinds.has('body')) {
        groups.push({
          source_id: '__loop__',
          source_label: 'Loop Context (for_each)',
          options: [
            { expr: '{{item}}', label: 'item', type: 'any', description: 'Current loop item' },
            { expr: '{{index}}', label: 'index', type: 'integer', description: '0-based iteration index' },
          ],
        });
      }
      if (ancestorKinds.has('catch')) {
        groups.push({
          source_id: '__error__',
          source_label: 'Caught Error (try_catch)',
          options: [
            { expr: '{{error.message}}', label: 'error.message', type: 'string' },
            { expr: '{{error.code}}', label: 'error.code', type: 'string' },
            { expr: '{{error.step_id}}', label: 'error.step_id', type: 'string' },
          ],
        });
      }
      const vars = collectDeclaredVarsBefore(spec.steps, stepId);
      groups.push({
        source_id: '__vars__',
        source_label: 'Flow Variables (vars.*)',
        options:
          vars.length > 0
            ? vars.map((v) => ({
                expr: `{{vars.${v}}}`,
                label: `vars.${v}`,
                type: 'any',
              }))
            : [{ expr: '{{vars.custom_key}}', label: 'vars.custom_key', type: 'any' }],
      });
    }

    groups.push({
      source_id: '__secrets__',
      source_label: 'Secrets (secrets.* · redacted)',
      options: DEFAULT_SECRET_OPTIONS.map((s) => ({
        expr: `{{secrets.${s.key}}}`,
        label: `secrets.${s.key}`,
        type: 'secret',
        description: s.desc,
      })),
    });

    return groups;
  }, [blocksById, isTrigger, spec, stepId]);

  const handleFieldChange = useCallback(
    (fieldKey: string, nextValue: unknown) => {
      if (isReadOnly || !stepId) return;
      const nextInputs = { ...currentInputs, [fieldKey]: nextValue };
      if (isTrigger) {
        onUpdateTrigger(nextInputs);
      } else {
        onUpdateStep(stepId, { with: nextInputs });
      }
    },
    [currentInputs, isReadOnly, isTrigger, onUpdateStep, onUpdateTrigger, stepId],
  );

  const handleInsertMagicVar = useCallback(
    (fieldKey: string, expr: string, widget: FlowInputWidget) => {
      if (isReadOnly) return;
      selectionHaptic();
      const next = insertMagicVariableValue(currentInputs[fieldKey], expr, fieldKey, widget);
      handleFieldChange(fieldKey, next);
      if (widget === 'json_schema') {
        setJsonDrafts((prev) => ({ ...prev, [fieldKey]: next }));
        setJsonErrors((prev) => {
          const copy = { ...prev };
          delete copy[fieldKey];
          return copy;
        });
      }
      setMagicPickerField(null);
    },
    [currentInputs, handleFieldChange, isReadOnly],
  );

  // Merge schema fields with any extra keys present on step.with so nothing is hidden.
  const groupedFields = useMemo(() => {
    const entries: Array<{ key: string; schema: FlowInputFieldSpec; group: string }> = [];
    const seen = new Set<string>();
    for (const [key, fieldSchema] of Object.entries(block?.inputs ?? {})) {
      seen.add(key);
      entries.push({
        key,
        schema: fieldSchema,
        group: fieldSchema.ui?.group?.trim() || 'Typed Inputs',
      });
    }
    for (const [key, val] of Object.entries(currentInputs)) {
      if (seen.has(key)) continue;
      const inferredType =
        typeof val === 'boolean'
          ? 'boolean'
          : typeof val === 'number'
            ? 'number'
            : Array.isArray(val) || (val && typeof val === 'object')
              ? 'json'
              : 'string';
      entries.push({
        key,
        schema: {
          type: inferredType,
          ui: { supports_magic_vars: true, group: 'Additional Parameters' },
        },
        group: 'Additional Parameters',
      });
    }

    const groups = new Map<string, Array<{ key: string; schema: FlowInputFieldSpec }>>();
    for (const entry of entries) {
      const list = groups.get(entry.group) ?? [];
      list.push({ key: entry.key, schema: entry.schema });
      groups.set(entry.group, list);
    }
    return Array.from(groups.entries());
  }, [block?.inputs, currentInputs]);

  const cat: FlowCategory = block?.category ?? (isTrigger ? 'core' : 'custom');
  const catVisual = FLOW_CATEGORY_META[cat] ?? FLOW_CATEGORY_META.custom;
  const catColor = mode === 'light' ? catVisual.light : catVisual.dark;
  const runtimeMeta = FLOW_RUNTIME_META[block?.runtime ?? 'deterministic'];
  const sideEffectMeta = FLOW_SIDE_EFFECT_META[block?.side_effects ?? 'none'];

  const renderMagicPicker = (fieldKey: string, widget: FlowInputWidget) => {
    if (magicPickerField !== fieldKey) return null;
    return (
      <View
        style={{
          marginTop: spacing.xs,
          padding: spacing.sm + 2,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.accentBorder,
          backgroundColor: colors.surfaceMuted,
          gap: spacing.sm,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5, flex: 1 }}>
            <Icon name="now" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Insert Upstream Magic Variable
            </Text>
          </View>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close Magic Variable picker"
            onPress={() => setMagicPickerField(null)}
            style={{
              width: 24,
              height: 24,
              borderRadius: radius.xs,
              alignItems: 'center',
              justifyContent: 'center',
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            }}
          >
            <Icon name="close" size={12} color={colors.textSecondary} />
          </Pressable>
        </View>

        {upstreamGroups.length === 0 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            No upstream outputs available yet.
          </Text>
        ) : (
          upstreamGroups.map((group) => (
            <View key={group.source_id} style={{ gap: 5 }}>
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, fontSize: 11, fontWeight: '700' },
                ]}
              >
                {group.source_label}
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                {group.options.map((opt) => (
                  <Pressable
                    key={opt.expr}
                    accessibilityRole="button"
                    accessibilityLabel={`Insert ${opt.label} (${opt.type})`}
                    disabled={isReadOnly}
                    onPress={() => handleInsertMagicVar(fieldKey, opt.expr, widget)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: 8,
                      paddingVertical: 5,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor:
                        opt.type === 'secret' ? colors.warningBorder : colors.accentBorder,
                      backgroundColor: pressed
                        ? colors.accentSoft
                        : opt.type === 'secret'
                          ? colors.warningSoft
                          : colors.surface,
                      maxWidth: '100%',
                    })}
                  >
                    {opt.type === 'secret' ? (
                      <Icon name="lock" size={10} color={colors.warning} />
                    ) : (
                      <Icon name="now" size={10} color={colors.accent} />
                    )}
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.mono,
                        {
                          fontSize: 11,
                          color: opt.type === 'secret' ? colors.warning : colors.text,
                          flexShrink: 1,
                        },
                      ]}
                    >
                      {opt.label}
                    </Text>
                    <Text
                      style={[
                        typography.mono,
                        {
                          fontSize: 10,
                          color: colors.textMuted,
                          paddingHorizontal: 4,
                          paddingVertical: 1,
                          borderRadius: 4,
                          backgroundColor: colors.neutralSoft,
                        },
                      ]}
                    >
                      {opt.type}
                    </Text>
                  </Pressable>
                ))}
              </View>
            </View>
          ))
        )}
      </View>
    );
  };

  const renderFieldControl = (fieldKey: string, schema: FlowInputFieldSpec) => {
    const widget = inferWidget(fieldKey, schema);
    const rawVal = currentInputs[fieldKey] !== undefined ? currentInputs[fieldKey] : schema.default;
    const fieldErrors = issuesByField.get(fieldKey) ?? [];
    const hasError = fieldErrors.length > 0 || Boolean(jsonErrors[fieldKey]);
    const supportsMagic =
      schema.ui?.supports_magic_vars !== false && widget !== 'toggle' && !isReadOnly;

    const inputBaseStyle = {
      borderRadius: radius.sm,
      borderWidth: 1,
      borderColor: hasError ? colors.dangerBorder : colors.border,
      backgroundColor: colors.canvas,
      color: colors.text,
      paddingHorizontal: spacing.md,
      paddingVertical: spacing.sm,
      minHeight: 40,
      fontSize: 13.5,
    };

    let control: React.ReactNode = null;

    if (widget === 'toggle') {
      const checked = Boolean(rawVal);
      control = (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.border,
            backgroundColor: colors.canvas,
          }}
        >
          <Text style={[typography.subhead, { color: colors.textSecondary, fontSize: 13 }]}>
            {checked ? 'Enabled (true)' : 'Disabled (false)'}
          </Text>
          <BridgeSwitch
            value={checked}
            disabled={isReadOnly}
            onValueChange={(next) => handleFieldChange(fieldKey, next)}
          />
        </View>
      );
    } else if (widget === 'select') {
      const options =
        schema.ui?.options && schema.ui.options.length > 0
          ? schema.ui.options
          : parseEnumOptions(schema.type ?? '');
      const currentStr = String(rawVal ?? '');
      control = (
        <View style={{ gap: spacing.xs }}>
          {options.length > 0 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {options.map((opt) => {
                const selected = currentStr === opt;
                return (
                  <Pressable
                    key={opt}
                    accessibilityRole="button"
                    accessibilityState={{ selected }}
                    disabled={isReadOnly}
                    onPress={() => {
                      selectionHaptic();
                      handleFieldChange(fieldKey, opt);
                    }}
                    style={{
                      paddingHorizontal: spacing.sm + 4,
                      paddingVertical: 6,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : colors.border,
                      backgroundColor: selected ? colors.accentSoft : colors.canvas,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: selected ? colors.accent : colors.textSecondary,
                          fontWeight: selected ? '700' : '500',
                        },
                      ]}
                    >
                      {opt}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          ) : null}
          <BridgeTextInput
            value={currentStr}
            editable={!isReadOnly}
            onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
            placeholder={schema.ui?.placeholder ?? 'Select or enter {{magic_var}}'}
            placeholderTextColor={colors.textMuted}
            style={inputBaseStyle}
          />
        </View>
      );
    } else if (widget === 'multiselect') {
      const options =
        schema.ui?.options && schema.ui.options.length > 0
          ? schema.ui.options
          : parseEnumOptions(schema.type ?? '');
      const selectedArr: string[] = Array.isArray(rawVal)
        ? rawVal.map((item) => String(item))
        : typeof rawVal === 'string' && rawVal.trim()
          ? rawVal
              .split(',')
              .map((s) => s.trim())
              .filter(Boolean)
          : [];
      const toggleItem = (opt: string) => {
        if (isReadOnly) return;
        selectionHaptic();
        const exists = selectedArr.includes(opt);
        const next = exists ? selectedArr.filter((v) => v !== opt) : [...selectedArr, opt];
        handleFieldChange(fieldKey, next);
      };
      control = (
        <View style={{ gap: spacing.xs }}>
          {options.length > 0 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {options.map((opt) => {
                const selected = selectedArr.includes(opt);
                return (
                  <Pressable
                    key={opt}
                    accessibilityRole="checkbox"
                    accessibilityState={{ checked: selected }}
                    disabled={isReadOnly}
                    onPress={() => toggleItem(opt)}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: spacing.sm + 3,
                      paddingVertical: 6,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : colors.border,
                      backgroundColor: selected ? colors.accentSoft : colors.canvas,
                    }}
                  >
                    {selected ? <Icon name="check" size={11} color={colors.accent} /> : null}
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: selected ? colors.accent : colors.textSecondary,
                          fontWeight: selected ? '700' : '500',
                        },
                      ]}
                    >
                      {opt}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          ) : null}
          <BridgeTextInput
            value={Array.isArray(rawVal) ? selectedArr.join(', ') : String(rawVal ?? '')}
            editable={!isReadOnly}
            onChangeText={(txt) => {
              if (txt.includes('{{')) {
                handleFieldChange(fieldKey, txt);
              } else {
                const parsed = txt
                  .split(',')
                  .map((s) => s.trim())
                  .filter(Boolean);
                handleFieldChange(fieldKey, parsed);
              }
            }}
            placeholder={schema.ui?.placeholder ?? 'Comma-separated items or {{magic_var}}'}
            placeholderTextColor={colors.textMuted}
            style={inputBaseStyle}
          />
        </View>
      );
    } else if (widget === 'number') {
      const strVal = rawVal === undefined || rawVal === null ? '' : String(rawVal);
      control = (
        <BridgeTextInput
          value={strVal}
          editable={!isReadOnly}
          keyboardType="numeric"
          onChangeText={(txt) => {
            const trimmed = txt.trim();
            if (!trimmed) {
              handleFieldChange(fieldKey, '');
            } else if (trimmed.includes('{{')) {
              handleFieldChange(fieldKey, txt);
            } else {
              const num = Number(trimmed);
              handleFieldChange(fieldKey, Number.isFinite(num) ? num : txt);
            }
          }}
          placeholder={schema.ui?.placeholder ?? '0'}
          placeholderTextColor={colors.textMuted}
          style={[inputBaseStyle, typography.mono]}
        />
      );
    } else if (widget === 'cron') {
      const strVal = String(rawVal ?? '');
      control = (
        <View style={{ gap: spacing.xs }}>
          <BridgeTextInput
            value={strVal}
            editable={!isReadOnly}
            onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
            placeholder={schema.ui?.placeholder ?? '0 9 * * 1-5'}
            placeholderTextColor={colors.textMuted}
            style={[inputBaseStyle, typography.mono]}
          />
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
            {CRON_PRESETS.map((preset) => {
              const active = strVal.trim() === preset.expr;
              return (
                <Pressable
                  key={preset.expr}
                  disabled={isReadOnly}
                  onPress={() => {
                    selectionHaptic();
                    handleFieldChange(fieldKey, preset.expr);
                  }}
                  style={{
                    paddingHorizontal: 8,
                    paddingVertical: 4,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                    backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        fontSize: 11,
                        color: active ? colors.accent : colors.textSecondary,
                        fontWeight: active ? '700' : '500',
                      },
                    ]}
                  >
                    {preset.label}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>
      );
    } else if (widget === 'secret_picker') {
      const strVal = String(rawVal ?? '');
      control = (
        <View style={{ gap: spacing.xs }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
            {DEFAULT_SECRET_OPTIONS.map((sec) => {
              const expr = `{{secrets.${sec.key}}}`;
              const active = strVal === expr;
              return (
                <Pressable
                  key={sec.key}
                  disabled={isReadOnly}
                  onPress={() => {
                    selectionHaptic();
                    handleFieldChange(fieldKey, expr);
                  }}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 4,
                    paddingHorizontal: 8,
                    paddingVertical: 5,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: active ? colors.warningBorder : colors.border,
                    backgroundColor: active ? colors.warningSoft : colors.surfaceMuted,
                  }}
                >
                  <Icon name="lock" size={11} color={active ? colors.warning : colors.textMuted} />
                  <Text
                    style={[
                      typography.mono,
                      { fontSize: 11, color: active ? colors.warning : colors.textSecondary },
                    ]}
                  >
                    {sec.key}
                  </Text>
                </Pressable>
              );
            })}
          </View>
          <BridgeTextInput
            value={strVal}
            editable={!isReadOnly}
            onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
            placeholder={schema.ui?.placeholder ?? '{{secrets.MY_SECRET}}'}
            placeholderTextColor={colors.textMuted}
            style={[inputBaseStyle, typography.mono]}
          />
        </View>
      );
    } else if (widget === 'agent_picker') {
      const strVal = String(rawVal ?? '');
      control = (
        <View style={{ gap: spacing.xs }}>
          {selectableAgents.length > 0 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {selectableAgents.slice(0, 8).map((ag) => {
                const active = strVal === ag.agent_id;
                return (
                  <Pressable
                    key={ag.agent_id}
                    disabled={isReadOnly}
                    onPress={() => {
                      selectionHaptic();
                      handleFieldChange(fieldKey, ag.agent_id);
                    }}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: 9,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : colors.border,
                      backgroundColor: active ? colors.accentSoft : colors.canvas,
                    }}
                  >
                    <View
                      style={{
                        width: 6,
                        height: 6,
                        borderRadius: 3,
                        backgroundColor: ag.online ? colors.success : colors.textMuted,
                      }}
                    />
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '500',
                        },
                      ]}
                    >
                      {ag.display_name || `@${ag.agent_id}`}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          ) : null}
          <BridgeTextInput
            value={strVal}
            editable={!isReadOnly}
            onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
            placeholder={schema.ui?.placeholder ?? 'Agent ID or {{trigger.*}}'}
            placeholderTextColor={colors.textMuted}
            style={inputBaseStyle}
          />
        </View>
      );
    } else if (widget === 'channel_picker') {
      const strVal = String(rawVal ?? '');
      control = (
        <View style={{ gap: spacing.xs }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            {channelOptions.slice(0, 10).map((ch) => {
              const active = strVal === ch;
              return (
                <Pressable
                  key={ch}
                  disabled={isReadOnly}
                  onPress={() => {
                    selectionHaptic();
                    handleFieldChange(fieldKey, ch);
                  }}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 3,
                    paddingHorizontal: 9,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                    backgroundColor: active ? colors.accentSoft : colors.canvas,
                  }}
                >
                  <Icon name="hash" size={10} color={active ? colors.accent : colors.textMuted} />
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: active ? colors.accent : colors.textSecondary,
                        fontWeight: active ? '700' : '500',
                      },
                    ]}
                  >
                    {ch}
                  </Text>
                </Pressable>
              );
            })}
          </View>
          <BridgeTextInput
            value={strVal}
            editable={!isReadOnly}
            onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
            placeholder={schema.ui?.placeholder ?? 'reviews or item:{{trigger.pr.item_id}}'}
            placeholderTextColor={colors.textMuted}
            style={inputBaseStyle}
          />
        </View>
      );
    } else if (widget === 'textarea' || widget === 'code' || widget === 'json_schema') {
      const draftStr =
        widget === 'json_schema' && jsonDrafts[fieldKey] !== undefined
          ? jsonDrafts[fieldKey]
          : formatInputTextValue(rawVal);
      control = (
        <View style={{ gap: 4 }}>
          <BridgeTextInput
            value={draftStr}
            editable={!isReadOnly}
            multiline
            numberOfLines={widget === 'textarea' ? 4 : 5}
            onChangeText={(txt) => {
              if (widget === 'json_schema') {
                setJsonDrafts((prev) => ({ ...prev, [fieldKey]: txt }));
                const trimmed = txt.trim();
                if (!trimmed || trimmed.includes('{{')) {
                  setJsonErrors((prev) => {
                    const copy = { ...prev };
                    delete copy[fieldKey];
                    return copy;
                  });
                  handleFieldChange(fieldKey, txt);
                  return;
                }
                try {
                  const parsed = JSON.parse(trimmed);
                  setJsonErrors((prev) => {
                    const copy = { ...prev };
                    delete copy[fieldKey];
                    return copy;
                  });
                  handleFieldChange(fieldKey, parsed);
                } catch (err) {
                  setJsonErrors((prev) => ({
                    ...prev,
                    [fieldKey]: err instanceof Error ? err.message : 'Invalid JSON',
                  }));
                }
              } else {
                handleFieldChange(fieldKey, txt);
              }
            }}
            placeholder={
              schema.ui?.placeholder ??
              (widget === 'json_schema' ? '{ "key": "value" }' : 'Enter value or {{magic_var}}…')
            }
            placeholderTextColor={colors.textMuted}
            style={[
              inputBaseStyle,
              widget === 'code' || widget === 'json_schema' ? typography.mono : typography.subhead,
              {
                minHeight: widget === 'textarea' ? 86 : 104,
                backgroundColor:
                  widget === 'code' || widget === 'json_schema' ? colors.codeBg : colors.canvas,
                textAlignVertical: 'top',
              },
            ]}
          />
          {jsonErrors[fieldKey] ? (
            <Text style={[typography.caption, { color: colors.danger }]}>
              JSON syntax: {jsonErrors[fieldKey]}
            </Text>
          ) : null}
        </View>
      );
    } else {
      const strVal = formatInputTextValue(rawVal);
      const isMagic = widget === 'magic_var' || strVal.includes('{{');
      control = (
        <BridgeTextInput
          value={strVal}
          editable={!isReadOnly}
          onChangeText={(txt) => handleFieldChange(fieldKey, txt)}
          placeholder={schema.ui?.placeholder ?? 'Enter value or {{magic_var}}'}
          placeholderTextColor={colors.textMuted}
          style={[
            inputBaseStyle,
            isMagic ? typography.mono : null,
            isMagic
              ? {
                  borderColor: hasError ? colors.dangerBorder : colors.accentBorder,
                  backgroundColor: hasError ? colors.dangerSoft : colors.accentSoft,
                }
              : null,
          ]}
        />
      );
    }

    return (
      <View key={fieldKey} style={{ gap: 6 }}>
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
              flex: 1,
              minWidth: 0,
            }}
          >
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              {formatFieldLabel(fieldKey)}
              {schema.required ? (
                <Text style={{ color: colors.danger }}> *</Text>
              ) : null}
            </Text>
            <Text
              style={[
                typography.mono,
                {
                  fontSize: 10.5,
                  color: colors.textMuted,
                  paddingHorizontal: 5,
                  paddingVertical: 1,
                  borderRadius: 4,
                  backgroundColor: colors.neutralSoft,
                },
              ]}
            >
              {schema.type || 'string'}
            </Text>
          </View>
          {supportsMagic ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Insert Magic Variable into ${fieldKey}`}
              onPress={() => {
                selectionHaptic();
                setMagicPickerField((prev) => (prev === fieldKey ? null : fieldKey));
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: 8,
                paddingVertical: 4,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor:
                  magicPickerField === fieldKey ? colors.accent : colors.accentBorder,
                backgroundColor:
                  magicPickerField === fieldKey
                    ? colors.accent
                    : pressed
                      ? colors.accentSoft
                      : colors.accentSoft,
              })}
            >
              <Icon
                name="now"
                size={11}
                color={magicPickerField === fieldKey ? colors.onAccent : colors.accent}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    fontSize: 11,
                    fontWeight: '700',
                    color: magicPickerField === fieldKey ? colors.onAccent : colors.accent,
                  },
                ]}
              >
                Magic Var
              </Text>
            </Pressable>
          ) : null}
        </View>

        {schema.description ? (
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
            {schema.description}
          </Text>
        ) : null}

        {control}

        {fieldErrors.map((msg, idx) => (
          <View
            key={idx}
            style={{
              flexDirection: 'row',
              alignItems: 'flex-start',
              gap: 5,
              padding: spacing.xs + 2,
              borderRadius: radius.xs,
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <Icon name="alert" size={12} color={colors.danger} />
            <Text style={[typography.caption, { color: colors.danger, flex: 1, fontSize: 11.5 }]}>
              {msg}
            </Text>
          </View>
        ))}

        {renderMagicPicker(fieldKey, widget)}
      </View>
    );
  };

  const renderContent = () => {
    if (!stepId || (!isTrigger && !stepObj)) {
      return (
        <View
          style={{
            padding: spacing.xl,
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              width: 44,
              height: 44,
              borderRadius: radius.md,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name="settings" size={20} color={colors.accent} />
          </View>
          <Text style={[typography.headline, { color: colors.text, textAlign: 'center' }]}>
            Select a Trigger or Step
          </Text>
          <Text
            style={[
              typography.subhead,
              { color: colors.textMuted, textAlign: 'center', maxWidth: 280 },
            ]}
          >
            Tap any card on the canvas to configure schema-driven inputs, insert Magic Variables, or
            inspect its YAML+Markdown block definition.
          </Text>
        </View>
      );
    }

    const outputsList = Object.entries(block?.outputs ?? {});
    const totalStepCount = flattenFlowSteps(spec.steps).length;

    return (
      <View style={{ padding: spacing.lg, gap: spacing.md }}>
        {/* Block Header */}
        <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm + 2 }}>
          <View
            style={{
              width: 38,
              height: 38,
              borderRadius: radius.sm + 2,
              backgroundColor: `${catColor}22`,
              borderWidth: 1,
              borderColor: `${catColor}55`,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
            }}
          >
            <Icon
              name={resolveCategoryIcon(block?.icon, cat)}
              size={18}
              color={catColor}
            />
          </View>
          <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
            {isTrigger || isReadOnly ? (
              <Text style={[typography.headline, { color: colors.text }]}>
                {isTrigger ? block?.name ?? spec.trigger.use : stepObj?.name ?? ''}
              </Text>
            ) : (
              <BridgeTextInput
                value={stepObj?.name ?? ''}
                onChangeText={(txt) => {
                  if (stepObj) onUpdateStep(stepObj.id, { name: txt });
                }}
                placeholder="Step display name"
                placeholderTextColor={colors.textMuted}
                style={[
                  typography.headline,
                  {
                    color: colors.text,
                    backgroundColor: colors.canvas,
                    borderWidth: 1,
                    borderColor: colors.border,
                    borderRadius: radius.sm,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 6,
                    minHeight: 36,
                  },
                ]}
              />
            )}
            <Text style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
              {blockId}
              {!isTrigger && stepObj ? ` · id: ${stepObj.id}` : ' · trigger'}
              {block?.version ? ` · v${block.version}` : ''}
            </Text>
          </View>
        </View>

        {block?.description ? (
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            {block.description}
          </Text>
        ) : null}

        {/* Metadata Badges */}
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
          <Badge label={runtimeMeta.label} tone={runtimeMeta.tone} />
          <Badge label={sideEffectMeta.label} tone={sideEffectMeta.tone} />
          {block?.dry_run?.mode ? (
            <Badge label={`dry_run: ${block.dry_run.mode}`} tone="muted" mono />
          ) : null}
          {isReadOnly ? <Badge label="Read-only" tone="muted" icon="lock" /> : null}
        </View>

        {/* Step-level Validation Issues */}
        {validationIssues.filter((i) => !i.field).length > 0 ? (
          <View
            style={{
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
              gap: 4,
            }}
          >
            {validationIssues
              .filter((i) => !i.field)
              .map((issue, idx) => (
                <View key={idx} style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                  <Icon name="alert" size={13} color={colors.danger} />
                  <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>
                    {issue.message}
                  </Text>
                </View>
              ))}
          </View>
        ) : null}

        {/* Schema-Driven Input Groups */}
        {groupedFields.length === 0 ? (
          <View
            style={{
              padding: spacing.md,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              backgroundColor: colors.surfaceMuted,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              This block takes no configurable inputs.
            </Text>
          </View>
        ) : (
          groupedFields.map(([groupName, fields]) => (
            <View key={groupName} style={{ gap: spacing.sm + 2 }}>
              <Text
                style={[
                  typography.sectionTitle,
                  { color: colors.textMuted, fontSize: 11, marginTop: spacing.xs },
                ]}
              >
                {groupName}
              </Text>
              {fields.map(({ key, schema }) => renderFieldControl(key, schema))}
            </View>
          ))
        )}

        {/* Declared Outputs */}
        {outputsList.length > 0 ? (
          <View
            style={{
              gap: spacing.xs + 2,
              paddingTop: spacing.md,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
              Declared Outputs ({outputsList.length})
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {outputsList.map(([outKey, outSpec]) => (
                <View
                  key={outKey}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 4,
                    paddingHorizontal: 8,
                    paddingVertical: 4,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  }}
                >
                  <Text style={[typography.mono, { fontSize: 11, color: colors.accent }]}>
                    {isTrigger ? `trigger.${outKey}` : `${stepObj?.id ?? 'step'}.${outKey}`}
                  </Text>
                  <Text style={[typography.mono, { fontSize: 10, color: colors.textMuted }]}>
                    :{outSpec.type}
                  </Text>
                </View>
              ))}
            </View>
          </View>
        ) : null}

        {/* Dry-Run Policy Box */}
        {block?.dry_run ? (
          <View
            style={{
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceMuted,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              gap: 3,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
              <Icon name="shield" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                Dry-Run Policy ({block.dry_run.mode})
              </Text>
            </View>
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              {block.dry_run.summary_template}
            </Text>
          </View>
        ) : null}

        {/* Footer Actions: View/Edit YAML+MD + Delete Step */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
            paddingTop: spacing.md,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          {block ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`View or edit YAML and Markdown for ${block.name}`}
              onPress={() => onOpenBlockYaml(block)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              })}
            >
              <Icon name="file" size={13} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                View / Edit YAML+MD
              </Text>
            </Pressable>
          ) : (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {totalStepCount} step(s) in flow
            </Text>
          )}

          {!isTrigger && !isReadOnly && stepObj ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Delete step ${stepObj.name}`}
              onPress={() => {
                selectionHaptic();
                onDeleteStep(stepObj.id);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                backgroundColor: pressed ? colors.dangerSoft : colors.dangerSoft,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon name="trash" size={13} color={colors.danger} />
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                Delete Step
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>
    );
  };

  if (inline) {
    return (
      <ScrollView
        style={{ flex: 1, backgroundColor: colors.surface }}
        contentContainerStyle={{ paddingBottom: spacing.xl }}
        keyboardShouldPersistTaps="handled"
      >
        {renderContent()}
      </ScrollView>
    );
  }

  return (
    <Modal
      visible={visible}
      transparent
      animationType="slide"
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Dismiss configuration sheet"
          onPress={onClose}
          style={{ flex: 1 }}
        />
        <View
          style={{
            maxHeight: '88%',
            backgroundColor: colors.surface,
            borderTopLeftRadius: radius.lg,
            borderTopRightRadius: radius.lg,
            borderTopWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          {/* Sheet Grabber */}
          <View style={{ alignItems: 'center', paddingTop: spacing.sm }}>
            <View
              style={{
                width: 38,
                height: 4,
                borderRadius: 2,
                backgroundColor: colors.neutralBorder,
              }}
            />
          </View>

          {/* Sheet Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2, flex: 1 }}>
              <Icon name="settings" size={16} color={colors.accent} />
              <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                {isTrigger ? 'Trigger Configuration' : 'Step Configuration'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Done"
              onPress={onClose}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET - 8,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: pressed ? 0.82 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Done
              </Text>
            </Pressable>
          </View>

          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{ paddingBottom: spacing.xxl }}
          >
            {renderContent()}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
