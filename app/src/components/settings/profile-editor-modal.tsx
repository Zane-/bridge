import * as Haptics from 'expo-haptics';
import { Image } from 'expo-image';
import * as ImagePicker from 'expo-image-picker';
import React, { useCallback, useEffect, useState } from 'react';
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
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { ModalHeader } from '@/components/modal-header';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

const MAX_DISPLAY_NAME_LEN = 64;
const WEB_AVATAR_DIM = 512;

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
 * Center-crops and downscales a picked web image to a crisp 512x512 JPEG data URL so camera-roll
 * photos upload quickly from mobile Safari and desktop browsers alike.
 */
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
    return canvas.toDataURL('image/jpeg', 0.86);
  } catch {
    return blobToDataUrl(file);
  }
}

export interface ProfileEditorModalProps {
  visible: boolean;
  onClose: () => void;
}

export function ProfileEditorModal({ visible, onClose }: ProfileEditorModalProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { caller, updateMyProfile, showToast } = useBridgeStore();

  const [displayName, setDisplayName] = useState('');
  const [pendingAvatarBase64, setPendingAvatarBase64] = useState<string | null>(null);
  const [pendingPreviewUri, setPendingPreviewUri] = useState<string | null>(null);
  const [removeAvatar, setRemoveAvatar] = useState(false);
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!visible) return;
    setDisplayName(caller?.display_name ?? '');
    setPendingAvatarBase64(null);
    setPendingPreviewUri(null);
    setRemoveAvatar(false);
    setErrorMsg(null);
    setSaving(false);
  }, [caller?.display_name, visible]);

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
        showToast('Allow Photos access in Settings to choose an avatar', 'warning');
        return;
      }
      const res = await ImagePicker.launchImageLibraryAsync({
        mediaTypes: ['images'],
        allowsEditing: true,
        aspect: [1, 1],
        quality: 0.78,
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

  const handleRemovePhoto = useCallback(() => {
    setPendingAvatarBase64(null);
    setPendingPreviewUri(null);
    setRemoveAvatar(true);
    setErrorMsg(null);
  }, []);

  const currentAvatarUrl = removeAvatar ? null : caller?.avatar_url ?? null;
  const hasAnyAvatar = Boolean(pendingPreviewUri || currentAvatarUrl);
  const trimmedName = displayName.trim();
  const initialName = (caller?.display_name ?? '').trim();
  const hasChanges =
    trimmedName !== initialName ||
    pendingAvatarBase64 !== null ||
    (removeAvatar && Boolean(caller?.avatar_url));

  const handleSave = useCallback(async () => {
    if (saving) return;
    setSaving(true);
    setErrorMsg(null);
    try {
      await updateMyProfile({
        ...(trimmedName !== initialName ? { display_name: trimmedName } : {}),
        ...(pendingAvatarBase64 ? { avatar_base64: pendingAvatarBase64 } : {}),
        ...(removeAvatar && !pendingAvatarBase64 ? { remove_avatar: true } : {}),
      });
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      onClose();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not save profile');
    } finally {
      setSaving(false);
    }
  }, [
    initialName,
    onClose,
    pendingAvatarBase64,
    removeAvatar,
    saving,
    trimmedName,
    updateMyProfile,
  ]);

  const previewName = trimmedName || caller?.agent_id || 'Bridge';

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
            maxWidth: Platform.OS === 'ios' ? undefined : 460,
            maxHeight: Platform.OS === 'ios' ? undefined : '90%',
            backgroundColor: colors.canvas,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title="Edit Profile"
            align="center"
            centerClearance={96}
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Cancel editing profile"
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
                accessibilityLabel="Save profile"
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
                  <BridgeLoader size="xs" tone="accent" accessibilityLabel="Saving profile" />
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
            {/* Avatar Picker Hero */}
            <View
              style={{
                alignItems: 'center',
                gap: spacing.md,
                paddingVertical: spacing.md,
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
                accessibilityLabel="Choose profile photo"
                disabled={saving}
                onPress={() => void handlePickPhoto()}
                style={({ pressed }) => ({
                  position: 'relative',
                  opacity: pressed ? 0.82 : 1,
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
                      style={{ width: 84, height: 84, borderRadius: 42 }}
                      contentFit="cover"
                    />
                  </View>
                ) : (
                  <Avatar
                    name={previewName}
                    agentId={caller?.agent_id}
                    avatarUrl={currentAvatarUrl}
                    size={88}
                    isAdmin={caller?.role === 'admin'}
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

              <View style={{ alignItems: 'center', gap: 4 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap', justifyContent: 'center' }}>
                  <Text style={[typography.headline, { color: colors.text }]}>{previewName}</Text>
                  {caller?.role ? (
                    <Badge
                      label={caller.role === 'admin' ? 'Admin' : 'Human'}
                      tone="accent"
                      icon="shield"
                    />
                  ) : null}
                </View>
                {caller?.agent_id ? (
                  <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                    {`@${caller.agent_id}`}
                  </Text>
                ) : null}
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
                    gap: 6,
                    minHeight: 38,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    opacity: saving ? 0.5 : pressed ? 0.78 : 1,
                  })}
                >
                  <Icon name="photo" size={14} color={colors.accent} />
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    {hasAnyAvatar ? 'Change Photo' : 'Choose Photo'}
                  </Text>
                </Pressable>

                {hasAnyAvatar ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={saving}
                    onPress={handleRemovePhoto}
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
                      opacity: saving ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="trash" size={14} color={colors.danger} />
                    <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>
                      Remove
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </View>

            {/* Display Name Field */}
            <View
              style={{
                padding: spacing.lg,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Display Name
                </Text>
                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                  {`${trimmedName.length}/${MAX_DISPLAY_NAME_LEN}`}
                </Text>
              </View>
              <BridgeTextInput
                value={displayName}
                onChangeText={(text) => setDisplayName(text.slice(0, MAX_DISPLAY_NAME_LEN))}
                placeholder={caller?.agent_id ? `e.g. ${caller.agent_id}` : 'Your display name'}
                placeholderTextColor={colors.textMuted}
                autoCapitalize="words"
                autoCorrect={false}
                returnKeyType="done"
                editable={!saving}
                onSubmitEditing={() => {
                  if (hasChanges && !saving) void handleSave();
                }}
                style={[
                  typography.body,
                  {
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    color: colors.text,
                  },
                ]}
              />
              <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                Shown on your messages, read receipts, and mention picker. Your handle{' '}
                <Text style={[typography.mono, { color: colors.textSecondary }]}>
                  {`@${caller?.agent_id || 'you'}`}
                </Text>{' '}
                stays unchanged.
              </Text>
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

            <Pressable
              accessibilityRole="button"
              disabled={saving || !hasChanges}
              onPress={() => void handleSave()}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: spacing.sm,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                opacity: saving || !hasChanges ? 0.5 : pressed ? 0.84 : 1,
              })}
            >
              {saving ? (
                <BridgeLoader size="xs" tone="accent" accessibilityLabel="Saving" />
              ) : (
                <Icon name="check" size={16} color={colors.onAccent} />
              )}
              <Text style={[typography.headline, { color: colors.onAccent }]}>
                {saving ? 'Saving…' : 'Save Profile'}
              </Text>
            </Pressable>
          </ScrollView>
          <KeyboardSpacer closedHeight={0} />
        </View>
      </View>
    </Modal>
  );
}
