import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConnectionsApi } from '../src/connections/api';
import { RefreshSchedules } from '../src/connections/RefreshSchedules';
import { decodeRefreshRuns, decodeRefreshSchedule } from '../src/connections/refresh';

const profile = { id: 'sales', source_id: `pgsrc_${'a'.repeat(64)}`, name: 'Sales extract' };
const schedule = { id: 'schedule', project_id: 'project', profile_id: 'sales', interval_seconds: 3600,
  next_due_at: '2026-11-12T12:00:00Z', enabled: true, last_success_version_id: null, last_failure_code: null };
const run = { id: 'run', project_id: 'project', schedule_id: 'schedule', scheduled_for: '2026-11-12T12:00:00Z',
  status: 'succeeded', attempt: 1, draft_version_id: 'draft-v5', error_code: null };
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
function service() {
  const calls: { path: string; init?: RequestInit }[] = [];
  let schedules: typeof schedule[] = [];
  const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    calls.push({ path: `${url.pathname}${url.search}`, init });
    if (url.pathname.endsWith('/cancel')) { schedules = schedules.map((item) => ({ ...item, enabled: false })); return json(schedules[0]); }
    if (url.pathname.endsWith('/runs')) { return json({ items: [run] }); }
    if (init?.method === 'POST') { schedules = [{ ...schedule, ...JSON.parse(String(init.body)) }]; return json(schedules[0]); }
    return json({ items: schedules });
  });
  return { calls, fetchImpl, api: new ConnectionsApi({ apiBaseUrl: 'https://synthetic.test', projectId: 'project', fetchImpl, getAccessToken: () => 'synthetic' }) };
}
const mount = (api: ConnectionsApi, canManage = true) => render(<RefreshSchedules api={api} profiles={[profile]} canManage={canManage} locale="en" />);
afterEach(cleanup);

