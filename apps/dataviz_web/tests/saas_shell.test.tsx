import { StrictMode } from 'react';
import type { INavigator } from 'oidc-client-ts';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isCallbackPath, parseAuthBootstrap } from '../src/auth/config';
import { createAuthController } from '../src/auth/controller';
import type { AuthController } from '../src/auth/controller';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import type { PublicationRecord } from '../src/publication/actions';
import SaaSEntry from '../src/saas/SaaSEntry';
import PublicationPage from '../src/saas/PublicationPage';
import { pastedInviteToken } from '../src/saas/InvitationPage';
import { isSaaSPath, saaSRoute } from '../src/saas/routes';

const seen = vi.hoisted(() => ({ authoring: [] as Record<string, unknown>[], viewer: [] as Record<string, unknown>[], panel: undefined as Record<string, unknown> | undefined }));
vi.mock(import('../src/authoring/AuthoringEntry'), () => ({
  default: (props: Record<string, unknown>) => { seen.authoring.push(props); return <p>authoring:{String((props.remote as { projectId: string }).projectId)}</p>; },
}));
vi.mock(import('../src/ViewerEntry'), () => ({ default: (props: Record<string, unknown>) => { seen.viewer.push(props); return <p>viewer</p>; } }));
vi.mock(import('../src/publication/PublicationActionsPanel'), () => ({
  PublicationActionsPanel: (props: Record<string, unknown>) => { seen.panel = props; return <p>publication panel</p>; },
}));

const AUTHORITY = 'https://id.example.test/oidc';
const TOKEN_ENDPOINT = `${AUTHORITY}/token`;
const REVOKE = `${AUTHORITY}/revoke`;
const END_SESSION = `${AUTHORITY}/logout`;
const INVITE = 'i'.repeat(43);
const capabilities = { view: true, edit: true, request_publish: true, publish: false, manage: false };
const PRINCIPAL = { id: 'principal-from-server', tenant_id: 'tenant-1', organization_id: 'org-1' };

const b64url = (value: unknown) => btoa(JSON.stringify(value)).replaceAll('+', '-').replaceAll('/', '_').replace(/[=]+$/, '');
const s256 = async (verifier: string) => btoa(String.fromCodePoint(...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier)))))
  .replaceAll('+', '-').replaceAll('/', '_').replace(/[=]+$/, '');
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

interface ApiCall { method: string; path: string; authorization: string | null; cache: string; credentials: string; redirect: string; body: string }

