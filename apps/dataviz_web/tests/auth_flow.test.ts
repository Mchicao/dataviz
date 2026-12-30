import type { INavigator } from 'oidc-client-ts';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseAuthBootstrap } from '../src/auth/config';
import type { OidcAuthConfig } from '../src/auth/config';
import { createAuthController } from '../src/auth/controller';
import type { AuthController, AuthSessionEvent } from '../src/auth/controller';
import { AuthenticationRequiredError } from '../src/auth/authorizedFetch';
import { AuthorizationOriginError } from '../src/auth/errors';

const APP = 'https://app.example.test';
const AUTHORITY = 'https://id.example.test/oidc';
const API = 'https://api.example.test';
const RESOURCE = 'https://api.example.test/dataviz';
const TOKEN_ENDPOINT = 'https://id.example.test/oidc/token';
const REVOKE_ENDPOINT = 'https://id.example.test/oidc/token/revocation';
const END_SESSION = 'https://id.example.test/oidc/session/end';

class RecordingStorage implements Storage {
  readonly data = new Map<string, string>();
  readonly written: string[] = [];
  get length() { return this.data.size; }
  clear() { this.data.clear(); }
  getItem(key: string) { return this.data.get(key) ?? null; }
  key(index: number) { return [...this.data.keys()][index] ?? null; }
  removeItem(key: string) { this.data.delete(key); }
  setItem(key: string, value: string) { this.written.push(`${key}=${value}`); this.data.set(key, value); }
}

const base64url = (bytes: Uint8Array) => btoa(String.fromCodePoint(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/[=]+$/, '');
const b64url = (value: unknown) => base64url(new TextEncoder().encode(JSON.stringify(value)));
const s256 = async (verifier: string) => base64url(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
const randomUUID = () => crypto.randomUUID();
const jwt = (claims: Record<string, unknown>) => `${b64url({ alg: 'RS256', typ: 'JWT', kid: 'k1' })}.${b64url(claims)}.c2lnbmF0dXJl`;
const opaque = () => `${randomUUID()}${randomUUID()}`.replaceAll('-', '');

interface ApiCall { url: string; authorization: string | null }
interface ProviderOptions {
  metadata?: Record<string, unknown>;
  idClaims?: (base: Record<string, unknown>) => Record<string, unknown>;
  expiresIn?: number;
  refreshStatus?: number;
  revokeStatus?: number;
  apiStatus?: number | (() => Promise<number>);
  apiBody?: unknown | (() => unknown);
  rotateRefresh?: boolean;
  orgRefreshStatus?: number | ((orgId: string | null) => number);
}

function createProvider(options: ProviderOptions = {}) {
  const subject = randomUUID();
  const email = `${randomUUID().slice(0, 8)}@example.test`;
  const issued = { access: [] as string[], refresh: [] as string[], id: [] as string[] };
  const tokenBodies: URLSearchParams[] = [];
  const revokeBodies: URLSearchParams[] = [];
  const apiCalls: ApiCall[] = [];
  const codes = new Map<string, { challenge: string; nonce: string | null }>();

  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
  const tokenResponse = (nonce: string | null) => {
    const access = opaque();
    const refresh = opaque();
    issued.access.push(access);
    issued.refresh.push(refresh);
    const now = Math.floor(Date.now() / 1000);
    const base: Record<string, unknown> = { iss: AUTHORITY, sub: subject, aud: 'dataviz-spa', exp: now + 300, iat: now, email, email_verified: false, name: `User ${subject.slice(0, 4)}` };
    if (nonce) {base.nonce = nonce;}
    const idToken = jwt(options.idClaims ? options.idClaims(base) : base);
    issued.id.push(idToken);
    return {
      access_token: access, refresh_token: refresh, token_type: 'Bearer', expires_in: options.expiresIn ?? 3600,
      scope: 'openid profile email offline_access', id_token: idToken,
    };
  };

  const transport = vi.fn(async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.href === `${AUTHORITY}/.well-known/openid-configuration`) {
      return json({
        issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: TOKEN_ENDPOINT,
        end_session_endpoint: END_SESSION, revocation_endpoint: REVOKE_ENDPOINT, jwks_uri: `${AUTHORITY}/jwks`,
        ...options.metadata,
      });
    }
    if (url.href === TOKEN_ENDPOINT) {
      const body = new URLSearchParams(await request.text());
      tokenBodies.push(body);
      if (body.get('grant_type') === 'authorization_code') {
        const entry = codes.get(body.get('code') ?? '');
        codes.delete(body.get('code') ?? '');
        const verifier = body.get('code_verifier') ?? '';
        if (!entry || await s256(verifier) !== entry.challenge) {return json({ error: 'invalid_grant' }, 400);}
        return json(tokenResponse(entry.nonce));
      }
      if (body.get('grant_type') === 'refresh_token') {
        const orgId = body.get('organization_id');
        const orgStatus = typeof options.orgRefreshStatus === 'function' ? options.orgRefreshStatus(orgId) : options.orgRefreshStatus;
        if (orgStatus && orgStatus !== 200) {return json({ error: 'invalid_grant' }, orgStatus);}
        if (options.refreshStatus && options.refreshStatus !== 200) {return json({ error: 'invalid_grant' }, options.refreshStatus);}
        const presented = body.get('refresh_token') ?? '';
        const validRefresh = options.rotateRefresh ? presented === issued.refresh.at(-1) : issued.refresh.includes(presented);
        if (!validRefresh) {return json({ error: 'invalid_grant' }, 400);}
        const response = tokenResponse(null);
        return json({ ...response, id_token: undefined, expires_in: options.expiresIn ?? 3600 });
      }
      return json({ error: 'unsupported_grant_type' }, 400);
    }
    if (url.href === REVOKE_ENDPOINT) {
      revokeBodies.push(new URLSearchParams(await request.text()));
      return new Response(null, { status: options.revokeStatus ?? 200 });
    }
    if (url.origin === API || url.origin === APP) {
      apiCalls.push({ url: url.href, authorization: request.headers.get('authorization') });
      const status = typeof options.apiStatus === 'function' ? await options.apiStatus() : options.apiStatus;
      const body = typeof options.apiBody === 'function' ? options.apiBody() : (options.apiBody ?? { ok: true });
      return json(body, status ?? 200);
    }
    throw new TypeError(`Unexpected host ${url.origin}`);
  });

  const approve = (authorizeUrl: string) => {
    const url = new URL(authorizeUrl);
    const code = opaque();
    codes.set(code, { challenge: url.searchParams.get('code_challenge') ?? '', nonce: url.searchParams.get('nonce') });
    return `${APP}/auth/callback?code=${code}&state=${url.searchParams.get('state')}`;
  };

  return { subject, email, issued, tokenBodies, revokeBodies, apiCalls, transport, approve };
}

