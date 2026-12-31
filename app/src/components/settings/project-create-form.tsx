import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  Text,
  View,
} from 'react-native';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  GithubLicenseOption,
  Project,
  ToolchainPreset,
  UpsertProjectInput,
} from '@/types/bridge';

import { TOOLCHAIN_PRESETS } from './project-toolchains-card';
import { SettingsSectionCard } from './settings-primitives';

const FALLBACK_GITIGNORE_TEMPLATES = [
  'Rust',
  'Node',
  'Python',
  'Swift',
  'Go',
  'Java',
  'C++',
];

const FALLBACK_LICENSES: GithubLicenseOption[] = [
  { key: 'mit', name: 'MIT' },
  { key: 'apache-2.0', name: 'Apache 2.0' },
  { key: 'gpl-3.0', name: 'GPL 3.0' },
  { key: 'bsd-3-clause', name: 'BSD 3-Clause' },
];

function slugifyProjectName(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48);
}

function guessDefaultOwner(projects: Project[]): string {
  for (const p of projects) {
    const repo = p.repo?.trim() ?? '';
    const match = /^([a-zA-Z0-9._-]+)\/[a-zA-Z0-9._-]+$/.exec(repo);
    if (match?.[1]) return match[1];
  }
  return '';
}

function SelectPill({
  label,
  selected,
  disabled,
  onPress,
}: {
  label: string;
  selected: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: selected ? colors.accentBorder : colors.border,
        backgroundColor: selected
          ? colors.accentSoft
          : pressed
            ? colors.surfaceRaised
            : colors.canvas,
        opacity: disabled ? 0.5 : 1,
      })}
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
        {label}
      </Text>
    </Pressable>
  );
}

