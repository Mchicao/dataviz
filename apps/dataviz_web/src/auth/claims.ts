
export type AuthClaimFailure = 'issuer_mismatch' | 'audience_mismatch' | 'token_expired' | 'invalid_token_response';

export interface ClaimExpectations {
  readonly issuer: string;
  readonly clientId: string;
  readonly nowSeconds: number | null;
  readonly clockSkewSeconds: number;
}

function audiences(value: unknown): string[] | undefined {
  if (typeof value === 'string' && value) {return [value];}
  if (Array.isArray(value) && value.length > 0 && value.every((item) => typeof item === 'string' && item)) {return value as string[];}
  return undefined;
}

export function checkIdTokenClaims(profile: Readonly<Record<string, unknown>>, expected: ClaimExpectations): AuthClaimFailure | null {
  if (typeof profile.sub !== 'string' || !profile.sub) {return 'invalid_token_response';}
  if (profile.iss !== expected.issuer) {return 'issuer_mismatch';}
  const aud = audiences(profile.aud);
  if (!aud || !aud.includes(expected.clientId)) {return 'audience_mismatch';}
  if ((aud.length > 1 || profile.azp !== undefined) && profile.azp !== expected.clientId) {return 'audience_mismatch';}
  if (typeof profile.exp !== 'number') {return 'invalid_token_response';}
  if (expected.nowSeconds !== null && profile.exp + expected.clockSkewSeconds <= expected.nowSeconds) {return 'token_expired';}
  return null;
}