function captureNavigator() {
  const urls: string[] = [];
  const navigator: INavigator = {
    prepare: async () => ({ navigate: async ({ url }) => { urls.push(url); return { url }; }, close: () => {} }),
    callback: async () => {},
  };
  return { navigator, urls };
}

function oidcConfig(overrides: Record<string, unknown> = {}): OidcAuthConfig {
  const config = parseAuthBootstrap({
    mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: RESOURCE,
    apiOrigins: [APP, API], ...overrides,
  }, APP);
  if (config.kind !== 'oidc') {throw new Error(`invalid test config: ${JSON.stringify(config)}`);}
  return config;
}

let controllers: AuthController[] = [];
let consoleText: string[] = [];

function setup(providerOptions: ProviderOptions = {}, configOverrides: Record<string, unknown> = {}) {
  const provider = createProvider(providerOptions);
  vi.stubGlobal('fetch', provider.transport);
  const storage = new RecordingStorage();
  const nav = captureNavigator();
  const controller = createAuthController(oidcConfig(configOverrides), { stateStorage: storage, redirectNavigator: nav.navigator });
  controllers.push(controller);
  const events: AuthSessionEvent[] = [];
  controller.onSessionChange((event) => events.push(event));
  return { provider, storage, nav, controller, events };
}

async function signedIn(providerOptions: ProviderOptions = {}, returnPath = '/app/workspaces?tab=recent') {
  const ctx = setup(providerOptions);
  await ctx.controller.signIn(returnPath);
  const callback = ctx.provider.approve(ctx.nav.urls[0]);
  const result = await ctx.controller.completeSignIn(callback);
  return { ...ctx, callback, result };
}

function expectNoTokenLeak(ctx: { provider: ReturnType<typeof createProvider>; storage: RecordingStorage; nav: { urls: string[] } }) {
  const secrets = [...ctx.provider.issued.access, ...ctx.provider.issued.refresh];
  const surfaces = [...ctx.storage.written, ...ctx.nav.urls, ...consoleText, JSON.stringify(globalThis.localStorage ?? null)];
  for (const secret of secrets) {
    for (const surface of surfaces) {expect(surface).not.toContain(secret);}
  }
}

const recordConsole = (...args: unknown[]) => { consoleText.push(args.map(String).join(' ')); };

beforeEach(() => {
  consoleText = [];
  for (const method of ['log', 'info', 'warn', 'error', 'debug'] as const) {
    vi.spyOn(console, method).mockImplementation(recordConsole);
  }
});

