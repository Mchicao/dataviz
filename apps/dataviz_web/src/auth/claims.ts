
export type AuthClaimFailure = 'issuer_mismatch' | 'audience_mismatch' | 'token_expired' | 'invalid_token_response';

export interface OrganizationInfo {
  readonly id: string;
  readonly name: string;
}

export interface ClaimExpectations {
  readonly issuer: string;
  readonly clientId: string;
  readonly nowSeconds: number | null;
  readonly clockSkewSeconds: number;
}

const ORG_ID = /^[\w-]{1,128}$/;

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

export function readOrganizationsFromClaims(profile: Readonly<Record<string, unknown>>): readonly OrganizationInfo[] {
  const names = new Map<string, string>();
  const orderedIds: string[] = [];
  const seen = new Set<string>();
  const addId = (candidate: unknown) => {
    if (typeof candidate === 'string' && ORG_ID.test(candidate) && !seen.has(candidate)) {
      seen.add(candidate);
      orderedIds.push(candidate);
    }
  };
  if (Array.isArray(profile.organization_data)) {
    for (const item of profile.organization_data) {
      if (typeof item === 'object' && item !== null) {
        const record = item as Record<string, unknown>;
        if (typeof record.id === 'string' && ORG_ID.test(record.id)) {
          if (typeof record.name === 'string' && record.name.trim()) {
            names.set(record.id, record.name.trim());
          }
        }
      }
    }
  }
  if (Array.isArray(profile.organizations)) {
    for (const item of profile.organizations) {addId(item);}
  }
  if (orderedIds.length === 0 && Array.isArray(profile.organization_data)) {
    for (const item of profile.organization_data) {
      if (typeof item === 'object' && item !== null) {addId((item as Record<string, unknown>).id);}
    }
  }
  return orderedIds.map((id) => ({ id, name: names.get(id) ?? id }));
}
