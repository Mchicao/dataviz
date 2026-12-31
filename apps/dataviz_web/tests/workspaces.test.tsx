import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AccessPanel } from '../src/workspaces/AccessPanel';
import { DataRoles } from '../src/workspaces/DataRoles';
import { workspaceCopy } from '../src/workspaces/copy';
import { InvitationAccept, takeInviteToken, WorkspaceApi, WorkspaceCatalog } from '../src/workspaces';

type Role = 'viewer' | 'editor' | 'owner';
interface Call { method: string; path: string; headers: Record<string, string>; body: unknown }

const caps = (role: Role) => ({ edit: role !== 'viewer', manage: role === 'owner', publish: role === 'owner', request_publish: role !== 'viewer', view: true });
const TOKEN = 'T'.repeat(43);

function fakeService(options: { role?: Role; workspaces?: number; failFirst?: string } = {}) {
  const role = options.role ?? 'owner';
  const calls: Call[] = [];
  let failures = new Set(options.failFirst ? [options.failFirst] : []);
  const members = [
    { granted_at: null, is_self: true, permissions: [], principal_id: 'owner-sub', role: 'owner' },
    { granted_at: null, is_self: false, permissions: [], principal_id: 'vera-sub', role: 'viewer' },
  ];
  const invitations: unknown[] = [];
  const projects = [
    { capabilities: caps(role), created_at: '2026-11-01T00:00:00Z', description: 'Monthly revenue', id: 'p1', name: 'Revenue', role,
      draft: role === 'viewer' ? null : { has_unpublished_changes: true, updated_at: '2026-11-10T00:00:00Z', version_id: 'ver-draft-2', version_number: 2 },
      published: { published_at: '2026-11-05T00:00:00Z', version_id: 'ver-pub-1', version_number: 1 } },
  ];
  let conflictOnce = true;
  const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });
  const fetchImpl = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
    const path = String(url).replace('https://api.test', '');
    const method = init?.method ?? 'GET';
    const headers = Object.fromEntries(Object.entries((init?.headers ?? {}) as Record<string, string>));
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ body, headers, method, path });
    const key = `${method} ${path.split('?')[0]}`;
    if (failures.has(key)) { failures = new Set(); throw new TypeError('network down'); }
    if (headers.Authorization !== 'Bearer access-token') { return json(401, { error: 'OIDC_TOKEN_INVALID' }); }
    if (key === 'GET /api/workspaces') {
      return json(200, { items: Array.from({ length: options.workspaces ?? 1 }, () => ({ can_create_project: role !== 'viewer', capabilities: caps(role), id: 'tenant_a', name: 'Acme Analytics', role })) });
    }
    if (key === 'GET /api/workspaces/tenant_a/projects') { return json(200, { items: projects, next_cursor: null, workspace_id: 'tenant_a' }); }
    if (key === 'POST /api/workspaces/tenant_a/projects') {
      if (role === 'viewer') { return json(403, { error: 'ACCESS_DENIED' }); }
      return json(201, { project: { capabilities: caps('owner'), created_at: '2026-11-11T00:00:00Z', description: null, draft: { has_unpublished_changes: true, updated_at: '2026-11-11T00:00:00Z', version_id: 'ver-new', version_number: 1 }, id: 'prj_new', name: (body as { name: string }).name, published: null, role: 'owner' }, replayed: false });
    }
    if (role !== 'owner' && /members|invitations/.test(path)) { return json(403, { error: 'ACCESS_DENIED' }); }
    if (key.endsWith('/members')) { return json(200, { items: members, next_cursor: null }); }
    if (key.endsWith('/members/role')) {
      if (conflictOnce) { conflictOnce = false; return json(409, { error: 'MEMBERSHIP_CONFLICT' }); }
      const request = body as { principal_id: string; role: Role; expected_role: Role };
      return json(200, { previous_role: request.expected_role, principal_id: request.principal_id, retains_workspace_access: true, role: request.role });
    }
    if (key.endsWith('/members/remove')) {
      return json(200, { previous_role: 'viewer', principal_id: (body as { principal_id: string }).principal_id, retains_workspace_access: false, role: null });
    }
    if (key.endsWith('/invitations') && method === 'GET') { return json(200, { items: invitations }); }
    if (key.endsWith('/invitations')) {
      const invitation = { created_at: '2026-11-11T00:00:00Z', created_by: 'owner-sub', expires_at: '2026-11-14T00:00:00Z', id: 'inv_1', invitee_principal_id: null, label: (body as { label: string | null }).label, resource_id: 'tenant_a', role: (body as { role: string }).role, scope: 'organization' };
      invitations.push(invitation);
      return json(201, { accept_url: `https://app.example/#invite=${TOKEN}`, delivery: { status: 'not_configured' }, invitation, token: TOKEN });
    }
    if (key.endsWith('/revoke')) { invitations.length = 0; return json(200, { revoked: true }); }
    if (key === 'POST /api/workspace-invitations/accept') {
      return (body as { token: string }).token === TOKEN && calls.filter((c) => c.path.endsWith('/accept')).length === 1
        ? json(200, { project_id: null, role: 'editor', scope: 'organization', workspace_id: 'tenant_a' })
        : json(410, { error: 'INVITATION_USED' });
    }
    return json(404, { error: 'NOT_FOUND' });
  });
  const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test/', fetchImpl: fetchImpl as unknown as typeof fetch, getAccessToken: () => 'access-token' });
  return { api, calls, fetchImpl };
}

