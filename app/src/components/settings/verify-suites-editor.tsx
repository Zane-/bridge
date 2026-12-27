import * as Haptics from 'expo-haptics';
import React, { useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  Switch,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { VerifySuite } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

const SUITE_NAME_RE = /^[a-z0-9_-]{1,32}$/;

const PRESET_SUITES: VerifySuite[] = [
  {
    name: 'rust',
    command: ['cargo', 'test', '--workspace'],
    timeout_secs: 1800,
    required: true,
    env: {},
    link_paths: [],
  },
  {
    name: 'clippy',
    command: ['cargo', 'clippy', '--workspace', '--all-targets', '--', '-D', 'warnings'],
    timeout_secs: 900,
    required: true,
    env: {},
    link_paths: [],
  },
  {
    name: 'app-typecheck',
    // Calls tsc directly so a commit can't redefine the check in package.json.
    command: ['node', 'app/node_modules/typescript/bin/tsc', '--noEmit', '--pretty', 'false', '-p', 'app'],
    timeout_secs: 600,
    required: true,
    env: {},
    link_paths: [],
    paths: ['app/**'],
    npm_dirs: ['app'],
  },
];

/**
 * Splits a command string into argv tokens (no shell execution — supports basic single/double quotes).
 */
export function parseCommandArgv(input: string): string[] {
  const args: string[] = [];
  let current = '';
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i]!;
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        current += ch;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (current.length > 0) {
        args.push(current);
        current = '';
      }
    } else {
      current += ch;
    }
  }
  if (current.length > 0) args.push(current);
  return args;
}