afterEach(() => {
  for (const controller of controllers) {controller.dispose();}
  controllers = [];
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('authorization code + PKCE sign-in', () => {
  it('starts only on request and sends a public-client PKCE request with resource and nonce', async () => {
    const { controller, nav, storage } = setup();
    expect(controller.getSnapshot().status).toBe('signed-out');
    expect(nav.urls).toHaveLength(0);
    await controller.signIn('/app');
    expect(nav.urls).toHaveLength(1);
    const authorize = new URL(nav.urls[0]);
    expect(authorize.origin + authorize.pathname).toBe(`${AUTHORITY}/auth`);
    expect(authorize.searchParams.get('response_type')).toBe('code');
    expect(authorize.searchParams.get('code_challenge_method')).toBe('S256');
    expect(authorize.searchParams.get('code_challenge')).toMatch(/^[\w-]{43}$/);
    expect(authorize.searchParams.get('nonce')).toMatch(/^[\da-f]{64}$/);
    expect(authorize.searchParams.get('resource')).toBe(RESOURCE);
    expect(authorize.searchParams.get('redirect_uri')).toBe(`${APP}/auth/callback`);
    expect(authorize.searchParams.has('client_secret')).toBe(false);
    expect([...storage.data.keys()].every((key) => key.startsWith('dataviz.oidc.'))).toBe(true);
    expect(storage.data.size).toBe(1);
  });

  it('exchanges the code with the verifier and resource, keeps tokens in memory, and exposes provider identity only', async () => {
    const ctx = await signedIn();
    expect(ctx.result).toEqual({ ok: true, returnPath: '/app/workspaces?tab=recent' });
    const exchange = ctx.provider.tokenBodies.find((body) => body.get('grant_type') === 'authorization_code');
    expect(exchange?.get('code_verifier')).toMatch(/^[\w-]{43,128}$/);
    expect(exchange?.get('resource')).toBe(RESOURCE);
    expect(exchange?.has('client_secret')).toBe(false);

    const snapshot = ctx.controller.getSnapshot();
    const identity = snapshot.status === 'authenticated' ? snapshot.identity : null;
    expect(identity).toMatchObject({ subject: ctx.provider.subject, issuer: AUTHORITY, email: ctx.provider.email, emailVerifiedClaim: false });
    expect(identity).not.toHaveProperty('tenantId');
    expect(identity).not.toHaveProperty('roles');
    expect(ctx.events).toEqual([{ type: 'signed-in', epoch: snapshot.epoch }]);
    await expect(ctx.controller.getAccessToken()).resolves.toBe(ctx.provider.issued.access[0]);
    expect([...ctx.storage.data]).toEqual([['dataviz.auth.restore', '1']]);
    expectNoTokenLeak(ctx);
  });

  it('deduplicates a concurrent StrictMode callback and rejects a later replay without ending the session', async () => {
    const ctx = setup();
    await ctx.controller.signIn('/app');
    const callback = ctx.provider.approve(ctx.nav.urls[0]);
    const [first, second] = await Promise.all([ctx.controller.completeSignIn(callback), ctx.controller.completeSignIn(callback)]);
    expect(first).toEqual(second);
    expect(first.ok).toBe(true);
    expect(ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'authorization_code')).toHaveLength(1);

    const replay = await ctx.controller.completeSignIn(callback);
    expect(replay).toEqual({ ok: false, code: 'state_mismatch' });
    expect(ctx.controller.getSnapshot().status).toBe('authenticated');
    expect(ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'authorization_code')).toHaveLength(1);
  });

  it('rejects a forged state without contacting the token endpoint', async () => {
    const ctx = setup();
    await ctx.controller.signIn('/app');
    const result = await ctx.controller.completeSignIn(`${APP}/auth/callback?code=${opaque()}&state=${opaque()}`);
    expect(result).toEqual({ ok: false, code: 'state_mismatch' });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'error', code: 'state_mismatch' });
    expect(ctx.provider.tokenBodies).toHaveLength(0);
  });

  it('rejects callbacks on another origin or path before touching state', async () => {
    const ctx = setup();
    await ctx.controller.signIn('/app');
    const legit = new URL(ctx.provider.approve(ctx.nav.urls[0]));
    for (const forged of [`https://evil.example${legit.pathname}${legit.search}`, `${APP}/app${legit.search}`, `${APP}/auth/callback?state=x`]) {
      await expect(ctx.controller.completeSignIn(forged)).resolves.toEqual({ ok: false, code: 'invalid_callback' });
    }
    expect(ctx.storage.data.size).toBe(1);
    expect(ctx.provider.tokenBodies).toHaveLength(0);
  });

  it('maps provider cancellation without rendering provider text', async () => {
    const ctx = setup();
    await ctx.controller.signIn('/app');
    const state = new URL(ctx.nav.urls[0]).searchParams.get('state');
    const result = await ctx.controller.completeSignIn(`${APP}/auth/callback?error=access_denied&error_description=%3Cscript%3E&state=${state}`);
    expect(result).toEqual({ ok: false, code: 'cancelled' });
    expect(ctx.storage.data.size).toBe(0);
  });

  it.each([
    ['nonce_mismatch', (base: Record<string, unknown>) => ({ ...base, nonce: opaque() })],
    ['issuer_mismatch', (base: Record<string, unknown>) => ({ ...base, iss: 'https://evil.example/oidc' })],
    ['audience_mismatch', (base: Record<string, unknown>) => ({ ...base, aud: 'other-client' })],
    ['audience_mismatch', (base: Record<string, unknown>) => ({ ...base, aud: ['dataviz-spa', 'other'], azp: 'other' })],
    ['token_expired', (base: Record<string, unknown>) => ({ ...base, exp: Math.floor(Date.now() / 1000) - 120 })],
  ] as const)('rejects ID token with %s and keeps no session', async (code, idClaims) => {
    const ctx = await signedIn({ idClaims });
    expect(ctx.result).toEqual({ ok: false, code });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'error', code });
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expect(ctx.events).toEqual([]);
  });

  it.each([
    ['issuer', { issuer: 'https://evil.example/oidc' }],
    ['token endpoint', { token_endpoint: 'https://evil.example/token' }],
    ['insecure authorization endpoint', { authorization_endpoint: 'http://id.example.test/oidc/auth' }],
  ])('refuses to redirect when discovery %s does not match the configured provider', async (_label, metadata) => {
    const ctx = setup({ metadata });
    await ctx.controller.signIn('/app');
    expect(ctx.nav.urls).toHaveLength(0);
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'error', code: 'provider_metadata_invalid' });
  });

  it('falls back to the default path when the round-tripped return path is malicious', async () => {
    const ctx = await signedIn({}, '//evil.example/app');
    expect(ctx.result).toEqual({ ok: true, returnPath: '/app' });
  });
});

