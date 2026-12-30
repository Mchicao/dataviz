import { createElement } from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import type { INavigator } from 'oidc-client-ts';
import { afterEach, expect, test, vi } from 'vitest';
import { parseAuthBootstrap } from '../src/auth/config';
import { createAuthController } from '../src/auth/controller';
import SaaSEntry from '../src/saas/SaaSEntry';

const APP = 'https://app.example.test';
const AUTHORITY = 'https://id.example.test/oidc';
const TOKEN_ENDPOINT = `${AUTHORITY}/token`;
const REVOKE_ENDPOINT = `${AUTHORITY}/revoke`;
const END_SESSION = `${AUTHORITY}/logout`;

const pendingForever = new Promise<{ url: string }>(() => {});
const b64url = (value: unknown) => btoa(JSON.stringify(value)).replaceAll('+', '-').replaceAll('/', '_').replace(/[=]+$/, '');
const s256 = async (verifier: string) => btoa(String.fromCodePoint(...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier)))))
  .replaceAll('+', '-').replaceAll('/', '_').replace(/[=]+$/, '');

function createMockIdp() {
  const codes = new Map<string, { challenge: string; nonce: string | null; subject: string }>();
  const revoked: string[] = [];
  const issued: string[] = [];
  const transport = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.href === `${AUTHORITY}/.well-known/openid-configuration`) {
      return Response.json({
        issuer: AUTHORITY,
        authorization_endpoint: `${AUTHORITY}/auth`,
        token_endpoint: TOKEN_ENDPOINT,
        revocation_endpoint: REVOKE_ENDPOINT,
        end_session_endpoint: END_SESSION,
        jwks_uri: `${AUTHORITY}/jwks`,
      });
    }
    if (url.href === TOKEN_ENDPOINT) {
      const body = new URLSearchParams(await request.text());
      const entry = codes.get(body.get('code') ?? '');
      codes.delete(body.get('code') ?? '');
      if (!entry || await s256(body.get('code_verifier') ?? '') !== entry.challenge) {
        return Response.json({ error: 'invalid_grant' }, { status: 400 });
      }
      const now = Math.floor(Date.now() / 1000);
      const access = `${crypto.randomUUID()}${crypto.randomUUID()}`.replaceAll('-', '');
      const refresh = `${crypto.randomUUID()}${crypto.randomUUID()}`.replaceAll('-', '');
      issued.push(access, refresh);
      const claims = { iss: AUTHORITY, sub: entry.subject, aud: 'dataviz-spa', exp: now + 300, iat: now, nonce: entry.nonce };
      return Response.json({
        access_token: access,
        refresh_token: refresh,
        token_type: 'Bearer',
        expires_in: 3600,
        id_token: `${b64url({ alg: 'RS256' })}.${b64url(claims)}.c2ln`,
      });
    }
    if (url.href === REVOKE_ENDPOINT) {
      revoked.push(new URLSearchParams(await request.text()).get('token') ?? '');
      return new Response(null, { status: 200 });
    }
    throw new TypeError(`unexpected ${url.href}`);
  });
  const approve = (authorizeUrl: string, subject = 'user-1') => {
    const url = new URL(authorizeUrl);
    const code = crypto.randomUUID();
    codes.set(code, { challenge: url.searchParams.get('code_challenge') ?? '', nonce: url.searchParams.get('nonce'), subject });
    return `${APP}/auth/callback?code=${code}&state=${url.searchParams.get('state')}`;
  };
  return { transport, approve, revoked, issued };
}

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() { return map.size; },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => { map.delete(key); },
    setItem: (key: string, value: string) => { map.set(key, value); },
  };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.sessionStorage.clear();
  window.localStorage.clear();
  history.replaceState(null, '', '/');
});

