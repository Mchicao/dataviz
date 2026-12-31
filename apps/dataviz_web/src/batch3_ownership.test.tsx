import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import * as sdk from 'oidc-client-ts';
import { createAuthController } from './auth/controller';
import { parseAuthBootstrap } from './auth/config';
import { AuthProvider, RequireAuth } from './auth/AuthProvider';
import AuthoringEntry from './authoring/AuthoringEntry';
import { createAuthoringDocument } from './authoring/seed';
import { VisualAuthoringEditor } from './authoring/VisualAuthoringEditor';
import { getHeadVersion } from './authoring/versioning';
import type { RemoteRollbackRequest } from './authoring/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import { AccessPanel } from './workspaces/AccessPanel';
import { WorkspaceApi } from './workspaces/api';
import type { IssuedInvitation } from './workspaces/api';

afterEach(cleanup);

function deferred<T>() {
  let finish = (_value: T): void => {};
  const promise = new Promise<T>((resolve) => {finish = resolve;});
  return { promise, resolve: finish };
}

describe('authoring session history', () => {
  it('undoes and redoes multiple local edits', () => {
    const doc = createAuthoringDocument();
    const onDocumentChange = vi.fn();
    render(<VisualAuthoringEditor initialDocument={doc} onDocumentChange={onDocumentChange} />);
    const add = screen.getByRole('button', { name: 'Agregar página' });
    const pages = within(screen.getByRole('tablist', { name: 'Páginas del dashboard' }));
    fireEvent.click(add);
    fireEvent.click(add);
    expect(pages.getAllByRole('tab')).toHaveLength(3);

    fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
    expect(pages.getAllByRole('tab')).toHaveLength(2);
    fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
    expect(pages.getAllByRole('tab')).toHaveLength(1);
    fireEvent.keyDown(window, { key: 'y', ctrlKey: true });
    expect(pages.getAllByRole('tab')).toHaveLength(2);
    fireEvent.keyDown(window, { key: 'y', ctrlKey: true });
    expect(pages.getAllByRole('tab')).toHaveLength(3);
    expect(onDocumentChange).toHaveBeenCalledTimes(6);
  });

  it('advances the remote rollback base and drops its stack on an external head change', async () => {
    const doc = createAuthoringDocument();
    const seed = getHeadVersion(doc);
    let head = 1;
    const rollbacks: RemoteRollbackRequest[] = [];
    const metadata = (version: number) => ({
      checksum: version.toString(16).padStart(64, '0'), created_at: '2026-01-01T00:00:00Z',
      created_by: 'fixture', id: `v${version}`, message: 'Revision',
      parent_version_id: version > 1 ? `v${version - 1}` : null, version_number: version,
    });
    const fetchImpl: typeof fetch = async (input, init) => {
      const path = new URL(String(input)).pathname;
      if (path.endsWith('/runtime')) {
        return Response.json({ plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } });
      }
      if (path.endsWith('/rollback')) {rollbacks.push(JSON.parse(String(init?.body)) as RemoteRollbackRequest);}
      if (path.endsWith('/drafts') || path.endsWith('/rollback')) {
        head += 1;
        return Response.json({ ...metadata(head), is_active: true, project_id: 'project' }, { status: 201 });
      }
      const envelope = { project_id: 'project', schema_version: '1.0' };
      if (path.endsWith('/versions')) {
        return Response.json({
          ...envelope, anchor: { id: `v${head}`, version_number: head }, has_more: false, next_cursor: null,
          published_version: null, published_version_id: null, versions: Array.from({ length: head }, (_, index) => metadata(head - index)),
        });
      }
      const version = Number(path.split('/v').at(-1));
      return Response.json({ ...envelope, version: { ...metadata(version), presentation: seed.presentation_ir, interaction: seed.interaction_ir, semantic: seed.model } });
    };
    render(<VisualAuthoringEditor initialDocument={doc} labels={{ canvas: 'Canvas', versions: 'History' }} remote={{ endpoint: 'https://api.example.test', projectId: 'project', fetchImpl }} />);
    await screen.findByText('Guardado en el servicio');
    await screen.findByText(/Versión de trabajo v1\b/);
    const undo = screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ });
    const redo = screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Y/ });
    for (const version of [2, 3]) {
      fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
      await screen.findByText(new RegExp(`Versión de trabajo v${version}\\b`));
      await waitFor(() => expect(undo.disabled).toBe(false));
    }
    for (const [button, version] of [[undo, 4], [undo, 5], [redo, 6], [redo, 7]] as const) {
      await waitFor(() => expect(button.disabled).toBe(false));
      fireEvent.click(button);
      await screen.findByText(new RegExp(`Versión de trabajo v${version}\\b`));
    }
    expect(rollbacks.map((request) => [request.base_version, request.target_version])).toEqual([[3, 2], [4, 1], [5, 2], [6, 3]]);
    await waitFor(() => expect(undo.disabled).toBe(false));
    fireEvent.click(screen.getByRole('button', { name: /History/ }));
    head += 1;
    fireEvent.click(await screen.findByRole('button', { name: 'Actualizar historial' }));
    await screen.findByText(/Versión de trabajo v8\b/);
    fireEvent.click(screen.getByRole('button', { name: 'Canvas' }));
    expect(undo.disabled).toBe(true);
    expect(redo.disabled).toBe(true);
  });

  it('rejects an unconfigured legacy authoring endpoint before fetching it', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 500 }));
    try {
      render(<AuthoringEntry endpoint="https://unknown.example.test" authToken="fixture-token" projectId="project" />);
      await screen.findByText(/Request origin is not allowed to receive credentials/);
      expect(fetch).not.toHaveBeenCalled();
    } finally {fetch.mockRestore();}
  });
});

