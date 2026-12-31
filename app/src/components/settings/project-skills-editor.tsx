import React, { useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { SKILL_MCP_TOOLS, SKILL_PROMPT_PRESETS } from '@/lib/agent-prompt-creators';
import {
  formatDraftMarkdown,
  formatSkillActivationMeta,
  formatSkillTurnModeLabel,
  SKILL_ACTIVATION_MODES,
  SKILL_LIMITS,
  SKILL_TURN_MODES,
  type SkillDraft,
} from '@/lib/skill-triggers';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, SkillMode } from '@/types/bridge';

import { AgentPromptCreator, CreatorTabSwitcher, type CreatorTab } from './agent-prompt-creator';
import { SkillChoicePill } from './project-skills-primitives';
import { SettingsSectionCard } from './settings-primitives';

export type SkillEditorTab = 'manual' | 'agent' | 'yaml';

const EDITOR_TABS: readonly CreatorTab<SkillEditorTab>[] = [
  { key: 'manual', label: 'Manual', icon: 'edit' },
  { key: 'agent', label: 'With Agent', icon: 'sparkles' },
  { key: 'yaml', label: 'YAML Preview', icon: 'file' },
];

/** What the editor asks the parent to send when the With Agent tab submits. */
export interface SkillAgentRequest {
  agent: AgentPresence;
  userPrompt: string;
  scope: 'project' | 'hub_global';
  editingSkill: { id: string; name: string } | null;
}

function FieldLabel({ children, hint }: { children: string; hint?: string }) {
  const { colors } = useAppTheme();
  return (
    <View style={{ gap: 2 }}>
      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>{children}</Text>
      {hint ? <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>{hint}</Text> : null}
    </View>
  );
}