describe('scheduled dataset refresh', () => {
  it.each(['en', 'es'] as const)('explains missing worker coverage in %s', async (locale) => {
    const api = new ConnectionsApi({ apiBaseUrl: 'https://synthetic.test', projectId: 'project', locale,
      fetchImpl: async () => json({ error: 'WORKER_TENANT_UNSERVED', detail: 'private' }, 503), getAccessToken: () => 'synthetic' });
    await expect(api.saveSchedule({ profile_id: 'sales', interval_seconds: 300, missed_run_policy: 'coalesce', max_attempts: 3 }, new AbortController().signal))
      .rejects.toMatchObject({ status: 503, code: 'WORKER_TENANT_UNSERVED', message: locale === 'es'
        ? 'Pide al administrador que habilite las importaciones y las actualizaciones programadas para tu organización.'
        : 'Ask your administrator to enable imports and scheduled refreshes for your organization.' });
  });

  it('saves only on explicit submit, reads bounded run history and cancels without publishing', async () => {
    const api = service(); mount(api.api);
    await screen.findByText('No refresh schedules.');
    expect(api.calls.every(({ init }) => init?.method !== 'POST')).toBe(true);
    fireEvent.click(screen.getByText('Schedule or replace refresh'));
    fireEvent.change(screen.getByLabelText('Interval (seconds)'), { target: { value: '300' } });
    fireEvent.change(screen.getByLabelText('First run (local time, optional)'), { target: { value: '2026-11-12T09:30' } });
    fireEvent.change(screen.getByLabelText('Missed intervals'), { target: { value: 'skip' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save schedule' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save schedule' }));
    await screen.findByText('Schedule saved. No data was published.');
    const posts = api.calls.filter(({ init }) => init?.method === 'POST');
    expect(posts).toHaveLength(1);
    expect(JSON.parse(String(posts[0].init?.body))).toEqual({ profile_id: 'sales', interval_seconds: 300, max_attempts: 3, missed_run_policy: 'skip', next_due_at: new Date('2026-11-12T09:30').toISOString() });
    fireEvent.click(screen.getByRole('button', { name: 'Run history: Sales extract' }));
    await screen.findByText('draft-v5');
    expect(api.calls.at(-1)?.path).toBe('/api/projects/project/dataset-refresh-schedules/schedule/runs?limit=20');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel schedule: Sales extract' }));
    await screen.findByText(/Cancelled · 300s/);
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(2);
    expect(api.calls.every(({ init }) => init?.cache === 'no-store' && init.redirect === 'error' && init.credentials === 'omit')).toBe(true);
    expect(api.calls.every(({ path }) => !/publish|activate|authoring/.test(path))).toBe(true);
  });

  it('explains why a refresh failed and what to do, without showing the code', async () => {
    const failed = { ...schedule, last_failure_code: 'POSTGRES_SCHEMA_DRIFT' };
    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => json({ items: String(input).includes('/runs')
      ? [{ ...run, status: 'failed', draft_version_id: null, error_code: 'ACCESS_DENIED' }, { ...run, id: 'odd', status: 'failed', draft_version_id: null, error_code: 'SOMETHING_NEW' }] : [failed] }));
    const api = new ConnectionsApi({ apiBaseUrl: 'https://synthetic.test', projectId: 'project', fetchImpl, getAccessToken: () => 'synthetic' });
    const view = mount(api);
    const reason = await screen.findByText(/The columns of the source changed\. Ask your administrator/);
    expect(reason.querySelector('code')).toBeNull();
    expect(reason.textContent).not.toContain('POSTGRES_SCHEMA_DRIFT');
    fireEvent.click(screen.getByRole('button', { name: 'Run history: Sales extract' }));
    await screen.findByText(/no longer has permission/);
    expect(screen.getByText(/The service did not explain the cause\. If it happens again, ask your administrator\./)).toBeTruthy();
    expect(document.body.textContent).not.toMatch(/ACCESS_DENIED|SOMETHING_NEW/);
    view.rerender(<RefreshSchedules api={api} profiles={[profile]} canManage locale="es" />);
    await expect(screen.findByText(/Las columnas de la fuente cambiaron/)).resolves.toBeTruthy();
    expect(screen.getByText(/El servicio no explicó el motivo\./)).toBeTruthy();
  });

  it.each([
    [401, 'OIDC_TOKEN_INVALID', 'Your session expired. Sign in again.'],
    [429, 'QUOTA_EXCEEDED', 'Too many requests were made in a short time. Wait a minute and retry.'],
    [503, 'REFRESH_UNAVAILABLE', 'Managed data storage is unavailable.'],
  ] as const)('keeps the cause of an HTTP %s schedule request instead of a generic notice', async (status, code, text) => {
    const fetchImpl = vi.fn(async () => json({ error: code, detail: 'private driver diagnostics' }, status));
    const api = new ConnectionsApi({ apiBaseUrl: 'https://synthetic.test', projectId: 'project', fetchImpl, getAccessToken: () => 'synthetic' });
    mount(api);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toBe(text);
    expect(alert.textContent).not.toMatch(/HTTP|OIDC_TOKEN_INVALID|QUOTA_EXCEEDED|REFRESH_UNAVAILABLE|diagnostics|could not be confirmed/);
  });

  it('rejects invalid intervals before network I/O and hides writes without management permission', async () => {
    const api = service(); const view = mount(api.api);
    await screen.findByText('No refresh schedules.');
    fireEvent.click(screen.getByText('Schedule or replace refresh'));
    fireEvent.change(screen.getByLabelText('Interval (seconds)'), { target: { value: '59' } });
    fireEvent.submit(screen.getByRole('button', { name: 'Save schedule' }).closest('form')!);
    await screen.findByRole('alert');
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(0);
    view.rerender(<RefreshSchedules api={api.api} profiles={[profile]} canManage={false} locale="es" />);
    await screen.findByText('No hay actualizaciones programadas.');
    expect(screen.queryByRole('button', { name: 'Guardar programa' })).toBeNull();
    expect(screen.getByText(/Necesitas permisos de edición/)).toBeTruthy();
  });

  it('fails closed on foreign or malformed schedule/run evidence', () => {
    for (const body of [{ ...schedule, project_id: 'other' }, { ...schedule, next_due_at: '2026-11-11T12:00:00' }, { ...schedule, id: '..' }]) {
      expect(() => decodeRefreshSchedule(body, 'project')).toThrow();
    }
    expect(() => decodeRefreshRuns({ items: [{ ...run, schedule_id: 'foreign' }] }, 'project', 'schedule')).toThrow();
    expect(() => decodeRefreshRuns({ items: Array.from({ length: 21 }, () => run) }, 'project', 'schedule')).toThrow();
  });

  it('recovers by GET from a service failure and rejects a response that ignores cancellation', async () => {
    const api = service();
    let finish!: (value: Response) => void;
    api.fetchImpl.mockResolvedValueOnce(json({ error: 'private driver diagnostics' }, 503));
    const view = mount(api.api);
    await screen.findByRole('alert');
    expect(document.body.textContent).not.toContain('private driver diagnostics');
    fireEvent.click(screen.getByRole('button', { name: 'Reload schedules' }));
    await screen.findByText('No refresh schedules.');
    api.fetchImpl.mockImplementationOnce(async () => new Promise<Response>((resolve) => { finish = resolve; }));
    fireEvent.click(screen.getByRole('button', { name: 'Reload schedules' }));
    await waitFor(() => expect(finish).toBeTypeOf('function'));
    view.rerender(<RefreshSchedules api={service().api} profiles={[profile]} canManage locale="en" />);
    await screen.findByText('No refresh schedules.');
    await act(async () => finish(json({ items: [{ ...schedule, last_success_version_id: 'OLD_SESSION' }] })));
    expect(screen.queryByText('OLD_SESSION')).toBeNull();
  });

  it('shows a saved schedule immediately, undoes only the failed save, and keeps cancel server-confirmed', async () => {
    const secondProfile = { id: 'costs', source_id: `pgsrc_${'b'.repeat(64)}`, name: 'Costs extract' };
    const existing = { ...schedule, id: 'sched-sales', interval_seconds: 3600, profile_id: 'sales' };
    const other = { ...schedule, id: 'sched-costs', interval_seconds: 1800, profile_id: 'costs' };
    const pending: { path: string; resolve: (value: Response) => void }[] = [];
    const fetchImpl = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (init?.method !== 'POST') { return Promise.resolve(json({ items: [existing, other] })); }
      return new Promise<Response>((resolve) => { pending.push({ path: url.pathname, resolve }); });
    });
    const api = new ConnectionsApi({ apiBaseUrl: 'https://synthetic.test', fetchImpl, getAccessToken: () => 'synthetic', projectId: 'project' });

    render(<RefreshSchedules api={api} profiles={[profile, secondProfile]} canManage locale="en" />);
    await screen.findByText(/3600s/);
    expect(screen.getByText(/1800s/)).toBeTruthy();

    fireEvent.click(screen.getByText('Schedule or replace refresh'));
    fireEvent.change(screen.getByLabelText('Interval (seconds)'), { target: { value: '600' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save schedule' }));
    expect(screen.getByText(/\b600s\b/)).toBeTruthy();
    expect(screen.getByText(/\b1800s\b/)).toBeTruthy();
    expect(screen.queryByText('Loading refresh schedules…')).toBeNull();

    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => {
      pending.shift()?.resolve(json({ error: 'REFRESH_UNAVAILABLE' }, 503));
    });
    await waitFor(() => expect(screen.queryByText(/\b600s\b/)).toBeNull());
    expect(screen.getByText(/\b3600s\b/)).toBeTruthy();
    expect(screen.getByText(/\b1800s\b/)).toBeTruthy();
    expect(screen.getByRole('alert').textContent).toBe('Managed data storage is unavailable.');

    fireEvent.click(screen.getByRole('button', { name: 'Cancel schedule: Costs extract' }));
    expect(screen.getByText(/Enabled · 1800s/)).toBeTruthy();
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => {
      pending.shift()?.resolve(json({ ...other, enabled: false }));
    });
    await screen.findByText(/Cancelled · 1800s/);
  });
});