describe('OIDC session ownership', () => {
  it('clears SDK storage after an in-flight refresh and blocks sign-in through the logout redirect', async () => {
    const now = 1_800_000_000;
    const appOrigin = 'https://app.example.test';
    const authority = 'https://id.example.test';
    const config = parseAuthBootstrap({ mode: 'oidc', authority, clientId: 'dataviz', resource: appOrigin }, appOrigin);
    const initial = new sdk.User({
      access_token: 'initial',
      refresh_token: 'refresh',
      token_type: 'Bearer',
      profile: { sub: 'alice', aud: 'dataviz', iss: authority, exp: now + 300, iat: now },
      expires_at: Math.floor(Date.now() / 1000) + 10,
    });
    let stored: sdk.User | null = null;
    const finishRefresh = deferred<undefined>();
    const finishRedirect = deferred<undefined>();
    const refresh = vi.fn(async () => {
      await finishRefresh.promise;
      stored = new sdk.User({ ...initial, access_token: 'refreshed' });
      return stored;
    });
    const signIn = vi.fn(async () => {});
    const signOut = vi.fn(async () => finishRedirect.promise);
    const removeUser = vi.fn(async () => {stored = null;});
    function Manager() {
      return {
        metadataService: {
          getMetadata: async () => ({ issuer: authority, authorization_endpoint: `${authority}/auth`, token_endpoint: `${authority}/token` }),
        },
        events: { addAccessTokenExpired: () => () => {}, unload: async () => {} },
        getUser: async () => stored,
        signinRedirect: signIn,
        signinRedirectCallback: async () => {stored = initial; return initial;},
        signinSilent: refresh,
        revokeTokens: async () => {},
        removeUser,
        signoutRedirect: signOut,
      };
    }
    const controller = createAuthController(config, {
      loadSdk: async () => ({ ...sdk, UserManager: Manager as unknown as typeof sdk.UserManager }),
      now: () => now * 1000,
    });
    const callback = `${appOrigin}/auth/callback?code=fixture&state=fixture`;
    await expect(controller.completeSignIn(callback)).resolves.toMatchObject({ ok: true });
    render(<AuthProvider controller={controller}><RequireAuth><p>Protected chart</p></RequireAuth></AuthProvider>);
    expect(screen.getByText('Protected chart')).toBeTruthy();
    const token = controller.getAccessToken();
    await waitFor(() => expect(refresh).toHaveBeenCalledOnce());

    let logout = Promise.resolve();
    act(() => {logout = controller.signOut();});
    expect(controller.getSnapshot()).toMatchObject({ pending: true, status: 'signed-out' });
    expect(screen.queryByText('Protected chart')).toBeNull();
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Sign in' }).disabled).toBe(true);
    await expect(controller.getAccessToken()).resolves.toBeUndefined();
    await controller.signIn();
    expect(signIn).not.toHaveBeenCalled();
    expect(removeUser).not.toHaveBeenCalled();

    finishRefresh.resolve(undefined);
    await expect(token).resolves.toBeUndefined();
    await waitFor(() => expect(signOut).toHaveBeenCalledOnce());
    expect(stored).toBeNull();
    await expect(controller.completeSignIn(callback)).resolves.toEqual({ ok: false, code: 'cancelled' });
    await controller.signIn();
    expect(signIn).not.toHaveBeenCalled();

    finishRedirect.resolve(undefined);
    await act(async () => logout);
    await act(async () => controller.signIn());
    expect(signIn).toHaveBeenCalledOnce();
    expect(stored).toBeNull();
    controller.dispose();
  });
});