describe('token lifetime', () => {
  it('refreshes an expiring token once for concurrent callers and sends the resource', async () => {
    const ctx = await signedIn({ expiresIn: 5 });
    const [first, second] = await Promise.all([ctx.controller.getAccessToken(), ctx.controller.getAccessToken()]);
    expect(first).toBe(ctx.provider.issued.access[1]);
    expect(second).toBe(first);
    const refreshes = ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token');
    expect(refreshes).toHaveLength(1);
    expect(refreshes[0].get('refresh_token')).toBe(ctx.provider.issued.refresh[0]);
    expect(refreshes[0].get('resource')).toBe(RESOURCE);
    expect(refreshes[0].has('client_secret')).toBe(false);
    expect(ctx.controller.getSnapshot().status).toBe('authenticated');
    expectNoTokenLeak(ctx);
  });

  it('ends the session and notifies cache owners when refresh is rejected', async () => {
    const ctx = await signedIn({ expiresIn: 5, refreshStatus: 400 });
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'expired' });
    expect(ctx.events.at(-1)).toMatchObject({ type: 'signed-out', reason: 'expired' });
    await expect(ctx.controller.fetch('/api/workspaces')).rejects.toBeInstanceOf(AuthenticationRequiredError);
    expect(ctx.provider.apiCalls).toHaveLength(0);
  });
});

describe('authorized fetch', () => {
  it('attaches the bearer only to allowlisted origins and replaces caller credentials', async () => {
    const ctx = await signedIn();
    const token = ctx.provider.issued.access[0];
    await ctx.controller.fetch('/api/workspaces', { headers: { Authorization: 'Bearer attacker' } });
    await ctx.controller.fetch(new Request(`${API}/v1/projects`, { headers: { authorization: 'Basic x' } }));
    expect(ctx.provider.apiCalls).toEqual([
      { url: `${APP}/api/workspaces`, authorization: `Bearer ${token}` },
      { url: `${API}/v1/projects`, authorization: `Bearer ${token}` },
    ]);

    const foreign = [
      'https://evil.example/api', '//evil.example/api', String.raw`/\evil.example/api`, 'https://app.example.test.evil.example/api',
      'https://app.example.test@evil.example/api', 'http://app.example.test/api', 'https://app.example.test:8443/api',
      'data:text/plain,hi', 'blob:https://app.example.test/1', 'javascript:alert(1)',
    ];
    for (const target of foreign) {
      await expect(ctx.controller.fetch(target)).rejects.toBeInstanceOf(AuthorizationOriginError);
    }
    await expect(ctx.controller.fetch(new Request('https://evil.example/api'))).rejects.toBeInstanceOf(AuthorizationOriginError);
    expect(ctx.provider.apiCalls).toHaveLength(2);
    expect(ctx.provider.transport.mock.calls.filter(([input]) => String(input instanceof Request ? input.url : input).includes('evil'))).toHaveLength(0);
  });

  it('refuses redirects so the bearer cannot follow a 3xx', async () => {
    const ctx = await signedIn();
    await ctx.controller.fetch('/api/workspaces', { redirect: 'follow' });
    await ctx.controller.fetch(new Request(`${API}/v1/projects`, { redirect: 'follow' }));
    const forwarded = ctx.provider.transport.mock.calls.slice(-2).map(([input]) => (input as Request).redirect);
    expect(forwarded).toEqual(['error', 'error']);
  });

  it('keeps the session on 403 and ends it on 401', async () => {
    const forbidden = await signedIn({ apiStatus: 403 });
    expect((await forbidden.controller.fetch('/api/workspaces')).status).toBe(403);
    expect(forbidden.controller.getSnapshot().status).toBe('authenticated');

    const unauthorized = await signedIn({ apiStatus: 401 });
    expect((await unauthorized.controller.fetch('/api/workspaces')).status).toBe(401);
    await vi.waitFor(() => expect(unauthorized.controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'rejected' }));
    expect(unauthorized.events.at(-1)).toMatchObject({ type: 'signed-out', reason: 'rejected' });
    await expect(unauthorized.controller.getAccessToken()).resolves.toBeUndefined();
  });
});

describe('sign-out', () => {
  it('notifies and clears before navigating, revokes best-effort, and never puts tokens in the logout URL', async () => {
    const ctx = await signedIn({ revokeStatus: 503 });
    const order: string[] = [];
    ctx.controller.onSessionChange((event) => order.push(`event:${event.type}`));
    const navigate = ctx.nav.urls.length;
    await ctx.controller.signOut();
    order.push(`navigated:${ctx.nav.urls.length - navigate}`);
    expect(order).toEqual(['event:signed-out', 'navigated:1']);
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'user' });
    expect(ctx.provider.revokeBodies[0]?.get('token')).toBe(ctx.provider.issued.refresh[0]);
    const logout = new URL(ctx.nav.urls.at(-1) ?? '');
    expect(logout.origin + logout.pathname).toBe(END_SESSION);
    expect(logout.searchParams.get('post_logout_redirect_uri')).toBe(`${APP}/`);
    expect(logout.searchParams.get('id_token_hint')).toBe(ctx.provider.issued.id[0]);
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expectNoTokenLeak(ctx);
  });
});

