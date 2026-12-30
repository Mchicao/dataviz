
export type AuthDisabledReason = 'unconfigured' | 'disabled' | 'invalid_config';

export type DirectSignInProvider = 'google' | 'microsoft';

export interface DirectSignInOption {
  readonly provider: DirectSignInProvider;
  readonly param: string;
}

export interface OidcAuthConfig {
  readonly kind: 'oidc';
  readonly appOrigin: string;
  readonly authority: string;
  readonly issuer: string;
  readonly clientId: string;
  readonly resource: string;
  readonly scopes: readonly string[];
  readonly callbackPath: string;
  readonly signedOutPath: string;
  readonly returnPathPrefixes: readonly string[];
  readonly defaultReturnPath: string;
  readonly apiOrigins: readonly string[];
  readonly directSignIn: readonly DirectSignInOption[];
  readonly organizations: boolean;
  readonly prompt?: 'login' | 'consent';
}

interface LocalDemoAuthConfig {
  readonly kind: 'local-demo';
  readonly appOrigin: string;
}

interface DisabledAuthConfig {
  readonly kind: 'disabled';
  readonly reason: AuthDisabledReason;
  readonly problems: readonly string[];
}

export type AuthConfig = OidcAuthConfig | LocalDemoAuthConfig | DisabledAuthConfig;

const LOOPBACK_HOSTS = new Set(['localhost', '127.0.0.1', '[::1]']);
const CLIENT_ID = /^[\w.~-]{1,128}$/;
const SCOPE = /^[\w:./-]{1,64}$/;
const APP_PATH = /^\/(?:[\w-]+(?:\/[\w-]+)*)?$/;
const SECRET_KEYS = ['clientSecret', 'client_secret', 'secret'];
const DEFAULT_SCOPES = ['openid', 'profile', 'email', 'offline_access'];
const LOGTO_ORG_SCOPE = 'urn:logto:scope:organizations';
const DIRECT_SIGN_IN_ALLOWED: Readonly<Record<string, DirectSignInOption>> = {
  google: { provider: 'google', param: 'social:google' },
  microsoft: { provider: 'microsoft', param: 'social:azuread' },
  'social:google': { provider: 'google', param: 'social:google' },
  'social:azuread': { provider: 'microsoft', param: 'social:azuread' },
  'social:microsoft': { provider: 'microsoft', param: 'social:microsoft' },
};

function parseDirectSignIn(value: unknown): DirectSignInOption[] | undefined {
  if (value === undefined) {return [];}
  if (!Array.isArray(value) || value.length > 2) {return undefined;}
  const seen = new Set<DirectSignInProvider>();
  const parsed: DirectSignInOption[] = [];
  for (const item of value) {
    if (typeof item !== 'string' || !Object.hasOwn(DIRECT_SIGN_IN_ALLOWED, item)) {return undefined;}
    const option = DIRECT_SIGN_IN_ALLOWED[item];
    if (seen.has(option.provider)) {return undefined;}
    seen.add(option.provider);
    parsed.push(option);
  }
  return parsed;
}

export function isTrustedTransport(url: URL): boolean {
  return url.protocol === 'https:' || (url.protocol === 'http:' && LOOPBACK_HOSTS.has(url.hostname));
}

function parseAbsolute(value: unknown, { allowPath }: { allowPath: boolean }): URL | undefined {
  if (typeof value !== 'string' || value.length > 2048) {return undefined;}
  let url: URL;
  try { url = new URL(value); } catch { return undefined; }
  if (!isTrustedTransport(url) || url.username || url.password || url.search || url.hash) {return undefined;}
  if (!allowPath && (url.pathname !== '/' || value !== url.origin)) {return undefined;}
  return url;
}

export function isCallbackPath(value: unknown): value is string {
  return typeof value === 'string' && value !== '/' && APP_PATH.test(value);
}

function parsePath(value: unknown, fallback: string): string | undefined {
  if (value === undefined) {return fallback;}
  return typeof value === 'string' && APP_PATH.test(value) ? value : undefined;
}

