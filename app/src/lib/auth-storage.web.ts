export interface StoredCredentials {
  serverUrl: string;
  token: string;
}

export function getDefaultServerUrl(): string {
  if (typeof window !== 'undefined' && window.location?.origin) {
    return window.location.origin.replace(/\/+$/, '');
  }
  return '';
}

/**
 * Web clients authenticate strictly via the server's HttpOnly `bridge_session` cookie
 * (`POST /api/auth/session` + `credentials: 'include'`). Zero bearer tokens are ever
 * persisted in `localStorage` or `sessionStorage`.
 */
export async function loadStoredCredentials(): Promise<StoredCredentials> {
  return {
    serverUrl: getDefaultServerUrl(),
    token: '',
  };
}

export async function saveStoredCredentials(_creds: StoredCredentials): Promise<void> {
  // Intentionally a no-op on Web: session state lives in the HttpOnly cookie.
}

export async function clearStoredCredentials(_keepServerUrl = true): Promise<void> {
  // Intentionally a no-op on Web: cleared server-side via DELETE /api/auth/session.
}