afterEach(() => { cleanup(); window.history.replaceState(null, '', '/'); });

describe('workspace catalog', () => {
  it('shows a viewer only published work, with no edit, share or draft data', async () => {
    const { api, calls } = fakeService({ role: 'viewer' });
    render(<WorkspaceCatalog api={api} locale="en" />);
    expect(screen.getByRole('status').textContent).toBe('Loading workspace…');
    const table = await screen.findByRole('table');
    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Acme Analytics');
    expect(within(table).queryByRole('columnheader', { name: 'Draft' })).toBeNull();
    expect(screen.getByRole('link', { name: 'View: Revenue' }).getAttribute('href')).toBe('?mode=viewer&version=ver-pub-1');
    expect(screen.queryByRole('link', { name: /Edit/ })).toBeNull();
    expect(screen.queryByRole('button', { name: /Share|New project|Members/ })).toBeNull();
    expect(document.body.textContent).not.toContain('ver-draft');
    expect(calls.every((call) => call.headers.Authorization === 'Bearer access-token')).toBe(true);
  });

  it('shows editors the draft state and an editor link', async () => {
    const { api } = fakeService({ role: 'editor' });
    render(<WorkspaceCatalog api={api} locale="en" links={{ editorHref: (p) => `/edit/${p.id}`, viewerHref: () => null }} />);
    const table = await screen.findByRole('table');
    expect(within(table).getByRole('columnheader', { name: 'Draft' })).toBeTruthy();
    expect(within(table).getByText('Unpublished changes')).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Edit: Revenue' }).getAttribute('href')).toBe('/edit/p1');
    expect(screen.queryByRole('button', { name: 'Share: Revenue' })).toBeNull();
  });

  it('renders the empty state and recovers from a network error with retry', async () => {
    const empty = fakeService({ workspaces: 0 });
    render(<WorkspaceCatalog api={empty.api} locale="en" />);
    await expect(screen.findByText(/not a member of a workspace yet/)).resolves.toBeTruthy();
    cleanup();
    const flaky = fakeService({ failFirst: 'GET /api/workspaces' });
    render(<WorkspaceCatalog api={flaky.api} locale="es" />);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('No se pudo conectar con el servicio');
    fireEvent.click(within(alert).getByRole('button', { name: 'Reintentar' }));
    await expect(screen.findByRole('table')).resolves.toBeTruthy();
    expect(screen.getByRole('columnheader', { name: 'Tu acceso' })).toBeTruthy();
  });

  it('reuses the idempotency key when retrying a failed project creation', async () => {
    const { api, calls } = fakeService({ failFirst: 'POST /api/workspaces/tenant_a/projects' });
    render(<WorkspaceCatalog api={api} locale="en" />);
    fireEvent.click(await screen.findByRole('button', { name: 'New project' }));
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Pipeline' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Could not reach the service');
    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    await expect(screen.findByText('Created “Pipeline”.')).resolves.toBeTruthy();
    const posts = calls.filter((call) => call.method === 'POST');
    expect(posts).toHaveLength(2);
    expect(posts[0]?.headers['Idempotency-Key']).toBeTruthy();
    expect(posts[1]?.headers['Idempotency-Key']).toBe(posts[0]?.headers['Idempotency-Key']);
    expect(screen.getByRole('link', { name: 'Edit: Pipeline' }).getAttribute('href')).toBe('?mode=author&project=prj_new');
  });
});

