import * as Haptics from 'expo-haptics';
import React, { useMemo, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
  ToolchainPreset,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

export interface ToolchainPresetMeta {
  id: ToolchainPreset;
  label: string;
  commandsPreview: string;
  description: string;
}

export const TOOLCHAIN_PRESETS: ToolchainPresetMeta[] = [
  {
    id: 'rust',
    label: 'Rust',
    commandsPreview: 'cargo · rustfmt · rustc',
    description: 'Cargo workspaces, tests, and Clippy',
  },
  {
    id: 'node',
    label: 'Node / TS',
    commandsPreview: 'node · npm · npx · pnpm · yarn · tsc',
    description: 'JavaScript, TypeScript, React, and Expo',
  },
  {
    id: 'python',
    label: 'Python',
    commandsPreview: 'python3 · pytest · uv',
    description: 'Python scripts, tests, and tooling',
  },
  {
    id: 'swift_ios',
    label: 'Swift / iOS',
    commandsPreview: 'swift · swiftc · xcodebuild · xcrun simctl · xcodegen · plutil · pod',
    description: 'Native Swift packages, Xcode builds, and Simulator tools',
  },
  {
    id: 'go',
    label: 'Go',
    commandsPreview: 'go · gofmt',
    description: 'Go modules, builds, and tests',
  },
];

export const DEFAULT_FALLBACK_TOOLCHAINS: ToolchainPreset[] = ['rust', 'node', 'python'];

export function toolchainLabel(preset: ToolchainPreset): string {
  return TOOLCHAIN_PRESETS.find((t) => t.id === preset)?.label ?? preset;
}

export function resolveEffectiveToolchains(settings?: ProjectDispatchSettings): {
  active: ToolchainPreset[];
  source: 'custom' | 'toml' | 'auto' | 'default';
  detected: ToolchainPreset[];
} {
  const detected = settings?.local?.detected_toolchains ?? [];
  if (settings?.toolchains != null) {
    return { active: settings.toolchains, source: 'custom', detected };
  }
  if (settings?.local?.toolchains != null) {
    return { active: settings.local.toolchains, source: 'toml', detected };
  }
  if (detected.length > 0) {
    return { active: detected, source: 'auto', detected };
  }
  return { active: DEFAULT_FALLBACK_TOOLCHAINS, source: 'default', detected };
}

export function ProjectToolchainsCard({
  projectName,
  settings,
  isAdmin,
  saving,
  hasVerifySuites,
  onPatch,
}: {
  projectName: string;
  settings?: ProjectDispatchSettings;
  isAdmin: boolean;
  saving: boolean;
  hasVerifySuites: boolean;
  onPatch: (patch: ProjectDispatchSettingsPatch) => Promise<boolean>;
}) {
  const { colors } = useAppTheme();
  const [commandInput, setCommandInput] = useState('');
  const [commandError, setCommandError] = useState<string | null>(null);
  const [showSandboxPolicy, setShowSandboxPolicy] = useState(false);

  const { active, source, detected } = useMemo(
    () => resolveEffectiveToolchains(settings),
    [settings],
  );
  const customCommands = settings?.allowed_commands ?? [];

  const activeSet = useMemo(() => new Set<ToolchainPreset>(active), [active]);
  const hasSwiftIos = activeSet.has('swift_ios');

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const toggleToolchain = (preset: ToolchainPreset) => {
    if (!isAdmin || saving) return;
    triggerHaptic();
    const next = activeSet.has(preset)
      ? active.filter((t) => t !== preset)
      : TOOLCHAIN_PRESETS.map((t) => t.id).filter((id) => id === preset || activeSet.has(id));
    void onPatch({ toolchains: next });
  };

  const handleResetAuto = () => {
    if (!isAdmin || saving) return;
    triggerHaptic();
    void onPatch({ toolchains: null });
  };

  const handleAddCommand = async () => {
    if (!isAdmin || saving) return;
    const trimmed = commandInput.trim();
    if (!trimmed) return;
    if (/[|&;$`<>(){}\n\r'"\\*?~!]/.test(trimmed)) {
      setCommandError('Enter a plain command prefix (no shell pipes, chains, or quotes).');
      return;
    }
    if (customCommands.some((c) => c.toLowerCase() === trimmed.toLowerCase())) {
      setCommandError(`"${trimmed}" is already allowed for ${projectName}.`);
      return;
    }
    setCommandError(null);
    triggerHaptic();
    const saved = await onPatch({ allowed_commands: [...customCommands, trimmed] });
    if (saved) {
      setCommandInput('');
    }
  };

  const handleRemoveCommand = (cmd: string) => {
    if (!isAdmin || saving) return;
    triggerHaptic();
    const next = customCommands.filter((c) => c !== cmd);
    void onPatch({ allowed_commands: next.length > 0 ? next : null });
  };

  const sourceBadge =
    source === 'custom'
      ? { label: 'Custom', tone: 'accent' as const }
      : source === 'auto'
        ? { label: 'Auto-detected', tone: 'success' as const }
        : source === 'toml'
          ? { label: 'toml', tone: 'muted' as const }
          : { label: 'Default', tone: 'muted' as const };

  return (
    <SettingsSectionCard>
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Icon name="terminal" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>
            Toolchains &amp; Commands
          </Text>
        </View>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          {saving ? (
            <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Saving toolchains" />
          ) : (
            <Badge label={sourceBadge.label} tone={sourceBadge.tone} />
          )}
          {isAdmin && source === 'custom' ? (
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={handleResetAuto}
              style={({ pressed }) => ({
                paddingHorizontal: 8,
                paddingVertical: 4,
                borderRadius: radius.xs,
                opacity: saving ? 0.5 : pressed ? 0.7 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                Reset to auto
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>

      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        Choose which language toolchains agents may run in Worktree Edit turns for {projectName}. Blocked safe commands can also be approved once or always from Needs You.
      </Text>

      {detected.length > 0 ? (
        <Text style={[typography.caption, { color: colors.textSecondary }]}>
          {`Detected from repo: ${detected.map(toolchainLabel).join(', ')}`}
        </Text>
      ) : null}

      {/* One-tap Toolchain Template toggles */}
      <View style={{ gap: spacing.xs }}>
        {TOOLCHAIN_PRESETS.map((preset) => {
          const selected = activeSet.has(preset.id);
          return (
            <Pressable
              key={preset.id}
              accessibilityRole="checkbox"
              accessibilityState={{ checked: selected, disabled: !isAdmin || saving }}
              disabled={!isAdmin || saving}
              onPress={() => toggleToolchain(preset.id)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: selected ? colors.accentBorder : colors.borderSubtle,
                backgroundColor: selected
                  ? colors.accentSoft
                  : pressed
                    ? colors.surfaceRaised
                    : colors.canvas,
                opacity: !isAdmin ? 0.78 : saving ? 0.6 : pressed ? 0.85 : 1,
              })}
            >
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <Text
                  style={[
                    typography.subhead,
                    {
                      color: selected ? colors.accent : colors.text,
                      fontWeight: selected ? '700' : '600',
                    },
                  ]}
                >
                  {preset.label}
                </Text>
                <Text
                  numberOfLines={2}
                  style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}
                >
                  {preset.commandsPreview}
                </Text>
              </View>
              <View
                style={{
                  width: 22,
                  height: 22,
                  borderRadius: 11,
                  alignItems: 'center',
                  justifyContent: 'center',
                  borderWidth: 1.5,
                  borderColor: selected ? colors.accent : colors.border,
                  backgroundColor: selected ? colors.accent : 'transparent',
                }}
              >
                {selected ? <Icon name="check" size={12} color={colors.onAccent} /> : null}
              </View>
            </Pressable>
          );
        })}
      </View>

      {hasSwiftIos && !hasVerifySuites ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'flex-start',
            gap: spacing.xs,
            padding: spacing.sm + 2,
            borderRadius: radius.sm,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          }}
        >
          <Icon name="sparkles" size={14} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.textSecondary, flex: 1, lineHeight: 17 }]}>
            Tip: Add an iOS Simulator check in Hub Verification Suites below so full xcodebuild runs execute outside the CLI sandbox.
          </Text>
        </View>
      ) : null}

      {/* Custom allowed commands (including commands granted via "Allow always") */}
      <View
        style={{
          gap: spacing.xs,
          paddingTop: spacing.sm,
          borderTopWidth: 1,
          borderTopColor: colors.borderSubtle,
        }}
      >
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
          Extra allowed commands
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Additional safe command prefixes for this project (also populated when you tap &ldquo;Allow always&rdquo; on a tool card).
        </Text>

        {customCommands.length > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
            {customCommands.map((cmd) => (
              <View
                key={cmd}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingLeft: spacing.sm + 2,
                  paddingRight: isAdmin ? spacing.xs + 2 : spacing.sm + 2,
                  paddingVertical: 5,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                <Text style={[typography.mono, { color: colors.text, fontSize: 12 }]}>{cmd}</Text>
                {isAdmin ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Remove allowed command ${cmd}`}
                    disabled={saving}
                    onPress={() => handleRemoveCommand(cmd)}
                    style={{ padding: 2, opacity: saving ? 0.5 : 1 }}
                  >
                    <Icon name="close" size={12} color={colors.textMuted} />
                  </Pressable>
                ) : null}
              </View>
            ))}
          </View>
        ) : null}

        {isAdmin ? (
          <View style={{ gap: 6, paddingTop: 2 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <BridgeTextInput
                value={commandInput}
                onChangeText={(next) => {
                  setCommandInput(next);
                  if (commandError) setCommandError(null);
                }}
                placeholder="e.g. just, python3 scripts/check.py"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                editable={!saving}
                onSubmitEditing={() => void handleAddCommand()}
                returnKeyType="done"
                style={[
                  typography.mono,
                  {
                    flex: 1,
                    minHeight: 38,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 7,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    color: colors.text,
                  },
                ]}
              />
              <Pressable
                accessibilityRole="button"
                disabled={saving || !commandInput.trim()}
                onPress={() => void handleAddCommand()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 38,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: saving || !commandInput.trim() ? 0.45 : pressed ? 0.82 : 1,
                })}
              >
                <Icon name="plus" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Add
                </Text>
              </Pressable>
            </View>
            {commandError ? (
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                {commandError}
              </Text>
            ) : null}
          </View>
        ) : null}
      </View>

      {/* Collapsible sandbox summary */}
      <View
        style={{
          paddingTop: spacing.xs,
          borderTopWidth: 1,
          borderTopColor: colors.borderSubtle,
          gap: spacing.xs,
        }}
      >
        <Pressable
          accessibilityRole="button"
          onPress={() => setShowSandboxPolicy((prev) => !prev)}
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingVertical: 4,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="lock" size={13} color={colors.textMuted} />
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Core allowed &amp; always-blocked commands
            </Text>
          </View>
          <Icon
            name={showSandboxPolicy ? 'chevron-up' : 'chevron-down'}
            size={14}
            color={colors.textMuted}
          />
        </Pressable>
        {showSandboxPolicy ? (
          <View
            style={{
              backgroundColor: colors.surfaceRaised,
              borderRadius: radius.sm,
              padding: spacing.sm,
              gap: 6,
            }}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}>
              <Text style={{ fontWeight: '700' }}>Always allowed (Worktree Edit): </Text>
              git (feature branches), gh (view/create PRs), rg, ls, find, diff, mkdir, cp, mv, touch, and Bridge MCP tools.
            </Text>
            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}>
              <Text style={{ fontWeight: '700' }}>Always blocked: </Text>
              bash, sh, zsh, cat, curl, wget, rm -rf, launchctl, gh pr merge, pushes to main/master, force-push, xcrun bash/sh/devicectl, and .env / *.token reads.
            </Text>
          </View>
        ) : null}
      </View>
    </SettingsSectionCard>
  );
}
