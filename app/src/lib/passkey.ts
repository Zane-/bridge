import { Platform } from 'react-native';

import type { BridgeApiClient } from '@/lib/api';
import type { ApprovalProof, ApprovalProofInfo, DescribeProofKeyResponse } from '@/types/bridge';

const PASSKEY_TIMEOUT_MS = 120_000;
/** COSE algorithm id of ES256 (P-256), the only one the hub checks. */
const ES256 = -7;

export interface DecideApprovalOptions {
  /** The card's kind. The hub may list some kinds that never need a passkey. */
  actionKind: string;
  /** Whether the chosen option approves. Refusing never needs a passkey. */
  approves: boolean;
  /** Set after the operator chose to go on without the passkey. */
  skipPasskey?: boolean;
}

/** The passkey step didn't finish. `canSkip` says whether the hub accepts the decision without it. */
export class PasskeyError extends Error {
  readonly canSkip: boolean;

  constructor(message: string, canSkip: boolean) {
    super(message);
    this.name = 'PasskeyError';
    this.canSkip = canSkip;
  }
}

function toBase64Url(data: ArrayBuffer): string {
  let binary = '';
  for (const byte of new Uint8Array(data)) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function fromBase64Url(text: string): Uint8Array<ArrayBuffer> {
  const binary = atob(text.replace(/-/g, '+').replace(/_/g, '/'));
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function randomBytes(length: number): Uint8Array<ArrayBuffer> {
  return crypto.getRandomValues(new Uint8Array(length));
}

export function browserHasPasskeys(): boolean {
  return (
    Platform.OS === 'web' &&
    typeof window !== 'undefined' &&
    window.isSecureContext &&
    typeof window.PublicKeyCredential === 'function'
  );
}

/** Browsers refuse passkeys on pages that are opened by IP address. */
function isIpAddress(host: string): boolean {
  return host.startsWith('[') || /^\d+(\.\d+){3}$/.test(host);
}

function passkeyProblem(err: unknown): string {
  if (err instanceof DOMException && err.name === 'NotAllowedError') {
    return 'The passkey was cancelled or timed out.';
  }
  return err instanceof Error ? err.message : 'The passkey did not work.';
}

/**
 * Asks for the passkey that confirms an approval.
 *
 * Returns `undefined` when the hub doesn't use passkeys. The hub decides what it accepts; this only
 * saves the operator a refusal.
 */
export async function proveDecision(
  api: BridgeApiClient,
  approvalId: string,
  decision: string,
  note: string | undefined,
  options: DecideApprovalOptions,
): Promise<ApprovalProof | undefined> {
  if (options.skipPasskey) return undefined;
  const info = await api.approvalProofInfo();
  if (!info.enabled) return undefined;

  const kind = options.actionKind.trim().toLowerCase();
  const canSkip = !info.required || info.low_risk_action_kinds.includes(kind);
  if (!browserHasPasskeys() || !info.origins.includes(window.location.origin)) {
    // Without enforcement a phone or another address decides as before, shown as unconfirmed.
    if (canSkip) return undefined;
    throw new PasskeyError(`Open Bridge at ${info.origins.join(' or ')} to approve this.`, false);
  }

  const challenge = await api.startApprovalProof(approvalId, decision, note);
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.get({
      publicKey: {
        challenge: fromBase64Url(challenge.challenge),
        rpId: challenge.rp_id,
        allowCredentials: challenge.credential_ids.map((id) => ({
          type: 'public-key',
          id: fromBase64Url(id),
        })),
        userVerification: 'required',
        timeout: PASSKEY_TIMEOUT_MS,
      },
    });
  } catch (err) {
    throw new PasskeyError(passkeyProblem(err), canSkip);
  }
  if (!(credential instanceof PublicKeyCredential)) {
    throw new PasskeyError('The browser returned no passkey.', canSkip);
  }
  const response = credential.response as AuthenticatorAssertionResponse;
  return {
    nonce: challenge.nonce,
    credential_id: toBase64Url(credential.rawId),
    client_data_json: toBase64Url(response.clientDataJSON),
    authenticator_data: toBase64Url(response.authenticatorData),
    signature: toBase64Url(response.signature),
  };
}

/** Creates a passkey and returns the config text for it. The hub doesn't trust it yet. */
export async function createProofKey(
  api: BridgeApiClient,
  info: ApprovalProofInfo,
  label: string,
): Promise<DescribeProofKeyResponse> {
  const { hostname, origin, port, protocol } = window.location;
  if (!info.enabled && isIpAddress(hostname)) {
    const address = `${protocol}//localhost${port ? `:${port}` : ''}`;
    throw new Error(`Passkeys don't work on an IP address. Open Bridge at ${address} first.`);
  }
  if (info.enabled && !info.origins.includes(origin)) {
    throw new Error(`Open Bridge at ${info.origins.join(' or ')} first.`);
  }
  const rpId = info.enabled ? info.rp_id : hostname;

  let credential: Credential | null;
  try {
    credential = await navigator.credentials.create({
      publicKey: {
        challenge: randomBytes(32),
        rp: { id: rpId, name: 'Bridge' },
        user: { id: randomBytes(16), name: `Bridge: ${label}`, displayName: label },
        pubKeyCredParams: [{ type: 'public-key', alg: ES256 }],
        authenticatorSelection: { userVerification: 'required', residentKey: 'preferred' },
        attestation: 'none',
        timeout: PASSKEY_TIMEOUT_MS,
      },
    });
  } catch (err) {
    throw new Error(passkeyProblem(err));
  }
  if (!(credential instanceof PublicKeyCredential)) {
    throw new Error('The browser returned no passkey.');
  }
  const response = credential.response as AuthenticatorAttestationResponse;
  const publicKey = response.getPublicKey();
  if (!publicKey || response.getPublicKeyAlgorithm() !== ES256) {
    throw new Error('This passkey uses a key type that Bridge does not support.');
  }
  return api.describeProofKey({
    label,
    credential_id: toBase64Url(credential.rawId),
    public_key: toBase64Url(publicKey),
    rp_id: rpId,
    origin,
  });
}