function createWorld() {
  const app = location.origin;
  const codes = new Map<string, { challenge: string; nonce: string | null }>();
  const access: string[] = [];
  const refresh: string[] = [];
  const tokenGrants: string[] = [];
  const revoked: string[] = [];
  const api: ApiCall[] = [];
  const projectAccess = new Map<string, () => Promise<Response>>();
  let apiOverride: ((call: ApiCall) => Response | undefined) | undefined;
  const transport = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    request.signal.throwIfAborted();
    const url = new URL(request.url);
    if (url.href === `${AUTHORITY}/.well-known/openid-configuration`) {
      return json({ issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: TOKEN_ENDPOINT, revocation_endpoint: REVOKE, end_session_endpoint: END_SESSION, jwks_uri: `${AUTHORITY}/jwks` });
    }
    if (url.href === TOKEN_ENDPOINT) {
      const body = new URLSearchParams(await request.text());
      tokenGrants.push(body.get('grant_type') ?? '');
      const entry = codes.get(body.get('code') ?? '');
      codes.delete(body.get('code') ?? '');
      if (!entry || await s256(body.get('code_verifier') ?? '') !== entry.challenge) { return json({ error: 'invalid_grant' }, 400); }
      const now = Math.floor(Date.now() / 1000);
      access.push(crypto.randomUUID().replaceAll('-', '') + crypto.randomUUID().replaceAll('-', ''));
      refresh.push(crypto.randomUUID().replaceAll('-', '') + crypto.randomUUID().replaceAll('-', ''));
      const claims = { iss: AUTHORITY, sub: 'provider-subject', aud: 'dataviz-spa', exp: now + 300, iat: now, nonce: entry.nonce, name: 'Provider Display Name' };
      return json({ access_token: access.at(-1), refresh_token: refresh.at(-1), token_type: 'Bearer', expires_in: 3600, id_token: `${b64url({ alg: 'RS256' })}.${b64url(claims)}.c2ln` });
    }
    if (url.href === REVOKE) { revoked.push(new URLSearchParams(await request.text()).get('token') ?? ''); return new Response(null, { status: 200 }); }
    if (url.origin !== app) { throw new TypeError(`unexpected host ${url.origin}`); }
    const call: ApiCall = { method: request.method, path: `${url.pathname}${url.search}`, authorization: request.headers.get('authorization'),
      cache: request.cache, credentials: request.credentials, redirect: request.redirect, body: request.method === 'POST' ? await request.text() : '' };
    api.push(call);
    const override = apiOverride?.(call);
    if (override) { return override; }
    if (url.pathname === '/api/workspaces') {
      return json({ items: [{ id: 'w1', name: 'Synthetic workspace', role: 'editor', capabilities, can_create_project: false }] });
    }
    if (url.pathname === '/api/workspaces/w1/projects') {
      const published = { version_number: 2, version_id: 'v2', published_at: '2026-11-01T00:00:00Z' };
      return json({ workspace_id: 'w1', next_cursor: null, items: [
        { id: 'pA', name: 'Project A', description: null, created_at: '2026-11-01T00:00:00Z', role: 'editor', capabilities, published, draft: null },
        { id: 'pB', name: 'Project B', description: null, created_at: '2026-11-01T00:00:00Z', role: 'editor', capabilities, published: null, draft: null },
      ] });
    }
    const project = /^\/api\/projects\/([^/]+)\/access$/.exec(url.pathname);
    if (project) { return projectAccess.get(decodeURIComponent(project[1]))?.() ?? json({ error: 'NOT_FOUND' }, 404); }
    if (url.pathname === '/api/workspace-invitations/accept') { return json({ workspace_id: 'w1', scope: 'organization', project_id: null, role: 'viewer' }); }
    return json({ error: 'UNEXPECTED' }, 500);
  });
  const navigated: string[] = [];
  const navigator: INavigator = {
    prepare: async () => ({ navigate: async ({ url }) => { navigated.push(url); return { url }; }, close: () => {} }),
    callback: async () => {},
  };
  const approve = (authorize: string, callbackPath = '/auth/callback') => {
    const url = new URL(authorize);
    const code = crypto.randomUUID();
    codes.set(code, { challenge: url.searchParams.get('code_challenge') ?? '', nonce: url.searchParams.get('nonce') });
    return `${app}${callbackPath}?code=${code}&state=${url.searchParams.get('state')}`;
  };
  const grantAccess = (projectId: string, permissions: string[], projectName?: string, published?: string) => {
    projectAccess.set(projectId, async () => json({ schema_version: '1.0', project_id: projectId, project_name: projectName, published_version_id: published, principal: PRINCIPAL, permissions }));
  };
  return { transport, navigator, navigated, approve, grantAccess, projectAccess, api, access, refresh, tokenGrants, revoked,
    override: (value: typeof apiOverride) => { apiOverride = value; } };
}

