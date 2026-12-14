export class AuthorizationOriginError extends Error {
  override readonly name = 'AuthorizationOriginError';
  constructor() { super('Request origin is not allowed to receive credentials.'); }
}

export function authorizedTarget(input: string, appOrigin: string, allowed: ReadonlySet<string>): URL {
  let target: URL;
  try { target = new URL(input, appOrigin); } catch { throw new AuthorizationOriginError(); }
  if ((target.protocol !== 'https:' && target.protocol !== 'http:') || target.username || target.password || !allowed.has(target.origin)) {
    throw new AuthorizationOriginError();
  }
  return target;
}

export function validateLegacyAuthTarget(endpoint: string, configuredBase?: string): void {
  const appOrigin = globalThis.location?.origin ?? 'http://localhost';
  const allowed = new Set([appOrigin]);
  if (configuredBase) {
    try { allowed.add(new URL(configuredBase, appOrigin).origin); } catch { throw new AuthorizationOriginError(); }
  }
  authorizedTarget(endpoint, globalThis.document?.baseURI ?? appOrigin, allowed);
}