export function ProjectSkillEditor({
  draft,
  setDraft,
  saving,
  error,
  canCreateGlobal,
  projectSlug,
  projectName,
  onCancel,
  onSubmit,
  onAskAgent,
}: {
  draft: SkillDraft;
  setDraft: React.Dispatch<React.SetStateAction<SkillDraft>>;
  saving: boolean;
  error: string | null;
  canCreateGlobal: boolean;
  projectSlug: string;
  projectName: string;
  onCancel: () => void;
  onSubmit: () => void;
  /** Posts the agent request; throw to surface an inline error. */
  onAskAgent: (request: SkillAgentRequest) => Promise<void>;
}) {
  const { colors } = useAppTheme();
  const [tab, setTab] = useState<SkillEditorTab>('manual');
  const yamlPreview = useMemo(() => (tab === 'yaml' ? formatDraftMarkdown(draft) : ''), [draft, tab]);

  const inputStyle = {
    minHeight: 40,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };
  const multilineStyle = { minHeight: 72, textAlignVertical: 'top' as const, fontSize: 12.5 };

  const patch = (next: Partial<SkillDraft>) => setDraft((prev) => ({ ...prev, ...next }));
  const toggleMode = (mode: SkillMode) =>
    setDraft((prev) => ({
      ...prev,
      modes: prev.modes.includes(mode) ? prev.modes.filter((m) => m !== mode) : [...prev.modes, mode],
    }));

  const isEditing = Boolean(draft.editingId);
  const isGlobal = draft.scope === 'hub_global';
  const bodyCharCount = Array.from(draft.body).length;
  const title = isEditing
    ? isGlobal
      ? 'Edit Hub-Global Skill'
      : 'Edit Project Skill'
    : isGlobal
      ? 'New Hub-Global Skill'
      : 'New Project Skill';

  const scopePicker =
    !isEditing && canCreateGlobal ? (
      <View style={{ gap: 6 }}>
        <FieldLabel
          hint={
            isGlobal
              ? 'Hub-global defaults apply to every project; each project can disable it locally.'
              : `Only applies to ${projectName}.`
          }
        >
          Scope
        </FieldLabel>
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
          <SkillChoicePill
            label="This Project"
            selected={!isGlobal}
            disabled={saving}
            onPress={() => patch({ scope: 'project' })}
          />
          <SkillChoicePill
            label="Hub Global Default"
            selected={isGlobal}
            disabled={saving}
            onPress={() => patch({ scope: 'hub_global' })}
          />
        </View>
      </View>
    ) : null;

  return (
    <SettingsSectionCard>
      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
        <Text style={[typography.headline, { color: colors.text, flex: 1, minWidth: 140 }]}>{title}</Text>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Close skill editor"
          disabled={saving}
          onPress={onCancel}
        >
          <Icon name="close" size={18} color={colors.textMuted} />
        </Pressable>
      </View>

      {/* Manual / With Agent / YAML preview switcher */}
      <CreatorTabSwitcher tabs={EDITOR_TABS} activeKey={tab} onSelect={setTab} disabled={saving} />

      {tab === 'agent' ? (
        <>
          {scopePicker}
          <AgentPromptCreator
            projectSlug={projectSlug}
            title={isEditing ? 'Refine with an Agent' : 'Create with an Agent'}
            description={
              isEditing
                ? `Describe what to change and the agent will update "${draft.name || 'this skill'}" for you.`
                : isGlobal
                  ? 'Describe the playbook and the agent will draft a Hub-global default skill with triggers and evals.'
                  : `Describe the playbook and the agent will draft a ${projectName} skill with triggers and evals.`
            }
            toolName={isEditing ? SKILL_MCP_TOOLS.update : SKILL_MCP_TOOLS.create}
            presets={SKILL_PROMPT_PRESETS}
            placeholder={
              isEditing
                ? 'e.g. tighten the triggers to only fire on migration files and add two must-not-fire evals…'
                : 'e.g. a runbook for flaky integration tests, triggered by timeout errors in the tests folder…'
            }
            actionLabel={isEditing ? 'Update Skill' : 'Create Skill'}
            resetKey={draft.editingId ?? 'new'}
            onCancel={onCancel}
            onSubmit={(agent, userPrompt) =>
              onAskAgent({
                agent,
                userPrompt,
                scope: isGlobal ? 'hub_global' : 'project',
                editingSkill: draft.editingId ? { id: draft.editingId, name: draft.name || draft.editingId } : null,
              })
            }
          />
        </>
      ) : tab === 'yaml' ? (
        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
            Read-only bridge-skill/v2 SKILL.md generated from this draft — commit it under
            .bridge/skills/&lt;name&gt;/SKILL.md to make it a repo skill.
          </Text>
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
              {yamlPreview}
            </Text>
          </View>
        </View>
      ) : (
        <>
          {scopePicker}

          <View style={{ gap: 5 }}>
            <FieldLabel>Name</FieldLabel>
            <BridgeTextInput
              value={draft.name}
              onChangeText={(name) => patch({ name })}
              placeholder="e.g. release-signing-debug"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!saving}
              style={[typography.mono, inputStyle]}
            />
          </View>

          <View style={{ gap: 5 }}>
            <FieldLabel>Description (optional)</FieldLabel>
            <BridgeTextInput
              value={draft.description}
              onChangeText={(description) => patch({ description })}
              placeholder="When agents should follow this playbook"
              placeholderTextColor={colors.textMuted}
              editable={!saving}
              style={[typography.body, inputStyle]}
            />
          </View>

          <View style={{ gap: 6 }}>
            <FieldLabel hint="Select one or more modes, or leave on All modes.">Turn Modes</FieldLabel>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              <SkillChoicePill
                label="All modes"
                selected={draft.modes.length === 0}
                disabled={saving}
                onPress={() => patch({ modes: [] })}
              />
              {SKILL_TURN_MODES.map((m) => (
                <SkillChoicePill
                  key={m}
                  label={formatSkillTurnModeLabel(m)}
                  selected={draft.modes.includes(m)}
                  disabled={saving}
                  onPress={() => toggleMode(m)}
                />
              ))}
            </View>
          </View>

          <View style={{ gap: 6 }}>
            <FieldLabel hint={formatSkillActivationMeta(draft.activationMode).description}>
              Activation Mode
            </FieldLabel>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {SKILL_ACTIVATION_MODES.map((mode) => (
                <SkillChoicePill
                  key={mode}
                  label={formatSkillActivationMeta(mode).label}
                  selected={draft.activationMode === mode}
                  disabled={saving}
                  onPress={() => patch({ activationMode: mode })}
                />
              ))}
            </View>
          </View>

          {draft.activationMode === 'triggered' ? (
            <View
              style={{
                gap: spacing.sm,
                padding: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                backgroundColor: colors.surfaceMuted,
              }}
            >
              <View style={{ gap: 5 }}>
                <FieldLabel hint="Comma or newline separated globs matched against touched files.">
                  Path globs
                </FieldLabel>
                <BridgeTextInput
                  value={draft.pathsText}
                  onChangeText={(pathsText) => patch({ pathsText })}
                  placeholder="ios/**, **/*.sql"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  editable={!saving}
                  style={[typography.mono, inputStyle]}
                />
              </View>
              <View style={{ gap: 5 }}>
                <FieldLabel hint="Comma separated, case-insensitive substring matches on the turn text.">
                  Keywords
                </FieldLabel>
                <BridgeTextInput
                  value={draft.keywordsText}
                  onChangeText={(keywordsText) => patch({ keywordsText })}
                  placeholder="CodeSign, SQLITE_BUSY"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  editable={!saving}
                  style={[typography.mono, inputStyle]}
                />
              </View>
              <View style={{ gap: 5 }}>
                <FieldLabel hint="One wildcard pattern per line (supports * / .* / .+ / . / ^ / $, e.g. *SQLITE_BUSY* or errSecInternalComponent).">
                  Error patterns
                </FieldLabel>
                <BridgeTextInput
                  value={draft.errorPatternsText}
                  onChangeText={(errorPatternsText) => patch({ errorPatternsText })}
                  placeholder={'*SQLITE_BUSY*\nerrSecInternalComponent'}
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  multiline
                  editable={!saving}
                  style={[typography.mono, inputStyle, multilineStyle]}
                />
              </View>
              <View style={{ gap: 5 }}>
                <FieldLabel hint="One short intent phrase per line; embedded into the skill-only vector index.">
                  Semantic phrases
                </FieldLabel>
                <BridgeTextInput
                  value={draft.semanticText}
                  onChangeText={(semanticText) => patch({ semanticText })}
                  placeholder={'release build failing code signing on device\narchive signing mismatch'}
                  placeholderTextColor={colors.textMuted}
                  multiline
                  editable={!saving}
                  style={[typography.body, inputStyle, multilineStyle]}
                />
              </View>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
                <View style={{ gap: 5, flex: 1, minWidth: 140 }}>
                  <FieldLabel hint="0.25–0.95 · default 0.62">Min similarity</FieldLabel>
                  <BridgeTextInput
                    value={draft.similarityText}
                    onChangeText={(similarityText) => patch({ similarityText })}
                    placeholder="0.62"
                    placeholderTextColor={colors.textMuted}
                    keyboardType="decimal-pad"
                    editable={!saving}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
                <View style={{ gap: 5, flex: 1, minWidth: 140 }}>
                  <FieldLabel hint="0–100 · default 50">Priority</FieldLabel>
                  <BridgeTextInput
                    value={draft.priorityText}
                    onChangeText={(priorityText) => patch({ priorityText })}
                    placeholder="50"
                    placeholderTextColor={colors.textMuted}
                    keyboardType="number-pad"
                    editable={!saving}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
              </View>
            </View>
          ) : null}

          <View style={{ gap: 5 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600', flex: 1 }]}>
                Playbook Body (Markdown)
              </Text>
              <Text
                style={[
                  typography.caption,
                  typography.tabular,
                  { color: bodyCharCount > SKILL_LIMITS.bodyChars ? colors.danger : colors.textMuted },
                ]}
              >
                {`${bodyCharCount.toLocaleString()} / ${SKILL_LIMITS.bodyChars.toLocaleString()}`}
              </Text>
            </View>
            <BridgeTextInput
              value={draft.body}
              onChangeText={(body) => patch({ body })}
              placeholder="Write clear instructions injected into [PROJECT SKILLS]…"
              placeholderTextColor={colors.textMuted}
              multiline
              editable={!saving}
              style={[typography.mono, inputStyle, { minHeight: 140, textAlignVertical: 'top', fontSize: 12.5 }]}
            />
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.md }}>
            <View style={{ flex: 1, minWidth: 160 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>Enabled</Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {isGlobal
                  ? 'Disabling a Hub-global skill turns it off for every project.'
                  : 'Disabled project skills suppress repo and Hub skills of the same name.'}
              </Text>
            </View>
            <BridgeSwitch value={draft.enabled} disabled={saving} onValueChange={(enabled) => patch({ enabled })} />
          </View>
        </>
      )}

      {tab !== 'agent' && error ? (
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

      {tab === 'agent' ? null : (
        <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
          <Pressable
            accessibilityRole="button"
            disabled={saving}
            onPress={onCancel}
            style={({ pressed }) => ({
              minHeight: 38,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              justifyContent: 'center',
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.canvas,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Cancel</Text>
          </Pressable>
          <Pressable
            accessibilityRole="button"
            disabled={saving}
            onPress={onSubmit}
            style={({ pressed }) => ({
              minHeight: 38,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.sm,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              backgroundColor: colors.accent,
              opacity: saving ? 0.55 : pressed ? 0.82 : 1,
            })}
          >
            {saving ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving skill" />
            ) : (
              <Icon name="check" size={14} color={colors.onAccent} />
            )}
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              {isEditing ? 'Save Skill' : isGlobal ? 'Create Hub Skill' : 'Create Skill'}
            </Text>
          </Pressable>
        </View>
      )}
    </SettingsSectionCard>
  );
}