export function VerifySuitesEditor({
  suites,
  isAdmin,
  saving,
  onSaveSuites,
}: {
  suites: VerifySuite[];
  isAdmin: boolean;
  saving: boolean;
  onSaveSuites: (next: VerifySuite[] | null) => Promise<boolean>;
}) {
  const { colors } = useAppTheme();
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState('');
  const [commandText, setCommandText] = useState('');
  const [timeoutText, setTimeoutText] = useState('900');
  const [linkPathsText, setLinkPathsText] = useState('');
  const [required, setRequired] = useState(true);
  const [formError, setFormError] = useState<string | null>(null);

  const existingNames = useMemo(
    () => new Set(suites.map((s) => s.name.toLowerCase())),
    [suites],
  );

  const availablePresets = useMemo(
    () => PRESET_SUITES.filter((p) => !existingNames.has(p.name)),
    [existingNames],
  );

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const handleAddPreset = async (preset: VerifySuite) => {
    if (!isAdmin || saving || suites.length >= 8) return;
    triggerHaptic();
    await onSaveSuites([...suites, preset]);
  };

  const handleToggleRequired = async (suiteName: string) => {
    if (!isAdmin || saving) return;
    triggerHaptic();
    const next = suites.map((s) =>
      s.name === suiteName ? { ...s, required: !s.required } : s,
    );
    await onSaveSuites(next);
  };

  const handleRemoveSuite = async (suiteName: string) => {
    if (!isAdmin || saving) return;
    triggerHaptic();
    const next = suites.filter((s) => s.name !== suiteName);
    await onSaveSuites(next.length > 0 ? next : null);
  };

  const handleAddCustom = async () => {
    if (!isAdmin || saving) return;
    const cleanName = name.trim().toLowerCase();
    if (!SUITE_NAME_RE.test(cleanName)) {
      setFormError('Suite name must be 1–32 chars matching a-z, 0-9, -, or _.');
      return;
    }
    if (existingNames.has(cleanName)) {
      setFormError(`A suite named "${cleanName}" already exists.`);
      return;
    }
    const argv = parseCommandArgv(commandText.trim());
    if (argv.length === 0) {
      setFormError('Enter a program and arguments (e.g. cargo test --workspace).');
      return;
    }
    const trimmedTimeout = timeoutText.trim();
    let timeoutSecs: number | null = null;
    if (trimmedTimeout) {
      const parsed = Number(trimmedTimeout);
      if (!Number.isInteger(parsed) || parsed < 1 || parsed > 3600) {
        setFormError('Timeout must be an integer between 1 and 3600 seconds.');
        return;
      }
      timeoutSecs = parsed;
    }
    const linkPaths = linkPathsText
      .split(',')
      .map((p) => p.trim())
      .filter(Boolean);
    for (const lp of linkPaths) {
      if (lp.startsWith('/') || lp.includes('\\') || lp.split('/').some((seg) => seg === '.' || seg === '..' || !seg)) {
        setFormError(`Invalid link path "${lp}" — use a relative path like app/node_modules.`);
        return;
      }
    }

    setFormError(null);
    triggerHaptic();
    const nextSuite: VerifySuite = {
      name: cleanName,
      command: argv,
      timeout_secs: timeoutSecs,
      required,
      env: {},
      link_paths: linkPaths,
    };
    const saved = await onSaveSuites([...suites, nextSuite]);
    if (saved) {
      setName('');
      setCommandText('');
      setTimeoutText('900');
      setLinkPathsText('');
      setRequired(true);
      setAdding(false);
    }
  };

  const inputStyle = {
    minHeight: 38,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: 7,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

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
          <Icon name="shield" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>
            Hub Verification Suites
          </Text>
        </View>
        {saving ? (
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Saving verify suites" />
        ) : suites.length > 0 ? (
          <Badge label={`${suites.length} configured`} tone="success" icon="check" />
        ) : (
          <Badge label="Inactive" tone="muted" />
        )}
      </View>

      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        Admin-defined check suites executed by the Hub on exact commit SHAs in throwaway worktrees with cleared secrets. When configured, required suites must pass on the PR head before auto-merge.
      </Text>

      {/* Existing configured suites */}
      {suites.length > 0 ? (
        <View style={{ gap: spacing.xs }}>
          {suites.map((suite) => (
            <View
              key={suite.name}
              style={{
                backgroundColor: colors.surfaceRaised,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                padding: spacing.sm,
                gap: 6,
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
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                  <Text style={[typography.mono, { color: colors.text, fontWeight: '700', fontSize: 13 }]}>
                    {suite.name}
                  </Text>
                  <Badge
                    label={suite.required ? 'Required' : 'Advisory'}
                    tone={suite.required ? 'accent' : 'muted'}
                  />
                  {suite.timeout_secs ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {`${suite.timeout_secs}s timeout`}
                    </Text>
                  ) : null}
                </View>

                {isAdmin ? (
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                    <Pressable
                      accessibilityRole="button"
                      disabled={saving}
                      onPress={() => void handleToggleRequired(suite.name)}
                      style={({ pressed }) => ({
                        paddingHorizontal: 8,
                        paddingVertical: 4,
                        borderRadius: radius.xs,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.surface,
                        opacity: saving ? 0.5 : pressed ? 0.75 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        {suite.required ? 'Make advisory' : 'Make required'}
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Remove suite ${suite.name}`}
                      disabled={saving}
                      onPress={() => void handleRemoveSuite(suite.name)}
                      style={({ pressed }) => ({
                        padding: 4,
                        opacity: saving ? 0.5 : pressed ? 0.7 : 1,
                      })}
                    >
                      <Icon name="close" size={14} color={colors.danger} />
                    </Pressable>
                  </View>
                ) : null}
              </View>

              <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                {suite.command.join(' ')}
              </Text>

              {suite.paths && suite.paths.length > 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`Only when these change: ${suite.paths.join(', ')}`}
                </Text>
              ) : null}

              {suite.npm_dirs && suite.npm_dirs.length > 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`Hub-cached node_modules: ${suite.npm_dirs.join(', ')}`}
                </Text>
              ) : null}

              {suite.link_paths && suite.link_paths.length > 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`Symlinked from base checkout: ${suite.link_paths.join(', ')}`}
                </Text>
              ) : null}
            </View>
          ))}
        </View>
      ) : null}

      {/* Admin quick-add presets + custom form */}
      {isAdmin && suites.length < 8 ? (
        <View style={{ gap: spacing.sm, paddingTop: 2 }}>
          {availablePresets.length > 0 ? (
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                QUICK ADD PRESET
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {availablePresets.map((preset) => (
                  <Pressable
                    key={preset.name}
                    accessibilityRole="button"
                    disabled={saving}
                    onPress={() => void handleAddPreset(preset)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: saving ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="plus" size={12} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {`${preset.name}: ${preset.command[0]} ${preset.command[1] ?? ''}`.trim()}
                    </Text>
                  </Pressable>
                ))}
              </View>
            </View>
          ) : null}

          {!adding ? (
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => {
                setFormError(null);
                setAdding(true);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                alignSelf: 'flex-start',
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surfaceRaised,
                opacity: saving ? 0.5 : pressed ? 0.78 : 1,
              })}
            >
              <Icon name="plus" size={13} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Add custom suite
              </Text>
            </Pressable>
          ) : (
            <View
              style={{
                backgroundColor: colors.surfaceRaised,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                padding: spacing.md,
                gap: spacing.sm,
              }}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                NEW VERIFICATION SUITE
              </Text>

              <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
                <View style={{ flex: 1, minWidth: 130, gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>Name</Text>
                  <BridgeTextInput
                    value={name}
                    onChangeText={setName}
                    placeholder="e.g. rust or app"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
                <View style={{ width: 120, gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>Timeout (sec)</Text>
                  <BridgeTextInput
                    value={timeoutText}
                    onChangeText={setTimeoutText}
                    placeholder="900"
                    placeholderTextColor={colors.textMuted}
                    keyboardType="number-pad"
                    style={[typography.mono, inputStyle]}
                  />
                </View>
              </View>

              <View style={{ gap: 4 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Command argv (executed directly, no shell)
                </Text>
                <BridgeTextInput
                  value={commandText}
                  onChangeText={setCommandText}
                  placeholder="cargo test --workspace"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  style={[typography.mono, inputStyle]}
                />
              </View>

              <View style={{ gap: 4 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Symlinked paths from base checkout (optional, comma-separated)
                </Text>
                <BridgeTextInput
                  value={linkPathsText}
                  onChangeText={setLinkPathsText}
                  placeholder="e.g. app/node_modules"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  style={[typography.mono, inputStyle]}
                />
              </View>

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.md,
                }}
              >
                <Text
                  style={[
                    typography.caption,
                    { flex: 1, minWidth: 0, color: colors.textSecondary, fontWeight: '600' },
                  ]}
                >
                  Required for auto-merge
                </Text>
                <View style={{ flexShrink: 0 }}>
                  <Switch
                    value={required}
                    onValueChange={setRequired}
                    trackColor={{ false: colors.border, true: colors.accent }}
                  />
                </View>
              </View>

              {formError ? (
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  {formError}
                </Text>
              ) : null}

              <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={saving}
                  onPress={() => {
                    setAdding(false);
                    setFormError(null);
                  }}
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: 7,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surface,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Cancel
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  disabled={saving}
                  onPress={() => void handleAddCustom()}
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: 7,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: saving ? 0.5 : 1,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Save Suite
                  </Text>
                </Pressable>
              </View>
            </View>
          )}
        </View>
      ) : null}
    </SettingsSectionCard>
  );
}
