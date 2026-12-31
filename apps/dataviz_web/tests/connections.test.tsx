import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConnectionsApi } from '../src/connections/api';
import { connectionCopy } from '../src/connections/copy';
import { DataConnectionsPanel } from '../src/connections/DataConnectionsPanel';

const state = {
  base_version: 2, base_checksum: 'a'.repeat(64), status: 'ready', max_import_bytes: 1024,
  sources: [{ id: 'orders', name: 'Orders', row_count: 2, refresh_modes: ['csv_reimport'],
    schema: [{ name: 'amount', physical_type: 'decimal', nullable: false }] }],
};
const version = { id: 'draft-3', project_id: 'project', version_number: 3, checksum: 'a'.repeat(64),
  is_active: true, created_at: '2026-11-10T12:00:00Z' };
const getAccessToken = () => 'test-token';
const config = { apiBaseUrl: 'https://api.example.test', projectId: 'project', getAccessToken, locale: 'es' as const };

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe('managed CSV connections', () => {
  it('uses English by default and distinguishes legacy datasets from available managed sources', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ ...state, status: 'requires_snapshot_backfill', sources: [] })));
    render(<DataConnectionsPanel {...config} locale="en" canImport onImported={() => {}} />);
    await expect(screen.findByText('This project still needs its data converted to managed storage.')).resolves.toBeTruthy();
    expect(screen.getByRole('heading', { name: 'Data connections' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Reimport CSV' })).toBeNull();
  });

  it('loads the physical schema and uploads CSV eagerly before attaching with CAS and idempotency key', async () => {
    const calls: { url: string; method: string; init?: RequestInit }[] = [];
    const fetcher = vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ url, method, init });
      if (method === 'GET') { return Response.json(calls.some((c) => c.url.includes('/reimport')) ? { ...state, base_version: 3 } : state); }
      if (method === 'POST' && url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u1.csv', size_bytes: 17 }, { status: 201 }); }
      if (method === 'DELETE' && url.includes('/tabular-sources/uploads')) { return Response.json({ deleted: true }); }
      return Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 }, { status: 201 });
    });
    vi.stubGlobal('fetch', fetcher);
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByRole('option', { name: 'Orders' });
    expect(screen.getByText('amount')).toBeTruthy();
    const file = new File(['amount\n2.50\n3.25\n'], 'orders.csv', { type: 'text/csv' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [file] } });
    await waitFor(() => expect(calls.some((c) => c.method === 'POST' && c.url.endsWith('/tabular-sources/uploads'))).toBe(true));
    const uploadCall = calls.find((c) => c.method === 'POST' && c.url.endsWith('/tabular-sources/uploads'))!;
    expect(uploadCall.init?.body).toBe(file);
    expect(new Headers(uploadCall.init?.headers).get('Content-Type')).toBe('text/csv');
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    expect(screen.getByText('Borrador 3 guardado. No se publicó.')).toBeTruthy();
    const reimportCall = calls.find((c) => c.url.includes('/reimport'))!;
    expect(reimportCall.url).toContain('/api/projects/project/tabular-sources/orders/reimport?base_version=2&base_checksum=');
    expect(new URL(reimportCall.url).searchParams.get('upload_key')).toBe('tenant/uploads/project/csv/owner/u1.csv');
    expect(reimportCall.init?.body).toBeUndefined();
    expect(new Headers(reimportCall.init?.headers).get('Authorization')).toBe('Bearer test-token');
    expect(new Headers(reimportCall.init?.headers).get('Idempotency-Key')).toMatch(/^[a-f0-9-]{36}$/);
    await waitFor(() => expect(calls.some((c) => c.method === 'DELETE' && c.url.includes('/tabular-sources/uploads'))).toBe(true));
  });

  it('keeps the same immutable retry key after a lost response and never reports an unconfirmed save', async () => {
    const reimports: RequestInit[] = [];
    let failedOnce = false;
    const fetcher = vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      if (method === 'GET') { return Response.json(reimports.length >= 2 ? { ...state, base_version: 3 } : state); }
      if (method === 'POST' && url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u1.csv', size_bytes: 9 }, { status: 201 }); }
      if (method === 'DELETE' && url.includes('/tabular-sources/uploads')) { return Response.json({ deleted: true }); }
      reimports.push(init ?? {});
      if (!failedOnce) { failedOnce = true; throw new TypeError('offline'); }
      return Response.json({ version, replayed: true });
    });
    vi.stubGlobal('fetch', fetcher);
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await screen.findByRole('alert');
    expect(onImported).not.toHaveBeenCalled();
    expect(screen.queryByText(/Borrador 3 guardado/)).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    expect(new Headers(reimports[0].headers).get('Idempotency-Key')).toBe(new Headers(reimports[1].headers).get('Idempotency-Key'));
  });

  it('denies importing without permission and rejects oversized files before a request', async () => {
    const fetcher = vi.fn().mockResolvedValue(Response.json(state));
    vi.stubGlobal('fetch', fetcher);
    const view = render(<DataConnectionsPanel {...config} canImport={false} onImported={() => {}} />);
    await screen.findByRole('option', { name: 'Orders' });
    expect((screen.getByLabelText('CSV de reemplazo') as HTMLInputElement).disabled).toBe(true);
    view.rerender(<DataConnectionsPanel {...config} canImport onImported={() => {}} />);
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['x'.repeat(1025)], 'large.csv')] } });
    await screen.findByRole('alert');
    expect((screen.getByRole('button', { name: 'Reimportar CSV' }) as HTMLButtonElement).disabled).toBe(true);
    expect(fetcher).toHaveBeenCalledOnce();
  });

  it('rejects wrong-project versions, unequal counts and malformed discovery responses', async () => {
    const api = new ConnectionsApi(config);
    const signal = new AbortController().signal;
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json({ ...state, base_checksum: 'not-a-hash' }))
      .mockResolvedValueOnce(Response.json({ version: { ...version, project_id: 'other' }, replayed: true }))
      .mockResolvedValueOnce(Response.json({ version, replayed: false, source_rows: 3, target_rows: 2 }));
    vi.stubGlobal('fetch', fetcher);
    await expect(api.discover(signal)).rejects.toThrow('inválido');
    await expect(api.reimport('orders', new Blob(['amount\n2\n']), state, 'key', signal)).rejects.toThrow('proyecto');
    await expect(api.reimport('orders', new Blob(['amount\n2\n']), state, 'key', signal)).rejects.toThrow('integridad');
  });

  const conflicted = () => {
    let base = 2;
    const writes: { url: URL; key: string | null }[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (init?.method === 'DELETE') { return Response.json({ deleted: true }); }
      if (init?.method !== 'POST') { return Response.json({ ...state, base_version: base }); }
      if (url.pathname.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u1.csv', size_bytes: 9 }, { status: 201 }); }
      if (url.pathname.endsWith('/preview')) { return Response.json({ row_count: 2, schema: [{ name: 'amount', physical_type: 'string', nullable: true }] }); }
      writes.push({ url, key: new Headers(init.headers).get('Idempotency-Key') });
      if (writes.length === 1) { base = 5; return Response.json({ error: 'TABULAR_CONFLICT' }, { status: 409 }); }
      return Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 }, { status: 201 });
    }));
    return writes;
  };
  const accepted = (writes: { url: URL; key: string | null }[]) => {
    expect(writes.map(({ url }) => url.searchParams.get('base_version'))).toEqual(['2', '5']);
    expect(writes[1].key).not.toBe(writes[0].key);
  };

  it('reimports on the current version after a conflict without choosing the file again', async () => {
    const writes = conflicted();
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    expect((await screen.findByRole('alert')).textContent).toContain('entró en conflicto');
    await screen.findByText(/versión 5/);
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    accepted(writes);
  });

  it('creates a source on the current version after a conflict and keeps what was typed', async () => {
    const writes = conflicted();
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('Nombre de la fuente'), { target: { value: 'Amounts' } });
    fireEvent.change(screen.getByLabelText('Archivo CSV'), { target: { files: [new File(['amount\n2\n'], 'amounts.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Revisar columnas' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Crear fuente' }));
    expect((await screen.findByRole('alert')).textContent).toContain('entró en conflicto');
    await screen.findAllByText(/versión 5/);
    fireEvent.click(screen.getByRole('button', { name: 'Crear fuente' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    accepted(writes);
  });

  it('asks to wait when other loads are running', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method !== 'POST') { return Response.json(state); }
      if (url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u1.csv', size_bytes: 9 }, { status: 201 }); }
      return Response.json({ error: 'DATA_SOURCES_BUSY' }, { status: 429 });
    }));
    render(<DataConnectionsPanel {...config} canImport onImported={() => {}} />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    expect((await screen.findByRole('alert')).textContent).toBe('Hay otras cargas en curso. Inténtalo de nuevo en unos minutos.');
  });

  it('reports a saved draft separately when the parent project reload fails', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === 'DELETE') { return Response.json({ deleted: true }); }
      if (init?.method !== 'POST') { return Response.json(state); }
      if (url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u1.csv', size_bytes: 9 }, { status: 201 }); }
      return Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 });
    }));
    render(<DataConnectionsPanel {...config} canImport onImported={() => { throw new Error('reload failed'); }} />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    expect((await screen.findByRole('alert')).textContent).toContain('El borrador se guardó');
    expect(screen.getByText('Borrador 3 guardado. No se publicó.')).toBeTruthy();
  });

  it('previews a new CSV and creates a typed source through the project-scoped API without uploading twice', async () => {
    const calls: { url: string; method: string; init?: RequestInit }[] = [];
    const fetcher = vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ url, method, init });
      if (method === 'GET') { return Response.json(calls.some((c) => c.url.includes('/create')) ? { ...state, base_version: 3 } : state); }
      if (method === 'DELETE') { return Response.json({ deleted: true }); }
      if (url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u2.csv', size_bytes: 17 }, { status: 201 }); }
      if (url.includes('/preview')) { return Response.json({ row_count: 2, schema: [{ name: 'amount', physical_type: 'string', nullable: true }] }); }
      return Response.json({ version, replayed: false, source_rows: 2, target_rows: 2 });
    });
    vi.stubGlobal('fetch', fetcher);
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByLabelText('Nombre de la fuente');
    fireEvent.click(screen.getByText('Nueva fuente CSV'));
    fireEvent.change(screen.getByLabelText('Nombre de la fuente'), { target: { value: 'new_orders' } });
    const file = new File(['amount\n2.50\n3.25\n'], 'new.csv');
    fireEvent.change(screen.getByLabelText('Archivo CSV'), { target: { files: [file] } });
    await waitFor(() => expect(calls.filter((c) => c.method === 'POST' && c.url.endsWith('/tabular-sources/uploads'))).toHaveLength(1));
    fireEvent.click(screen.getByRole('button', { name: 'Revisar columnas' }));
    const type = await screen.findByLabelText('Tipo: amount');
    fireEvent.change(type, { target: { value: 'decimal' } });
    fireEvent.change(screen.getByLabelText('Decimales: amount'), { target: { value: '4' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear fuente' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    expect(calls.filter((c) => c.method === 'POST' && c.url.endsWith('/tabular-sources/uploads'))).toHaveLength(1);
    const createCall = calls.find((c) => c.url.includes('/tabular-sources/create?'))!;
    const query = new URL(createCall.url).searchParams;
    expect(query.get('source_id')).toBe('new_orders');
    expect(query.get('upload_key')).toBe('tenant/uploads/project/csv/owner/u2.csv');
    expect(JSON.parse(query.get('schema')!)).toEqual([{ name: 'amount', physical_type: 'decimal', nullable: true, precision: 38, scale: 4 }]);
    expect(query.get('base_version')).toBe('2');
    expect(createCall.init?.body).toBeUndefined();
    expect(new Headers(createCall.init?.headers).get('Authorization')).toBe('Bearer test-token');
  });

  it('retries source creation with the same key after a lost response without claiming success', async () => {
    const creates: { url: string; init?: RequestInit }[] = [];
    let failedOnce = false;
    const fetcher = vi.fn(async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      if (method === 'GET') { return Response.json(creates.length >= 2 ? { ...state, base_version: 3 } : state); }
      if (method === 'DELETE') { return Response.json({ deleted: true }); }
      if (url.endsWith('/tabular-sources/uploads')) { return Response.json({ upload_key: 'tenant/uploads/project/csv/owner/u3.csv', size_bytes: 20 }, { status: 201 }); }
      if (url.includes('/preview')) { return Response.json({ row_count: 1, schema: [{ name: 'id', physical_type: 'string', nullable: true }] }); }
      creates.push({ url, init });
      if (!failedOnce) { failedOnce = true; throw new TypeError('offline'); }
      return Response.json({ version, replayed: true });
    });
    vi.stubGlobal('fetch', fetcher);
    const onImported = vi.fn();
    render(<DataConnectionsPanel {...config} canImport onImported={onImported} />);
    await screen.findByLabelText('Nombre de la fuente');
    fireEvent.click(screen.getByText('Nueva fuente CSV'));
    fireEvent.change(screen.getByLabelText('Nombre de la fuente'), { target: { value: 'identifiers' } });
    fireEvent.change(screen.getByLabelText('Archivo CSV'), { target: { files: [new File(['id\n9007199254740993\n'], 'ids.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Revisar columnas' }));
    await screen.findByLabelText('Tipo: id');
    fireEvent.click(screen.getByRole('button', { name: 'Crear fuente' }));
    await screen.findByRole('alert');
    expect(onImported).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Crear fuente' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    expect(new Headers(creates[0].init?.headers).get('Idempotency-Key')).toBe(new Headers(creates[1].init?.headers).get('Idempotency-Key'));
    expect(creates[0].url).toBe(creates[1].url);
  });

  it.each(['en', 'es'] as const)('names the cause of every refused request in %s instead of its status', (locale) => {
    const { http, migrated } = connectionCopy(locale);
    for (const status of [400, 401, 403, 404, 408, 409, 413, 429, 500, 502, 503, 504, 418, 522]) {
      expect(http(status)).not.toMatch(/HTTP|\b\d{3}\b/);
    }
    expect(http(429)).toBe(locale === 'es' ? 'Se hicieron demasiadas solicitudes en poco tiempo. Espera un minuto y reintenta.' : 'Too many requests were made in a short time. Wait a minute and retry.');
    expect(http(522)).toBe(http(418));
    expect(migrated.errors.INVALID_DATA_SOURCE_REQUEST).toBeTruthy();
    expect(migrated.errors.TABULAR_INPUT_TOO_LARGE).toBe(migrated.errors.TABULAR_BUDGET_EXCEEDED);
  });
});