describe('session races', () => {
  it('signs out once for a double click and sends no bearer after the click', async () => {
    const ctx = await signedIn();
    const navigated = ctx.nav.urls.length;
    const pending = ctx.controller.fetch('/api/workspaces');
    await Promise.all([ctx.controller.signOut(), ctx.controller.signOut()]);
    await expect(pending).rejects.toBeInstanceOf(AuthenticationRequiredError);
    expect(ctx.provider.apiCalls).toHaveLength(0);
    expect(ctx.provider.revokeBodies).toHaveLength(1);
    expect(ctx.nav.urls.length - navigated).toBe(1);
    expect(ctx.events.filter((event) => event.type === 'signed-out')).toHaveLength(1);
  });

  it('ignores a late 401 from a previous session instead of ending the current one', async () => {
    let release: (status: number) => void = () => {};
    let held = true;
    const ctx = await signedIn({ apiStatus: () => held ? new Promise<number>((resolve) => { release = resolve; }) : Promise.resolve(200) });
    const stale = ctx.controller.fetch('/api/workspaces');
    await vi.waitFor(() => expect(ctx.provider.apiCalls).toHaveLength(1));
    held = false;
    await ctx.controller.signOut();
    await ctx.controller.signIn('/app');
    const result = await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls.at(-1) ?? ''));
    expect(result.ok).toBe(true);
    const current = ctx.controller.getSnapshot().epoch;
    release(401);
    expect((await stale).status).toBe(401);
    await new Promise((resolve) => { setTimeout(resolve, 0); });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated', epoch: current });
  });

  it('announces a replaced session before the new subject is visible', async () => {
    let calls = 0;
    const ctx = await signedIn({ idClaims: (base) => (calls++ === 0 ? base : { ...base, sub: crypto.randomUUID() }) });
    const other = createAuthController(oidcConfig(), { stateStorage: ctx.storage, redirectNavigator: ctx.nav.navigator });
    controllers.push(other);
    await other.signIn('/app');
    const before = ctx.controller.getSnapshot().epoch;
    const seen: string[] = [];
    ctx.controller.onSessionChange((event) => seen.push(`${event.type}:${event.type === 'signed-out' ? event.reason : ''}:${ctx.controller.getSnapshot().status}`));
    expect((await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls.at(-1) ?? ''))).ok).toBe(true);
    expect(seen).toEqual(['signed-out:replaced:authenticated', 'signed-in::authenticated']);
    expect(ctx.controller.getSnapshot().epoch).toBe(before + 2);
  });
});

describe('isolated modes', () => {
  it('local demo never attaches credentials or claims an identity subject', async () => {
    const provider = createProvider();
    vi.stubGlobal('fetch', provider.transport);
    const controller = createAuthController(parseAuthBootstrap({ mode: 'local-demo' }, APP));
    controllers.push(controller);
    await controller.signIn('/app');
    expect(controller.getSnapshot()).toEqual({ status: 'local-demo', epoch: 0 });
    await expect(controller.getAccessToken()).resolves.toBeNull();
    await controller.fetch('/api/workspaces', { headers: { Authorization: 'Bearer smuggled' } });
    expect(provider.apiCalls).toEqual([{ url: `${APP}/api/workspaces`, authorization: null }]);
    await expect(controller.fetch(`${API}/x`)).rejects.toBeInstanceOf(AuthorizationOriginError);
  });

  it('restores a previous session silently after a reload and returns to the same page', async () => {
    const first = await signedIn();
    const nav = captureNavigator();
    const reloaded = createAuthController(oidcConfig(), { stateStorage: first.storage, redirectNavigator: nav.navigator });
    controllers.push(reloaded);
    await reloaded.restoreSession('/app/projects/p1?tab=data');
    expect(new URL(nav.urls[0]).searchParams.get('prompt')).toBe('none');
    const callback = first.provider.approve(nav.urls[0]);
    await expect(reloaded.completeSignIn(callback)).resolves.toMatchObject({ ok: true, returnPath: '/app/projects/p1?tab=data' });
    expect(reloaded.getSnapshot().status).toBe('authenticated');
    expectNoTokenLeak({ ...first, nav });
  });

  it('asks for a sign-in once when the provider has no session, keeping the page', async () => {
    const first = await signedIn();
    const nav = captureNavigator();
    const reloaded = createAuthController(oidcConfig(), { stateStorage: first.storage, redirectNavigator: nav.navigator });
    controllers.push(reloaded);
    await reloaded.restoreSession('/app/projects/p1');
    const state = new URL(nav.urls[0]).searchParams.get('state');
    await expect(reloaded.completeSignIn(`${APP}/auth/callback?error=login_required&state=${state}`)).resolves.toMatchObject({ ok: false, returnPath: '/app/projects/p1' });
    expect(reloaded.getSnapshot()).toMatchObject({ reason: 'expired', status: 'signed-out' });
    await reloaded.restoreSession('/app/projects/p1');
    expect(nav.urls).toHaveLength(1);
  });

  it('never restores after an explicit sign-out or without a previous session', async () => {
    const first = await signedIn();
    await first.controller.signOut();
    const nav = captureNavigator();
    const reloaded = createAuthController(oidcConfig(), { stateStorage: first.storage, redirectNavigator: nav.navigator });
    controllers.push(reloaded);
    await reloaded.restoreSession('/app');
    expect(nav.urls).toEqual([]);
  });

  it('unconfigured auth performs no network or navigation', async () => {
    const transport = vi.fn();
    vi.stubGlobal('fetch', transport);
    const nav = captureNavigator();
    const controller = createAuthController(parseAuthBootstrap(undefined, APP), { redirectNavigator: nav.navigator });
    controllers.push(controller);
    await controller.signIn('/app');
    expect(controller.getSnapshot()).toMatchObject({ status: 'disabled', reason: 'unconfigured' });
    await expect(controller.fetch('/api/workspaces')).rejects.toBeInstanceOf(AuthenticationRequiredError);
    await expect(controller.completeSignIn(`${APP}/auth/callback?code=a&state=b`)).resolves.toEqual({ ok: false, code: 'invalid_callback' });
    expect(transport).not.toHaveBeenCalled();
    expect(nav.urls).toHaveLength(0);
  });
});

