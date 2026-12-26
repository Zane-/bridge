import { requireOptionalNativeModule } from 'expo-modules-core';
import { Platform } from 'react-native';

export interface NativePastedImageEvent {
  dataBase64: string;
  mimeType: string;
  filename: string;
}

interface BridgeImagePasteNativeModule {
  addListener: (
    eventName: 'onImagePaste',
    listener: (event: NativePastedImageEvent) => void,
  ) => { remove: () => void };
}

const nativeModule =
  Platform.OS === 'ios'
    ? requireOptionalNativeModule<BridgeImagePasteNativeModule>('BridgeImagePaste')
    : null;

/**
 * Subscribes to native iOS cursor-tap "Paste" image events when running inside the compiled
 * native iOS app. Safely returns a no-op unsubscribe on Web, Android, and Expo Go.
 */
export function subscribeNativeImagePaste(
  onPaste: (event: NativePastedImageEvent) => void,
): () => void {
  if (!nativeModule?.addListener) {
    return () => {};
  }
  const sub = nativeModule.addListener('onImagePaste', onPaste);
  return () => {
    sub?.remove?.();
  };
}