function issuedInvitation(token: string): IssuedInvitation {
  return {
    accept_url: null,
    token,
    delivery: { status: 'not_sent' },
    invitation: {
      created_at: '2026-01-01T00:00:00Z', created_by: 'alice', expires_at: '2026-12-30T00:00:00Z',
      id: token, invitee_principal_id: null, label: 'Invite', resource_id: 'project', role: 'viewer', scope: 'project',
    },
  };
}

describe('workspace access ownership', () => {
  it('assigns people to migrated data roles', async () => {
    const api = new WorkspaceApi({ apiBaseUrl: '', getAccessToken: () => '' });
    vi.spyOn(api, 'listMembers').mockResolvedValue({ items: [], next_cursor: null });
    vi.spyOn(api, 'listInvitations').mockResolvedValue([]);
    vi.spyOn(api, 'listDataRoles').mockResolvedValue([{ members: [], role: 'West' }]);
    const change = vi.spyOn(api, 'changeDataRole').mockResolvedValueOnce([{ members: ['ana'], role: 'West' }]).mockResolvedValueOnce([{ members: [], role: 'West' }]);
    render(<AccessPanel api={api} locale="en" target={{ workspaceId: 'workspace', projectId: 'project' }} onClose={() => {}} title="Access" />);
    fireEvent.change(await screen.findByLabelText('Email or user ID for West'), { target: { value: ' ana ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    const remove = await screen.findByRole('button', { name: 'Remove ana from West' });
    remove.focus();
    fireEvent.click(remove);
    await screen.findByText('No members');
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText('Email or user ID for West')));
    expect(change.mock.calls.map((call) => call[1])).toEqual([{ add: ['ana'], expected_members: [], role: 'West' }, { expected_members: ['ana'], remove: ['ana'], role: 'West' }]);
  });

  it('clears issued invitations and discards an old mutation when its project changes', async () => {
    const api = new WorkspaceApi({ apiBaseUrl: '', getAccessToken: () => '' });
    vi.spyOn(api, 'listMembers').mockResolvedValue({ items: [], next_cursor: null });
    vi.spyOn(api, 'listInvitations').mockResolvedValue([]);
    vi.spyOn(api, 'listDataRoles').mockResolvedValue([]);
    const late = deferred<IssuedInvitation>();
    const create = vi.spyOn(api, 'createInvitation')
      .mockResolvedValueOnce(issuedInvitation('first-link'))
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(issuedInvitation('new-link'));
    const onClose = () => {};
    const panel = (projectId: string) => <AccessPanel api={api} locale="en" target={{ workspaceId: 'workspace', projectId }} onClose={onClose} title="Access" />;
    const view = render(panel('old'));
    fireEvent.click(await screen.findByRole('button', { name: 'Create invitation link' }));
    await screen.findByDisplayValue(`${location.origin}/app/invitations/accept#invite=first-link`);
    fireEvent.click(screen.getByRole('button', { name: 'Create invitation link' }));
    expect(create).toHaveBeenCalledTimes(2);

    view.rerender(panel('new'));
    expect(screen.queryByDisplayValue(`${location.origin}/app/invitations/accept#invite=first-link`)).toBeNull();
    expect(create.mock.calls[1][2]?.aborted).toBe(true);
    await act(async () => late.resolve(issuedInvitation('late-link')));
    expect(screen.queryByDisplayValue(`${location.origin}/app/invitations/accept#invite=late-link`)).toBeNull();
    fireEvent.click(await screen.findByRole('button', { name: 'Create invitation link' }));
    await screen.findByDisplayValue(`${location.origin}/app/invitations/accept#invite=new-link`);
  });
});