test('re-enables sign-in when Back restores the page from bfcache mid-redirect', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: `${AUTHORITY}/token`, jwks_uri: `${AUTHORITY}/jwks`,
  })));
  const navigated: string[] = [];
  const navigator: INavigator = {
    prepare: async () => ({ navigate: ({ url }) => { navigated.push(url); return pendingForever; }, close: () => null }),
    callback: async () => { navigated.push('unexpected-callback'); },
  };
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: navigator });
  try {
    void controller.signIn('/app');
    await vi.waitFor(() => expect(navigated).toHaveLength(1));
    expect(controller.getSnapshot()).toMatchObject({ status: 'working', action: 'redirecting' });

    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: false }));
    expect(controller.getSnapshot().status).toBe('working');
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    expect(controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'initial' });
  } finally {
    controller.dispose();
  }
});

test('re-enables sign-in when Back restores the page from bfcache mid-signout', async () => {
  const idp = createMockIdp();
  vi.stubGlobal('fetch', idp.transport);
  const navigated: string[] = [];
  let holdNext = false;
  const navigator: INavigator = {
    prepare: async () => ({
      navigate: ({ url }) => {
        navigated.push(url);
        return holdNext ? pendingForever : Promise.resolve({ url });
      },
      close: () => null,
    }),
    callback: async () => {},
  };
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: navigator });
  try {
    await controller.signIn('/app');
    await controller.completeSignIn(idp.approve(navigated[0]));
    holdNext = true;
    void controller.signOut();
    await vi.waitFor(() => expect(navigated).toHaveLength(2));
    expect(controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'user', pending: true });

    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    expect(controller.getSnapshot()).toEqual({ status: 'signed-out', epoch: 2, reason: 'user' });
    holdNext = false;
    await controller.signIn('/app');
    expect(navigated).toHaveLength(3);
  } finally {
    controller.dispose();
  }
});

test('ignores a stale redirect rejection after bfcache Back starts a new sign-in', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: `${AUTHORITY}/token`, jwks_uri: `${AUTHORITY}/jwks`,
  })));
  const navigated: string[] = [];
  let rejectFirst: (reason: Error) => void = () => {};
  const navigator: INavigator = {
    prepare: async () => ({
      navigate: ({ url }) => {
        navigated.push(url);
        if (navigated.length === 1) {
          return new Promise<{ url: string }>((_resolve, reject) => { rejectFirst = reject; });
        }
        return pendingForever;
      },
      close: () => null,
    }),
    callback: async () => {},
  };
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: navigator });
  try {
    void controller.signIn('/app');
    await vi.waitFor(() => expect(navigated).toHaveLength(1));
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    void controller.signIn('/app');
    await vi.waitFor(() => expect(navigated).toHaveLength(2));
    rejectFirst(new Error('Redirect aborted'));
    await new Promise((resolve) => { setTimeout(resolve, 0); });
    expect(controller.getSnapshot()).toMatchObject({ status: 'working', action: 'redirecting' });
  } finally {
    controller.dispose();
  }
});

test('signs out another open tab immediately without a second provider logout or token storage', async () => {
  const idp = createMockIdp();
  vi.stubGlobal('fetch', idp.transport);
  const navA: string[] = [];
  const navB: string[] = [];
  const makeNav = (list: string[]): INavigator => ({
    prepare: async () => ({ navigate: async ({ url }) => { list.push(url); return { url }; }, close: () => null }),
    callback: async () => {},
  });
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const tabA = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navA) });
  const tabB = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navB) });
  const eventsB: string[] = [];
  tabB.onSessionChange((event) => eventsB.push(`${event.type}:${event.type === 'signed-out' ? event.reason : ''}`));
  try {
    await tabA.signIn('/app');
    await tabA.completeSignIn(idp.approve(navA[0], 'alice'));
    await tabB.signIn('/app');
    await tabB.completeSignIn(idp.approve(navB[0], 'alice'));
    expect(tabA.getSnapshot().status).toBe('authenticated');
    expect(tabB.getSnapshot().status).toBe('authenticated');

    await tabA.signOut();
    await vi.waitFor(() => expect(tabB.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'user' }));
    await expect(tabB.getAccessToken()).resolves.toBeUndefined();
    expect(eventsB.at(-1)).toBe('signed-out:user');
    expect(navB).toHaveLength(1);
    expect(idp.revoked).toHaveLength(1);
    const persisted = JSON.stringify({ ...window.localStorage, ...window.sessionStorage });
    for (const secret of idp.issued) { expect(persisted).not.toContain(secret); }
  } finally {
    tabA.dispose();
    tabB.dispose();
  }
});

