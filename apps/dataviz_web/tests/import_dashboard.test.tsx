import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AuthController } from '../src/auth/controller';
import { connectionCopy } from '../src/connections/copy';
import { fileProblem, MAX_UPLOAD_BYTES } from '../src/connections/upload';
import ProjectPage from '../src/saas/ProjectPage';

const editor = vi.hoisted(() => ({ opened: [] as unknown[] }));
vi.mock(import('../src/authoring/AuthoringEntry'), async () => {
  const { useEffect } = await import('react');
  const Editor = (props: Record<string, unknown>) => {
    useEffect(() => { editor.opened.push(props.openConnections); }, []);
    return <p>editor</p>;
  };
  return { default: Editor };
});

const reply = (body: unknown, status = 200): Response => Response.json(body, { status });
const source = { source_key: 'tenant/uploads/project/actor/key', source_name: 'sales.twbx', source_kind: 'tableau', size_bytes: 4 };
const job = (status: string, extra = {}) => ({ id: 'job-1', status, error_code: null, error_message: null, ...extra });

interface Call { method: string; path: string; key: string | null; body: unknown; signal: AbortSignal | null | undefined }
type Reply = Response | Promise<Response>;

function service(routes: Record<string, ((call: Call) => Reply)[]> = {}, permissions = ['author', 'manage_connections'], person = 'p', locale: 'en' | 'es' = 'en') {
  const calls: Call[] = [];
  const defaults: Record<string, () => Reply> = {
    'GET /access': () => reply({ schema_version: '1.0', project_id: 'project', project_name: 'Sales', permissions, principal: { id: person, tenant_id: 't', organization_id: 'o' } }),
    'POST /uploads?name=sales.twbx': () => reply(source, 201),
    'GET /authoring/versions?limit=1': () => reply({ anchor: { id: 'v1', version_number: 1 } }),
    'POST /versions/v1/jobs': () => reply(job('PENDING'), 201),
    'GET /api/jobs/job-1': () => reply(job('COMPLETED')),
    'GET /data-sources': () => reply({ items: [], warnings: [] }),
    'GET /data-roles': () => reply({ error: 'ACCESS_DENIED' }, 403),
  };
  const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input).replace('https://api.test', '');
    const call = { method: init?.method ?? 'GET', path: url.replace('/api/projects/project', ''), key: new Headers(init?.headers).get('Idempotency-Key'),
      body: init?.body, signal: init?.signal };
    calls.push(call);
    const route = `${call.method} ${call.path}`;
    const planned = routes[route]?.shift();
    return planned ? planned(call) : defaults[route]?.() ?? reply({ error: 'UNEXPECTED' }, 500);
  });
  const controller = { fetch: fetchImpl, getAccessToken: async () => 'token' } as unknown as AuthController;
  const view = render(<ProjectPage controller={controller} apiBase="https://api.test" projectId="project" review={false} locale={locale} epoch={1} />);
  const sent = (route: string) => calls.filter((call) => `${call.method} ${call.path}` === route);
  return { calls, sent, view };
}

const report = (name = 'sales.twbx') => new File(['data'], name);
const tick = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const button = (name: string) => screen.getByRole<HTMLButtonElement>('button', { name });
const pending = (call: Call) => new Promise<Response>((_resolve, reject) => {
  call.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
});

async function openWith(file = report()) {
  const opener = await screen.findByRole('button', { name: 'Import dashboard' });
  fireEvent.click(opener);
  const input = await screen.findByLabelText('Tableau or Power BI file');
  fireEvent.change(input, { target: { files: [file] } });
  return { input, opener };
}

beforeEach(() => { editor.opened = []; vi.useFakeTimers({ shouldAdvanceTime: true }); });
afterEach(() => { cleanup(); vi.useRealTimers(); sessionStorage.clear(); });

