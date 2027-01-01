import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConnectionsApi } from '../src/connections/api';
import { CsvSourceForm } from '../src/connections/CsvSourceForm';
import ImportPanel from '../src/connections/ImportPanel';
import { StagedUpload } from '../src/connections/stagedUpload';
import { WorkspaceApi } from '../src/workspaces/api';
import { WorkspaceCatalog } from '../src/workspaces/WorkspaceCatalog';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

function deferred<T>() {
  let resolveFn!: (value: T) => void;
  let rejectFn!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => { resolveFn = resolve; rejectFn = reject; });
  return { promise, resolve: resolveFn, reject: rejectFn };
}

describe('staged upload lifecycle', () => {
  it('starts uploading immediately, waits on save, and deletes unsaved or raced files', async () => {
    const first = deferred<string>();
    const second = deferred<string>();
    const queue = [first.promise, second.promise];
    const signals: AbortSignal[] = [];
    const removed: string[] = [];
    const staged = new StagedUpload<string>(
      (_file, signal) => {
        signals.push(signal);
        return queue.shift()!;
      },
      (key) => { removed.push(key); },
    );

    staged.pick(new File(['a'], 'one.csv'));
    expect(staged.snapshot().status).toBe('uploading');

    staged.pick(new File(['b'], 'two.csv'));
    expect(signals[0].aborted).toBe(true);
    first.resolve('late-first-key');
    await waitFor(() => expect(removed).toEqual(['late-first-key']));

    const waiting = staged.wait();
    second.resolve('second-key');
    await expect(waiting).resolves.toBe('second-key');
    expect(staged.snapshot().status).toBe('ready');

    staged.discard();
    expect(removed).toEqual(['late-first-key', 'second-key']);
    expect(staged.snapshot().status).toBe('idle');
  });

  it('uploads CSV while filling in CsvSourceForm, waits for in-flight upload on preview/save, and deletes unsaved files on unmount', async () => {
    const gate = deferred<Response>();
    const calls: { method: string; url: string }[] = [];
    const fetchImpl = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ method, url });
      if (method === 'POST' && url.endsWith('/tabular-sources/uploads')) { return gate.promise; }
      if (method === 'POST' && url.includes('/preview')) {
        return Response.json({ row_count: 1, schema: [{ name: 'id', physical_type: 'string', nullable: false }] });
      }
      if (method === 'DELETE' && url.includes('/tabular-sources/uploads')) {
        return Response.json({ deleted: true });
      }
      return Response.json({ error: 'UNEXPECTED' }, { status: 500 });
    });
    const api = new ConnectionsApi({ apiBaseUrl: 'https://api.test', projectId: 'p1', getAccessToken: () => 'tok', fetchImpl: fetchImpl as unknown as typeof fetch, locale: 'en' });
    const state = { base_version: 1, base_checksum: 'a'.repeat(64), status: 'ready' as const, max_import_bytes: 1024, sources: [] };
    const view = render(<CsvSourceForm api={api} state={state} canImport locale="en" onImported={() => {}} onBaseReloaded={() => {}} />);

    fireEvent.click(screen.getByText('New CSV source'));
    fireEvent.change(screen.getByLabelText('CSV file'), { target: { files: [new File(['id\n1\n'], 'items.csv')] } });
    await waitFor(() => expect(calls).toEqual([{ method: 'POST', url: 'https://api.test/api/projects/p1/tabular-sources/uploads' }]));
    fireEvent.change(screen.getByLabelText('Source name'), { target: { value: 'Items' } });
    fireEvent.click(screen.getByRole('button', { name: 'Review columns' }));
    expect(calls.some((c) => c.url.includes('/preview'))).toBe(false);

    gate.resolve(Response.json({ upload_key: 't/uploads/p1/csv/owner/items.csv', size_bytes: 5 }, { status: 201 }));
    await screen.findByLabelText('Type: id');
    expect(calls.filter((c) => c.method === 'POST' && c.url.endsWith('/tabular-sources/uploads'))).toHaveLength(1);
    expect(calls.some((c) => c.url.includes('/preview?upload_key='))).toBe(true);

    view.unmount();
    await waitFor(() => expect(calls.some((c) => c.method === 'DELETE' && c.url.includes('t%2Fuploads%2Fp1%2Fcsv%2Fowner%2Fitems.csv'))).toBe(true));
  });

  it('uploads immediately in CreateProjectForm while typing name and description, waits on save, and deletes on cancel', async () => {
    const uploadGate = deferred<Response>();
    const calls: { method: string; url: string; body?: unknown }[] = [];
    const project = {
      id: 'proj-1', name: 'Q4 Sales', description: 'Quarterly', role: 'owner' as const,
      created_at: '2026-12-01T00:00:00Z', published: null,
      draft: { version_id: 'v1', version_number: 1, has_unpublished_changes: true, updated_at: '2026-12-01T00:00:00Z' },
      capabilities: { view: true, edit: true, request_publish: true, publish: true, manage: true },
    };
    const fetchImpl = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ method, url, body: init?.body });
      if (method === 'GET' && url.endsWith('/api/workspaces')) {
        return Response.json({ items: [{ id: 'ws-1', name: 'Acme', role: 'owner', can_create_project: true, capabilities: { view: true, edit: true, request_publish: true, publish: true, manage: true } }] });
      }
      if (method === 'GET' && url.includes('/api/workspaces/ws-1/projects')) {
        return Response.json({ workspace_id: 'ws-1', items: [], next_cursor: null });
      }
      if (method === 'POST' && url.includes('/api/workspaces/ws-1/uploads')) {
        return uploadGate.promise;
      }
      if (method === 'DELETE' && url.includes('/api/workspaces/ws-1/uploads')) {
        return Response.json({ deleted: true });
      }
      if (method === 'POST' && url.endsWith('/api/workspaces/ws-1/projects')) {
        return Response.json({ project, replayed: false }, { status: 201 });
      }
      if (method === 'POST' && url.endsWith('/api/projects/proj-1/versions/v1/jobs')) {
        return Response.json({ id: 'job-1', status: 'PENDING', error_code: null, error_message: null }, { status: 201 });
      }
      return Response.json({ error: 'UNEXPECTED' }, { status: 500 });
    });
    const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test', fetchImpl: fetchImpl as unknown as typeof fetch, getAccessToken: () => 'tok' });
    render(<WorkspaceCatalog api={api} locale="en" uploads={{ apiBaseUrl: 'https://api.test', fetchImpl: fetchImpl as unknown as typeof fetch }} />);

    fireEvent.click(await screen.findByRole('button', { name: 'New project' }));
    fireEvent.change(screen.getByLabelText('Dashboard file (optional)'), { target: { files: [new File(['<workbook/>'], 'sales.twb')] } });
    await waitFor(() => expect(calls.some((c) => c.method === 'POST' && c.url.includes('/api/workspaces/ws-1/uploads?name=sales.twb'))).toBe(true));
    expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('sales');
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Q4 Sales' } });
    fireEvent.change(screen.getByLabelText('Description (optional)'), { target: { value: 'Quarterly' } });

    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    expect(screen.getByRole('button', { name: 'Waiting for upload to finish…' })).toBeTruthy();
    expect(calls.some((c) => c.method === 'POST' && c.url.endsWith('/api/workspaces/ws-1/projects'))).toBe(false);

    uploadGate.resolve(Response.json({ source_key: 'ws-1/uploads/_workspace/ws-1/owner/k.twb', source_name: 'sales.twb', source_kind: 'tableau', size_bytes: 11 }, { status: 201 }));
    await screen.findByText('Created “Q4 Sales”.');
    const jobCall = calls.find((c) => c.url.endsWith('/api/projects/proj-1/versions/v1/jobs'))!;
    expect(JSON.parse(String(jobCall.body))).toEqual({ source_key: 'ws-1/uploads/_workspace/ws-1/owner/k.twb', source_name: 'sales.twb', source_kind: 'tableau' });
    expect(calls.some((c) => c.method === 'DELETE')).toBe(false);

    fireEvent.click(screen.getByRole('button', { name: 'New project' }));
    fetchImpl.mockImplementationOnce(async () => Response.json({ source_key: 'ws-1/uploads/_workspace/ws-1/owner/abandoned.twb', source_name: 'abandoned.twb', source_kind: 'tableau', size_bytes: 11 }, { status: 201 }));
    fireEvent.change(screen.getByLabelText('Dashboard file (optional)'), { target: { files: [new File(['<workbook/>'], 'abandoned.twb')] } });
    await screen.findByText('File uploaded. Ready to save.');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(calls.some((c) => c.method === 'DELETE' && c.url.includes('abandoned.twb'))).toBe(true));
  });

  it.each([
    ['keeps the file when the form closes while the import is being submitted', null, false],
    ['keeps the file when the import outcome is unknown', 503, false],
    ['deletes the file when the import was refused', 403, true],
  ])('%s', async (_title, status, deleted) => {
    const calls: { method: string; url: string }[] = [];
    const fetchImpl = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ method, url });
      if (method === 'GET' && url.endsWith('/api/workspaces')) {
        return Response.json({ items: [{ id: 'ws-1', name: 'Acme', role: 'owner', can_create_project: true, capabilities: { view: true, edit: true, request_publish: true, publish: true, manage: true } }] });
      }
      if (method === 'GET') { return Response.json({ workspace_id: 'ws-1', items: [], next_cursor: null }); }
      if (method === 'DELETE') { return Response.json({ deleted: true }); }
      if (url.includes('/api/workspaces/ws-1/uploads')) {
        return Response.json({ source_key: 't/uploads/_workspace/ws-1/owner/k.twb', source_name: 'sales.twb', source_kind: 'tableau', size_bytes: 11 }, { status: 201 });
      }
      if (url.endsWith('/api/workspaces/ws-1/projects')) {
        return Response.json({ project: {
          id: 'proj-1', name: 'sales', description: '', role: 'owner', created_at: '2026-12-01T00:00:00Z', published: null,
          draft: { version_id: 'v1', version_number: 1, has_unpublished_changes: true, updated_at: '2026-12-01T00:00:00Z' },
          capabilities: { view: true, edit: true, request_publish: true, publish: true, manage: true },
        }, replayed: false }, { status: 201 });
      }
      if (status === null) { return deferred<Response>().promise; }
      return Response.json({ error: 'REFUSED' }, { status });
    });
    const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test', fetchImpl: fetchImpl as unknown as typeof fetch, getAccessToken: () => 'tok' });
    const view = render(<WorkspaceCatalog api={api} locale="en" uploads={{ apiBaseUrl: 'https://api.test', fetchImpl: fetchImpl as unknown as typeof fetch }} />);
    fireEvent.click(await screen.findByRole('button', { name: 'New project' }));
    fireEvent.change(screen.getByLabelText('Dashboard file (optional)'), { target: { files: [new File(['<workbook/>'], 'sales.twb')] } });
    await screen.findByText('File uploaded. Ready to save.');
    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    await waitFor(() => expect(calls.some((c) => c.url.endsWith('/versions/v1/jobs'))).toBe(true));
    if (status !== null) { await screen.findByRole('alert'); }
    view.unmount();
    await new Promise((resolve) => { setTimeout(resolve, 0); });
    expect(calls.some((c) => c.method === 'DELETE')).toBe(deleted);
  });

  it('deletes an unsaved upload when ImportPanel closes without submitting', async () => {
    const calls: { method: string; url: string }[] = [];
    const fetchImpl = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ method, url });
      if (method === 'GET' && url.includes('/authoring/versions')) {
        return Response.json({ anchor: { id: 'v1', version_number: 1 } });
      }
      if (method === 'POST' && url.includes('/uploads?name=draft.twb')) {
        return Response.json({ source_key: 't/uploads/p1/owner/draft.twb', source_name: 'draft.twb', source_kind: 'tableau', size_bytes: 11 }, { status: 201 });
      }
      if (method === 'DELETE' && url.includes('/uploads?key=')) {
        return Response.json({ deleted: true });
      }
      return Response.json({ error: 'UNEXPECTED' }, { status: 500 });
    });
    const view = render(<ImportPanel apiBaseUrl="https://api.test" projectId="p1" pendingKey="k" projectHref="/p1" projectsHref="/"
      fetchImpl={fetchImpl as unknown as typeof fetch} getAccessToken={async () => 'tok'} canManageConnections locale="en"
      onBusyChange={() => {}} onOpenDraft={() => {}} onClose={() => {}} />);

    fireEvent.change(screen.getByLabelText('Tableau or Power BI file'), { target: { files: [new File(['<workbook/>'], 'draft.twb')] } });
    await screen.findByText(/File uploaded\. Ready to save\./);
    view.unmount();
    await waitFor(() => expect(calls.some((c) => c.method === 'DELETE' && c.url.includes('t%2Fuploads%2Fp1%2Fowner%2Fdraft.twb'))).toBe(true));
  });
});