export function ProjectCreateForm({
  onBack,
  onCreated,
}: {
  onBack: () => void;
  onCreated: (project: Project) => void;
}) {
  const { colors } = useAppTheme();
  const {
    projects,
    caller,
    upsertProject,
    updateProjectDispatchSettings,
    getGithubRepoOptions,
    createProjectWithGithubRepo,
    selectProject,
  } = useBridgeStore();

  const isAdmin = caller?.role === 'admin';
  const defaultOwner = useMemo(() => guessDefaultOwner(projects), [projects]);

  const [createGithubRepo, setCreateGithubRepo] = useState(false);
  const [name, setName] = useState('');
  const [slug, setSlug] = useState('');
  const [slugTouched, setSlugTouched] = useState(false);
  const [goal, setGoal] = useState('');
  const [defaultBranch, setDefaultBranch] = useState('main');

  // Existing-repo / local project fields
  const [existingRepo, setExistingRepo] = useState('');
  const [codepathsText, setCodepathsText] = useState('');
  const [conventions, setConventions] = useState('');
  const [discordChannelId, setDiscordChannelId] = useState('');

  // GitHub repo provisioning fields
  const [ghOwner, setGhOwner] = useState(defaultOwner);
  const [ghRepoName, setGhRepoName] = useState('');
  const [ghRepoNameTouched, setGhRepoNameTouched] = useState(false);
  const [visibility, setVisibility] = useState<'private' | 'public'>('private');
  const [addReadme, setAddReadme] = useState(true);
  const [cloneLocally, setCloneLocally] = useState(true);
  const [gitignore, setGitignore] = useState<string>('');
  const [license, setLicense] = useState<string>('');
  const [gitignoreOptions, setGitignoreOptions] = useState<string[]>(FALLBACK_GITIGNORE_TEMPLATES);
  const [licenseOptions, setLicenseOptions] = useState<GithubLicenseOption[]>(FALLBACK_LICENSES);
  const [loadingOptions, setLoadingOptions] = useState(false);
  const [selectedToolchains, setSelectedToolchains] = useState<ToolchainPreset[]>([]);
  const [toolchainsTouched, setToolchainsTouched] = useState(false);

  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!createGithubRepo) return;
    let active = true;
    setLoadingOptions(true);
    void getGithubRepoOptions()
      .then((res) => {
        if (!active) return;
        if (res.gitignore_templates?.length) {
          setGitignoreOptions(res.gitignore_templates);
        }
        if (res.licenses?.length) {
          setLicenseOptions(res.licenses);
        }
      })
      .catch(() => {
        // Keep clean fallback template options when Hub endpoint is not yet live.
      })
      .finally(() => {
        if (active) setLoadingOptions(false);
      });
    return () => {
      active = false;
    };
  }, [createGithubRepo, getGithubRepoOptions]);

  useEffect(() => {
    if (toolchainsTouched || !gitignore) return;
    const lower = gitignore.toLowerCase();
    const mapped: ToolchainPreset | null =
      lower === 'rust'
        ? 'rust'
        : lower === 'node'
          ? 'node'
          : lower === 'python'
            ? 'python'
            : lower === 'swift'
              ? 'swift_ios'
              : lower === 'go'
                ? 'go'
                : null;
    if (mapped) {
      setSelectedToolchains([mapped]);
    }
  }, [gitignore, toolchainsTouched]);

  const toggleCreateToolchain = (preset: ToolchainPreset) => {
    setToolchainsTouched(true);
    setSelectedToolchains((prev) =>
      prev.includes(preset)
        ? prev.filter((item) => item !== preset)
        : TOOLCHAIN_PRESETS.map((t) => t.id).filter(
            (id) => id === preset || prev.includes(id),
          ),
    );
  };

  const handleNameChange = (next: string) => {
    setName(next);
    const derived = slugifyProjectName(next);
    if (!slugTouched) setSlug(derived);
    if (!ghRepoNameTouched) setGhRepoName(derived);
  };

  const handleRepoNameChange = (next: string) => {
    setGhRepoNameTouched(true);
    setGhRepoName(next);
    if (!slugTouched) setSlug(slugifyProjectName(next));
    if (!name.trim()) setName(next);
  };

  const resolvedSlug = (slug.trim() || slugifyProjectName(createGithubRepo ? ghRepoName || name : name)).toLowerCase();
  const resolvedProjectName = name.trim() || ghRepoName.trim() || resolvedSlug;

  const canSubmit = createGithubRepo
    ? isAdmin && Boolean(ghOwner.trim() && ghRepoName.trim() && resolvedSlug) && !submitting
    : Boolean(resolvedProjectName && resolvedSlug) && !submitting;

  const handleSubmit = async () => {
    if (!canSubmit) return;
    setError(null);
    setSubmitting(true);
    try {
      if (createGithubRepo) {
        const singleLineDescription = goal
          .trim()
          .replace(/[\r\n\t]+/g, ' ')
          .replace(/\s{2,}/g, ' ')
          .slice(0, 350);
        const res = await createProjectWithGithubRepo({
          owner: ghOwner.trim(),
          name: ghRepoName.trim(),
          visibility,
          description: singleLineDescription || undefined,
          add_readme: addReadme,
          gitignore: gitignore || undefined,
          license: license || undefined,
          clone: cloneLocally,
          slug: resolvedSlug,
          project_name: resolvedProjectName,
          goal: goal.trim() || undefined,
          default_branch: defaultBranch.trim() || 'main',
        });
        if (isAdmin && selectedToolchains.length > 0) {
          await updateProjectDispatchSettings(res.project.slug, {
            toolchains: selectedToolchains,
          }).catch(() => {});
        }
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
        }
        await selectProject(res.project.slug).catch(() => {});
        onCreated(res.project);
      } else {
        const codepaths = codepathsText
          .split(/[\n,]+/)
          .map((s) => s.trim())
          .filter(Boolean);
        const payload: UpsertProjectInput = {
          slug: resolvedSlug,
          name: resolvedProjectName,
          goal: goal.trim(),
          conventions: conventions.trim(),
          discord_channel_id: discordChannelId.trim() || null,
        };
        if (isAdmin) {
          if (existingRepo.trim()) {
            payload.repo = existingRepo.trim();
          }
          if (defaultBranch.trim()) {
            payload.default_branch = defaultBranch.trim();
          }
          if (codepaths.length > 0) {
            payload.codepaths = codepaths;
          }
        }
        const created = await upsertProject(payload);
        if (isAdmin && selectedToolchains.length > 0) {
          await updateProjectDispatchSettings(created.slug, {
            toolchains: selectedToolchains,
          }).catch(() => {});
        }
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
        }
        await selectProject(created.slug).catch(() => {});
        onCreated(created);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create project');
    } finally {
      setSubmitting(false);
    }
  };

  const inputStyle = {
    minHeight: 42,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

  return (
    <View style={{ gap: spacing.md }}>
      {/* Submenu Back Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Back to Projects"
          onPress={onBack}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            minHeight: MIN_TOUCH_TARGET,
            paddingRight: spacing.md,
            opacity: pressed ? 0.7 : 1,
          })}
        >
          <Icon name="chevron-left" size={18} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.accent }]}>Projects</Text>
        </Pressable>
        <Badge label="New Project" tone="accent" icon="plus" />
      </View>

      {/* GitHub Repo Creation Toggle Card */}
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.md,
          }}
        >
          <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Icon name="code-branch" size={15} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.text }]}>
                Create a new GitHub repository
              </Text>
            </View>
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              {isAdmin
                ? 'Provision a public or private repo via gh with README, .gitignore, license, and optional local clone.'
                : 'Admin role required to provision new GitHub repositories.'}
            </Text>
          </View>
          <BridgeSwitch
            value={createGithubRepo}
            disabled={!isAdmin || submitting}
            onValueChange={(next) => {
              if (Platform.OS !== 'web') {
                void Haptics.selectionAsync().catch(() => {});
              }
              setCreateGithubRepo(next);
              setError(null);
            }}
          />
        </View>
      </SettingsSectionCard>

      {/* GitHub Provisioning Fields */}
      {createGithubRepo ? (
        <SettingsSectionCard>
          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              GitHub Repository
            </Text>
            {ghOwner.trim() && ghRepoName.trim() ? (
              <Text style={[typography.mono, { color: colors.accent, fontSize: 12 }]}>
                {`github.com/${ghOwner.trim()}/${ghRepoName.trim()}`}
              </Text>
            ) : null}
          </View>

          <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
            <View style={{ flex: 1, minWidth: 140, gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Owner / Org *
              </Text>
              <BridgeTextInput
                value={ghOwner}
                onChangeText={setGhOwner}
                placeholder="acme"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                editable={!submitting}
                style={[typography.body, inputStyle]}
              />
            </View>
            <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Repository Name *
              </Text>
              <BridgeTextInput
                value={ghRepoName}
                onChangeText={handleRepoNameChange}
                placeholder="my-awesome-app"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                editable={!submitting}
                style={[typography.body, inputStyle]}
              />
            </View>
          </View>

          {/* Visibility Segmented Control */}
          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Visibility
            </Text>
            <View
              style={{
                flexDirection: 'row',
                backgroundColor: colors.canvas,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                padding: 3,
                gap: 4,
              }}
            >
              {(['private', 'public'] as const).map((vis) => {
                const active = visibility === vis;
                return (
                  <Pressable
                    key={vis}
                    accessibilityRole="radio"
                    accessibilityState={{ checked: active }}
                    disabled={submitting}
                    onPress={() => setVisibility(vis)}
                    style={{
                      flex: 1,
                      minHeight: 36,
                      borderRadius: radius.sm,
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      backgroundColor: active ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : 'transparent',
                    }}
                  >
                    <Icon
                      name={vis === 'private' ? 'lock' : 'external-link'}
                      size={14}
                      color={active ? colors.accent : colors.textMuted}
                    />
                    <Text
                      style={[
                        typography.subhead,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '500',
                        },
                      ]}
                    >
                      {vis === 'private' ? 'Private' : 'Public'}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          </View>

          {/* README & Local Clone Toggles */}
          <View
            style={{
              gap: spacing.sm,
              paddingTop: spacing.xs,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.md,
              }}
            >
              <View style={{ flex: 1 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Initialize with README.md
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Adds a starter README on the default branch
                </Text>
              </View>
              <BridgeSwitch
                value={addReadme}
                disabled={submitting}
                onValueChange={setAddReadme}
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
              <View style={{ flex: 1 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Clone locally to workspace
                </Text>
                <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                  {`~/Projects/${resolvedSlug || '<slug>'}`}
                </Text>
              </View>
              <BridgeSwitch
                value={cloneLocally}
                disabled={submitting}
                onValueChange={setCloneLocally}
              />
            </View>
          </View>

          {/* .gitignore Template Picker */}
          <View style={{ gap: 6 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                .gitignore template
              </Text>
              {loadingOptions ? <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Loading options" /> : null}
            </View>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              <SelectPill
                label="None"
                selected={gitignore === ''}
                disabled={submitting}
                onPress={() => setGitignore('')}
              />
              {gitignoreOptions.map((tpl) => (
                <SelectPill
                  key={tpl}
                  label={tpl}
                  selected={gitignore === tpl}
                  disabled={submitting}
                  onPress={() => setGitignore(tpl)}
                />
              ))}
            </View>
          </View>

          {/* License Picker */}
          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              License
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              <SelectPill
                label="None"
                selected={license === ''}
                disabled={submitting}
                onPress={() => setLicense('')}
              />
              {licenseOptions.map((lic) => (
                <SelectPill
                  key={lic.key}
                  label={lic.name}
                  selected={license === lic.key}
                  disabled={submitting}
                  onPress={() => setLicense(lic.key)}
                />
              ))}
            </View>
          </View>
        </SettingsSectionCard>
      ) : null}

      {/* Bridge Project Metadata */}
      <SettingsSectionCard>
        <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
          Bridge Project Metadata
        </Text>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Project Name *
            </Text>
            <BridgeTextInput
              value={name}
              onChangeText={handleNameChange}
              placeholder="e.g. Atlas"
              placeholderTextColor={colors.textMuted}
              editable={!submitting}
              style={[typography.body, inputStyle]}
            />
          </View>
          <View style={{ flex: 1, minWidth: 140, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Slug *
            </Text>
            <BridgeTextInput
              value={slug}
              onChangeText={(next) => {
                setSlugTouched(true);
                setSlug(next.toLowerCase().replace(/[^a-z0-9_-]/g, ''));
              }}
              placeholder="atlas"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!submitting}
              style={[typography.mono, inputStyle]}
            />
          </View>
        </View>

        <View style={{ gap: 5 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Goal / Description
          </Text>
          <BridgeTextInput
            value={goal}
            onChangeText={setGoal}
            placeholder="What is this project building?"
            placeholderTextColor={colors.textMuted}
            multiline
            editable={!submitting}
            style={[typography.body, inputStyle, { minHeight: 68, textAlignVertical: 'top' }]}
          />
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          {!createGithubRepo ? (
            <View style={{ flex: 2, minWidth: 180, gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                {isAdmin ? 'GitHub Repo (optional)' : 'GitHub Repo (Admin only)'}
              </Text>
              <BridgeTextInput
                value={existingRepo}
                onChangeText={setExistingRepo}
                placeholder={isAdmin ? 'owner/repo' : 'Admin required to link repo'}
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                editable={isAdmin && !submitting}
                style={[
                  typography.mono,
                  inputStyle,
                  !isAdmin
                    ? { backgroundColor: colors.surfaceMuted, color: colors.textSecondary, opacity: 0.78 }
                    : undefined,
                ]}
              />
            </View>
          ) : null}
          <View style={{ flex: 1, minWidth: 120, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'Default Branch' : 'Default Branch (Admin only)'}
            </Text>
            <BridgeTextInput
              value={defaultBranch}
              onChangeText={setDefaultBranch}
              placeholder="main"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={isAdmin && !submitting}
              style={[
                typography.mono,
                inputStyle,
                !isAdmin
                  ? { backgroundColor: colors.surfaceMuted, color: colors.textSecondary, opacity: 0.78 }
                  : undefined,
              ]}
            />
          </View>
        </View>

        {!createGithubRepo ? (
          <>
            <View style={{ gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                {isAdmin ? 'Local Codepaths (one per line)' : 'Local Codepaths (Admin only)'}
              </Text>
              <BridgeTextInput
                value={codepathsText}
                onChangeText={setCodepathsText}
                placeholder={isAdmin ? '~/Projects/atlas' : 'Admin required to configure codepaths'}
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                multiline
                editable={isAdmin && !submitting}
                style={[
                  typography.mono,
                  inputStyle,
                  { minHeight: 58, textAlignVertical: 'top' },
                  !isAdmin
                    ? { backgroundColor: colors.surfaceMuted, color: colors.textSecondary, opacity: 0.78 }
                    : undefined,
                ]}
              />
            </View>

            <View style={{ gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Engineering Conventions
              </Text>
              <BridgeTextInput
                value={conventions}
                onChangeText={setConventions}
                placeholder="Languages, linters, test rules, branch naming…"
                placeholderTextColor={colors.textMuted}
                multiline
                editable={!submitting}
                style={[typography.body, inputStyle, { minHeight: 64, textAlignVertical: 'top' }]}
              />
            </View>

            <View style={{ gap: 5 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Discord Channel ID (optional)
              </Text>
              <BridgeTextInput
                value={discordChannelId}
                onChangeText={setDiscordChannelId}
                placeholder="123456789012345678"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                editable={!submitting}
                style={[typography.mono, inputStyle]}
              />
            </View>
          </>
        ) : null}

        {isAdmin ? (
          <View style={{ gap: 6 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Toolchains (optional · defaults to Auto-detect)
              </Text>
              {selectedToolchains.length > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={submitting}
                  onPress={() => {
                    setToolchainsTouched(true);
                    setSelectedToolchains([]);
                  }}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    Auto-detect
                  </Text>
                </Pressable>
              ) : null}
            </View>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {TOOLCHAIN_PRESETS.map((preset) => (
                <SelectPill
                  key={preset.id}
                  label={preset.label}
                  selected={selectedToolchains.includes(preset.id)}
                  disabled={submitting}
                  onPress={() => toggleCreateToolchain(preset.id)}
                />
              ))}
            </View>
          </View>
        ) : null}

        {error ? (
          <View
            style={{
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <Text style={[typography.caption, { color: colors.danger }]}>{error}</Text>
          </View>
        ) : null}

        <View style={{ flexDirection: 'row', gap: spacing.sm, justifyContent: 'flex-end' }}>
          <Pressable
            accessibilityRole="button"
            disabled={submitting}
            onPress={onBack}
            style={({ pressed }) => ({
              minHeight: 42,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.md,
              justifyContent: 'center',
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: submitting ? 0.5 : pressed ? 0.8 : 1,
            })}
          >
            <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
              Cancel
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            disabled={!canSubmit}
            onPress={() => void handleSubmit()}
            style={({ pressed }) => ({
              minHeight: 42,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.md,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 8,
              backgroundColor: colors.accent,
              opacity: !canSubmit ? 0.45 : pressed ? 0.82 : 1,
            })}
          >
            {submitting ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Creating project" />
            ) : (
              <Icon name={createGithubRepo ? 'code-branch' : 'plus'} size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
              {createGithubRepo ? 'Create Repo & Project' : 'Create Project'}
            </Text>
          </Pressable>
        </View>
      </SettingsSectionCard>
    </View>
  );
}
