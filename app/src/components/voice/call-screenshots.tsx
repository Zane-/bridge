import * as ImagePicker from 'expo-image-picker';
import { Image } from 'expo-image';
import { useFocusEffect } from 'expo-router';
import React, { useCallback, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RichText } from '@/components/rich-text';
import { type CallImage, MAX_PROPOSAL_SCREENSHOTS } from '@/lib/voice';
import { useBridgeMedia, useBridgeStore } from '@/state/bridge-store';
import { useVoiceStore } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

/** Shared screenshots as thumbnails that open full size. */
export function CallScreenshots({ ids }: { ids: readonly string[] }) {
  if (ids.length === 0) return null;
  return (
    <RichText
      selectable={false}
      content={ids.map((id) => `![Image](/api/attachments/${encodeURIComponent(id)})`).join('\n\n')}
    />
  );
}

/** Chooses which of the call's screenshots go with a proposal. */
export function ScreenshotPicker({
  available,
  selected,
  onChange,
}: {
  available: readonly string[];
  selected: readonly string[];
  onChange: (next: string[]) => void;
}) {
  const { colors } = useAppTheme();
  const { serverUrl, authToken } = useBridgeMedia();
  const base = serverUrl.trim().replace(/\/+$/, '');
  const headers =
    Platform.OS !== 'web' && authToken ? { Authorization: `Bearer ${authToken}` } : undefined;
  if (available.length === 0) return null;

  return (
    <View style={{ gap: 4 }}>
      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
        Screenshots
      </Text>
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
        {available.map((id, index) => {
          const chosen = selected.includes(id);
          const full = !chosen && selected.length >= MAX_PROPOSAL_SCREENSHOTS;
          return (
            <Pressable
              key={id}
              accessibilityRole="checkbox"
              accessibilityLabel={`Attach screenshot ${index + 1}`}
              accessibilityState={{ checked: chosen, disabled: full }}
              disabled={full}
              onPress={() =>
                onChange(chosen ? selected.filter((other) => other !== id) : [...selected, id])
              }
              style={({ pressed }) => ({
                borderRadius: radius.sm,
                borderWidth: 2,
                borderColor: chosen ? colors.accent : colors.border,
                overflow: 'hidden',
                opacity: full ? 0.4 : pressed ? 0.8 : 1,
              })}
            >
              <Image
                source={{ uri: `${base}/api/attachments/${encodeURIComponent(id)}`, headers }}
                contentFit="cover"
                style={{ width: 84, height: 60 }}
              />
              {chosen ? (
                <View
                  style={{
                    position: 'absolute',
                    top: 3,
                    right: 3,
                    padding: 2,
                    borderRadius: radius.full,
                    backgroundColor: colors.accent,
                  }}
                >
                  <Icon name="check" size={10} color={colors.onAccent} />
                </View>
              ) : null}
            </Pressable>
          );
        })}
      </View>
    </View>
  );
}

function readAsDataUri(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () =>
      typeof reader.result === 'string'
        ? resolve(reader.result)
        : reject(new Error('Could not read the image'));
    reader.onerror = () => reject(new Error('Could not read the image'));
    reader.readAsDataURL(blob);
  });
}

/** The image types the hub takes as a screenshot. */
const SCREENSHOT_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];

/** Lets a person in a running call share a screenshot, by picking one or, on the web, pasting it. */
export function ShareScreenshotBar({ call }: { call: Call }) {
  const { colors } = useAppTheme();
  const { showToast } = useBridgeStore();
  const { shareScreenshot } = useVoiceStore();
  const [sharing, setSharing] = useState(0);

  const share = useCallback(
    async (read: () => Promise<CallImage>) => {
      setSharing((count) => count + 1);
      try {
        await shareScreenshot(call, await read());
        showToast('Screenshot shared with the call', 'success');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not share the screenshot', 'danger');
      } finally {
        setSharing((count) => count - 1);
      }
    },
    [call, shareScreenshot, showToast],
  );

  const shareFile = useCallback(
    (file: File) =>
      share(async () => ({
        filename: file.name || `screenshot-${Date.now()}.png`,
        content_type: file.type || 'image/png',
        data_base64: await readAsDataUri(file),
      })),
    [share],
  );

  // Only while this screen is on top: screens under it stay mounted and take pastes of their own.
  useFocusEffect(
    useCallback(() => {
      if (Platform.OS !== 'web') return undefined;
      const win = globalThis as unknown as {
        addEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
        removeEventListener?: (t: string, fn: (e: ClipboardEvent) => void) => void;
      };
      const onPaste = (e: ClipboardEvent) => {
        // Text that happens to carry a picture too is still a text paste.
        if (e.clipboardData?.getData('text/plain')) return;
        const images = Array.from(e.clipboardData?.items ?? []).filter((item) =>
          item.type.startsWith('image/'),
        );
        for (const image of images) {
          // Refused here, before an upload leaves a file nothing points at.
          if (!SCREENSHOT_TYPES.includes(image.type)) {
            showToast('Share a PNG, JPEG, GIF or WebP screenshot', 'warning');
            continue;
          }
          const file = image.getAsFile();
          if (!file) continue;
          e.preventDefault();
          void shareFile(file);
        }
      };
      win.addEventListener?.('paste', onPaste);
      return () => win.removeEventListener?.('paste', onPaste);
    }, [shareFile, showToast]),
  );

  const pick = async () => {
    if (Platform.OS === 'web') {
      const doc = (globalThis as unknown as { document?: Document }).document;
      if (!doc) return;
      const input = doc.createElement('input');
      input.type = 'file';
      input.accept = SCREENSHOT_TYPES.join(',');
      input.onchange = () => {
        const file = input.files?.[0];
        if (file) void shareFile(file);
      };
      input.click();
      return;
    }
    try {
      const permission = await ImagePicker.requestMediaLibraryPermissionsAsync();
      if (!permission.granted) {
        showToast('Allow Photos access in Settings to share screenshots', 'warning');
        return;
      }
      const result = await ImagePicker.launchImageLibraryAsync({
        mediaTypes: ['images'],
        quality: 0.82,
        base64: true,
      });
      const asset = result.canceled ? undefined : result.assets?.[0];
      if (!asset?.base64) return;
      const base64 = asset.base64;
      const contentType = asset.mimeType || 'image/jpeg';
      await share(async () => ({
        filename: asset.fileName || `screenshot-${Date.now()}.jpg`,
        content_type: contentType,
        data_base64: base64,
      }));
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not pick a screenshot', 'danger');
    }
  };

  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
      <Pressable
        accessibilityRole="button"
        disabled={sharing > 0}
        onPress={() => void pick()}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          gap: 6,
          paddingHorizontal: spacing.sm + 2,
          paddingVertical: 6,
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.border,
          backgroundColor: colors.surface,
          opacity: sharing > 0 ? 0.6 : pressed ? 0.78 : 1,
        })}
      >
        {sharing > 0 ? (
          <BridgeLoader size="xs" accessibilityLabel="Sharing screenshot" />
        ) : (
          <Icon name="photo" size={14} color={colors.text} />
        )}
        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
          Share screenshot
        </Text>
      </Pressable>
      {Platform.OS === 'web' ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>or paste one</Text>
      ) : null}
    </View>
  );
}
