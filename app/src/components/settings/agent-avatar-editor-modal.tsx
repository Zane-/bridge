import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
import * as ImagePicker from 'expo-image-picker';
import React, { useCallback, useEffect, useState } from 'react';
import { Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

const WEB_AVATAR_DIM = 512;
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

async function prepareWebAvatarDataUrl(file: File): Promise<string> {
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
    const targetSide = Math.min(side, WEB_AVATAR_DIM);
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

export interface AgentAvatarTarget {
  agent_id: string;
  display_name?: string | null;
  avatar_url?: string | null;
}

export interface AgentAvatarEditorModalProps {
  visible: boolean;
  agent: AgentAvatarTarget | null;
  onClose: () => void;
}

export function AgentAvatarEditorModal({
  visible,
  agent,
  onClose,
}: AgentAvatarEditorModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { setAgentAvatar, showToast } = useBridgeStore();

  const [pendingAvatarBase64, setPendingAvatarBase64] = useState<string | null>(null);
  const [pendingPreviewUri, setPendingPreviewUri] = useState<string | null>(null);
  const [removeAvatar, setRemoveAvatar] = useState(false);
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!visible) return;
    setPendingAvatarBase64(null);
    setPendingPreviewUri(null);
    setRemoveAvatar(false);
    setSaving(false);
    setErrorMsg(null);
  }, [agent?.agent_id, visible]);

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
        void prepareWebAvatarDataUrl(file)
          .then((dataUrl) => {
            setPendingAvatarBase64(dataUrl);
            setPendingPreviewUri(dataUrl);
            setRemoveAvatar(false);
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
        showToast('Allow Photos access in Settings to choose an agent avatar', 'warning');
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
      setPendingAvatarBase64(`data:${mime};base64,${asset.base64}`);
      setPendingPreviewUri(asset.uri);
      setRemoveAvatar(false);
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync().catch(() => {});
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not pick photo');
    }
  }, [showToast]);

  const handleRemove = useCallback(() => {
    setPendingAvatarBase64(null);
    setPendingPreviewUri(null);
    setRemoveAvatar(true);
    setErrorMsg(null);
  }, []);

  const hasCustomAvatar = Boolean(agent?.avatar_url);
  const currentPreviewUrl = removeAvatar ? null : agent?.avatar_url ?? null;
  const canRemove = Boolean(pendingPreviewUri || (!removeAvatar && hasCustomAvatar));
  const hasChanges = pendingAvatarBase64 !== null || (removeAvatar && hasCustomAvatar);

  const handleSave = useCallback(async () => {
    if (!agent || saving || !hasChanges) return;
    setSaving(true);
    setErrorMsg(null);
    try {
      await setAgentAvatar(
        agent.agent_id,
        pendingAvatarBase64 ? { avatar_base64: pendingAvatarBase64 } : { remove_avatar: true },
      );
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not update agent avatar');
    } finally {
      setSaving(false);
    }
  }, [agent, hasChanges, onClose, pendingAvatarBase64, saving, setAgentAvatar]);

  if (!visible || !agent) return null;

  const displayName = agent.display_name || agent.agent_id;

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
            maxWidth: Platform.OS === 'ios' ? undefined : 460,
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
            title="Agent Avatar"
            align="center"
            centerClearance={96}
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel editing agent avatar"
                disabled={saving}
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: saving ? 0.5 : pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.headline, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Save agent avatar"
                disabled={saving || !hasChanges}
                onPress={() => void handleSave()}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: saving || !hasChanges ? 0.45 : pressed ? 0.7 : 1,
                })}
              >
                {saving ? (
                  <BridgeLoader size="xs" tone="accent" accessibilityLabel="Saving avatar" />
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
                accessibilityLabel={`Choose avatar image for ${displayName}`}
                disabled={saving}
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
                      borderRadius: 44,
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
                  <Avatar
                    name={displayName}
                    agentId={agent.agent_id}
                    avatarUrl={currentPreviewUrl}
                    size={88}
                  />
                )}
                <View
                  style={{
                    position: 'absolute',
                    right: -2,
                    bottom: -2,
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
                <Text style={[typography.headline, { color: colors.text }]}>{displayName}</Text>
                <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                  @{agent.agent_id}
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
                  disabled={saving}
                  onPress={() => void handlePickPhoto()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.xs,
                    paddingHorizontal: spacing.md,
                    minHeight: 38,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    backgroundColor: pressed ? colors.accentSoft : colors.canvas,
                  })}
                >
                  <Icon name="photo" size={15} color={colors.accent} />
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    Choose Image
                  </Text>
                </Pressable>

                {canRemove ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={saving}
                    onPress={handleRemove}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.xs,
                      paddingHorizontal: spacing.md,
                      minHeight: 38,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                    })}
                  >
                    <Icon name="trash" size={15} color={colors.danger} />
                    <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>
                      Remove
                    </Text>
                  </Pressable>
                ) : null}
              </View>

              <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
                Stored locally in your Bridge hub database (PNG, JPEG, WebP, or GIF up to 2 MiB). Agents can also update their own avatar via bridge_agent_avatar_set.
              </Text>
            </View>

            {errorMsg ? (
              <Text style={[typography.caption, { color: colors.danger, textAlign: 'center' }]}>
                {errorMsg}
              </Text>
            ) : null}
          </ScrollView>
        </View>
      </View>
    </Modal>
  );
}
