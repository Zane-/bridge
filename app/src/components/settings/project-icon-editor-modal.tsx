import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
import * as ImagePicker from 'expo-image-picker';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { ModalHeader } from '@/components/modal-header';
import { ProjectIcon } from '@/components/project-icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Project } from '@/types/bridge';

const WEB_ICON_DIM = 512;
const MAX_WEB_PNG_DATA_URL_LEN = 2_000_000;

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      if (typeof reader.result === 'string') {
        resolve(reader.result);
      } else {
        reject(new Error('Could not read image'));
      }
    };
    reader.onerror = () => reject(new Error('Failed to read image'));
    reader.readAsDataURL(blob);
  });
}

/**
 * Center-crops and downscales a picked web image to a square 512x512 PNG (preserving transparency
 * for emblem artwork; falls back to JPEG if PNG exceeds size limits).
 */
async function prepareWebIconDataUrl(file: File): Promise<string> {
  if (file.type === 'image/gif') {
    return blobToDataUrl(file);
  }
  try {
    const rawUrl = await blobToDataUrl(file);
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new globalThis.Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error('Failed to decode image'));
      el.src = rawUrl;
    });
    const doc = (globalThis as unknown as { document?: Document }).document;
    if (!doc) return rawUrl;
    const srcW = img.naturalWidth || img.width;
    const srcH = img.naturalHeight || img.height;
    if (!srcW || !srcH) return rawUrl;
    const side = Math.min(srcW, srcH);
    const sx = Math.floor((srcW - side) / 2);
    const sy = Math.floor((srcH - side) / 2);
    const targetSide = Math.min(side, WEB_ICON_DIM);
    const canvas = doc.createElement('canvas');
    canvas.width = targetSide;
    canvas.height = targetSide;
    const ctx = canvas.getContext('2d');
    if (!ctx) return rawUrl;
    ctx.drawImage(img, sx, sy, side, side, 0, 0, targetSide, targetSide);
    const pngUrl = canvas.toDataURL('image/png');
    if (pngUrl.length <= MAX_WEB_PNG_DATA_URL_LEN) {
      return pngUrl;
    }
    return canvas.toDataURL('image/jpeg', 0.88);
  } catch {
    return blobToDataUrl(file);
  }
}

export interface ProjectIconEditorModalProps {
  visible: boolean;
  project: Project;
  onClose: () => void;
}