export function parseAuthBootstrap(raw: unknown, pageOrigin: string): AuthConfig {
  if (raw === undefined || raw === null) {return { kind: 'disabled', reason: 'unconfigured', problems: [] };}
  if (typeof raw !== 'object' || Array.isArray(raw)) {return { kind: 'disabled', reason: 'invalid_config', problems: ['auth'] };}
  const input = raw as Record<string, unknown>;
  if (input.mode === 'disabled') {return { kind: 'disabled', reason: 'disabled', problems: [] };}

  const origin = parseAbsolute(pageOrigin, { allowPath: false });
  if (!origin) {return { kind: 'disabled', reason: 'invalid_config', problems: ['appOrigin'] };}
  if (input.mode === 'local-demo') {return { kind: 'local-demo', appOrigin: origin.origin };}
  if (input.mode !== 'oidc') {return { kind: 'disabled', reason: 'invalid_config', problems: ['mode'] };}

  const problems: string[] = [];
  for (const key of SECRET_KEYS) {if (key in input) {problems.push(key);}}

  const authority = parseAbsolute(input.authority, { allowPath: true });
  if (!authority) {problems.push('authority');}
  const issuer = input.issuer === undefined ? authority : parseAbsolute(input.issuer, { allowPath: true });
  if (!issuer) {problems.push('issuer');}
  const clientId = typeof input.clientId === 'string' && CLIENT_ID.test(input.clientId) ? input.clientId : undefined;
  if (!clientId) {problems.push('clientId');}
  const resource = parseAbsolute(input.resource, { allowPath: true });
  if (!resource) {problems.push('resource');}

  const scopes = input.scopes === undefined ? DEFAULT_SCOPES : input.scopes;
  const validScopes = Array.isArray(scopes) && scopes.length <= 20
    && scopes.every((scope) => typeof scope === 'string' && SCOPE.test(scope)) && scopes.includes('openid');
  if (!validScopes) {problems.push('scopes');}

  const callbackPath = parsePath(input.callbackPath, '/auth/callback');
  if (!isCallbackPath(callbackPath)) {problems.push('callbackPath');}
  const signedOutPath = parsePath(input.signedOutPath, '/');
  if (!signedOutPath) {problems.push('signedOutPath');}

  const prefixes = input.returnPathPrefixes === undefined ? ['/app'] : input.returnPathPrefixes;
  const validPrefixes = Array.isArray(prefixes) && prefixes.length > 0 && prefixes.length <= 20
    && prefixes.every((prefix) => typeof prefix === 'string' && APP_PATH.test(prefix) && prefix !== '/' && prefix !== callbackPath);
  if (!validPrefixes) {problems.push('returnPathPrefixes');}

  const apiOrigins = input.apiOrigins === undefined ? [origin.origin] : input.apiOrigins;
  const validOrigins = Array.isArray(apiOrigins) && apiOrigins.length > 0 && apiOrigins.length <= 10
    && apiOrigins.every((value) => parseAbsolute(value, { allowPath: false }) !== undefined);
  if (!validOrigins) {problems.push('apiOrigins');}

  const directSignIn = parseDirectSignIn(input.directSignIn);
  if (!directSignIn) {problems.push('directSignIn');}

  const organizations = input.organizations === undefined ? false : input.organizations;
  if (typeof organizations !== 'boolean') {problems.push('organizations');}

  const { prompt } = input;
  const validPrompt = prompt === 'login' || prompt === 'consent' ? prompt : undefined;
  if (prompt !== undefined && !validPrompt) {problems.push('prompt');}

  if (problems.length > 0 || !authority || !issuer || !clientId || !resource || !callbackPath || !signedOutPath || !directSignIn || typeof organizations !== 'boolean') {
    return { kind: 'disabled', reason: 'invalid_config', problems };
  }
  const returnPathPrefixes = prefixes as string[];
  const baseScopes = [...(scopes as string[])];
  const resolvedScopes = organizations
    ? [...new Set([...baseScopes, 'offline_access', LOGTO_ORG_SCOPE])]
    : baseScopes;
  return {
    kind: 'oidc',
    appOrigin: origin.origin,
    authority: input.authority as string,
    issuer: (input.issuer ?? input.authority) as string,
    clientId,
    resource: input.resource as string,
    scopes: resolvedScopes,
    callbackPath,
    signedOutPath,
    returnPathPrefixes: [...returnPathPrefixes],
    defaultReturnPath: returnPathPrefixes[0],
    apiOrigins: [...new Set(apiOrigins as string[])],
    directSignIn,
    organizations,
    ...(validPrompt ? { prompt: validPrompt } : {}),
  };
}
