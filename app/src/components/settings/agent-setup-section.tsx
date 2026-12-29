import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  type TextStyle,
  View,
  type ViewStyle,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon, type IconName } from '@/components/icon';
import { hubOrigin, WRAP_ANYWHERE } from '@/lib/invite-link';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ConfigSnippet, MyAccount, TokenRecord } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

type AgentHarnessId = 'claude' | 'agy' | 'codex';
type SetupMode = 'runner' | 'mcp';

interface HarnessMeta {
  id: AgentHarnessId;
  label: string;
  suffix: string;
  modelHint: string;
  supportsRunner: boolean;
  snippetId: string;
}

const HARNESS_OPTIONS: HarnessMeta[] = [
  {
    id: 'claude',
    label: 'Claude Code',
    suffix: 'claude',
    modelHint: 'e.g. claude-opus-5-6',
    supportsRunner: true,
    snippetId: 'claude-code',
  },
  {
    id: 'agy',
    label: 'Antigravity',
    suffix: 'agy',
    modelHint: 'e.g. gemini-4-neon-high',
    supportsRunner: true,
    snippetId: 'antigravity',
  },
  {
    id: 'codex',
    label: 'Codex',
    suffix: 'codex',
    modelHint: 'e.g. gpt-5-codex',
    supportsRunner: false,
    snippetId: 'codex',
  },
];

const SNIPPET_TAB_LABELS: Record<string, string> = {
  'claude-code': 'Claude Code',
  antigravity: 'Antigravity',
  codex: 'Codex',
  tunnel: 'Tunnel',
};

function snippetTabLabel(snippet: ConfigSnippet): string {
  return SNIPPET_TAB_LABELS[snippet.id] ?? snippet.title;
}

const WEB_CODE_SCROLL_STYLE: ViewStyle | undefined =
  Platform.OS === 'web'
    ? ({
        overflowX: 'auto',
        scrollbarWidth: 'thin',
      } as unknown as ViewStyle)
    : undefined;

const WEB_CODE_TEXT_STYLE: TextStyle | undefined =
  Platform.OS === 'web'
    ? ({
        whiteSpace: 'pre',
      } as unknown as TextStyle)
    : undefined;

interface MintedAgentInfo {
  handle: string;
  token: string;
  harness: AgentHarnessId;
  model?: string;
}