describe('audit defect proofs', () => {
  it('surfaces an unreachable identity service error on reload instead of claiming the session expired', async () => {
    const first = await signedIn();
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch'); }));
    const nav = captureNavigator();
    const reloaded = createAuthController(oidcConfig(), { stateStorage: first.storage, redirectNavigator: nav.navigator });
    controllers.push(reloaded);
    await reloaded.restoreSession('/app');
    expect(reloaded.getSnapshot()).toMatchObject({ status: 'error', code: 'network' });
  });

  it('surfaces an unreachable identity service error when token refresh cannot reach the provider', async () => {
    const ctx = await signedIn({ expiresIn: 5 });
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch'); }));
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    await vi.waitFor(() => expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'error', code: 'network' }));
    expect(ctx.events.at(-1)).toMatchObject({ type: 'signed-out', reason: 'expired' });
  });

  it('maps HTTP 503 from the token endpoint to unavailable instead of provider_error', async () => {
    const ctx = setup();
    await ctx.controller.signIn('/app');
    const callback = ctx.provider.approve(ctx.nav.urls[0]);
    const original = ctx.provider.transport;
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = input instanceof Request ? input.url : String(input);
      if (url === TOKEN_ENDPOINT) {
        return new Response('<html>503</html>', { status: 503, statusText: 'Service Unavailable', headers: { 'Content-Type': 'text/html' } });
      }
      return original(input, init);
    }));
    const result = await ctx.controller.completeSignIn(callback);
    expect(result).toEqual({ ok: false, code: 'unavailable' });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'error', code: 'unavailable' });
  });

  it('does not navigate if disposed while provider metadata is loading', async () => {
    let releaseMetadata: () => void = () => {};
    const fetchMock = vi.fn(() => new Promise<Response>((resolve) => {
      releaseMetadata = () => resolve(Response.json({
        issuer: AUTHORITY,
        authorization_endpoint: `${AUTHORITY}/auth`,
        token_endpoint: TOKEN_ENDPOINT,
        jwks_uri: `${AUTHORITY}/jwks`,
      }));
    }));
    vi.stubGlobal('fetch', fetchMock);
    const nav = captureNavigator();
    const controller = createAuthController(oidcConfig(), { stateStorage: new RecordingStorage(), redirectNavigator: nav.navigator });
    controllers.push(controller);
    const pending = controller.signIn('/app');
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledOnce());
    controller.dispose();
    releaseMetadata();
    await pending;
    expect(nav.urls).toHaveLength(0);
  });
});

describe('direct sign-in configuration and extra query parameters', () => {
  it('validates directSignIn against a strict closed list', () => {
    const valid = parseAuthBootstrap({
      mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: RESOURCE,
      directSignIn: ['google', 'microsoft'],
    }, APP);
    expect(valid).toMatchObject({
      kind: 'oidc',
      directSignIn: [
        { provider: 'google', param: 'social:google' },
        { provider: 'microsoft', param: 'social:azuread' },
      ],
    });
    const explicit = parseAuthBootstrap({
      mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: RESOURCE,
      directSignIn: ['social:microsoft'],
    }, APP);
    expect(explicit).toMatchObject({
      kind: 'oidc',
      directSignIn: [{ provider: 'microsoft', param: 'social:microsoft' }],
    });
    for (const bad of [
      'google',
      ['github'],
      ['sso:corp'],
      ['social:google&prompt=none'],
      ['google', 'google'],
      ['microsoft', 'social:azuread'],
      ['toString'],
      ['google', 'microsoft', 'social:microsoft'],
      [123],
    ]) {
      const parsed = parseAuthBootstrap({
        mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: RESOURCE, directSignIn: bad,
      }, APP);
      expect(parsed).toMatchObject({ kind: 'disabled', reason: 'invalid_config', problems: expect.arrayContaining(['directSignIn']) });
    }
  });

  it('passes Logto direct_sign_in via extraQueryParams only for configured providers', async () => {
    const ctx = setup({}, { directSignIn: ['google', 'microsoft'] });
    await ctx.controller.signIn('/app', { directSignIn: 'google' });
    expect(new URL(ctx.nav.urls[0]).searchParams.get('direct_sign_in')).toBe('social:google');

    const ms = setup({}, { directSignIn: ['microsoft'] });
    await ms.controller.signIn('/app', { directSignIn: 'google' });
    expect(ms.nav.urls).toHaveLength(0);
    await ms.controller.signIn('/app', { directSignIn: 'microsoft' });
    expect(new URL(ms.nav.urls[0]).searchParams.get('direct_sign_in')).toBe('social:azuread');

    const hosted = setup({}, { directSignIn: ['google', 'microsoft'] });
    await hosted.controller.signIn('/app');
    expect(new URL(hosted.nav.urls[0]).searchParams.has('direct_sign_in')).toBe(false);
  });
});

