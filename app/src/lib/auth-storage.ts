import * as SecureStore from 'expo-secure-store';

const SERVER_URL_KEY = 'bridge_server_url';
const BEARER_TOKEN_KEY = 'bridge_bearer_token';

export interface StoredCredentials {
  serverUrl: string;
  token: string;
}

export async function loadStoredCredentials(): Promise<StoredCredentials> {
  try {
    const [serverUrl, token] = await Promise.all([
      SecureStore.getItemAsync(SERVER_URL_KEY),
      SecureStore.getItemAsync(BEARER_TOKEN_KEY),
    ]);
    return {
      serverUrl: (serverUrl ?? '').trim().replace(/\/+$/, ''),
      token: (token ?? '').trim(),
    };
  } catch {
    return { serverUrl: '', token: '' };
  }
}

export async function saveStoredCredentials(creds: StoredCredentials): Promise<void> {
  const cleanUrl = creds.serverUrl.trim().replace(/\/+$/, '');
  const cleanToken = creds.token.trim();
  await SecureStore.setItemAsync(SERVER_URL_KEY, cleanUrl);
  if (cleanToken) {
    await SecureStore.setItemAsync(BEARER_TOKEN_KEY, cleanToken);
  } else {
    await SecureStore.deleteItemAsync(BEARER_TOKEN_KEY);
  }
}

export async function clearStoredCredentials(keepServerUrl = true): Promise<void> {
  try {
    await SecureStore.deleteItemAsync(BEARER_TOKEN_KEY);
    if (!keepServerUrl) {
      await SecureStore.deleteItemAsync(SERVER_URL_KEY);
    }
  } catch {
    // Ignore secure store errors on sign out
  }
}

export function getDefaultServerUrl(): string {
  return '';
}