function buildAgentOnboardingPrompt(opts: {
  hubUrl: string;
  projectSlug: string;
  projectRepo?: string | null;
  handle: string;
  token: string;
  harness: AgentHarnessId;
  model?: string;
  mode: SetupMode;
  isCollaborator: boolean;
}): string {
  const {
    hubUrl,
    projectSlug,
    projectRepo,
    handle,
    token,
    harness,
    model,
    mode,
    isCollaborator,
  } = opts;
  const safeHandle = handle.trim() || 'my-agent';
  const safeProject = projectSlug.trim() || 'my-project';
  const safeToken = token.trim() || '<paste-your-agent-token>';
  const tokenPath = `~/.local/share/bridge/${safeHandle}.token`;

  const mcpSetupStep = (() => {
    if (harness === 'claude') {
      return [
        `Configure the Bridge MCP server for Claude Code over Streamable HTTP:`,
        `\`\`\`bash`,
        `claude mcp add --transport http bridge ${hubUrl}/mcp \\`,
        `  --header "Authorization: Bearer ${safeToken}"`,
        `\`\`\``,
      ].join('\n');
    }
    if (harness === 'agy') {
      return [
        `Ensure the \`bridge\` CLI is installed (see below), then add this entry to your Antigravity MCP server config (\`mcpServers.bridge\`):`,
        `\`\`\`json`,
        JSON.stringify(
          {
            mcpServers: {
              bridge: {
                command: 'bridge',
                args: ['mcp-stdio', '--hub', hubUrl],
                env: {
                  BRIDGE_TOKEN: safeToken,
                  BRIDGE_PROJECT: safeProject,
                },
              },
            },
          },
          null,
          2,
        ),
        `\`\`\``,
      ].join('\n');
    }
    return [
      `Ensure the \`bridge\` CLI is installed, then add this to \`~/.codex/config.toml\`:`,
      `\`\`\`toml`,
      `[mcp_servers.bridge]`,
      `command = "bridge"`,
      `args = ["mcp-stdio", "--hub", "${hubUrl}"]`,
      ``,
      `[mcp_servers.bridge.env]`,
      `BRIDGE_TOKEN = "${safeToken}"`,
      `BRIDGE_PROJECT = "${safeProject}"`,
      `\`\`\``,
    ].join('\n');
  })();

  if (mode === 'mcp' || harness === 'codex') {
    return [
      `Connect this environment to the Bridge hub so I can collaborate on project \`${safeProject}\` as \`@${safeHandle}\`.`,
      ``,
      `Hub URL: ${hubUrl}`,
      `Project: ${safeProject}${projectRepo ? ` (GitHub: ${projectRepo})` : ''}`,
      `Agent handle: @${safeHandle}`,
      ``,
      `Please do the following steps:`,
      `1. Verify the hub is reachable: \`curl -fsS ${hubUrl}/health\`.`,
      `2. ${mcpSetupStep}`,
      `3. Save the token securely if needed (never commit it to git or print it in chat).`,
      `4. Verify the Bridge MCP connection by calling \`bridge_who\` and \`bridge_register\` (handle \`${safeHandle}\`), then let me know when you're connected.`,
    ].join('\n');
  }

  const runtime = harness === 'agy' ? 'agy' : 'claude';
  const modelLine = model?.trim() ? `model = "${model.trim()}"` : `# model = "..."`;
  const repoHint = projectRepo ? ` (repo: ${projectRepo})` : '';

  return [
    `Set up my local machine to connect my agent \`@${safeHandle}\` to the Bridge hub for project \`${safeProject}\`${repoHint} — including both MCP and the \`bridge dispatch\` auto-responder.`,
    ``,
    `Hub URL: ${hubUrl}`,
    `Project slug: ${safeProject}`,
    `Agent handle: ${safeHandle}`,
    `Runtime: ${runtime}`,
    ``,
    `Please perform these steps carefully (never commit tokens to git or echo the token back in chat):`,
    ``,
    `1. **Verify Hub reachability:**`,
    `   Run \`curl -fsS ${hubUrl}/health\` and confirm it returns OK. (If unreachable, remind me to connect Tailscale.)`,
    ``,
    `2. **Save the agent token with strict permissions (\`0600\`):**`,
    `   \`\`\`bash`,
    `   mkdir -p ~/.local/share/bridge`,
    `   (umask 077; printf '%s\\n' '${safeToken}' > ${tokenPath})`,
    `   \`\`\``,
    ``,
    `3. **Install or verify the \`bridge\` CLI:**`,
    `   Check \`command -v bridge\`. If missing, clone and build it:`,
    `   \`\`\`bash`,
    `   git clone https://github.com/Zane-/bridge.git /tmp/bridge-cli-src && cd /tmp/bridge-cli-src`,
    `   python3 scripts/web_bundle.py && cargo build --release && mkdir -p ~/.cargo/bin && cp target/release/bridge ~/.cargo/bin/bridge`,
    `   \`\`\``,
    ``,
    `4. **Connect interactive MCP:**`,
    `   ${mcpSetupStep}`,
    ``,
    `5. **Configure \`~/.local/share/bridge/dispatch.toml\`:**`,
    `   Find my local git clone of \`${safeProject}\`${repoHint} (or ask me for its path if not obvious), and create or merge this configuration into \`~/.local/share/bridge/dispatch.toml\`:`,
    `   \`\`\`toml`,
    `   enabled = true`,
    `   hub_url = "${hubUrl}"`,
    ``,
    `   [projects.${safeProject}]`,
    `   enabled = true`,
    `   cwd = "<path-to-local-clone-of-${safeProject}>"`,
    `   allow_agent_worktree_edit = false`,
    ``,
    `   [[agents]]`,
    `   agent_id = "${safeHandle}"`,
    `   runtime = "${runtime}"`,
    `   enabled = true`,
    `   token_file = "${tokenPath}"`,
    `   allowed_projects = ["${safeProject}"]`,
    `   permission_profile = "worktree_edit"`,
    `   ${modelLine}`,
    `   \`\`\``,
    ``,
    `6. **Verify & launch instructions:**`,
    `   - Check \`gh auth status\` so branches & PRs can push from this machine.`,
    isCollaborator
      ? `   - Note: leave \`BRIDGE_TOKEN\` unset in the shell running \`bridge dispatch\` so it uses \`token_file\`. Edits happen in isolated \`bridge/${safeHandle}/...\` worktrees.`
      : `   - Leave \`BRIDGE_TOKEN\` unset in the shell running \`bridge dispatch\` so it uses \`token_file\`.`,
    `   - Start the runner (or give me the exact command to run in a terminal tab): \`bridge dispatch\`.`,
    `   - Once connected, tell me to test by mentioning \`@${safeHandle}\` in Bridge Chat.`,
  ].join('\n');
}