describe('server identity error mapping and account switching', () => {
  it.each([
    ['OIDC_TENANT_REQUIRED', 'no_company'],
    ['OIDC_ROLE_REQUIRED', 'no_role'],
    ['OIDC_ACCESS_DENIED', 'access_denied'],
  ] as const)('maps 403 %s to accessProblem %s without losing the session, and clears on 200', async (code, expected) => {
    let status = 403;
    let body: unknown = { error: code };
    const ctx = await signedIn({ apiStatus: () => Promise.resolve(status), apiBody: () => body });
    const refused = await ctx.controller.fetch('/api/workspaces');
    expect(refused.status).toBe(403);
    await expect(refused.json()).resolves.toEqual({ error: code });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated', accessProblem: expected });

    status = 200;
    body = { ok: true };
    const accepted = await ctx.controller.fetch('/api/workspace-invitations/accept', { method: 'POST' });
    expect(accepted.status).toBe(200);
    await vi.waitFor(() => expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated' }));
    expect((ctx.controller.getSnapshot() as { accessProblem?: unknown }).accessProblem).toBeUndefined();
  });

  it('leaves ordinary resource 403 errors untouched and rejects 401 OIDC_TOKEN_INVALID or unknown 401', async () => {
    const resourceForbidden = await signedIn({ apiStatus: 403, apiBody: { error: 'ACCESS_DENIED' } });
    expect((await resourceForbidden.controller.fetch('/api/projects/p1')).status).toBe(403);
    expect(resourceForbidden.controller.getSnapshot()).toMatchObject({ status: 'authenticated' });
    expect((resourceForbidden.controller.getSnapshot() as { accessProblem?: unknown }).accessProblem).toBeUndefined();

    const invalidToken = await signedIn({ apiStatus: 401, apiBody: { error: 'OIDC_TOKEN_INVALID' } });
    expect((await invalidToken.controller.fetch('/api/workspaces')).status).toBe(401);
    await vi.waitFor(() => expect(invalidToken.controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'rejected' }));
  });

  it('switchAccount clears local session and starts sign-in with prompt=login', async () => {
    const ctx = await signedIn();
    await ctx.controller.switchAccount('/app/projects/p1');
    expect(ctx.events.at(-1)).toMatchObject({ type: 'signed-out', reason: 'user' });
    const authorize = new URL(ctx.nav.urls.at(-1) ?? '');
    expect(authorize.searchParams.get('prompt')).toBe('login');
    expect(authorize.searchParams.has('direct_sign_in')).toBe(false);
  });
});