test('drops a frozen bfcache tab session when another tab signed out in the meantime', async () => {
  const idp = createMockIdp();
  vi.stubGlobal('fetch', idp.transport);
  const navA: string[] = [];
  const navB: string[] = [];
  const makeNav = (list: string[]): INavigator => ({
    prepare: async () => ({ navigate: async ({ url }) => { list.push(url); return { url }; }, close: () => null }),
    callback: async () => {},
  });
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const OriginalChannel = globalThis.BroadcastChannel;
  vi.stubGlobal('BroadcastChannel', undefined);
  const tabA = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navA) });
  const tabB = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navB) });
  try {
    await tabA.signIn('/app');
    await tabA.completeSignIn(idp.approve(navA[0], 'alice'));
    await tabB.signIn('/app');
    await tabB.completeSignIn(idp.approve(navB[0], 'alice'));
    await tabA.signOut();
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    await vi.waitFor(() => expect(tabB.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'user' }));
    await expect(tabB.getAccessToken()).resolves.toBeUndefined();
  } finally {
    tabA.dispose();
    tabB.dispose();
    vi.stubGlobal('BroadcastChannel', OriginalChannel);
  }
});

test('signs out another open tab when a different account signs in', async () => {
  const idp = createMockIdp();
  vi.stubGlobal('fetch', idp.transport);
  const navA: string[] = [];
  const navB: string[] = [];
  const makeNav = (list: string[]): INavigator => ({
    prepare: async () => ({ navigate: async ({ url }) => { list.push(url); return { url }; }, close: () => null }),
    callback: async () => {},
  });
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const tabA = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navA) });
  const tabB = createAuthController(config, { stateStorage: memoryStorage(), redirectNavigator: makeNav(navB) });
  const eventsB: string[] = [];
  tabB.onSessionChange((event) => eventsB.push(`${event.type}:${event.type === 'signed-out' ? event.reason : ''}`));
  try {
    await tabB.signIn('/app');
    await tabB.completeSignIn(idp.approve(navB[0], 'alice'));
    await tabA.signIn('/app');
    await tabA.completeSignIn(idp.approve(navA[0], 'bob'));
    await vi.waitFor(() => expect(tabB.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'replaced' }));
    await expect(tabB.getAccessToken()).resolves.toBeUndefined();
    expect(eventsB.at(-1)).toBe('signed-out:replaced');
  } finally {
    tabA.dispose();
    tabB.dispose();
  }
});