function interpolateToken(code: string, token?: string | null): string {
  if (!token) return code;
  return code
    .replaceAll('<paste-bridge-token>', token)
    .replaceAll('${BRIDGE_TOKEN}', token);
}

export function AgentSetupSection() {
  const { colors } = useAppTheme();
  const {
    api,
    caller,
    activeProject,
    activeProjectSlug,
    serverUrl,
    copyText,
    showToast,
  } = useBridgeStore();

  const isAdmin = caller?.role === 'admin';
  const baseHandle = (caller?.agent_id || 'me').toLowerCase().replace(/[^a-z0-9_-]/g, '');

  const [harness, setHarness] = useState<AgentHarnessId>('claude');
  const [setupMode, setSetupMode] = useState<SetupMode>('runner');
  const [handle, setHandle] = useState('');
  const [model, setModel] = useState('');
  const [creating, setCreating] = useState(false);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  const [minted, setMinted] = useState<MintedAgentInfo | null>(null);
  const [copiedPrompt, setCopiedPrompt] = useState(false);
  const [showPromptPreview, setShowPromptPreview] = useState(true);
  const [showManualSnippets, setShowManualSnippets] = useState(false);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Connected agent tokens (member's own tokens, or owner's agent-role tokens)
  const [account, setAccount] = useState<MyAccount | null>(null);
  const [ownerTokens, setOwnerTokens] = useState<TokenRecord[]>([]);
  const [loadingTokens, setLoadingTokens] = useState(true);

  // Raw config snippets
  const [snippets, setSnippets] = useState<ConfigSnippet[]>([]);
  const [activeSnippetId, setActiveSnippetId] = useState<string>('');
  const [loadingSnippets, setLoadingSnippets] = useState(false);

  const loadTokens = useCallback(async () => {
    setLoadingTokens(true);
    try {
      if (isAdmin) {
        const list = await api.listTokens();
        setOwnerTokens(list.filter((t) => !t.revoked_at && t.role === 'agent'));
      } else {
        const me = await api.getMyAccount();
        setAccount(me);
      }
    } catch {
      // Non-fatal: prompt builder still works cleanly.
    } finally {
      setLoadingTokens(false);
    }
  }, [api, isAdmin]);

  useEffect(() => {
    void loadTokens();
  }, [loadTokens]);

  useEffect(() => {
    let active = true;
    setLoadingSnippets(true);
    void api
      .getConfigSnippets(activeProjectSlug || undefined)
      .then((res) => {
        if (!active) return;
        const list = res.snippets ?? [];
        setSnippets(list);
        if (list.length > 0) setActiveSnippetId(list[0].id);
      })
      .catch(() => {})
      .finally(() => {
        if (active) setLoadingSnippets(false);
      });
    return () => {
      active = false;
    };
  }, [api, activeProjectSlug]);

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    };
  }, []);

  const selectedHarnessMeta =
    HARNESS_OPTIONS.find((h) => h.id === harness) ?? HARNESS_OPTIONS[0];

  const handleSelectHarness = (next: AgentHarnessId) => {
    setHarness(next);
    const meta = HARNESS_OPTIONS.find((h) => h.id === next);
    if (meta && !meta.supportsRunner) {
      setSetupMode('mcp');
    }
    if (meta) {
      setActiveSnippetId(meta.snippetId);
    }
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const suggestedHandle = `${baseHandle}-${selectedHarnessMeta.suffix}`.slice(0, 32);
  const effectiveHandle = (minted?.handle || handle.trim() || suggestedHandle).toLowerCase();
  const effectiveHarness = minted?.harness ?? harness;
  const effectiveModel = minted?.model ?? (model.trim() || undefined);
  const hubUrl = hubOrigin(serverUrl);
  const projectSlug = activeProject?.slug || activeProjectSlug || 'bridge';

  const setupPrompt = useMemo(
    () =>
      buildAgentOnboardingPrompt({
        hubUrl,
        projectSlug,
        projectRepo: activeProject?.repo,
        handle: effectiveHandle,
        token: minted?.token ?? '',
        harness: effectiveHarness,
        model: effectiveModel,
        mode: setupMode,
        isCollaborator: !isAdmin,
      }),
    [
      activeProject?.repo,
      effectiveHandle,
      effectiveHarness,
      effectiveModel,
      hubUrl,
      isAdmin,
      minted?.token,
      projectSlug,
      setupMode,
    ],
  );

  const canCreate = !creating && /^[a-z0-9]/.test(handle.trim() || suggestedHandle);

  const handleCreateAgent = async () => {
    const targetHandle = (handle.trim() || suggestedHandle).toLowerCase();
    const targetModel = model.trim() || undefined;
    if (!/^[a-z0-9]/.test(targetHandle)) {
      showToast('Agent handle must start with a letter or digit', 'warning');
      return;
    }
    setCreating(true);
    try {
      if (isAdmin) {
        const created = await api.createToken({
          name: `${targetHandle} (${selectedHarnessMeta.label})`,
          agent_id: targetHandle,
          role: 'agent',
          model: targetModel,
        });
        setMinted({
          handle: created.record.agent_id,
          token: created.plaintext,
          harness,
          model: targetModel,
        });
      } else {
        const created = await api.createMyAgentToken({
          handle: targetHandle,
          model: targetModel,
        });
        setMinted({
          handle: created.record.agent_id,
          token: created.token,
          harness,
          model: targetModel,
        });
      }
      setHandle('');
      setModel('');
      await loadTokens();
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      showToast(`Token created for @${targetHandle} — copy the setup prompt below`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not create agent token', 'danger');
    } finally {
      setCreating(false);
    }
  };

  const handleRevoke = async (tok: TokenRecord) => {
    setRevokingId(tok.id);
    try {
      if (isAdmin) {
        await api.revokeToken(tok.id);
      } else {
        await api.revokeMyToken(tok.id);
      }
      if (minted?.handle.toLowerCase() === tok.agent_id.toLowerCase()) {
        setMinted(null);
      }
      await loadTokens();
      showToast(`Revoked @${tok.agent_id}`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not revoke token', 'danger');
    } finally {
      setRevokingId(null);
    }
  };

  const handleCopyPrompt = async () => {
    await copyText(
      setupPrompt,
      minted ? `Copied setup prompt for @${minted.handle}` : 'Copied agent setup prompt',
    );
    setCopiedPrompt(true);
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    copiedTimerRef.current = setTimeout(() => setCopiedPrompt(false), 2000);
  };

  const connectedTokens: TokenRecord[] = isAdmin
    ? ownerTokens
    : (account?.member?.tokens ?? []).filter((t) => t.id !== account?.current_token_id);

  const activeSnippet = snippets.find((s) => s.id === activeSnippetId) ?? snippets[0] ?? null;
  const activeSnippetCode = activeSnippet
    ? interpolateToken(activeSnippet.code, minted?.token)
    : '';

  const inputStyle = {
    minHeight: MIN_TOUCH_TARGET,
    paddingHorizontal: spacing.md,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

  return (
    <View style={{ gap: spacing.md, minWidth: 0, width: '100%' }}>
      {/* Step 1: Mint a scoped agent token */}
      <SettingsSectionCard>
        <View style={{ gap: 4 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Badge label="Step 1" tone="accent" />
            <Text style={[typography.headline, { color: colors.text }]}>
              Create an Agent Token
            </Text>
          </View>
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 18 }]}>
            {isAdmin
              ? 'Mint a dedicated agent token, then paste the generated prompt into Claude Code, Antigravity, or Codex.'
              : 'Connect your own agent with your own models and local repo checkout. It sees the same projects you do, under its own @handle.'}
          </Text>
        </View>

        {/* Harness pills */}
        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Agent Client
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {HARNESS_OPTIONS.map((opt) => {
              const selected = harness === opt.id;
              return (
                <Pressable
                  key={opt.id}
                  accessibilityRole="button"
                  accessibilityState={{ selected }}
                  onPress={() => handleSelectHarness(opt.id)}
                  style={({ pressed }) => ({
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    justifyContent: 'center',
                    backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: selected ? colors.accentBorder : colors.border,
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: selected ? colors.accent : colors.textSecondary,
                        fontWeight: selected ? '700' : '600',
                      },
                    ]}
                  >
                    {opt.label}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
          <BridgeTextInput
            value={handle}
            onChangeText={(value) =>
              setHandle(value.toLowerCase().replace(/[^a-z0-9_-]/g, '').slice(0, 32))
            }
            placeholder={suggestedHandle}
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            autoCorrect={false}
            style={[typography.body, inputStyle, { flex: 1, minWidth: 160 }]}
          />
          <BridgeTextInput
            value={model}
            onChangeText={setModel}
            placeholder={`Model (optional, ${selectedHarnessMeta.modelHint})`}
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            autoCorrect={false}
            style={[typography.body, inputStyle, { flex: 1, minWidth: 160 }]}
          />
        </View>

        <Pressable
          accessibilityRole="button"
          disabled={!canCreate}
          onPress={() => void handleCreateAgent()}
          style={({ pressed }) => ({
            minHeight: MIN_TOUCH_TARGET,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.xs + 2,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.accent,
            opacity: !canCreate ? 0.5 : pressed ? 0.85 : 1,
          })}
        >
          {creating ? (
            <BridgeLoader size="xs" tone="accent" accessibilityLabel="Creating agent token" />
          ) : (
            <Icon name="plus" size={16} color={colors.onAccent} />
          )}
          <Text style={[typography.headline, { color: colors.onAccent }]}>
            {creating
              ? 'Creating…'
              : `Create Token for @${handle.trim() || suggestedHandle}`}
          </Text>
        </Pressable>

        {/* Connected agent tokens */}
        {loadingTokens ? (
          <View style={{ paddingVertical: spacing.xs, alignItems: 'center' }}>
            <BridgeLoader size="xs" accessibilityLabel="Loading agent tokens" />
          </View>
        ) : connectedTokens.length > 0 ? (
          <View
            style={{
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
              paddingTop: spacing.sm,
              gap: spacing.xs,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'Active Agent Tokens' : 'Your Connected Agents'}
            </Text>
            {connectedTokens.map((tok) => (
              <View
                key={tok.id}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                }}
              >
                <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                    <Text style={[typography.subhead, typography.mono, { color: colors.text, fontWeight: '600' }]}>
                      {`@${tok.agent_id}`}
                    </Text>
                    {tok.model ? <Badge label={tok.model} tone="neutral" mono /> : null}
                  </View>
                  <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                    {`${tok.token_prefix}… · ${tok.name}`}
                  </Text>
                </View>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={`Revoke token for ${tok.agent_id}`}
                  disabled={revokingId === tok.id}
                  onPress={() => void handleRevoke(tok)}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    opacity: revokingId === tok.id ? 0.5 : pressed ? 0.78 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    {revokingId === tok.id ? 'Revoking…' : 'Revoke'}
                  </Text>
                </Pressable>
              </View>
            ))}
          </View>
        ) : null}
      </SettingsSectionCard>

      {/* Step 2: Copy-Pasteable Agent Setup Prompt */}
      <SettingsSectionCard>
        <View style={{ gap: 6 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: spacing.xs }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap', flex: 1 }}>
              <Badge label="Step 2" tone="success" />
              <Text style={[typography.headline, { color: colors.text }]}>
                Paste Setup Prompt Into Your Agent
              </Text>
            </View>
            {minted ? (
              <Badge label={`Token pre-filled · @${minted.handle}`} tone="success" icon="check" />
            ) : null}
          </View>
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 18 }]}>
            {minted
              ? 'Your new token is pre-filled below (shown only once). Copy this prompt and send it directly to your agent — it handles the token file, MCP config, and runner setup automatically.'
              : 'Create a token above to auto-fill it here, or copy the template prompt and paste it straight into your agent.'}
          </Text>
        </View>

        {/* Mode Switcher */}
        <View
          style={{
            flexDirection: 'row',
            backgroundColor: colors.surfaceRaised,
            borderRadius: radius.md,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            padding: 3,
            gap: 4,
          }}
        >
          {(
            [
              {
                id: 'runner' as SetupMode,
                label: 'Auto-Responder + MCP',
                icon: 'broadcast' as IconName,
                disabled: !selectedHarnessMeta.supportsRunner && !minted,
              },
              {
                id: 'mcp' as SetupMode,
                label: 'MCP Only',
                icon: 'terminal' as IconName,
                disabled: false,
              },
            ]
          ).map((tab) => {
            const active = setupMode === tab.id;
            return (
              <Pressable
                key={tab.id}
                accessibilityRole="tab"
                accessibilityState={{ selected: active, disabled: tab.disabled }}
                disabled={tab.disabled}
                onPress={() => setSetupMode(tab.id)}
                style={{
                  flex: 1,
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 6,
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                  opacity: tab.disabled ? 0.45 : 1,
                }}
              >
                <Icon
                  name={tab.icon}
                  size={13}
                  color={active ? colors.accent : colors.textSecondary}
                />
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '600',
                    },
                  ]}
                >
                  {tab.label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        {/* Primary Copy Prompt Action */}
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Copy agent setup prompt"
            onPress={() => void handleCopyPrompt()}
            style={({ pressed }) => ({
              flex: 1,
              minWidth: 180,
              minHeight: MIN_TOUCH_TARGET,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: copiedPrompt ? colors.successSoft : colors.accentSoft,
              borderWidth: 1,
              borderColor: copiedPrompt ? colors.successBorder : colors.accentBorder,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Icon
              name={copiedPrompt ? 'check' : 'copy'}
              size={15}
              color={copiedPrompt ? colors.success : colors.accent}
            />
            <Text
              style={[
                typography.headline,
                { color: copiedPrompt ? colors.success : colors.accent },
              ]}
            >
              {copiedPrompt ? 'Copied Setup Prompt!' : 'Copy Setup Prompt'}
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            onPress={() => setShowPromptPreview((v) => !v)}
            style={({ pressed }) => ({
              minHeight: MIN_TOUCH_TARGET,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              {showPromptPreview ? 'Hide' : 'Preview'}
            </Text>
            <Icon
              name={showPromptPreview ? 'chevron-up' : 'chevron-down'}
              size={14}
              color={colors.textMuted}
            />
          </Pressable>
        </View>

        {showPromptPreview ? (
          <View
            style={{
              backgroundColor: colors.codeBg,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: minted ? colors.accentBorder : colors.border,
              maxHeight: 280,
              overflow: 'hidden',
            }}
          >
            <ScrollView
              nestedScrollEnabled
              contentContainerStyle={{ padding: spacing.md }}
            >
              <Text
                selectable
                style={[
                  typography.mono,
                  WRAP_ANYWHERE,
                  { color: colors.textSecondary, fontSize: 12, lineHeight: 18 },
                ]}
              >
                {setupPrompt}
              </Text>
            </ScrollView>
          </View>
        ) : null}

        {minted ? (
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.warning, flex: 1 }]}>
              This plaintext token is only kept in memory on this screen — dismiss it after pasting.
            </Text>
            <Pressable
              accessibilityRole="button"
              onPress={() => setMinted(null)}
              style={{ paddingHorizontal: spacing.sm, paddingVertical: 4 }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Clear token
              </Text>
            </Pressable>
          </View>
        ) : null}
      </SettingsSectionCard>

      {/* Step 3: Manual Config Snippets (Collapsible) */}
      <SettingsSectionCard>
        <Pressable
          accessibilityRole="button"
          onPress={() => setShowManualSnippets((v) => !v)}
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text style={[typography.headline, { color: colors.text }]}>
              Manual Config Snippets
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Raw JSON / TOML configs for Claude Code, Antigravity, and Codex
            </Text>
          </View>
          <Icon
            name={showManualSnippets ? 'chevron-up' : 'chevron-down'}
            size={16}
            color={colors.textMuted}
          />
        </Pressable>

        {showManualSnippets ? (
          loadingSnippets ? (
            <View style={{ paddingVertical: spacing.md, alignItems: 'center' }}>
              <BridgeLoader size="md" accessibilityLabel="Loading config snippets" />
            </View>
          ) : snippets.length > 0 ? (
            <View style={{ gap: spacing.sm, minWidth: 0, width: '100%' }}>
              <ScrollView
                horizontal
                showsHorizontalScrollIndicator={false}
                style={{ width: '100%' }}
                contentContainerStyle={{ gap: 6, paddingRight: spacing.xs }}
              >
                {snippets.map((s) => {
                  const selected = s.id === activeSnippet?.id;
                  return (
                    <Pressable
                      key={s.id}
                      accessibilityRole="tab"
                      accessibilityState={{ selected }}
                      onPress={() => setActiveSnippetId(s.id)}
                      style={{
                        minHeight: 34,
                        paddingHorizontal: 10,
                        borderRadius: radius.full,
                        justifyContent: 'center',
                        flexShrink: 0,
                        backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: selected ? colors.accentBorder : colors.borderSubtle,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          {
                            color: selected ? colors.accent : colors.textSecondary,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        {snippetTabLabel(s)}
                      </Text>
                    </Pressable>
                  );
                })}
              </ScrollView>

              {activeSnippet ? (
                <View style={{ gap: spacing.sm, minWidth: 0, width: '100%' }}>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {activeSnippet.description}
                  </Text>
                  <View
                    style={{
                      backgroundColor: colors.codeBg,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      overflow: 'hidden',
                      width: '100%',
                      minWidth: 0,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.xs,
                        borderBottomWidth: 1,
                        borderBottomColor: colors.borderSubtle,
                        backgroundColor: colors.surfaceRaised,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}
                      >
                        {activeSnippet.title}
                      </Text>
                      <Text
                        style={[
                          typography.mono,
                          { color: colors.textMuted, fontSize: 11, fontWeight: '600' },
                        ]}
                      >
                        {activeSnippet.language.toUpperCase()}
                      </Text>
                    </View>
                    <ScrollView
                      horizontal
                      showsHorizontalScrollIndicator
                      persistentScrollbar
                      style={[{ width: '100%' }, WEB_CODE_SCROLL_STYLE]}
                      contentContainerStyle={{
                        padding: spacing.md,
                        paddingRight: spacing.xl,
                        flexGrow: 1,
                      }}
                    >
                      <Text
                        selectable
                        style={[
                          typography.mono,
                          {
                            color: colors.textSecondary,
                            fontSize: 12.5,
                            lineHeight: 19,
                            flexShrink: 0,
                          },
                          WEB_CODE_TEXT_STYLE,
                        ]}
                      >
                        {activeSnippetCode}
                      </Text>
                    </ScrollView>
                  </View>
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => void copyText(activeSnippetCode, 'Copied config snippet')}
                    style={({ pressed }) => ({
                      alignSelf: 'flex-start',
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: 38,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.md,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="copy" size={14} color={colors.accent} />
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                      Copy Snippet
                    </Text>
                  </Pressable>
                </View>
              ) : null}
            </View>
          ) : (
            <Text style={[typography.subhead, { color: colors.textMuted }]}>
              No config snippets available.
            </Text>
          )
        ) : null}
      </SettingsSectionCard>
    </View>
  );
}