describe('dashboard import', () => {
  it('explains a rejected package in Spanish without appending the English message', async () => {
    vi.useRealTimers();
    service({ 'GET /api/jobs/job-1': [() => reply(job('FAILED', {
      error_code: 'MIGRATION_INPUT_TOO_MANY_FILES', error_message: 'Too many files.',
    }))] }, undefined, undefined, 'es');
    fireEvent.click(await screen.findByRole('button', { name: 'Importar dashboard' }));
    fireEvent.change(await screen.findByLabelText('Archivo de Tableau o Power BI'), { target: { files: [report()] } });
    fireEvent.click(button('Importar'));
    expect((await screen.findByRole('alert', {}, { timeout: 3000 })).textContent).toBe('El paquete contiene demasiados archivos. Quita los archivos innecesarios y vuelve a empaquetarlo.');
    expect(button('Importar').disabled).toBe(true);
  });

  it('uploads the raw file once, follows the migration and opens the draft without publishing', async () => {
    const { calls, sent } = service({
      'GET /api/jobs/job-1': [() => reply(job('RUNNING'))],
      'GET /data-sources': [() => reply({ advice: [{ code: 'ADVICE_DATE_TABLE', message: 'Relate their dates to one calendar table.' }], warnings: [{ code: 'DATA_SOURCE_FILTER_NOT_APPLIED', message: 'The filter on Day was not applied.' }], items: [{
        entity: 'Orders', status: 'needs_login', connector: 'postgres', server: 's', host: 'h', port: 1, database: 'd', username: '', custom_sql: [], missing_columns: [], loaded_at: null, loaded_rows: null }] })],
      'GET /data-roles': [() => reply({ items: [{ role: 'West', members: [] }] })],
    });
    const file = report();
    await openWith(file);
    const start = button('Import');
    start.focus();
    fireEvent.click(start);
    fireEvent.click(start);
    await expect(screen.findByText('Migrating the dashboard. You can leave this page; it continues on the service.')).resolves.toBeTruthy();
    expect(document.activeElement).toBe(start);
    expect(screen.getByText('editor').closest('[role="region"]')?.hasAttribute('inert')).toBe(true);
    await tick(2000);
    const heading = await screen.findByRole('heading', { name: 'Draft ready' });
    await waitFor(() => expect(document.activeElement).toBe(heading));
    expect(sent('POST /uploads?name=sales.twbx')).toHaveLength(1);
    expect(sent('POST /uploads?name=sales.twbx')[0].body).toBe(file);
    expect(sent('POST /versions/v1/jobs')).toHaveLength(1);
    expect(JSON.parse(String(sent('POST /versions/v1/jobs')[0].body))).toEqual({ source_key: source.source_key, source_name: 'sales.twbx', source_kind: 'tableau' });
    expect(sent('POST /versions/v1/jobs')[0].key).toBeTruthy();
    await expect(screen.findByText(/The filter on Day was not applied/)).resolves.toBeTruthy();
    expect(screen.getByRole('region', { name: 'Model improvements (optional)' }).textContent).toContain('Relate their dates to one calendar table.');
    expect(screen.getByText(/These data roles have no people: West/)).toBeTruthy();
    expect(calls.some((call) => /publi|approv/.test(call.path))).toBe(false);
    const connections = screen.getByRole('link', { name: 'Open connections' });
    connections.addEventListener('click', (event) => event.preventDefault());
    fireEvent.click(connections);
    await waitFor(() => expect(editor.opened).toEqual([false, true]));
    expect(screen.queryByRole('dialog')).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('region', { name: 'Editor' })));
  });

  const sources = (extra = {}) => reply({ base_version: 2, base_checksum: 'a'.repeat(64), status: 'ready', max_import_bytes: 1024, sources: [], ...extra });

  it.each([
    [() => sources(), /Could not check whether the import left items to review/],
    [() => sources({ migration_review: 3 }), /The import left 3 items to review before sharing\. A project owner can see them/],
    [() => sources({ migration_review: 1 }), /The import left 1 item to review before sharing/],
    [() => reply({ error: 'DATABASE_BUSY' }, 503), /Could not check whether the import left items to review/],
  ])('tells an editor who can see what the import left to review', async (answer, text) => {
    const { sent } = service({ 'GET /tabular-sources': [answer] }, ['author']);
    await openWith();
    fireEvent.click(button('Import'));
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    await expect(screen.findByText(text)).resolves.toBeTruthy();
    expect(sent('GET /data-sources')).toHaveLength(0);
  });

  it('does not invent items to review', async () => {
    const { sent } = service({ 'GET /tabular-sources': [() => sources({ migration_review_complete: true })] }, ['author']);
    await openWith();
    fireEvent.click(button('Import'));
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    await waitFor(() => expect(sent('GET /tabular-sources')).toHaveLength(1));
    await tick(50);
    expect(screen.queryByText(/items? to review/)).toBeNull();
  });

  it('hides the action from people who cannot edit', async () => {
    service({}, ['consume']);
    await screen.findByText('You cannot edit this project. Open its published version from the catalog.');
    expect(screen.queryByRole('button', { name: 'Import dashboard' })).toBeNull();
  });

  it('checks the file before sending it, and accepts a dropped one', async () => {
    const huge = report('big.pbix');
    Object.defineProperty(huge, 'size', { value: MAX_UPLOAD_BYTES + 1 });
    expect([report('A.TWB'), report('a.xlsx'), report('.twb'), new File([], 'a.zip'), huge].map((file) => fileProblem(file)))
      .toEqual(['', 'UPLOAD_TYPE_UNSUPPORTED', 'UPLOAD_TYPE_UNSUPPORTED', 'UPLOAD_EMPTY', 'REQUEST_BODY_TOO_LARGE']);
    const { calls } = service();
    const { opener } = await openWith(report('a.xlsx'));
    expect(screen.getByRole('alert').textContent).toContain('This file type cannot be imported');
    expect(button('Import').disabled).toBe(true);
    const panel = screen.getByRole('dialog');
    fireEvent.drop(panel, { dataTransfer: { files: [report(), report('b.pbix')] } });
    expect(screen.getByRole('alert').textContent).toBe('Import one file at a time.');
    fireEvent.drop(panel, { dataTransfer: { files: [report()] } });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(button('Import').disabled).toBe(false);
    expect(calls.some((call) => call.method === 'POST')).toBe(false);
    screen.getByLabelText('Tableau or Power BI file').focus();
    fireEvent.keyDown(panel, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.activeElement).toBe(opener);
  });

  it('cancels an upload and starts it again with the same file', async () => {
    const { sent } = service({ 'POST /uploads?name=sales.twbx': [pending] });
    await openWith();
    fireEvent.click(button('Import'));
    await waitFor(() => expect(sent('POST /uploads?name=sales.twbx')).toHaveLength(1));
    const cancel = button('Cancel');
    cancel.focus();
    fireEvent.click(cancel);
    await expect(screen.findByText('Import cancelled. The project did not change.')).resolves.toBeTruthy();
    await waitFor(() => expect(document.activeElement).toBe(button('Import')));
    fireEvent.click(button('Import'));
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    expect(sent('POST /uploads?name=sales.twbx')).toHaveLength(2);
  });

  it('cancels a running migration on the service, and says so when that fails', async () => {
    const { sent } = service({
      'POST /versions/v1/jobs': [() => reply(job('PENDING', { jobs_ahead: 2 }), 201)],
      'GET /api/jobs/job-1': Array.from({ length: 9 }, () => () => reply(job('RUNNING'))),
      'POST /api/jobs/job-1/cancel': [() => reply({ error: 'INTERNAL_SERVER_ERROR' }, 500), () => reply(job('CANCELLED'))],
    });
    await openWith();
    fireEvent.click(button('Import'));
    await screen.findByText(/The migration is queued/);
    expect(screen.getByText('2 migrations are ahead of yours.')).toBeTruthy();
    fireEvent.click(button('Cancel'));
    await expect(screen.findByText('Could not cancel. The migration continues; try again.')).resolves.toBeTruthy();
    fireEvent.click(button('Cancel'));
    await expect(screen.findByText('Import cancelled. The project did not change.')).resolves.toBeTruthy();
    expect(sent('POST /api/jobs/job-1/cancel')).toHaveLength(2);
  });

  it('retries an unconfirmed start with the same key and without a second upload', async () => {
    const { sent } = service({ 'POST /versions/v1/jobs': [() => Promise.reject(new TypeError('offline'))] });
    await openWith();
    fireEvent.click(button('Import'));
    expect((await screen.findByRole('alert')).textContent).toContain('Could not reach the service');
    fireEvent.click(button('Retry'));
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    const starts = sent('POST /versions/v1/jobs');
    expect(starts).toHaveLength(2);
    expect(starts[1].key).toBe(starts[0].key);
    expect(sent('POST /uploads?name=sales.twbx')).toHaveLength(1);
  });

  it.each([
    ['POST /uploads?name=sales.twbx', () => reply({ error: 'WORKER_TENANT_UNSERVED' }, 503), 'Ask your administrator to enable imports', true],
    ['POST /uploads?name=sales.twbx', () => reply({ error: 'UPLOAD_CONTENT_INVALID' }, 400), 'The content does not match the file type', false],
    ['POST /uploads?name=sales.twbx', () => new Response('<html>', { status: 413 }), 'The file is larger than 1 GB', false],
    ['POST /versions/v1/jobs', () => reply({ error: 'IDEMPOTENCY_CONFLICT' }, 409), 'already has content and was not replaced', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'INVALID_MIGRATION_INPUT', error_message: 'No dashboards were found.' })), 'The content of the file could not be migrated.', false],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'IMPORT_PROCESS_FAILED' })), 'stopped before finishing', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'IMPORT_TIMED_OUT' })), 'longer than the allowed time', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'IMPORT_SANDBOX_UNAVAILABLE' })), 'cannot isolate uploaded files', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'TABULAR_BUDGET_EXCEEDED', error_message: 'The table is larger than a data source can be.' })), 'larger than one import allows', false],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'DATABASE_BUSY' })), 'service is busy right now', true],
    ['POST /uploads?name=sales.twbx', () => new Response('<html>Bad gateway</html>', { status: 502 }), 'service is unavailable right now', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'NEW_CODE', error_message: 'Check the source.' })), 'Check the source.', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'NEW_CODE' })), 'The import did not complete.', true],
    ['GET /api/jobs/job-1', () => reply(job('FAILED', { error_code: 'MIGRATION_INPUT_PROJECT' })), 'one complete PBIP or PbixProj project', false],
  ])('explains a failure of %s and uses a new key afterwards', async (route, failure, text, retryable) => {
    const { sent } = service({ [route]: [failure] });
    const { input } = await openWith();
    fireEvent.click(button('Import'));
    await tick(1500);
    const alert = (await screen.findByRole('alert')).textContent;
    expect(alert).toContain(text);
    expect(alert).not.toMatch(/NEW_CODE|No dashboards were found/);
    if (retryable) {
      fireEvent.click(button('Retry'));
    } else {
      expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
      expect(button('Import').disabled).toBe(true);
      fireEvent.change(input, { target: { files: [report()] } });
      fireEvent.click(button('Import'));
    }
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    const keys = sent('POST /versions/v1/jobs').map((call) => call.key);
    expect(new Set(keys).size).toBe(keys.length);
  });

  it('keeps checking after a lost connection and stops when the page closes', async () => {
    const running = () => reply(job('RUNNING'));
    const { sent, view } = service({ 'GET /api/jobs/job-1': [() => Promise.reject(new TypeError('offline')), ...Array.from({ length: 9 }, () => running)] });
    await openWith();
    fireEvent.click(button('Import'));
    await tick(1500);
    await expect(screen.findByText(/Could not check the status/)).resolves.toBeTruthy();
    await tick(11_000);
    expect(screen.queryByText(/Could not check the status/)).toBeNull();
    view.unmount();
    const checks = sent('GET /api/jobs/job-1').length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sent('GET /api/jobs/job-1')).toHaveLength(checks);
    for (const code of ['IMPORT_PROCESS_FAILED', 'IMPORT_TIMED_OUT', 'IMPORT_SANDBOX_UNAVAILABLE', 'UPLOAD_FAILED']) {
      expect(connectionCopy('en').upload.errors[code]).toBeTruthy();
      expect(connectionCopy('es').upload.errors[code]).toBeTruthy();
    }
  });

  const leaveRunning = async () => {
    const running = Array.from({ length: 9 }, () => () => reply(job('RUNNING')));
    const { view } = service({ 'GET /api/jobs/job-1': running });
    await openWith();
    fireEvent.click(button('Import'));
    await screen.findByText(/Migrating the dashboard/);
    view.unmount();
  };

  it('finds a running import again after leaving the page and shows its result once', async () => {
    await leaveRunning();
    const back = service({ 'GET /api/jobs/job-1': [() => reply(job('RUNNING'))] });
    await expect(screen.findByText(/Migrating the dashboard/)).resolves.toBeTruthy();
    expect(screen.getByText('sales.twbx')).toBeTruthy();
    await tick(2000);
    await screen.findByRole('heading', { name: 'Draft ready' });
    expect(screen.getByText(/sales\.twbx was saved as a draft/)).toBeTruthy();
    expect(back.calls.some((call) => call.method === 'POST')).toBe(false);
    back.view.unmount();
    const later = service();
    await screen.findByText('editor');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(later.sent('GET /api/jobs/job-1')).toHaveLength(0);
  });

  it('keeps a running import to the person who started it', async () => {
    await leaveRunning();
    const { sent } = service({}, ['author'], 'someone-else');
    await screen.findByText('editor');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(sent('GET /api/jobs/job-1')).toHaveLength(0);
  });

  it.each([[403, 'ACCESS_DENIED'], [404, 'RESOURCE_NOT_FOUND']])('forgets an import that the service no longer knows (%s)', async (status, error) => {
    await leaveRunning();
    const { view } = service({ 'GET /api/jobs/job-1': [() => reply({ error }, status)] });
    await expect(screen.findByText(/This import can no longer be checked/)).resolves.toBeTruthy();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByLabelText<HTMLInputElement>('Tableau or Power BI file').disabled).toBe(false);
    view.unmount();
    service();
    await screen.findByText('editor');
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('shows why an import failed while the page was closed, and lets the person choose a file', async () => {
    await leaveRunning();
    service({ 'GET /api/jobs/job-1': [() => reply(job('FAILED', { error_code: 'IMPORT_TIMED_OUT' }))] });
    expect((await screen.findByRole('alert')).textContent).toContain('longer than the allowed time');
    expect(button('Import').disabled).toBe(true);
    fireEvent.change(screen.getByLabelText('Tableau or Power BI file'), { target: { files: [report()] } });
    fireEvent.click(button('Import'));
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
  });

  it('keeps an import whose check needs a new session, and checks it again', async () => {
    await leaveRunning();
    service({ 'GET /api/jobs/job-1': [() => reply({ error: 'OIDC_TOKEN_INVALID' }, 401)] });
    expect((await screen.findByRole('alert')).textContent).toContain('Your session expired');
    fireEvent.click(button('Retry'));
    await tick(100);
    await screen.findByRole('heading', { name: 'Draft ready' });
  });

  it('says before the upload that a project already has content', async () => {
    const { calls } = service({ 'GET /authoring/versions?limit=1': [() => reply({ anchor: { id: 'v3', version_number: 3 } })] });
    fireEvent.click(await screen.findByRole('button', { name: 'Import dashboard' }));
    expect((await screen.findByRole('alert')).textContent).toContain('already has content and was not replaced');
    expect(screen.getByRole('link', { name: 'Go to projects' }).getAttribute('href')).toBe('/app');
    expect(screen.getByLabelText<HTMLInputElement>('Tableau or Power BI file').disabled).toBe(true);
    fireEvent.drop(screen.getByRole('dialog'), { dataTransfer: { files: [report()] } });
    expect(button('Import').disabled).toBe(true);
    expect(calls.some((call) => call.method === 'POST')).toBe(false);
  });

  it('does not submit an unresumable job when storage is full', async () => {
    const { sent } = service();
    await openWith();
    const denied = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new DOMException('QuotaExceededError'); });
    try {
      fireEvent.click(button('Import'));
      expect((await screen.findByRole('alert')).textContent).toContain('Could not save import progress');
      expect(sent('POST /versions/v1/jobs')).toHaveLength(0);
    } finally { denied.mockRestore(); }
  });

  it('resubmits the identical start after losing its response and reloading', async () => {
    const first = service({ 'POST /versions/v1/jobs': [() => Promise.reject(new TypeError('offline'))] });
    await openWith();
    fireEvent.click(button('Import'));
    await screen.findByRole('alert');
    first.view.unmount();
    const second = service();
    await tick(1500);
    await screen.findByRole('heading', { name: 'Draft ready' });
    const request = first.sent('POST /versions/v1/jobs')[0];
    expect(second.sent('POST /versions/v1/jobs')).toMatchObject([{ key: request.key, body: request.body }]);
    expect(second.sent('POST /uploads?name=sales.twbx')).toHaveLength(0);
    expect(first.calls.some((call) => call.method === 'DELETE')).toBe(false);
  });

  it.each([503, 200])('blocks import and allows a fresh check on an unavailable or malformed anchor (%s)', async (status) => {
    const { calls } = service({ 'GET /authoring/versions?limit=1': [() => reply({}, status)] });
    fireEvent.click(await screen.findByRole('button', { name: 'Import dashboard' }));
    await screen.findByRole('alert');
    expect(button('Import').disabled).toBe(true);
    expect(calls.some((call) => call.method === 'POST')).toBe(false);
    fireEvent.click(button('Retry'));
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
    expect(screen.getByLabelText<HTMLInputElement>('Tableau or Power BI file').disabled).toBe(false);
  });
});
