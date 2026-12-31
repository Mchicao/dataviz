import { authorizedTarget } from '../security/apiOrigin';
import { mapServerAuthResponse, readServerErrorCode } from './serverErrors';
import type { AuthAccessProblem } from './serverErrors';

export class AuthenticationRequiredError extends Error {
  override readonly name = 'AuthenticationRequiredError';
  constructor() { super('Sign in to continue.'); }
}

export interface AuthorizedFetchOptions {
  readonly appOrigin: string;
  readonly allowedOrigins: readonly string[];
  readonly getAccessToken: () => Promise<string | null | undefined>;
  readonly onUnauthorized: (token: string) => void | Promise<void>;
  readonly onAccessProblem?: (token: string, problem: AuthAccessProblem) => void | Promise<void>;
  readonly onAuthorizedSuccess?: (token: string) => void | Promise<void>;
  readonly baseFetch?: typeof fetch;
}

function requestUrl(input: RequestInfo | URL): string {
  if (input instanceof URL) {return input.href;}
  if (typeof Request !== 'undefined' && input instanceof Request) {return input.url;}
  return String(input);
}

export function createAuthorizedFetch(options: AuthorizedFetchOptions): typeof fetch {
  const allowed = new Set(options.allowedOrigins);
  return async (input, init) => {
    const target = authorizedTarget(requestUrl(input), options.appOrigin, allowed);
    const token = await options.getAccessToken();
    if (token === undefined) {throw new AuthenticationRequiredError();}

    const headers = new Headers(input instanceof Request ? input.headers : undefined);
    new Headers(init?.headers).forEach((value, key) => headers.set(key, value));
    headers.delete('authorization');
    const method = (init?.method ?? (input instanceof Request ? input.method : 'GET')).toUpperCase();
    if (['POST', 'PATCH', 'DELETE'].includes(method) && !headers.has('Idempotency-Key')
      && /\/(?:invitations|upload-links|uploads|bookmarks(?:\/[^/]+(?:\/share)?)?|analysis(?:\/[^/]+\/replay)?|data-roles|connector-credentials\/[^/]+|data-sources\/credentials|revoke|role|remove)$/.test(target.pathname)) {
      headers.set('Idempotency-Key', crypto.randomUUID());
    }
    if (token !== null) {headers.set('Authorization', `Bearer ${token}`);}

    const request = input instanceof Request
      ? new Request(input, { ...init, headers, redirect: 'error', cache: 'no-store', credentials: 'omit' })
      : new Request(target.href, { ...init, headers, redirect: 'error', cache: 'no-store', credentials: 'omit' });
    const response = await (options.baseFetch ?? globalThis.fetch)(request);
    if (token !== null) {
      if (response.status === 401 || response.status === 403) {
        const code = await readServerErrorCode(response);
        const outcome = mapServerAuthResponse(response.status, code);
        if (outcome?.kind === 'session_rejected') {await options.onUnauthorized(token);}
        else if (outcome?.kind === 'access_problem') {await options.onAccessProblem?.(token, outcome.problem);}
      } else if (response.ok) {
        await options.onAuthorizedSuccess?.(token);
      }
    }
    return response;
  };
}
