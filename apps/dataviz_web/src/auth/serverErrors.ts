export type AuthAccessProblem = 'no_company' | 'no_role' | 'access_denied';

export type ServerAuthOutcome =
  | { readonly kind: 'session_rejected' }
  | { readonly kind: 'access_problem'; readonly problem: AuthAccessProblem };

const SERVER_AUTH_CODES: Readonly<Record<string, { readonly status: 401 | 403; readonly outcome: ServerAuthOutcome }>> = {
  OIDC_TOKEN_INVALID: { status: 401, outcome: { kind: 'session_rejected' } },
  OIDC_TENANT_REQUIRED: { status: 403, outcome: { kind: 'access_problem', problem: 'no_company' } },
  OIDC_ROLE_REQUIRED: { status: 403, outcome: { kind: 'access_problem', problem: 'no_role' } },
  OIDC_ACCESS_DENIED: { status: 403, outcome: { kind: 'access_problem', problem: 'access_denied' } },
};

export function mapServerAuthResponse(status: number, code: string | null): ServerAuthOutcome | null {
  if (code && Object.hasOwn(SERVER_AUTH_CODES, code)) {
    const entry = SERVER_AUTH_CODES[code];
    if (entry.status === status) {return entry.outcome;}
  }
  if (status === 401) {return { kind: 'session_rejected' };}
  return null;
}

export async function readServerErrorCode(response: Response): Promise<string | null> {
  try {
    const body: unknown = await response.clone().json();
    if (typeof body === 'object' && body !== null && 'error' in body && typeof body.error === 'string' && body.error) {
      return body.error;
    }
    return null;
  } catch {
    return null;
  }
}