describe('Logto organization token flow', () => {
  it('validates organizations boolean and adds organization + offline_access scopes only when enabled', () => {
    const invalid = parseAuthBootstrap({
      mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: RESOURCE, organizations: 'yes',
    }, APP);
    expect(invalid).toMatchObject({ kind: 'disabled', reason: 'invalid_config', problems: expect.arrayContaining(['organizations']) });

    const off = oidcConfig({ scopes: ['openid', 'profile', 'dataviz:read'] });
    expect(off.organizations).toBe(false);
    expect(off.scopes).toEqual(['openid', 'profile', 'dataviz:read']);

    const on = oidcConfig({ organizations: true, scopes: ['openid', 'profile', 'dataviz:read'] });
    expect(on.organizations).toBe(true);
    expect(on.scopes).toEqual(['openid', 'profile', 'dataviz:read', 'offline_access', 'urn:logto:scope:organizations']);
  });

  it('keeps standard OIDC providers unchanged when organizations is disabled', async () => {
    const ctx = setup({ idClaims: (base) => ({ ...base, organizations: ['org_1', 'org_2'] }) });
    await ctx.controller.signIn('/app');
    const authUrl = new URL(ctx.nav.urls[0]);
    expect(authUrl.searchParams.get('scope')).not.toContain('urn:logto:scope:organizations');
    const result = await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    expect(result).toEqual({ ok: true, returnPath: '/app' });
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated' });
    expect(ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token')).toHaveLength(0);
    expect(ctx.storage.getItem('dataviz.auth.org')).toBeNull();
  });

  it('shows no_company and withholds tokens when the validated ID token has no organizations', async () => {
    const ctx = setup(
      { idClaims: (base) => ({ ...base, organizations: [] }) },
      { organizations: true, scopes: ['openid', 'profile', 'email', 'dataviz:read'] },
    );
    await ctx.controller.signIn('/app');
    const authUrl = new URL(ctx.nav.urls[0]);
    expect(authUrl.searchParams.get('scope')).toContain('urn:logto:scope:organizations');
    expect(authUrl.searchParams.get('scope')).toContain('offline_access');
    expect(authUrl.searchParams.get('resource')).toBe(RESOURCE);
    const result = await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    expect(result).toEqual({ ok: true, returnPath: '/app' });
    expect(ctx.controller.getSnapshot()).toMatchObject({
      status: 'authenticated',
      accessProblem: 'no_company',
      organizations: [],
      organizationId: null,
    });
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expect(ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token')).toHaveLength(0);
    expectNoTokenLeak(ctx);
  });

  it('exchanges the refresh token with resource and organization_id automatically for a single organization', async () => {
    const ctx = setup(
      {
        rotateRefresh: true,
        idClaims: (base) => ({ ...base, organizations: ['org_solo'], organization_data: [{ id: 'org_solo', name: 'Acme Analytics' }] }),
      },
      { organizations: true, scopes: ['openid', 'profile', 'email', 'dataviz:read'] },
    );
    await ctx.controller.signIn('/app');
    const result = await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    expect(result).toEqual({ ok: true, returnPath: '/app' });
    expect(ctx.controller.getSnapshot()).toMatchObject({
      status: 'authenticated',
      organizationId: 'org_solo',
      organizations: [{ id: 'org_solo', name: 'Acme Analytics' }],
    });
    const refreshes = ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token');
    expect(refreshes).toHaveLength(1);
    expect(refreshes[0].get('resource')).toBe(RESOURCE);
    expect(refreshes[0].get('organization_id')).toBe('org_solo');
    expect(refreshes[0].has('scope')).toBe(false);
    await expect(ctx.controller.getAccessToken()).resolves.toBe(ctx.provider.issued.access[1]);
    expect(ctx.storage.getItem('dataviz.auth.org')).toBe('org_solo');
    expectNoTokenLeak(ctx);
  });

  it('never chooses silently when several organizations exist, and exchanges on selection', async () => {
    const ctx = setup(
      {
        rotateRefresh: true,
        idClaims: (base) => ({
          ...base,
          organizations: ['org_a', 'org_b'],
          organization_data: [{ id: 'org_a', name: 'Alpha' }, { id: 'org_b', name: 'Beta' }],
        }),
      },
      { organizations: true },
    );
    await ctx.controller.signIn('/app/projects/p1');
    const result = await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    expect(result).toEqual({ ok: true, returnPath: '/app/projects/p1' });
    expect(ctx.controller.getSnapshot()).toMatchObject({
      status: 'selecting-organization',
      organizations: [{ id: 'org_a', name: 'Alpha' }, { id: 'org_b', name: 'Beta' }],
    });
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expect(ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token')).toHaveLength(0);

    await ctx.controller.selectOrganization('org_unknown');
    expect(ctx.controller.getSnapshot().status).toBe('selecting-organization');

    await ctx.controller.selectOrganization('org_b');
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated', organizationId: 'org_b' });
    const refreshes = ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token');
    expect(refreshes).toHaveLength(1);
    expect(refreshes[0].get('resource')).toBe(RESOURCE);
    expect(refreshes[0].get('organization_id')).toBe('org_b');
    expect(ctx.storage.getItem('dataviz.auth.org')).toBe('org_b');
    expectNoTokenLeak(ctx);
  });

  it('repeats the same organization on single-flight renewals with refresh rotation and signs out on failure', async () => {
    let failRefresh = false;
    const ctx = setup(
      {
        expiresIn: 5,
        rotateRefresh: true,
        orgRefreshStatus: () => (failRefresh ? 400 : 200),
        idClaims: (base) => ({ ...base, organizations: ['org_keep'] }),
      },
      { organizations: true },
    );
    await ctx.controller.signIn('/app');
    await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    const [first, second] = await Promise.all([ctx.controller.getAccessToken(), ctx.controller.getAccessToken()]);
    expect(first).toBe(ctx.provider.issued.access[2]);
    expect(second).toBe(first);
    const refreshes = ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token');
    expect(refreshes).toHaveLength(2);
    expect(refreshes[1].get('organization_id')).toBe('org_keep');
    expect(refreshes[1].get('resource')).toBe(RESOURCE);
    expect(refreshes[1].get('refresh_token')).toBe(ctx.provider.issued.refresh[1]);

    failRefresh = true;
    await expect(ctx.controller.getAccessToken()).resolves.toBeUndefined();
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'expired' });
    expectNoTokenLeak(ctx);
  });

  it('restores a valid stored organization after reload and ignores a stale stored organization', async () => {
    let orgs = ['org_a', 'org_b'];
    const ctx = setup(
      { rotateRefresh: true, idClaims: (base) => ({ ...base, organizations: orgs }) },
      { organizations: true },
    );
    await ctx.controller.signIn('/app');
    await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    await ctx.controller.selectOrganization('org_b');
    expect(ctx.storage.getItem('dataviz.auth.org')).toBe('org_b');

    const navReloadValid = captureNavigator();
    const validReload = createAuthController(oidcConfig({ organizations: true }), { stateStorage: ctx.storage, redirectNavigator: navReloadValid.navigator });
    controllers.push(validReload);
    await validReload.restoreSession('/app/projects/p1');
    await validReload.completeSignIn(ctx.provider.approve(navReloadValid.urls[0]));
    expect(validReload.getSnapshot()).toMatchObject({ status: 'authenticated', organizationId: 'org_b' });

    orgs = ['org_a', 'org_c'];
    const navReloadStale = captureNavigator();
    const staleReload = createAuthController(oidcConfig({ organizations: true }), { stateStorage: ctx.storage, redirectNavigator: navReloadStale.navigator });
    controllers.push(staleReload);
    await staleReload.restoreSession('/app');
    await staleReload.completeSignIn(ctx.provider.approve(navReloadStale.urls[0]));
    expect(staleReload.getSnapshot()).toMatchObject({
      status: 'selecting-organization',
      organizations: [{ id: 'org_a', name: 'org_a' }, { id: 'org_c', name: 'org_c' }],
    });
    expect(ctx.storage.getItem('dataviz.auth.org')).toBeNull();
    expect(ctx.provider.tokenBodies.at(-1)?.get('organization_id')).not.toBe('org_b');
  });

  it('clears the previous company epoch and caches before activating the new company on switch', async () => {
    const ctx = setup(
      { rotateRefresh: true, idClaims: (base) => ({ ...base, organizations: ['org_1', 'org_2'] }) },
      { organizations: true },
    );
    await ctx.controller.signIn('/app');
    await ctx.controller.completeSignIn(ctx.provider.approve(ctx.nav.urls[0]));
    await ctx.controller.selectOrganization('org_1');
    const epochBefore = ctx.controller.getSnapshot().epoch;
    const timeline: string[] = [];
    ctx.controller.onSessionChange((event) => {
      timeline.push(`${event.type}:${event.type === 'signed-out' ? event.reason : ''}:${ctx.controller.getSnapshot().status}:${event.epoch}`);
    });
    await ctx.controller.selectOrganization('org_2');
    expect(timeline).toEqual([
      `signed-out:replaced:selecting-organization:${epochBefore + 1}`,
      `signed-in::authenticated:${epochBefore + 2}`,
    ]);
    expect(ctx.controller.getSnapshot()).toMatchObject({ status: 'authenticated', organizationId: 'org_2', epoch: epochBefore + 2 });
    const refreshes = ctx.provider.tokenBodies.filter((body) => body.get('grant_type') === 'refresh_token');
    expect(refreshes.map((body) => body.get('organization_id'))).toEqual(['org_1', 'org_2']);
    expectNoTokenLeak(ctx);
  });
});