describe('access management', () => {
  it('sends CAS-bound role changes, reloads on conflict and confirms removal', async () => {
    const { api, calls } = fakeService();
    render(<WorkspaceCatalog api={api} locale="en" />);
    fireEvent.click(await screen.findByRole('button', { name: 'Members' }));
    expect(document.activeElement?.textContent).toBe('Workspace access');
    const select = await screen.findByLabelText('Role for vera-sub');
    fireEvent.change(select, { target: { value: 'editor' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Someone changed this access');
    await waitFor(() => expect(calls.filter((call) => call.path.includes('/members?'))).toHaveLength(2));
    fireEvent.change(await screen.findByLabelText('Role for vera-sub'), { target: { value: 'editor' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await expect(screen.findByText('Updated vera-sub.')).resolves.toBeTruthy();
    const roleCalls = calls.filter((call) => call.path.endsWith('/members/role'));
    expect(roleCalls.at(-1)?.body).toEqual({ expected_role: 'viewer', principal_id: 'vera-sub', role: 'editor' });
    const row = screen.getByRole('rowheader', { name: /vera-sub/ }).closest('tr') as HTMLElement;
    fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
    expect(calls.some((call) => call.path.endsWith('/remove'))).toBe(false);
    fireEvent.click(within(row).getByRole('button', { name: 'Remove vera-sub? They lose access immediately.' }));
    await expect(screen.findByText('Removed vera-sub.')).resolves.toBeTruthy();
    expect(calls.find((call) => call.path.endsWith('/remove'))?.body).toEqual({ expected_role: 'editor', principal_id: 'vera-sub' });
    expect(screen.queryByRole('rowheader', { name: /vera-sub/ })).toBeNull();
  });

  it('shows a created invitation link once, states it was not delivered, and revokes it', async () => {
    const { api, calls } = fakeService();
    render(<WorkspaceCatalog api={api} locale="en" />);
    fireEvent.click(await screen.findByRole('button', { name: 'Members' }));
    await screen.findByText('No pending invitations.');
    fireEvent.change(screen.getByLabelText('Role'), { target: { value: 'editor' } });
    fireEvent.change(screen.getByLabelText('Note (optional)'), { target: { value: 'Contractor' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create invitation link' }));
    const link = await screen.findByLabelText('Invitation link');
    expect((link as HTMLInputElement).value).toBe(`https://app.example/#invite=${TOKEN}`);
    expect(screen.getByText(/Email delivery is not set up, so nothing was sent/)).toBeTruthy();
    expect(calls.at(-1)?.body).toEqual({ invitee_principal_id: null, label: 'Contractor', role: 'editor', ttl_hours: 72 });
    fireEvent.click(screen.getByRole('button', { name: 'Revoke' }));
    await expect(screen.findByText('Invitation revoked.')).resolves.toBeTruthy();
    expect(screen.queryByLabelText('Invitation link')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('heading', { name: 'Workspace access' })).toBeNull();
  });
});

describe('invitation acceptance', () => {
  it('erases the fragment token before any request and accepts once', async () => {
    window.history.replaceState(null, '', `/app?mode=workspaces#invite=${TOKEN}`);
    const { api, calls } = fakeService();
    render(<InvitationAccept api={api} locale="en" continueHref="/app?mode=workspaces" />);
    await waitFor(() => expect(window.location.hash).toBe(''));
    expect(window.location.search).toBe('?mode=workspaces');
    expect(calls).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Accept invitation' }));
    await expect(screen.findByText('You now have editor access to this workspace.')).resolves.toBeTruthy();
    expect(calls[0]?.body).toEqual({ token: TOKEN });
    expect(screen.getByRole('link', { name: 'Go to projects' })).toBeTruthy();
  });

  it('reports used invitations without offering a retry, and incomplete links up front', async () => {
    const { api } = fakeService();
    await api.acceptInvitation(TOKEN);
    render(<InvitationAccept api={api} locale="en" readToken={() => TOKEN} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Accept invitation' }));
    expect((await screen.findByRole('alert')).textContent).toContain('already used or revoked');
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
    cleanup();
    render(<InvitationAccept api={api} locale="es" readToken={() => null} />);
    expect((await screen.findByRole('alert')).textContent).toContain('enlace de invitación está incompleto');
  });

  it('strips malformed tokens too and keeps unrelated fragment params', () => {
    const replaceState = vi.fn();
    const token = takeInviteToken({ hash: '#tab=2&invite=short', pathname: '/w', search: '' }, { replaceState, state: null });
    expect(token).toBe('');
    expect(replaceState).toHaveBeenCalledWith(null, '', '/w#tab=2');
  });

  it('requires a signed-in token before calling the service', async () => {
    const fetchImpl = vi.fn();
    const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test', fetchImpl, getAccessToken: () => '  ' });
    await expect(api.listWorkspaces()).rejects.toMatchObject({ code: 'SIGN_IN_REQUIRED' });
    expect(fetchImpl).not.toHaveBeenCalled();
    await act(async () => {});
  });

  it('copies a full invitation link that carries the code only in the fragment', async () => {
    const { api } = fakeService();
    const writeText = vi.fn(async (_text: string) => {});
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    render(<AccessPanel api={api} locale="en" target={{ workspaceId: 'tenant_a' }} title="Access" onClose={() => {}} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Create invitation link' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Copy link' }));
    await waitFor(() => expect(writeText).toHaveBeenCalledOnce());
    const link = new URL(writeText.mock.calls[0][0]);
    expect(link.search).toBe('');
    expect(link.hash).toBe(`#invite=${TOKEN}`);
    vi.unstubAllGlobals();
  });

  it('names people by email and sends their id', async () => {
    const person = (principal_id: string, email: string | null) => ({ email, granted_at: null, is_self: false, permissions: [], principal_id, role: 'viewer' });
    const everyone = [person('idp#1', 'ana@x.example'), person('idp#2', 'luis@x.example'), person('idp#3', 'Luis@x.example'), person('idp#4', null)];
    const members = everyone.slice(1);
    const changeDataRole = vi.fn(async (_project: string, change: { add?: string[] }) => [{ members: change.add ?? [], role: 'North' }]);
    const api = {
      changeDataRole, listDataRoles: async () => [{ members: ['idp#1', 'idp#4'], role: 'North' }], listInvitations: async () => [],
      listMembers: async (target: { projectId?: string }) => ({ items: target.projectId === undefined ? everyone : members, next_cursor: null }),
      setRole: async () => ({}),
    } as unknown as WorkspaceApi;
    render(<AccessPanel api={api} locale="en" onClose={() => {}} target={{ projectId: 'p1', workspaceId: 'w' }} title="Access" />);
    await expect(screen.findByRole('button', { name: 'Remove ana@x.example from North' })).resolves.toBeTruthy();
    expect(screen.getByRole('button', { name: 'Remove idp#4 from North' })).toBeTruthy();
    expect(screen.getByLabelText('Role for luis@x.example (idp#2)')).toBeTruthy();
    expect(screen.getByLabelText('Role for idp#4')).toBeTruthy();
    const input = screen.getByLabelText('Email or user ID for North');
    const add = (value: string) => { fireEvent.change(input, { target: { value } }); fireEvent.submit(input.closest('form') as HTMLFormElement); };
    for (const refused of ['luis@x.example', 'nobody@x.example']) {
      add(refused);
      expect(screen.getByRole('alert').textContent).toContain(refused);
    }
    expect(changeDataRole).not.toHaveBeenCalled();
    for (const [typed, id] of [[' ANA@x.example ', 'idp#1'], ['Luis@x.example (idp#3)', 'idp#3'], ['idp#9', 'idp#9']] as const) {
      add(typed);
      expect(screen.queryByRole('alert')).toBeNull();
      await waitFor(() => expect(changeDataRole).toHaveBeenLastCalledWith('p1', expect.objectContaining({ add: [id], role: 'North' }), expect.anything()));
      await waitFor(() => expect((input as HTMLInputElement).value).toBe(''));
    }
  });

  it('applies data-role changes immediately, saves them in order, and undoes only the change that fails', async () => {
    const pending: { resolve: (value: { role: string; members: string[] }[]) => void; reject: (error: unknown) => void }[] = [];
    const changeDataRole = vi.fn(
      () => new Promise<{ role: string; members: string[] }[]>((resolve, reject) => { pending.push({ reject, resolve }); }),
    );
    const listDataRoles = vi.fn(async () => [
      { members: ['bob'], role: 'North' },
      { members: [], role: 'South' },
    ]);
    const api = { changeDataRole, listDataRoles, listMembers: async () => ({ items: [], next_cursor: null }) } as unknown as WorkspaceApi;

    render(<DataRoles api={api} projectId="p1" workspaceId="w" members={[]} t={workspaceCopy.en} />);
    const northInput = await screen.findByLabelText('Email or user ID for North');
    const southInput = screen.getByLabelText('Email or user ID for South');
    fireEvent.change(northInput, { target: { value: 'ana' } });
    fireEvent.change(southInput, { target: { value: 'luis' } });

    fireEvent.submit(northInput.closest('form') as HTMLFormElement);
    expect(screen.getByText('ana')).toBeTruthy();
    expect((northInput as HTMLInputElement).value).toBe('');

    fireEvent.submit(southInput.closest('form') as HTMLFormElement);
    expect(screen.getByText('luis')).toBeTruthy();
    expect((southInput as HTMLInputElement).value).toBe('');
    expect(changeDataRole).toHaveBeenCalledExactlyOnceWith('p1', { add: ['ana'], expected_members: ['bob'], role: 'North' }, expect.anything());

    await act(async () => {
      pending.shift()?.reject(new TypeError('network down'));
    });
    expect(screen.queryByText('ana')).toBeNull();
    expect(screen.getByText('luis')).toBeTruthy();
    expect(screen.getByText('bob')).toBeTruthy();
    expect(screen.getByRole('alert').textContent).toContain('Something went wrong');
    expect(changeDataRole).toHaveBeenCalledTimes(2);
    expect(changeDataRole).toHaveBeenLastCalledWith('p1', { add: ['luis'], expected_members: [], role: 'South' }, expect.anything());

    await act(async () => {
      pending.shift()?.resolve([
        { members: ['bob'], role: 'North' },
        { members: ['luis'], role: 'South' },
      ]);
    });
    expect(screen.queryByText('ana')).toBeNull();
    expect(screen.getByText('luis')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Remove bob from North' }));
    expect(screen.queryByText('bob')).toBeNull();
    expect(screen.getByText('luis')).toBeTruthy();
    await act(async () => {
      pending.shift()?.reject(new TypeError('network down'));
    });
    expect(screen.getByText('bob')).toBeTruthy();
    expect(screen.getByText('luis')).toBeTruthy();
  });

  it('applies member role changes immediately, undoes only the failed member, and keeps member removal server-confirmed', async () => {
    const roleCalls = new Map<string, { resolve: () => void; reject: (error: unknown) => void }>();
    let resolveRemove!: (value: { retains_workspace_access: boolean }) => void;
    const members = [
      { granted_at: null, is_self: true, permissions: [], principal_id: 'owner-sub', role: 'owner' as const },
      { granted_at: null, is_self: false, permissions: [], principal_id: 'vera-sub', role: 'viewer' as const },
      { granted_at: null, is_self: false, permissions: [], principal_id: 'alex-sub', role: 'viewer' as const },
    ];
    const api = {
      listInvitations: async () => [],
      listMembers: async () => ({ items: members, next_cursor: null }),
      removeMember: vi.fn(() => new Promise<{ retains_workspace_access: boolean }>((resolve) => { resolveRemove = resolve; })),
      setRole: vi.fn((_target: unknown, input: { principalId: string }) => new Promise<void>((resolve, reject) => {
        roleCalls.set(input.principalId, { reject, resolve });
      })),
    } as unknown as WorkspaceApi;

    render(<AccessPanel api={api} locale="en" target={{ workspaceId: 'w' }} title="Access" onClose={() => {}} />);
    const veraSelect = await screen.findByLabelText('Role for vera-sub') as HTMLSelectElement;
    const alexSelect = screen.getByLabelText('Role for alex-sub') as HTMLSelectElement;

    fireEvent.change(veraSelect, { target: { value: 'editor' } });
    fireEvent.click(within(veraSelect.closest('tr') as HTMLElement).getByRole('button', { name: 'Save' }));
    expect(veraSelect.value).toBe('editor');
    expect(within(veraSelect.closest('tr') as HTMLElement).queryByRole('button', { name: 'Save' })).toBeNull();

    fireEvent.change(alexSelect, { target: { value: 'owner' } });
    fireEvent.click(within(alexSelect.closest('tr') as HTMLElement).getByRole('button', { name: 'Save' }));
    expect(alexSelect.value).toBe('owner');
    expect(within(alexSelect.closest('tr') as HTMLElement).queryByRole('button', { name: 'Save' })).toBeNull();

    await act(async () => {
      roleCalls.get('vera-sub')?.reject(new TypeError('network down'));
      roleCalls.get('alex-sub')?.resolve();
    });
    expect(veraSelect.value).toBe('viewer');
    expect(alexSelect.value).toBe('owner');
    expect(screen.getByRole('status').textContent).toBe('Updated alex-sub.');

    const alexRow = alexSelect.closest('tr') as HTMLElement;
    fireEvent.click(within(alexRow).getByRole('button', { name: 'Remove' }));
    fireEvent.click(within(alexRow).getByRole('button', { name: 'Remove alex-sub? They lose access immediately.' }));
    expect(screen.getByRole('rowheader', { name: /alex-sub/ })).toBeTruthy();
    await act(async () => { resolveRemove({ retains_workspace_access: false }); });
    expect(screen.queryByRole('rowheader', { name: /alex-sub/ })).toBeNull();
  });
});
