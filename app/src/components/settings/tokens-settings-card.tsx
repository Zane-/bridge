import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentRole,
  CreatedToken,
  DispatchModelCatalogResponse,
  TokenRecord,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

const ROLE_OPTIONS: { value: AgentRole; label: string; hint: string }[] = [
  { value: 'agent', label: 'Agent', hint: 'Read/write MCP & REST as its bound handle' },
  { value: 'admin', label: 'Admin', hint: 'Full admin access, token minting & overrides' },
  { value: 'read_only', label: 'Read-only', hint: 'Observe board, chats & diffs only' },
];

const FALLBACK_MODEL_PRESETS = [
  'claude-opus-5-6',
  'fable',
  'claude-sonnet-5-6',
  'gemini-4-neon-high',
  'gemini-4-neon-xhigh',
  'claude-opus-5-5',
];

function roleBadgeTone(role: AgentRole): 'accent' | 'neutral' | 'muted' {
  if (role === 'admin') return 'accent';
  if (role === 'read_only') return 'muted';
  return 'neutral';
}

export function TokensSettingsCard() {
  const { colors } = useAppTheme();
  const { api, agents, copyText } = useBridgeStore();

  const [tokens, setTokens] = useState<TokenRecord[]>([]);
  const [modelCatalog, setModelCatalog] = useState<DispatchModelCatalogResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const [showMintForm, setShowMintForm] = useState(false);
  const [name, setName] = useState('');
  const [agentId, setAgentId] = useState('');
  const [role, setRole] = useState<AgentRole>('agent');
  const [model, setModel] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const [createdToken, setCreatedToken] = useState<CreatedToken | null>(null);
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  const [showRevoked, setShowRevoked] = useState(false);

  const loadTokens = useCallback(async () => {
    setLoading(true);
    setErrorMsg(null);
    try {
      const list = await api.listTokens();
      setTokens(list);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to load API tokens');
    } finally {
      setLoading(false);
    }
  }, [api]);

  useEffect(() => {
    let mounted = true;
    setLoading(true);
    api
      .listTokens()
      .then((list) => {
        if (!mounted) return;
        setTokens(list);
        setErrorMsg(null);
      })
      .catch((err: unknown) => {
        if (!mounted) return;
        setErrorMsg(err instanceof Error ? err.message : 'Failed to load API tokens');
      })
      .finally(() => {
        if (mounted) setLoading(false);
      });
    api
      .getDispatchModels()
      .then((cat) => {
        if (mounted) setModelCatalog(cat);
      })
      .catch(() => {
        // Non-fatal: fallback presets remain available.
      });
    return () => {
      mounted = false;
      setCreatedToken(null);
    };
  }, [api]);

  const modelSuggestions = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    const add = (id: string) => {
      const trimmed = id.trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        out.push(trimmed);
      }
    };
    const typedAgent = agentId.trim().toLowerCase();
    const matchedAgent = typedAgent
      ? modelCatalog?.agents.find((a) => a.agent_id.toLowerCase() === typedAgent)
      : undefined;
    if (matchedAgent && modelCatalog) {
      const harness = modelCatalog.harnesses.find(
        (h) => h.runtime.toLowerCase() === matchedAgent.runtime.toLowerCase(),
      );
      for (const m of harness?.models ?? []) add(m.id);
    } else if (modelCatalog && modelCatalog.harnesses.length > 0) {
      for (const h of modelCatalog.harnesses) {
        for (const m of h.models.slice(0, 4)) add(m.id);
      }
    }
    for (const preset of FALLBACK_MODEL_PRESETS) add(preset);
    for (const agent of agents) add(agent.model);
    return out.slice(0, 10);
  }, [agentId, agents, modelCatalog]);

  const activeTokens = useMemo(
    () => tokens.filter((t) => !t.revoked_at),
    [tokens],
  );
  const revokedTokens = useMemo(
    () => tokens.filter((t) => Boolean(t.revoked_at)),
    [tokens],
  );

  const handleMint = async () => {
    const trimmedName = name.trim();
    const trimmedAgent = agentId.trim();
    const trimmedModel = model.trim();
    if (!trimmedName || !trimmedAgent) {
      setFormError('Token label and agent/user ID are required.');
      return;
    }
    setSubmitting(true);
    setFormError(null);
    try {
      const created = await api.createToken({
        name: trimmedName,
        agent_id: trimmedAgent,
        role,
        model: trimmedModel.length > 0 ? trimmedModel : undefined,
      });
      setCreatedToken(created);
      setTokens((prev) => [created.record, ...prev.filter((t) => t.id !== created.record.id)]);
      setName('');
      setAgentId('');
      setModel('');
      setRole('agent');
      setShowMintForm(false);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to mint API token');
    } finally {
      setSubmitting(false);
    }
  };

  const handleRevoke = async (id: string) => {
    setRevokingId(id);
    setErrorMsg(null);
    try {
      const updated = await api.revokeToken(id);
      setTokens((prev) => prev.map((t) => (t.id === id ? updated : t)));
      setConfirmRevokeId(null);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to revoke token');
    } finally {
      setRevokingId(null);
    }
  };

  const renderTokenRow = (token: TokenRecord) => {
    const isRevoked = Boolean(token.revoked_at);
    const isConfirming = confirmRevokeId === token.id;
    const isRevoking = revokingId === token.id;

    return (
      <View
        key={token.id}
        style={{
          padding: spacing.sm + 2,
          borderRadius: radius.sm,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          gap: 6,
          opacity: isRevoked ? 0.65 : 1,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap', flex: 1 }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
              {token.name}
            </Text>
            <Badge label={token.agent_id} tone="neutral" mono />
            <Badge label={token.role} tone={roleBadgeTone(token.role)} />
            {token.model ? (
              <Badge label={token.model} tone="success" icon="shield" mono />
            ) : (
              <Badge label="Unbound model" tone="muted" />
            )}
            {isRevoked ? <Badge label="Revoked" tone="danger" /> : null}
          </View>

          {!isRevoked ? (
            isConfirming ? (
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={isRevoking}
                  onPress={() => void handleRevoke(token.id)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.xs,
                    backgroundColor: colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    opacity: isRevoking ? 0.5 : 1,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    {isRevoking ? 'Revoking…' : 'Confirm revoke'}
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  disabled={isRevoking}
                  onPress={() => setConfirmRevokeId(null)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.xs,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>Cancel</Text>
                </Pressable>
              </View>
            ) : (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Revoke token ${token.name}`}
                onPress={() => setConfirmRevokeId(token.id)}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.xs,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  Revoke
                </Text>
              </Pressable>
            )
          ) : null}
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
          <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11.5 }]}>
            {`${token.token_prefix}…`}
          </Text>
          <RelativeTime
            iso={isRevoked ? token.revoked_at : token.created_at}
            prefix={isRevoked ? 'Revoked ' : 'Created '}
            style={[typography.caption, { color: colors.textMuted }]}
          />
        </View>
      </View>
    );
  };

  return (
    <SettingsSectionCard>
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
        <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="shield" size={15} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>
              API Tokens & Bound Models
            </Text>
          </View>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Bind a token to a model ID to lock its cross-model review identity on the hub.
          </Text>
        </View>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh API tokens"
            disabled={loading}
            onPress={() => void loadTokens()}
            style={({ pressed }) => ({
              paddingHorizontal: spacing.sm,
              paddingVertical: 6,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surfaceRaised,
              opacity: loading ? 0.5 : pressed ? 0.75 : 1,
            })}
          >
            <Icon name="refresh" size={13} color={colors.textSecondary} />
          </Pressable>
          <Pressable
            accessibilityRole="button"
            onPress={() => {
              setShowMintForm((v) => !v);
              setFormError(null);
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: showMintForm ? colors.surfaceRaised : colors.accentSoft,
              borderWidth: 1,
              borderColor: showMintForm ? colors.border : colors.accentBorder,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Icon
              name={showMintForm ? 'close' : 'plus'}
              size={13}
              color={showMintForm ? colors.textSecondary : colors.accent}
            />
            <Text
              style={[
                typography.caption,
                {
                  color: showMintForm ? colors.textSecondary : colors.accent,
                  fontWeight: '700',
                },
              ]}
            >
              {showMintForm ? 'Close' : 'Mint Token'}
            </Text>
          </Pressable>
        </View>
      </View>

      {/* One-time newly minted token banner */}
      {createdToken ? (
        <View
          style={{
            padding: spacing.md,
            borderRadius: radius.sm,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
            gap: spacing.xs,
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
              <Icon name="check-circle" size={15} color={colors.success} />
              <Text style={[typography.subhead, { color: colors.success, fontWeight: '700' }]}>
                Token minted — copy now (shown once)
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              onPress={() => setCreatedToken(null)}
              style={{ paddingHorizontal: 6, paddingVertical: 2 }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Dismiss
              </Text>
            </Pressable>
          </View>

          <Pressable
            accessibilityRole="button"
            onPress={() => void copyText(createdToken.plaintext, 'Copied bearer token')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.codeBg,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Text selectable style={[typography.mono, { color: colors.text, flex: 1, fontSize: 12 }]}>
              {createdToken.plaintext}
            </Text>
            <Icon name="copy" size={14} color={colors.accent} />
          </Pressable>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
            <Badge label={createdToken.record.agent_id} tone="neutral" mono />
            <Badge label={createdToken.record.role} tone={roleBadgeTone(createdToken.record.role)} />
            {createdToken.record.model ? (
              <Badge label={`Bound: ${createdToken.record.model}`} tone="success" icon="shield" mono />
            ) : (
              <Badge label="Unbound model" tone="muted" />
            )}
          </View>
        </View>
      ) : null}

      {/* Mint token form */}
      {showMintForm ? (
        <View
          style={{
            padding: spacing.md,
            borderRadius: radius.sm,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            gap: spacing.sm,
          }}
        >
          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              TOKEN LABEL
            </Text>
            <BridgeTextInput
              value={name}
              onChangeText={setName}
              placeholder="e.g. claude-worktree"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={[
                typography.body,
                {
                  color: colors.text,
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.border,
                  borderRadius: radius.sm,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 8,
                },
              ]}
            />
          </View>

          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              AGENT / USER ID
            </Text>
            <BridgeTextInput
              value={agentId}
              onChangeText={setAgentId}
              placeholder="e.g. claude-dev or gemini-dev"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={[
                typography.body,
                {
                  color: colors.text,
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.border,
                  borderRadius: radius.sm,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 8,
                },
              ]}
            />
          </View>

          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              ROLE
            </Text>
            <View style={{ flexDirection: 'row', gap: spacing.xs, flexWrap: 'wrap' }}>
              {ROLE_OPTIONS.map((opt) => {
                const selected = role === opt.value;
                return (
                  <Pressable
                    key={opt.value}
                    accessibilityRole="button"
                    onPress={() => setRole(opt.value)}
                    style={{
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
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
                      {opt.label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {ROLE_OPTIONS.find((o) => o.value === role)?.hint}
            </Text>
          </View>

          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              BOUND MODEL (OPTIONAL)
            </Text>
            <BridgeTextInput
              value={model}
              onChangeText={setModel}
              placeholder="e.g. claude-opus-5-6 or gemini-4-neon-high"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={[
                typography.mono,
                {
                  color: colors.text,
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.border,
                  borderRadius: radius.sm,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 8,
                  fontSize: 13,
                },
              ]}
            />
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              {modelSuggestions.map((preset) => {
                const active = model.trim() === preset;
                return (
                  <Pressable
                    key={preset}
                    accessibilityRole="button"
                    onPress={() => setModel(active ? '' : preset)}
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 4,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: active ? colors.successBorder : colors.borderSubtle,
                      backgroundColor: active ? colors.successSoft : colors.canvas,
                    }}
                  >
                    <Text
                      style={[
                        typography.mono,
                        {
                          fontSize: 11,
                          color: active ? colors.success : colors.textSecondary,
                          fontWeight: active ? '700' : '500',
                        },
                      ]}
                    >
                      {preset}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
              When set, the hub overrides self-reported model strings on this token&apos;s reviews,
              items, and presence so cross-model merge gates cannot be bypassed. Leave blank for
              unbound human or admin tokens.
            </Text>
          </View>

          {formError ? (
            <Text style={[typography.caption, { color: colors.danger }]}>{formError}</Text>
          ) : null}

          <Pressable
            accessibilityRole="button"
            disabled={submitting}
            onPress={() => void handleMint()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: spacing.xs,
              minHeight: MIN_TOUCH_TARGET,
              borderRadius: radius.sm,
              backgroundColor: colors.accent,
              opacity: submitting ? 0.6 : pressed ? 0.82 : 1,
            })}
          >
            {submitting ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Creating token" />
            ) : (
              <Icon name="lock" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.headline, { color: colors.onAccent }]}>
              {submitting ? 'Minting…' : 'Create Bearer Token'}
            </Text>
          </Pressable>
        </View>
      ) : null}

      {/* Error banner */}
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

      {/* Token list */}
      {loading && tokens.length === 0 ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.xs }}>
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Loading API tokens" />
          <Text style={[typography.caption, { color: colors.textMuted }]}>Loading API tokens…</Text>
        </View>
      ) : activeTokens.length === 0 && revokedTokens.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          No API tokens minted yet.
        </Text>
      ) : (
        <View style={{ gap: spacing.xs }}>
          {activeTokens.map(renderTokenRow)}

          {revokedTokens.length > 0 ? (
            <View style={{ gap: spacing.xs, marginTop: spacing.xs }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => setShowRevoked((v) => !v)}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingVertical: 4,
                }}
              >
                <Icon
                  name={showRevoked ? 'chevron-down' : 'chevron-right'}
                  size={13}
                  color={colors.textMuted}
                />
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  {`${showRevoked ? 'Hide' : 'Show'} revoked tokens (${revokedTokens.length})`}
                </Text>
              </Pressable>
              {showRevoked ? revokedTokens.map(renderTokenRow) : null}
            </View>
          ) : null}
        </View>
      )}
    </SettingsSectionCard>
  );
}
