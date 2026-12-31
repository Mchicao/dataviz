import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import type { AuthController } from '../src/auth/controller';
import WorkspacePages from '../src/saas/WorkspacePages';

const reply = (body: unknown, status = 200): Response => Response.json(body, { status });
const workspace = (canCreate: boolean) => ({ can_create_project: canCreate, capabilities: { edit: true, manage: false, publish: true, request_publish: true, view: true }, id: 'tenant', name: 'Acme', role: 'editor' });
const created = (name: string) => ({
  capabilities: { edit: true, manage: false, publish: true, request_publish: true, view: true }, created_at: '2026-12-01T00:00:00Z', description: null,
  draft: { updated_at: '2026-12-01T00:00:00Z', has_unpublished_changes: true, version_id: 'v1', version_number: 1 }, id: 'new', name, published: null, role: 'owner',
});
const job = (status: string, extra = {}) => ({ id: 'job-1', status, error_code: null, error_message: null, ...extra });

function service(routes: Record<string, (() => Response)[]> = {}, canCreate = true, locale: 'en' | 'es' = 'en') {
  const calls: { route: string; key: string | null; body: unknown }[] = [];
  const defaults: Record<string, () => Response> = {
    'GET /api/workspaces': () => reply({ items: [workspace(canCreate)] }),
    'GET /api/workspaces/tenant/projects': () => reply({ items: [], next_cursor: null, workspace_id: 'tenant' }),
    'POST /api/workspaces/tenant/projects': () => reply({ project: created('Sales'), replayed: false }, 201),
    'POST /api/workspaces/tenant/uploads': () => reply({ source_key: 'tenant/uploads/_workspace/tenant/actor/k.twbx', source_name: 'Sales.twbx', source_kind: 'tableau' }, 201),
    'DELETE /api/workspaces/tenant/uploads': () => reply({ deleted: true }),
    'GET /api/projects/new/authoring/versions': () => reply({ anchor: { id: 'v1', version_number: 1 } }),
    'POST /api/projects/new/versions/v1/jobs': () => reply(job('COMPLETED'), 201),
    'GET /api/projects/new/versions/v1/power-bi': () => reply({ file_name: 'Sales.zip', notices: [] }),
  };
  const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
    const route = `${init?.method ?? 'GET'} ${new URL(String(input)).pathname}`;
    calls.push({ body: init?.body, key: new Headers(init?.headers).get('Idempotency-Key'), route });
    return (routes[route]?.shift() ?? defaults[route] ?? (() => reply({ error: 'UNEXPECTED' }, 500)))();
  };
  const controller = { fetch: fetchImpl, getAccessToken: async () => 'token' } as unknown as AuthController;
  render(<Suspense fallback={null}><WorkspacePages controller={controller} apiBase="https://api.test" route={{ kind: 'catalog' }} locale={locale} epoch={1} /></Suspense>);
  return (route: string) => calls.filter((call) => call.route === route);
}

async function choose(name: string) {
  fireEvent.click(await screen.findByRole('button', { name: 'Convert Tableau to Power BI' }));
  const input = await screen.findByLabelText('Tableau file');
  fireEvent.change(input, { target: { files: [new File(['data'], name)] } });
}

afterEach(cleanup);

describe('Tableau to Power BI conversion', () => {
  it('goes from a Tableau file to the Power BI download and keeps the project', async () => {
    const sent = service();
    await choose('Sales.twbx');
    await waitFor(() => expect(sent('POST /api/workspaces/tenant/uploads')).toHaveLength(1));
    fireEvent.click(screen.getByRole('button', { name: 'Convert' }));
    await expect(screen.findByRole('button', { name: 'Download' })).resolves.toBeTruthy();
    expect(screen.getByRole('link', { name: 'Open in DataVIZ' }).getAttribute('href')).toBe('/app/projects/new');
    expect(screen.getByRole('link', { name: 'Edit: Sales' })).toBeTruthy();
    expect(JSON.parse(String(sent('POST /api/workspaces/tenant/projects')[0].body)).name).toBe('Sales');
    expect(sent('POST /api/workspaces/tenant/uploads')).toHaveLength(1);
    expect(sent('DELETE /api/workspaces/tenant/uploads')).toHaveLength(0);
  });

  it('retries in the same project instead of leaving another empty one', async () => {
    const sent = service({ 'POST /api/projects/new/versions/v1/jobs': [() => reply(job('FAILED', { error_code: 'IMPORT_TIMED_OUT' }), 201)] });
    await choose('Sales.twbx');
    fireEvent.click(screen.getByRole('button', { name: 'Convert' }));
    expect((await screen.findByRole('alert')).textContent).toContain('longer than');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await expect(screen.findByRole('button', { name: 'Download' })).resolves.toBeTruthy();
    expect(sent('POST /api/workspaces/tenant/projects')).toHaveLength(1);
  });

  it('retries a failed project creation with the same key', async () => {
    const route = 'POST /api/workspaces/tenant/projects';
    const sent = service({ [route]: [() => reply({ error: 'QUOTA_EXCEEDED' }, 429)] });
    await choose('Sales.twb');
    fireEvent.click(screen.getByRole('button', { name: 'Convert' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Too many requests');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(sent(route)).toHaveLength(2));
    expect(sent(route)[1].key).toBe(sent(route)[0].key);
  });

  it('refuses a Power BI file before creating anything', async () => {
    const sent = service();
    await choose('Sales.pbix');
    expect(screen.getByRole('alert').textContent).toBe('Choose a Tableau file: TWB or TWBX.');
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Convert' }).disabled).toBe(true);
    expect(sent('POST /api/workspaces/tenant/projects')).toHaveLength(0);
  });

  it('is offered only to people who can create projects', async () => {
    service({}, false, 'es');
    await expect(screen.findByRole('heading', { name: 'Acme' })).resolves.toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Convertir de Tableau a Power BI' })).toBeNull();
  });
});