export function ProjectIconEditorModal({
  visible,
  project,
  onClose,
}: ProjectIconEditorModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { api, agents, setProjectIcon, showToast } = useBridgeStore();

  const [pendingIconBase64, setPendingIconBase64] = useState<string | null>(null);
  const [pendingPreviewUri, setPendingPreviewUri] = useState<string | null>(null);
  const [removeIcon, setRemoveIcon] = useState(false);
  const [saving, setSaving] = useState(false);
  const [sendingPrompt, setSendingPrompt] = useState(false);
  const [selectedAgentId, setSelectedAgentId] = useState<string>('');
  const [styleBrief, setStyleBrief] = useState('');
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const sortedAgents = useMemo(() => {
    return [...agents]
      .filter((a) => Boolean(a.agent_id?.trim()))
      .sort((a, b) => {
        if (a.online !== b.online) return a.online ? -1 : 1;
        const aLabel = (a.display_name || a.agent_id).toLowerCase();
        const bLabel = (b.display_name || b.agent_id).toLowerCase();
        return aLabel.localeCompare(bLabel);
      });
  }, [agents]);

  useEffect(() => {
    if (!visible) return;
    setPendingIconBase64(null);
    setPendingPreviewUri(null);
    setRemoveIcon(false);
    setSaving(false);
    setSendingPrompt(false);
    setStyleBrief('');
    setErrorMsg(null);
    setSelectedAgentId((prev) => {
      if (prev && sortedAgents.some((a) => a.agent_id === prev)) return prev;
      return sortedAgents[0]?.agent_id ?? '';
    });
  }, [project.slug, sortedAgents, visible]);

  const handlePickPhoto = useCallback(async () => {
    setErrorMsg(null);
    if (Platform.OS === 'web') {
      const doc = (globalThis as unknown as { document?: Document }).document;
      if (!doc) return;
      const input = doc.createElement('input');
      input.type = 'file';
      input.accept = 'image/png,image/jpeg,image/webp,image/gif,image/*';
      input.onchange = () => {
        const file = input.files?.[0];
        if (!file) return;
        void prepareWebIconDataUrl(file)
          .then((dataUrl) => {
            setPendingIconBase64(dataUrl);
            setPendingPreviewUri(dataUrl);
            setRemoveIcon(false);
          })
          .catch((err) => {
            setErrorMsg(err instanceof Error ? err.message : 'Could not read image');
          });
      };
      input.click();
      return;
    }

    try {
      const perm = await ImagePicker.requestMediaLibraryPermissionsAsync();
      if (!perm.granted) {
        showToast('Allow Photos access in Settings to choose a project icon', 'warning');
        return;
      }
      const res = await ImagePicker.launchImageLibraryAsync({
        mediaTypes: ['images'],
        allowsEditing: true,
        aspect: [1, 1],
        quality: 0.82,
        base64: true,
      });
      if (res.canceled || !res.assets?.length) return;
      const asset = res.assets[0];
      if (!asset?.base64) {
        setErrorMsg('Could not read selected photo');
        return;
      }
      const mime = asset.mimeType || 'image/jpeg';
      setPendingIconBase64(`data:${mime};base64,${asset.base64}`);
      setPendingPreviewUri(asset.uri);
      setRemoveIcon(false);
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync().catch(() => {});
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not pick photo');
    }
  }, [showToast]);

  const handleRemoveIcon = useCallback(() => {
    setPendingIconBase64(null);
    setPendingPreviewUri(null);
    setRemoveIcon(true);
    setErrorMsg(null);
  }, []);

  const hasCustomIcon = Boolean(project.icon_url);
  const currentPreviewUrl = removeIcon ? null : project.icon_url ?? null;
  const canRemove = Boolean(pendingPreviewUri || (!removeIcon && hasCustomIcon));
  const hasChanges = pendingIconBase64 !== null || (removeIcon && hasCustomIcon);
  const busy = saving || sendingPrompt;

  const handleSave = useCallback(async () => {
    if (busy || !hasChanges) return;
    setSaving(true);
    setErrorMsg(null);
    try {
      await setProjectIcon(
        project.slug,
        pendingIconBase64 ? { icon_base64: pendingIconBase64 } : { remove_icon: true },
      );
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not update project icon');
    } finally {
      setSaving(false);
    }
  }, [busy, hasChanges, onClose, pendingIconBase64, project.slug, setProjectIcon]);

  const selectedAgent = useMemo(
    () => sortedAgents.find((a) => a.agent_id === selectedAgentId) ?? sortedAgents[0] ?? null,
    [selectedAgentId, sortedAgents],
  );

  const handleAskAgentToGenerate = useCallback(async () => {
    if (busy || !selectedAgent) return;
    setSendingPrompt(true);
    setErrorMsg(null);
    try {
      const trimmedBrief = styleBrief.trim();
      const briefSegment = trimmedBrief ? `\n\nStyle brief: ${trimmedBrief}` : '';
      const goalSegment =
        !trimmedBrief && project.goal?.trim()
          ? `\n\nProject context: ${project.goal.trim()}`
          : '';
      const body =
        `@${selectedAgent.agent_id} Please design and generate a crisp 512x512 square project icon for **${project.name}** (\`${project.slug}\`).` +
        `${briefSegment}${goalSegment}\n\n` +
        `Once generated, set it as the project icon via \`bridge_project_icon_set\` with \`project_slug: "${project.slug}"\` (passing \`icon_base64\` or uploading first and passing \`attachment_id\`), and share a preview here.`;

      await api.postMessage({
        project_slug: project.slug,
        channel: 'general',
        body,
        mentions: [selectedAgent.agent_id],
      });

      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      const label = selectedAgent.display_name || `@${selectedAgent.agent_id}`;
      showToast(`Asked ${label} to generate an icon in #general`, 'success');
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not send agent request');
    } finally {
      setSendingPrompt(false);
    }
  }, [api, busy, onClose, project.goal, project.name, project.slug, selectedAgent, showToast, styleBrief]);

  if (!visible) return null;

  return (
    <Modal
      visible
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      transparent={Platform.OS !== 'ios'}
      onRequestClose={onClose}
    >
      <View
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.canvas : 'rgba(6, 10, 18, 0.72)',
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.lg,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 480,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.canvas,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title="Project Icon"
            align="center"
            centerClearance={96}
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel editing project icon"
                disabled={busy}
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: busy ? 0.5 : pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.headline, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Save project icon"
                disabled={busy || !hasChanges}
                onPress={() => void handleSave()}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: busy || !hasChanges ? 0.45 : pressed ? 0.7 : 1,
                })}
              >
                {saving ? (
                  <BridgeLoader size="xs" tone="accent" accessibilityLabel="Saving icon" />
                ) : (
                  <Text style={[typography.headline, { color: colors.accent }]}>Save</Text>
                )}
              </Pressable>
            }
          />

          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: insets.bottom + spacing.xl,
              gap: spacing.lg,
            }}
          >
            {/* Icon Preview & Manual Upload Card */}
            <View
              style={{
                alignItems: 'center',
                gap: spacing.md,
                paddingVertical: spacing.lg,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Choose icon image for ${project.name}`}
                disabled={busy}
                onPress={() => void handlePickPhoto()}
                style={({ pressed }) => ({
                  position: 'relative',
                  opacity: pressed ? 0.84 : 1,
                })}
              >
                {pendingPreviewUri ? (
                  <View
                    style={{
                      width: 88,
                      height: 88,
                      borderRadius: 24,
                      borderCurve: 'continuous',
                      borderWidth: 2,
                      borderColor: colors.accentBorder,
                      overflow: 'hidden',
                      backgroundColor: colors.surfaceRaised,
                    }}
                  >
                    <Image
                      source={{ uri: pendingPreviewUri }}
                      style={{ width: 84, height: 84 }}
                      contentFit="cover"
                    />
                  </View>
                ) : (
                  <ProjectIcon
                    slug={project.slug}
                    name={project.name}
                    iconUrl={currentPreviewUrl}
                    size={88}
                  />
                )}
                <View
                  style={{
                    position: 'absolute',
                    right: -4,
                    bottom: -4,
                    width: 30,
                    height: 30,
                    borderRadius: 15,
                    backgroundColor: colors.accent,
                    borderWidth: 2,
                    borderColor: colors.surface,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="photo" size={14} color={colors.onAccent} />
                </View>
              </Pressable>

              <View style={{ alignItems: 'center', gap: 2 }}>
                <Text style={[typography.headline, { color: colors.text }]}>{project.name}</Text>
                <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                  {project.slug}
                </Text>
              </View>

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                }}
              >
                <Pressable
                  accessibilityRole="button"
                  disabled={busy}
                  onPress={() => void handlePickPhoto()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    minHeight: 38,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    opacity: busy ? 0.5 : pressed ? 0.78 : 1,
                  })}
                >
                  <Icon name="photo" size={14} color={colors.accent} />
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    {canRemove ? 'Change Image' : 'Choose Image'}
                  </Text>
                </Pressable>

                {canRemove ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={handleRemoveIcon}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: 38,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.md,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: busy ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="trash" size={14} color={colors.danger} />
                    <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>
                      Remove
                    </Text>
                  </Pressable>
                ) : null}
              </View>

              {hasChanges ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={busy}
                  onPress={() => void handleSave()}
                  style={({ pressed }) => ({
                    alignSelf: 'stretch',
                    minHeight: MIN_TOUCH_TARGET,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: spacing.sm,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.accent,
                    opacity: busy ? 0.5 : pressed ? 0.84 : 1,
                  })}
                >
                  {saving ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving icon" />
                  ) : (
                    <Icon name="check" size={16} color={colors.onAccent} />
                  )}
                  <Text style={[typography.headline, { color: colors.onAccent }]}>
                    {saving ? 'Saving…' : removeIcon ? 'Remove Custom Icon' : 'Save Icon'}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            {/* Ask an Agent to Generate Card */}
            <View
              style={{
                padding: spacing.lg,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                gap: spacing.md,
              }}
            >
              <View style={{ gap: 4 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                  <Icon name="sparkles" size={16} color={colors.accent} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    Generate with an Agent
                  </Text>
                </View>
                <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                  Mention an agent in #general to design a custom icon and apply it straight to this
                  project.
                </Text>
              </View>

              {sortedAgents.length > 0 ? (
                <View style={{ gap: spacing.xs }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Agent to mention
                  </Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                    {sortedAgents.map((agent) => {
                      const active = selectedAgent?.agent_id === agent.agent_id;
                      return (
                        <Pressable
                          key={agent.agent_id}
                          accessibilityRole="button"
                          accessibilityState={{ selected: active }}
                          disabled={busy}
                          onPress={() => {
                            setSelectedAgentId(agent.agent_id);
                            if (Platform.OS === 'ios') {
                              void Haptics.selectionAsync().catch(() => {});
                            }
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 6,
                            minHeight: 36,
                            paddingLeft: 6,
                            paddingRight: spacing.sm + 4,
                            paddingVertical: 5,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : colors.canvas,
                            opacity: busy ? 0.5 : 1,
                          })}
                        >
                          <Avatar
                            name={agent.display_name || agent.agent_id}
                            agentId={agent.agent_id}
                            avatarUrl={agent.avatar_url}
                            size={22}
                            online={agent.online}
                          />
                          <Text
                            style={[
                              typography.caption,
                              {
                                color: active ? colors.accent : colors.text,
                                fontWeight: active ? '700' : '600',
                              },
                            ]}
                          >
                            {agent.display_name || `@${agent.agent_id}`}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </View>
                </View>
              ) : (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  No agents are registered on this Hub yet.
                </Text>
              )}

              <View style={{ gap: spacing.xs }}>
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Style prompt (optional)
                </Text>
                <BridgeTextInput
                  value={styleBrief}
                  onChangeText={setStyleBrief}
                  placeholder={`e.g. minimalist geometric emblem for ${project.name} on a deep slate background…`}
                  placeholderTextColor={colors.textMuted}
                  multiline
                  numberOfLines={3}
                  editable={!busy && sortedAgents.length > 0}
                  style={[
                    typography.body,
                    {
                      minHeight: 74,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                      textAlignVertical: 'top',
                    },
                  ]}
                />
              </View>

              <Pressable
                accessibilityRole="button"
                disabled={busy || !selectedAgent}
                onPress={() => void handleAskAgentToGenerate()}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.sm,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: busy || !selectedAgent ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                {sendingPrompt ? (
                  <BridgeLoader size="xs" tone="accent" accessibilityLabel="Sending request" />
                ) : (
                  <Icon name="sparkles" size={16} color={colors.accent} />
                )}
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                  {sendingPrompt
                    ? 'Sending to #general…'
                    : selectedAgent
                      ? `Ask @${selectedAgent.agent_id} to Generate`
                      : 'Select an Agent'}
                </Text>
              </Pressable>
            </View>

            {errorMsg ? (
              <View
                style={{
                  padding: spacing.md,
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
          <KeyboardSpacer closedHeight={0} />
        </View>
      </View>
    </Modal>
  );
}