function createOrgSaaSWorld(options: {
  organizations: readonly { id: string; name: string }[];
  workspacesByOrg: (orgId: string) => Response;
  onAcceptInvitation?: () => Response;
}) {
  const app = location.origin;
  const codes = new Map<string, { challenge: string; nonce: string | null }>();
  const tokenOrg = new Map<string, string>();
  const navigated: string[] = [];
  const transport = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.href === `${AUTHORITY}/.well-known/openid-configuration`) {
      return Response.json({
        issuer: AUTHORITY,
        authorization_endpoint: `${AUTHORITY}/auth`,
        token_endpoint: TOKEN_ENDPOINT,
        revocation_endpoint: REVOKE_ENDPOINT,
        end_session_endpoint: END_SESSION,
        jwks_uri: `${AUTHORITY}/jwks`,
      });
    }
    if (url.href === TOKEN_ENDPOINT) {
      const body = new URLSearchParams(await request.text());
      const now = Math.floor(Date.now() / 1000);
      const access = `${crypto.randomUUID()}${crypto.randomUUID()}`.replaceAll('-', '');
      const refresh = `${crypto.randomUUID()}${crypto.randomUUID()}`.replaceAll('-', '');
      if (body.get('grant_type') === 'authorization_code') {
        const entry = codes.get(body.get('code') ?? '');
        codes.delete(body.get('code') ?? '');
        if (!entry || await s256(body.get('code_verifier') ?? '') !== entry.challenge) {
          return Response.json({ error: 'invalid_grant' }, { status: 400 });
        }
        const claims = {
          iss: AUTHORITY,
          sub: 'user-1',
          aud: 'dataviz-spa-org',
          exp: now + 300,
          iat: now,
          nonce: entry.nonce,
          email: 'ana@example.test',
          organizations: options.organizations.map((org) => org.id),
          organization_data: options.organizations,
        };
        return Response.json({
          access_token: access,
          refresh_token: refresh,
          token_type: 'Bearer',
          expires_in: 3600,
          id_token: `${b64url({ alg: 'RS256' })}.${b64url(claims)}.c2ln`,
        });
      }
      if (body.get('grant_type') === 'refresh_token') {
        const orgId = body.get('organization_id') ?? '';
        tokenOrg.set(access, orgId);
        return Response.json({ access_token: access, refresh_token: refresh, token_type: 'Bearer', expires_in: 3600 });
      }
    }
    const bearer = request.headers.get('authorization')?.replace(/^Bearer\s+/i, '') ?? '';
    const orgId = tokenOrg.get(bearer) ?? '';
    if (url.origin === app && url.pathname === '/api/workspaces') {
      return options.workspacesByOrg(orgId);
    }
    if (url.origin === app && /^\/api\/workspaces\/[^/]+\/projects$/.test(url.pathname)) {
      return Response.json({ workspace_id: url.pathname.split('/')[3], next_cursor: null, items: [] });
    }
    if (url.origin === app && url.pathname === '/api/workspace-invitations/accept') {
      return options.onAcceptInvitation ? options.onAcceptInvitation()
        : Response.json({ workspace_id: 'w1', scope: 'organization', project_id: null, role: 'viewer', workspace_name: 'Norte Workspace', project_name: null });
    }
    return Response.json({ error: 'UNEXPECTED' }, { status: 500 });
  });
  const navigator: INavigator = {
    prepare: async () => ({ navigate: async ({ url }) => { navigated.push(url); return { url }; }, close: () => {} }),
    callback: async () => {},
  };
  const approve = (authorize: string) => {
    const url = new URL(authorize);
    const code = crypto.randomUUID();
    codes.set(code, { challenge: url.searchParams.get('code_challenge') ?? '', nonce: url.searchParams.get('nonce') });
    return `${app}/auth/callback?code=${code}&state=${url.searchParams.get('state')}`;
  };
  return { transport, navigator, navigated, approve };
}

