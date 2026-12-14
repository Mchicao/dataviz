import { authorizedTarget } from '../security/apiOrigin';

export class AuthenticationRequiredError extends Error {
  override readonly name = 'AuthenticationRequiredError';
  constructor() { super('Sign in to continue.'); }
}

export interface AuthorizedFetchOptions {
  readonly appOrigin: string;
  readonly allowedOrigins: readonly string[];
  readonly getAccessToken: () => Promise<string | null | undefined>;
  readonly onUnauthorized: (token: string) => void;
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
    if (token !== null) {headers.set('Authorization', `Bearer ${token}`);}

    const request = input instanceof Request
      ? new Request(input, { ...init, headers, redirect: 'error', cache: 'no-store', credentials: 'omit' })
      : new Request(target.href, { ...init, headers, redirect: 'error', cache: 'no-store', credentials: 'omit' });
    const response = await (options.baseFetch ?? globalThis.fetch)(request);
    if (response.status === 401 && token !== null) {options.onUnauthorized(token);}
    return response;
  };
}