let world: ReturnType<typeof createWorld>;
const controllers: AuthController[] = [];
const OIDC = { mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test/dataviz' };

function boot(path: string, auth: unknown = OIDC) {
  history.replaceState(null, '', path);
  const controller = createAuthController(parseAuthBootstrap(auth, location.origin), { stateStorage: sessionStorage, redirectNavigator: world.navigator });
  controllers.push(controller);
  render(<StrictMode><SaaSEntry controller={controller} /></StrictMode>);
  return controller;
}

async function signInFrom(path: string) {
  boot(path);
  fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
  await waitFor(() => expect(world.navigated).toHaveLength(1));
  cleanup();
  return boot(world.approve(world.navigated[0]));
}

const flush = () => act(async () => { await new Promise((resolve) => { setTimeout(resolve, 0); }); });
const link = (name: string) => screen.getByRole('link', { name });

beforeEach(() => {
  world = createWorld();
  vi.stubGlobal('fetch', world.transport);
  seen.authoring = []; seen.viewer = []; seen.panel = undefined;
  sessionStorage.clear(); localStorage.clear();
});

afterEach(() => {
  cleanup();
  for (const controller of controllers.splice(0)) { controller.dispose(); }
  vi.unstubAllGlobals();
  history.replaceState(null, '', '/');
});

describe('SaaS routes', () => {
  it('claims only valid callback paths and safe route ids', () => {
    expect(isSaaSPath('/signin/callback', '/signin/callback')).toBe(true);
    for (const bad of ['/', '//evil.example', 'relative', '/a b', 42]) { expect(isSaaSPath(String(bad), bad)).toBe(false); }
    expect(isSaaSPath('/', undefined)).toBe(false);
    for (const candidate of ['/auth/callback', '/signin/callback', '/a_b-c/d', '/', '//x', '/x/', '/x//y', '/x y', '/x.y', '/%2e', 'x', '', 7, null]) {
      expect(isSaaSPath(String(candidate), candidate) && String(candidate) === candidate)
        .toBe(isCallbackPath(candidate) || (candidate === '/auth/callback'));
    }
    const route = (path: string) => saaSRoute(new URL(path, 'https://app.example.test'));
    expect(route('/app/projects/p%201/publication')).toEqual({ kind: 'project', projectId: 'p 1', review: true });
    for (const bad of ['/app/projects/%2E%2E%2Fadmin', `/app/projects/${'x'.repeat(201)}`, '/app/projects/%E0%A4%A', '/app/projects/a%00', '/app/view', '/app/view?version=..']) {
      expect(route(bad)).toEqual({ kind: 'not-found' });
    }
  });

  it('accepts a pasted same-origin invitation link or raw code only', () => {
    const origin = 'https://app.example.test';
    expect(pastedInviteToken(`  ${origin}/app/invitations/accept#invite=${INVITE}  `, origin)).toBe(INVITE);
    expect(pastedInviteToken(INVITE, origin)).toBe(INVITE);
    for (const bad of [`https://evil.example/app/invitations/accept#invite=${INVITE}`, `${origin}/app#invite=${INVITE}`, `${origin}/app/invitations/accept?invite=${INVITE}`, 'short', `${INVITE}!`]) {
      expect(pastedInviteToken(bad, origin)).toBeNull();
    }
  });
});

describe('SaaS shell', () => {
  it.each([['unconfigured', undefined], ['disabled', { mode: 'disabled' }], ['local demo', { mode: 'local-demo' }]])(
    '%s mode never calls workspace APIs and still strips invitation fragments', async (_label, auth) => {
      for (const path of ['/app', '/app/projects/pA', `/app/invitations/accept#invite=${INVITE}`]) {
        boot(path, auth);
        await flush();
        expect(location.hash).toBe('');
        cleanup();
      }
      expect(world.transport).not.toHaveBeenCalled();
      expect(world.navigated).toHaveLength(0);
    });

  it('signs in only on click, completes once under StrictMode and keeps tokens out of URLs and storage', async () => {
    boot('/app');
    await flush();
    expect(world.navigated).toHaveLength(0);
    expect(world.transport).not.toHaveBeenCalled();
    cleanup();
    await signInFrom('/app?tab=recent');
    await screen.findByRole('heading', { name: 'Synthetic workspace' });
    expect(`${location.pathname}${location.search}`).toBe('/app?tab=recent');
    expect(world.tokenGrants).toEqual(['authorization_code']);
    const secrets = [...world.access, ...world.refresh];
    const surfaces = [location.href, ...Object.keys(sessionStorage).map((key) => `${key}=${sessionStorage.getItem(key)}`), JSON.stringify({ ...localStorage }), document.body.innerHTML];
    for (const secret of secrets) { for (const surface of surfaces) { expect(surface).not.toContain(secret); } }
    expect(Object.keys(sessionStorage).filter((key) => key.startsWith('dataviz.oidc.'))).toEqual([]);
    expect(world.api.length).toBeGreaterThan(0);
    for (const call of world.api) {
      expect(call).toMatchObject({ authorization: `Bearer ${world.access[0]}`, cache: 'no-store', credentials: 'omit', redirect: 'error' });
    }
  });

  it('completes only on a configured custom callback path and cleans the URL', async () => {
    const custom = { ...OIDC, callbackPath: '/signin/callback' };
    boot('/app?tab=recent', custom);
    fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
    await waitFor(() => expect(world.navigated).toHaveLength(1));
    expect(new URL(world.navigated[0]).searchParams.get('redirect_uri')).toBe(`${location.origin}/signin/callback`);
    cleanup();
    const onDefault = world.approve(world.navigated[0]);
    boot(onDefault, custom);
    await flush();
    expect(world.tokenGrants).toEqual([]);
    expect(screen.queryByText('Synthetic workspace')).toBeNull();
    cleanup();
    const params = new URL(onDefault).search;
    boot(`/signin/callback${params}`, custom);
    await screen.findByRole('heading', { name: 'Synthetic workspace' });
    expect(world.tokenGrants).toEqual(['authorization_code']);
    expect(`${location.pathname}${location.search}`).toBe('/app?tab=recent');
  });

  describe.each([
    { route: '/app/projects/pA', permissions: ['author'], name: () => seen.authoring.at(-1)?.projectName },
    { route: '/app/view?version=v2&project=pA', permissions: ['consume'], name: () => seen.viewer.at(-1)?.reportName },
  ])('project name on $route', ({ route, permissions, name }) => {
    it.each([
      { projectName: 'Name from access', pages: 0, requests: 1 },
      { projectName: undefined, pages: 1, requests: 3 },
      { projectName: undefined, pages: 20, requests: 22 },
    ])('resolves the name in $requests request(s) with $pages catalog page(s)', async ({ projectName, pages, requests }) => {
      world.grantAccess('pA', permissions, projectName);
      let page = 0;
      world.override(({ path }) => {
        if (path.startsWith('/api/workspaces/w1/projects') && ++page < pages) {
          return json({ workspace_id: 'w1', next_cursor: String(page), items: [] });
        }
      });
      await signInFrom(route);
      await waitFor(() => expect(name()).toBe(projectName ?? 'Project A'));
      const access = world.api.filter(({ path }) => path === '/api/projects/pA/access');
      const catalog = world.api.filter(({ path }) => path.startsWith('/api/workspaces'));
      expect(access).toHaveLength(1);
      expect(catalog).toHaveLength(requests - 1);
    });
  });

  it('keeps focus in the list of projects while a failed load is retried', async () => {
    world.override(({ path }) => (path === '/api/workspaces' ? json({ error: 'UNAVAILABLE' }, 503) : undefined));
    await signInFrom('/app');
    const retry = await screen.findByRole('button', { name: 'Retry' });
    world.override(undefined);
    retry.focus();
    fireEvent.click(retry);
    await screen.findByRole('table');
    await waitFor(() => expect(document.activeElement?.matches('main section')).toBe(true), { timeout: 1000 });
  });

  it('links to the published version from another version, without moving or asking for more', async () => {
    world.grantAccess('p A', ['consume'], 'Sales', 'v 3');
    await signInFrom('/app/view?version=v2&project=p%20A');
    const published = await screen.findByRole('link', { name: 'Open the published version' });
    expect(published.closest('[role="status"]')?.textContent).toContain('This is not the published version of the report.');
    expect(location.search).toBe('?version=v2&project=p%20A');
    expect(world.api.map(({ path }) => path)).toEqual(['/api/projects/p%20A/access']);
    fireEvent.click(published);
    await waitFor(() => expect(seen.viewer.at(-1)?.endpoint).toBe(`${location.origin}/api/versions/v%203/runtime`));
    await waitFor(() => expect(world.api).toHaveLength(2));
    await flush();
    expect(screen.queryByRole('link', { name: 'Open the published version' })).toBeNull();
  });

  it('says nothing about a published version that is absent or that the person cannot open', async () => {
    world.grantAccess('pA', [], 'Sales', 'v3');
    await signInFrom('/app/view?version=v2&project=pA');
    await waitFor(() => expect(seen.viewer.at(-1)?.reportName).toBe('Sales'));
    expect(screen.queryByRole('link', { name: 'Open the published version' })).toBeNull();
  });

  it('navigates catalog, editor, review and viewer in-app with permissions from /access only', async () => {
    world.grantAccess('pA', ['consume', 'author', 'request_publish']);
    world.grantAccess('pB', ['consume']);
    const controller = await signInFrom('/app');
    await screen.findByRole('heading', { name: 'Synthetic workspace' });
    (window as unknown as { marker?: number }).marker = 1;

    fireEvent.click(link('Edit: Project A'));
    expect(location.pathname).toBe('/app/projects/pA');
    await screen.findByText('authoring:pA');
    expect(document.activeElement?.tagName).toBe('MAIN');
    const editor = seen.authoring.at(-1);
    expect(editor?.permissions).toEqual(['consume', 'author', 'request_publish']);
    expect(editor?.remote).toEqual({ endpoint: location.origin, projectId: 'pA', fetchImpl: controller.fetch,
      viewerHref: expect.any(Function), getAccessToken: expect.any(Function), sessionEpoch: controller.getSnapshot().epoch,
      principal: { id: PRINCIPAL.id, tenantId: PRINCIPAL.tenant_id, organizationId: PRINCIPAL.organization_id } });

    expect((editor!.remote as { viewerHref: (id: string) => string }).viewerHref('v 1')).toBe('/app/view?version=v%201&project=pA');

    fireEvent.click(link('Publication review'));
    await screen.findByText('publication panel');
    expect(seen.panel).toMatchObject({ projectId: 'pA', principal: { id: PRINCIPAL.id, tenantId: PRINCIPAL.tenant_id, organizationId: PRINCIPAL.organization_id },
      permissions: { canRequest: true, canApprove: false, canActivate: false, canRollback: false } });

    act(() => { history.pushState(null, '', '/app/projects/pB?permissions=author,publish'); window.dispatchEvent(new PopStateEvent('popstate')); });
    await screen.findByText('You cannot edit this project. Open its published version from the catalog.');
    expect(seen.authoring.some((props) => (props.remote as { projectId: string }).projectId === 'pB')).toBe(false);

    act(() => { history.pushState(null, '', '/app/view?version=v2&endpoint=https://evil.example/runtime'); window.dispatchEvent(new PopStateEvent('popstate')); });
    await screen.findByText('viewer');
    expect(seen.viewer.at(-1)).toEqual({ endpoint: `${location.origin}/api/versions/v2/runtime`, fetchImpl: controller.fetch, locale: 'en', persistBookmarks: false, remoteBookmarks: true });

    expect((window as unknown as { marker?: number }).marker).toBe(1);
    expect(world.tokenGrants).toEqual(['authorization_code']);
    expect(world.api.every((call) => call.authorization === `Bearer ${world.access[0]}`)).toBe(true);
  });

  it('leaves the editor through the browser prompt while edits are not saved', async () => {
    world.grantAccess('pA', ['consume', 'author', 'request_publish']);
    await signInFrom('/app/projects/pA');
    await screen.findByText('authoring:pA');
    const unsaved = (event: Event) => event.preventDefault();
    window.addEventListener('beforeunload', unsaved);
    try {
      fireEvent.click(link('Publication review'));
      expect(location.pathname).toBe('/app/projects/pA');
      act(() => { history.pushState(null, '', '/app'); window.dispatchEvent(new PopStateEvent('popstate')); });
      expect(location.pathname).toBe('/app/projects/pA');
      expect(screen.getByText('authoring:pA')).toBeTruthy();
    } finally { window.removeEventListener('beforeunload', unsaved); }
    fireEvent.click(link('Publication review'));
    await screen.findByText('publication panel');
  });

  it('ignores a late access failure for a different project on the same viewer version', async () => {
    let release: () => void = () => {};
    world.projectAccess.set('pA', () => new Promise((resolve) => { release = () => resolve(json({}, 503)); }));
    world.projectAccess.set('pB', async () => json({ schema_version: '1.0', project_id: 'pB', project_name: 'Project B', principal: PRINCIPAL, permissions: [] }));
    await signInFrom('/app/view?version=v2&project=pA');
    await waitFor(() => expect(world.api.some((call) => call.path === '/api/projects/pA/access')).toBe(true));
    act(() => { history.pushState(null, '', '/app/view?version=v2&project=pB'); window.dispatchEvent(new PopStateEvent('popstate')); });
    await waitFor(() => expect(seen.viewer.at(-1)?.reportName).toBe('Project B'));
    release();
    await flush();
    expect(seen.viewer.at(-1)?.reportName).toBe('Project B');
  });

  it('never renders a previous project after a quick switch', async () => {
    let releaseA: () => void = () => {};
    world.projectAccess.set('pA', () => new Promise((resolve) => { releaseA = () => resolve(json({ schema_version: '1.0', project_id: 'pA', principal: PRINCIPAL, permissions: ['author'] })); }));
    world.grantAccess('pB', ['author']);
    await signInFrom('/app/projects/pA');
    await waitFor(() => expect(world.api.some((call) => call.path === '/api/projects/pA/access')).toBe(true));
    act(() => { history.pushState(null, '', '/app/projects/pB'); window.dispatchEvent(new PopStateEvent('popstate')); });
    await screen.findByText('authoring:pB');
    releaseA();
    await flush();
    expect(screen.queryByText('authoring:pA')).toBeNull();
    expect(seen.authoring.map((props) => (props.remote as { projectId: string }).projectId)).toEqual(expect.not.arrayContaining(['pA']));
  });

  it('a 401 clears project content at once and asks for sign-in without redirecting', async () => {
    world.grantAccess('pA', ['author']);
    await signInFrom('/app');
    await screen.findByRole('heading', { name: 'Synthetic workspace' });
    world.override((call) => (call.path === '/api/projects/pA/access' ? json({ error: 'UNAUTHORIZED' }, 401) : undefined));
    fireEvent.click(link('Edit: Project A'));
    await screen.findByText('The server did not accept your session. Sign in again to continue.');
    expect(screen.queryByText('Synthetic workspace')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Sign out' })).toBeNull();
    const calls = world.api.length;
    await flush();
    expect(world.api).toHaveLength(calls);
    expect(world.navigated).toHaveLength(1);
  });

  it.each([
    [403, 'The project is unavailable or access was denied.', false],
    [429, 'Too many requests were made in a short time. Wait a minute.', true],
    [503, 'The service is unavailable right now.', true],
  ] as const)('tells why a project could not be opened after HTTP %s and offers a retry only when it can work', async (status, text, retry) => {
    await signInFrom('/app');
    await screen.findByRole('heading', { name: 'Synthetic workspace' });
    world.override((call) => (call.path === '/api/projects/pA/access' ? json({ error: 'SYNTHETIC_CODE' }, status) : undefined));
    fireEvent.click(link('Edit: Project A'));
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain(text);
    expect(alert.textContent).not.toMatch(/HTTP|SYNTHETIC_CODE/);
    expect(screen.queryByRole('button', { name: 'Retry' }) !== null).toBe(retry);
  });

  it('sign-out clears every project view before the provider logout, without tokens in the logout URL', async () => {
    world.grantAccess('pA', ['author']);
    await signInFrom('/app/projects/pA');
    await screen.findByText('authoring:pA');
    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(screen.queryByText('authoring:pA')).toBeNull();
    await waitFor(() => expect(world.navigated).toHaveLength(2));
    const logout = new URL(world.navigated[1]);
    expect(logout.origin + logout.pathname).toBe(END_SESSION);
    for (const secret of [...world.access, ...world.refresh]) { expect(logout.href).not.toContain(secret); }
    expect(world.revoked).toEqual([world.refresh[0]]);
    await screen.findByText('You signed out.');
  });

  it('keeps the invitation in memory only, never auto-accepts, and accepts a pasted link once', async () => {
    boot(`/app/invitations/accept#invite=${INVITE}`);
    await screen.findByText('After signing in, paste the invitation link here again. It is not stored across the redirect.');
    expect(location.hash).toBe('');
    expect(world.transport).not.toHaveBeenCalled();
    cleanup();

    await signInFrom('/app/invitations/accept');
    const input = await screen.findByLabelText('Invitation link or code');
    fireEvent.change(input, { target: { value: `https://evil.example/app/invitations/accept#invite=${INVITE}` } });
    fireEvent.click(screen.getByRole('button', { name: 'Review invitation' }));
    expect(screen.getByRole('alert').textContent).toContain('The invitation is not valid');
    expect(document.activeElement).toBe(input);

    fireEvent.change(input, { target: { value: `${location.origin}/app/invitations/accept#invite=${INVITE}` } });
    fireEvent.click(screen.getByRole('button', { name: 'Review invitation' }));
    const accept = await screen.findByRole('button', { name: 'Accept invitation' });
    expect(world.api.filter((call) => call.method === 'POST')).toEqual([]);
    fireEvent.click(accept);
    await screen.findByText('You now have viewer access to this workspace.');
    const posts = world.api.filter((call) => call.method === 'POST');
    expect(posts.map((call) => [call.path, JSON.parse(call.body)])).toEqual([['/api/workspace-invitations/accept', { token: INVITE }]]);
    expect(location.href).not.toContain(INVITE);

    fireEvent.click(screen.getByRole('button', { name: 'Use a different invitation' }));
    expect((screen.getByLabelText('Invitation link or code') as HTMLInputElement).value).toBe('');
  });
});

describe('publication activation reload', () => {
  const seed = getHeadVersion(createAuthoringDocument());
  const metadata = { checksum: 'a'.repeat(64), created_at: '2026-11-01T00:00:00Z', created_by: 'synthetic', id: 'v4', message: null, parent_version_id: 'v3', version_number: 4 };
  const record = (target: number) => ({ target_version: target }) as PublicationRecord;
  function mount(published: number) {
    const fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input));
      if (url.pathname.endsWith('/versions/v4')) {
        return json({ schema_version: '1.0', project_id: 'pA', version: { ...metadata, interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model } });
      }
      return json({ schema_version: '1.0', project_id: 'pA', anchor: { id: 'v4', version_number: 4 }, has_more: false, next_cursor: null, published_version: published, published_version_id: `v${published}`, versions: [metadata] });
    });
    const access = { principal: { id: 'u', tenantId: 't', organizationId: 'o' }, permissions: ['publish' as const] };
    render(<PublicationPage controller={{ fetch } as unknown as AuthController} apiBase="https://api.example.test" projectId="pA" access={access} epoch={1} locale="en" />);
    return { fetch, onActivated: seen.panel?.onActivated as (value: PublicationRecord, signal: AbortSignal) => Promise<void> };
  }

  it('does nothing for a cancelled activation', async () => {
    const { fetch, onActivated } = mount(3);
    const cancelled = new AbortController();
    cancelled.abort();
    await expect(onActivated(record(3), cancelled.signal)).rejects.toThrow();
    expect(fetch).not.toHaveBeenCalled();
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('re-reads the service and reports the published pointer it confirms', async () => {
    const { fetch, onActivated } = mount(3);
    await act(async () => { await onActivated(record(3), new AbortController().signal); });
    expect(fetch.mock.calls.map(([url]) => String(url))).toEqual([
      'https://api.example.test/api/projects/pA/authoring/versions?limit=50', 'https://api.example.test/api/projects/pA/authoring/versions/v4']);
    expect(screen.getByRole('status').textContent).toBe('Canonical project state reloaded: published v3, draft head v4.');
  });

  it('fails the reload when the service has not moved the published pointer yet', async () => {
    const { onActivated } = mount(2);
    await expect(onActivated(record(3), new AbortController().signal)).rejects.toThrow('activated version');
    expect(screen.queryByRole('status')).toBeNull();
  });
});