test('invited user with 403 OIDC_ROLE_REQUIRED can accept invitation and load workspaces, while 200 empty stays normal', async () => {
  const INVITE = 'i'.repeat(43);
  const capabilities = { view: true, edit: true, request_publish: true, publish: false, manage: false };
  let accepted = false;
  const world = createOrgSaaSWorld({
    organizations: [{ id: 'org_1', name: 'Norte' }],
    workspacesByOrg: () => accepted
      ? Response.json({ items: [{ id: 'w1', name: 'Norte Workspace', role: 'viewer', capabilities, can_create_project: false }] })
      : Response.json({ error: 'OIDC_ROLE_REQUIRED' }, { status: 403 }),
    onAcceptInvitation: () => {
      accepted = true;
      return Response.json({ workspace_id: 'w1', scope: 'organization', project_id: null, role: 'viewer', workspace_name: 'Norte Workspace', project_name: null });
    },
  });
  vi.stubGlobal('fetch', world.transport);
  history.replaceState(null, '', '/app');
  const config = parseAuthBootstrap({
    mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa-org', resource: 'https://api.example.test/dataviz', organizations: true,
  }, location.origin);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: world.navigator });
  try {
    render(createElement(SaaSEntry, { controller }));
    fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
    await waitFor(() => expect(world.navigated).toHaveLength(1));
    const callback = world.approve(world.navigated[0]);
    await act(async () => { await controller.completeSignIn(callback); });
    await screen.findByRole('heading', { name: 'No role assigned yet' });

    const main = screen.getByRole('main');
    fireEvent.click(within(main).getByRole('link', { name: 'Accept invitation' }));
    const input = await screen.findByLabelText('Invitation link or code');
    fireEvent.change(input, { target: { value: `${location.origin}/app/invitations/accept#invite=${INVITE}` } });
    fireEvent.click(screen.getByRole('button', { name: 'Review invitation' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Accept invitation' }));
    await screen.findByText(/Norte Workspace/);
    fireEvent.click(screen.getByRole('link', { name: 'Go to projects' }));
    await screen.findByRole('heading', { name: 'Norte Workspace' });
  } finally {
    controller.dispose();
  }

  cleanup();
  window.sessionStorage.clear();
  const emptyWorld = createOrgSaaSWorld({
    organizations: [{ id: 'org_1', name: 'Norte' }],
    workspacesByOrg: () => Response.json({ items: [] }),
  });
  vi.stubGlobal('fetch', emptyWorld.transport);
  history.replaceState(null, '', '/app');
  const emptyController = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: emptyWorld.navigator });
  try {
    render(createElement(SaaSEntry, { controller: emptyController }));
    fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
    await waitFor(() => expect(emptyWorld.navigated).toHaveLength(1));
    const callback = emptyWorld.approve(emptyWorld.navigated[0]);
    await act(async () => { await emptyController.completeSignIn(callback); });
    await screen.findByText('You are not a member of a workspace yet. Ask a workspace owner for an invitation link.');
    expect(screen.queryByRole('heading', { name: 'No role assigned yet' })).toBeNull();
  } finally {
    emptyController.dispose();
  }
});

test('switching company from the signed-in UI clears previous company UI before loading the next', async () => {
  const capabilities = { view: true, edit: true, request_publish: true, publish: false, manage: false };
  const world = createOrgSaaSWorld({
    organizations: [{ id: 'org_1', name: 'Alpha Corp' }, { id: 'org_2', name: 'Beta Corp' }],
    workspacesByOrg: (orgId) => Response.json({
      items: [{ id: `w-${orgId}`, name: orgId === 'org_1' ? 'Alpha Workspace' : 'Beta Workspace', role: 'editor', capabilities, can_create_project: false }],
    }),
  });
  vi.stubGlobal('fetch', world.transport);
  history.replaceState(null, '', '/app');
  const config = parseAuthBootstrap({
    mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa-org', resource: 'https://api.example.test/dataviz', organizations: true,
  }, location.origin);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: world.navigator });
  try {
    render(createElement(SaaSEntry, { controller }));
    fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
    await waitFor(() => expect(world.navigated).toHaveLength(1));
    const callback = world.approve(world.navigated[0]);
    await act(async () => { await controller.completeSignIn(callback); });
    await screen.findByRole('heading', { name: 'Choose a company' });
    fireEvent.click(screen.getByRole('button', { name: 'Alpha Corp' }));
    await screen.findByRole('heading', { name: 'Alpha Workspace' });

    const switcher = screen.getByLabelText<HTMLSelectElement>('Company');
    fireEvent.change(switcher, { target: { value: 'org_2' } });
    expect(screen.queryByRole('heading', { name: 'Alpha Workspace' })).toBeNull();
    await screen.findByRole('heading', { name: 'Beta Workspace' });
  } finally {
    controller.dispose();
  }
});
