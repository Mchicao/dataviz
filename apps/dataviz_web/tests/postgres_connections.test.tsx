import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConnectionsApi } from '../src/connections/api';
import { DataConnectionsPanel } from '../src/connections/DataConnectionsPanel';

const sourceId = `pgsrc_${'1'.repeat(64)}`;
const state = { base_version: 2, base_checksum: 'a'.repeat(64), status: 'ready', max_import_bytes: 1024,
  sources: [], postgres_status: 'configured', postgres_profiles: [{ id: 'sales', source_id: sourceId, name: 'Sales warehouse' }] };
const source = { id: sourceId, name: 'Sales warehouse', row_count: 2, refresh_modes: ['postgres_on_demand'],
  schema: [{ name: 'amount', physical_type: 'decimal', nullable: false }] };
const version = { id: 'draft-3', project_id: 'project', version_number: 3, checksum: 'b'.repeat(64),
  is_active: true, created_at: '2026-11-10T12:00:00Z' };
const getAccessToken = vi.fn(() => 'test-token');
const config = { apiBaseUrl: 'https://api.example.test', projectId: 'project', getAccessToken };

afterEach(() => { cleanup(); vi.clearAllMocks(); });

describe('configured PostgreSQL sources', () => {
  it('discovers profiles, imports without client network config, confirms the canonical callback and exposes refresh', async () => {
    let resolveDiscovery!: (response: Response) => void;
    const discovery = new Promise<Response>((resolve) => { resolveDiscovery = resolve; });
    const fetcher = vi.fn().mockReturnValueOnce(discovery)
      .mockResolvedValueOnce(Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 3, base_checksum: version.checksum, sources: [source] }));
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} fetchImpl={fetcher} canImport onImported={onImported} />);
    expect(screen.getByRole('status').textContent).toContain('Loading');
    resolveDiscovery(Response.json(state));
    await screen.findByRole('option', { name: 'Sales warehouse' });
    fireEvent.click(screen.getByRole('button', { name: 'Import PostgreSQL' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    await screen.findByText('Draft 3 saved. Not published.');
    expect(screen.getByRole('button', { name: 'Refresh now' })).toBeTruthy();
    expect(screen.queryByLabelText('Replacement CSV')).toBeNull();
    const [url, init] = fetcher.mock.calls[1];
    expect(url).toBe('https://api.example.test/api/projects/project/tabular-sources/postgres');
    expect(JSON.parse(init.body)).toEqual({ profile_id: 'sales', mode: 'import', base_version: 2, base_checksum: state.base_checksum });
    expect(init.headers.Authorization).toBe('Bearer test-token');
    expect(init.headers['Idempotency-Key']).toMatch(/^[a-f0-9-]{36}$/);
    expect(getAccessToken).toHaveBeenCalledTimes(3);
  });

  it('shows progress and retries a lost refresh response with the same base and idempotency key', async () => {
    let reject!: (error: Error) => void;
    const pending = new Promise<Response>((_resolve, _reject) => { reject = _reject; });
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json({ ...state, sources: [source] }))
      .mockReturnValueOnce(pending).mockResolvedValueOnce(Response.json({ version, replayed: true }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 3, sources: [source] }));
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} fetchImpl={fetcher} canImport onImported={onImported} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Refresh now' }));
    await screen.findByText('Reading and verifying PostgreSQL source…');
    expect((screen.getByLabelText('Authorized source') as HTMLSelectElement).disabled).toBe(true);
    reject(new Error('offline'));
    await screen.findByRole('alert');
    expect(onImported).not.toHaveBeenCalled();
    expect(screen.queryByText('Draft 3 saved. Not published.')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Refresh now' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    expect(fetcher.mock.calls[1][1].body).toBe(fetcher.mock.calls[2][1].body);
    expect(JSON.parse(fetcher.mock.calls[1][1].body).mode).toBe('refresh');
    expect(fetcher.mock.calls[1][1].headers['Idempotency-Key']).toBe(fetcher.mock.calls[2][1].headers['Idempotency-Key']);
  });

  it('retains confirmed save after callback failure and reloads without another source read', async () => {
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json(state))
      .mockResolvedValueOnce(Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 3, sources: [source] }));
    const onImported = vi.fn().mockRejectedValueOnce(new Error('canonical reload failed')).mockResolvedValueOnce(undefined);
    render(<DataConnectionsPanel {...config} fetchImpl={fetcher} canImport onImported={onImported} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Import PostgreSQL' }));
    expect((await screen.findByRole('alert')).textContent).toContain('draft was saved');
    expect(screen.getByText('Draft 3 saved. Not published.')).toBeTruthy();
    const reloads = screen.getAllByRole('button', { name: 'Reload' });
    fireEvent.click(reloads[1]);
    await waitFor(() => expect(onImported).toHaveBeenCalledTimes(2));
    await screen.findByRole('button', { name: 'Refresh now' });
    expect(fetcher.mock.calls.filter((call) => call[1]?.method === 'POST')).toHaveLength(1);
  });

  it.each([
    [{ ...state, postgres_status: 'unconfigured', postgres_profiles: [] }, 'PostgreSQL is not configured.'],
    [{ ...state, postgres_profiles: [] }, 'No PostgreSQL profiles are authorized'],
  ])('shows fail-closed availability instead of credential or arbitrary network inputs', async (discovery, text) => {
    const fetcher = vi.fn().mockResolvedValue(Response.json(discovery));
    render(<DataConnectionsPanel {...config} fetchImpl={fetcher} canImport onImported={() => {}} />);
    await screen.findByText((content) => content.startsWith(text));
    expect(screen.queryByRole('button', { name: 'Import PostgreSQL' })).toBeNull();
    expect(screen.queryByLabelText(/password|host|^sql$|dsn/i)).toBeNull();
  });

  it('shows source permission failures and disables import without authoring permission in Spanish', async () => {
    const fetcher = vi.fn().mockResolvedValue(Response.json(state));
    render(<DataConnectionsPanel {...config} locale="es" fetchImpl={fetcher} canImport={false} onImported={() => {}} />);
    expect((await screen.findByRole('button', { name: 'Importar PostgreSQL' }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText('Necesitas permiso de edición para actualizar los datos.')).toBeTruthy();
    const api = new ConnectionsApi({ ...config, fetchImpl: vi.fn().mockResolvedValue(Response.json({ error: 'ACCESS_DENIED' }, { status: 403 })) });
    await expect(api.postgres('sales', 'import', state, 'key', new AbortController().signal)).rejects.toThrow('permission');
  });

  it('rejects malformed profile discovery and unconfirmed import results', async () => {
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json({ ...state, postgres_profiles: [{ id: 'sales' }] }))
      .mockResolvedValueOnce(Response.json({ ...state, postgres_profiles: undefined }))
      .mockResolvedValueOnce(Response.json({ version, replayed: false, source_rows: 3, target_rows: 2 }));
    const api = new ConnectionsApi({ ...config, fetchImpl: fetcher });
    const signal = new AbortController().signal;
    await expect(api.discover(signal)).rejects.toThrow('schema');
    await expect(api.discover(signal)).rejects.toThrow('schema');
    await expect(api.postgres('sales', 'import', state, 'key', signal)).rejects.toThrow('integrity');
  });

  it.each([
    [413, 'TABULAR_INPUT_TOO_LARGE', 'authorized source exceeded its limits', false],
    [401, 'OIDC_TOKEN_INVALID', 'session expired', false],
    [429, 'QUOTA_EXCEEDED', 'Too many requests', true],
    [504, 'INTERNAL_ERROR', 'took too long to answer', true],
  ] as const)('explains an HTTP %s import by its cause and promises a safe retry only when retrying can work', async (status, code, text, retryNote) => {
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json(state))
      .mockResolvedValueOnce(Response.json({ error: code, detail: 'private driver diagnostics' }, { status }));
    render(<DataConnectionsPanel {...config} fetchImpl={fetcher} canImport onImported={() => {}} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Import PostgreSQL' }));
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain(text);
    expect(alert.textContent?.includes('Retrying the same request')).toBe(retryNote);
    expect(alert.textContent).not.toMatch(/HTTP \d+|TABULAR_INPUT_TOO_LARGE|QUOTA_EXCEEDED|OIDC_TOKEN_INVALID|INTERNAL_ERROR|diagnostics|Reduce its size/);
  });
});
