import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DataConnectionsPanel } from '../src/connections/DataConnectionsPanel';

afterEach(cleanup);

const reply = (body: unknown, status = 200): Response => Response.json(body, { status });
const server = 'postgres://db.example.com:5432/shop';
const table = (entity: string, status: string, loaded = status === 'loaded') => ({
  entity, status, connector: 'postgres', server, host: 'db.example.com', port: 5432, database: 'shop', username: 'reader',
  custom_sql: entity === 'Orders' ? ['select * from orders'] : [], missing_columns: [],
  loaded_at: loaded ? '2026-12-01T10:00:00Z' : null, loaded_rows: loaded ? 12 : null,
});
const base = (version: number) => ({
  base_version: version, base_checksum: String(version).repeat(64), status: 'ready', max_import_bytes: 1024, sources: [], migrated_sources: 3,
});

const orders = 'let\n  Source = Sql.Database(Server, "Shop")\nin\n  Source';
const queries = (entity: string) => ({ entity, incomplete: false, origins: [{ function: 'Sql.Database', location: ['db.example.com', 'Shop'] }],
  queries: [{ name: entity, text: orders }, { name: 'Server', text: '"db.example.com"' }] });

function service(options: { code?: (() => Response)[]; signedIn?: boolean; loaded?: boolean; loads?: (() => Response)[]; logins?: (() => Response)[] } = {}) {
  const state = { version: 2, status: options.signedIn ? 'connected' : 'needs_login' };
  const sent: { path: string; method: string; body: Record<string, unknown>; key: string | null }[] = [];
  const fetchImpl = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
    const path = String(url).replace('https://api.test/api/projects/project/', '');
    const method = init?.method ?? 'GET';
    if (method !== 'GET') {
      sent.push({ path, method, body: init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {},
        key: new Headers(init?.headers).get('Idempotency-Key') });
    }
    if (path === 'tabular-sources') { return reply(base(state.version)); }
    if (path === 'data-sources') {
      return reply({ items: [table('Orders', state.status, options.loaded), table('Clients', state.status, options.loaded),
        { entity: 'Merged', status: 'unsupported', reason: 'It combines two databases.', ...(options.code ? { queries: 2 } : {}) }],
        warnings: Array.from({ length: 2 }, () => ({ code: 'DATA_SOURCE_FILTER_NOT_APPLIED', message: 'The filter on Day was not applied.' })) });
    }
    if (path === 'data-sources/queries') { return options.code?.shift()?.() ?? reply({ items: [queries('Merged'), queries('Say "hi"')] }); }
    if (path === 'data-sources/credentials') {
      const planned = options.logins?.shift();
      if (planned) { return planned(); }
      state.status = 'connected';
      return reply({ saved: true });
    }
    if (path.startsWith('data-sources/credentials?')) { state.status = 'needs_login'; return reply({ deleted: true }); }
    if (path === 'data-sources/test') { return reply({ connected: true, skipped_columns: [{ name: 'shape', reason: 'Unsupported type.' }] }); }
    if (path === 'data-sources/load') {
      const planned = options.loads?.shift();
      if (planned) { return planned(); }
      state.version = 3; state.status = 'loaded';
      return reply({ replayed: false, source_rows: 24, target_rows: 24, rows: { Clients: 12, Orders: 12 }, skipped_columns: {},
        version: { id: 'draft-3', project_id: 'project', version_number: 3, checksum: '3'.repeat(64), is_active: true, created_at: '2026-12-01T10:00:00Z' } }, 201);
    }
    return reply({ error: 'NOT_FOUND' }, 404);
  });
  const onImported = vi.fn();
  const view = render(<DataConnectionsPanel apiBaseUrl="https://api.test" projectId="project" getAccessToken={() => 'test-token'}
    fetchImpl={fetchImpl as unknown as typeof fetch} canImport onImported={onImported} locale="en" />);
  return { onImported, sent, state, view };
}

describe('CSV for existing model tables', () => {
  const tables = ['Sales & tax', 'Products'].map((entity) => ({ entity, columns: [
    { name: 'id', aliases: ['Key'], nullable: false, data_type: 'integer' },
  ] }));
  const state = (n: number) => ({ ...base(n), migrated_sources: undefined, model_tables: tables,
    max_import_bytes: 64 * 1024 * 1024, sources: tables.slice(0, n - 1).map(({ entity }) => ({
      id: entity, name: entity, row_count: 1, schema: [], refresh_modes: ['csv_reimport'],
    })) });

  it('loads one table at a time without migrated connections and advances the base', async () => {
    let n = 1;
    let uploads = 0;
    const file = new File(['KEY\n42\n'], 'rows.csv');
    const sent: { url: URL; init?: RequestInit }[] = [];
    const fetchImpl: typeof fetch = async (input, init) => {
      const url = new URL(String(input));
      if (url.pathname.endsWith('/tabular-sources')) { return reply(state(n)); }
      if (init?.method === 'DELETE' && url.pathname.endsWith('/tabular-sources/uploads')) { return reply({ deleted: true }); }
      if (url.pathname.endsWith('/tabular-sources/uploads')) {
        uploads += 1;
        return reply({ upload_key: `tenant/uploads/p/csv/owner/u${uploads}.csv`, size_bytes: file.size }, 201);
      }
      sent.push({ url, init });
      n += 1;
      return reply({ replayed: false, source_rows: 1, target_rows: 1,
        version: { id: `v${n}`, project_id: 'p', version_number: n, checksum: String(n).repeat(64), is_active: true, created_at: '2026-12-01' } }, 201);
    };
    const imported = vi.fn();
    render(<DataConnectionsPanel apiBaseUrl="https://api.test" projectId="p" getAccessToken={() => 'test'} fetchImpl={fetchImpl} canImport onImported={imported} />);
    for (const [index, { entity }] of tables.entries()) {
      fireEvent.change(await screen.findByLabelText(`CSV for ${entity}`), { target: { files: [file] } });
      fireEvent.click(screen.getByRole('button', { name: 'Load table' }));
      await waitFor(() => expect(imported).toHaveBeenCalledTimes(index + 1));
      const { url, init } = sent[index];
      expect(url.pathname).toBe('/api/projects/p/tabular-sources/bind');
      expect(Object.fromEntries(url.searchParams)).toEqual({
        source_id: entity, base_version: String(index + 1), base_checksum: String(index + 1).repeat(64),
        upload_key: `tenant/uploads/p/csv/owner/u${index + 1}.csv`,
      });
      expect(init?.body).toBeUndefined();
      expect(new Headers(init?.headers).get('Idempotency-Key')).toBeTruthy();
    }
    await screen.findByRole('option', { name: 'Products · Loaded' });
    expect(screen.getByText(/All rows in this table/)).toBeTruthy();
  });

  it('explains missing columns in Spanish and hides binding when editing is disabled', async () => {
    const fetchImpl: typeof fetch = async (input, init) => {
      const url = new URL(String(input));
      if (init?.method === 'DELETE') { return reply({ deleted: true }); }
      if (init?.method === 'POST' && url.pathname.endsWith('/tabular-sources/uploads')) {
        return reply({ upload_key: 'tenant/uploads/p/csv/owner/bad.csv', size_bytes: 7 }, 201);
      }
      return init?.method === 'POST'
        ? reply({ error: 'INVALID_MODEL_CSV', detail: 'Missing CSV columns: id.' }, 400) : reply(state(1));
    };
    const props = { apiBaseUrl: 'https://api.test', projectId: 'p', getAccessToken: () => 'test', fetchImpl, onImported: vi.fn() };
    const view = render(<DataConnectionsPanel {...props} canImport locale="es" />);
    fireEvent.change(await screen.findByLabelText('CSV para Sales & tax'), { target: { files: [new File(['other\n1'], 'bad.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Cargar tabla' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Faltan columnas en el CSV: id.');
    expect(props.onImported).not.toHaveBeenCalled();
    view.rerender(<DataConnectionsPanel {...props} canImport={false} locale="es" />);
    expect(screen.queryByLabelText('Tabla del modelo')).toBeNull();
  });
});

describe('migrated report databases', () => {
  it('saves a login once per server, loads its tables and never shows the password again', async () => {
    const { onImported, sent, view } = service();
    fireEvent.change(await screen.findByLabelText('Password'), { target: { value: 'typed-by-a-person' } });
    expect(screen.queryByRole('button', { name: 'Load Orders' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Save login' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Load 2 tables' }));
    await waitFor(() => expect(onImported).toHaveBeenCalledOnce());
    expect(sent[0]).toMatchObject({ path: 'data-sources/credentials', body: { server, username: 'reader', password: 'typed-by-a-person' } });
    expect(sent[1]).toMatchObject({ path: 'data-sources/load',
      body: { entities: ['Orders', 'Clients'], base_version: 2, base_checksum: '2'.repeat(64) } });
    expect(sent[1].key).toBeTruthy();
    await expect(screen.findByRole('button', { name: 'Load 2 tables again' })).resolves.toBeTruthy();
    expect(view.container.innerHTML).not.toContain('typed-by-a-person');
    expect(screen.getByText(/It combines two databases/)).toBeTruthy();
  });

  it('retries a failed load with the same key and explains the failure', async () => {
    const { sent } = service({ signedIn: true, loads: [() => reply({ error: 'EXTERNAL_SOURCE_UNREACHABLE' }, 502)] });
    fireEvent.click(await screen.findByRole('button', { name: 'Load Orders' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Could not connect to the server');
    fireEvent.click(screen.getByRole('button', { name: 'Load Orders' }));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1].key).toBe(sent[0].key);
  });

  it('names the table that stopped a load of several tables', async () => {
    const { onImported } = service({ signedIn: true, loads: [() => reply({ error: 'EXTERNAL_SOURCE_FORBIDDEN', detail: 'Clients' }, 422)] });
    fireEvent.click(await screen.findByRole('button', { name: 'Load 2 tables' }));
    expect((await screen.findByRole('alert')).textContent).toBe('Clients: This user cannot read one of the tables.');
    expect(onImported).not.toHaveBeenCalled();
  });

  it('reloads the project after a conflict and uses a new key', async () => {
    const { sent, state } = service({ signedIn: true, loads: [() => { state.version = 5; return reply({ error: 'TABULAR_CONFLICT' }, 409); }] });
    fireEvent.click(await screen.findByRole('button', { name: 'Load Orders' }));
    await screen.findByText(/conflicted with the project state/);
    await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Load Orders' }).disabled).toBe(false));
    fireEvent.click(screen.getByRole('button', { name: 'Load Orders' }));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1].body.base_version).toBe(5);
    expect(sent[1].key).not.toBe(sent[0].key);
  });

  it('shows, copies and downloads the original query code only when asked', async () => {
    const written = vi.fn<(text: string) => Promise<void>>().mockResolvedValue();
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: written } });
    const blobs: Blob[] = [];
    const names: string[] = [];
    const url = vi.spyOn(URL, 'createObjectURL').mockImplementation((blob) => { blobs.push(blob as Blob); return 'blob:code'; });
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function record(this: HTMLAnchorElement) { names.push(this.download); });
    try {
      service({ code: [() => reply({ error: 'DATA_SOURCES_UNAVAILABLE' }, 503)] });
      const summary = await screen.findByText('Sources and Power Query code (1 table)');
      expect(screen.queryByText('Merged', { selector: 'summary' })).toBeNull();
      fireEvent.click(summary);
      await screen.findByText('The report connections are not available.');
      fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
      await screen.findByText('Merged', { selector: 'summary' });
      expect(screen.getAllByText('SQL Server · db.example.com · Shop')).toHaveLength(2);
      fireEvent.click(screen.getByRole('button', { name: 'Copy Merged', hidden: true }));
      await screen.findByText('Copied.');
      expect(written).toHaveBeenCalledWith(orders);
      fireEvent.click(screen.getByRole('button', { name: 'Download all queries' }));
      expect(names).toEqual(['queries.pq']);
      const text = await blobs[0].text();
      expect(text.startsWith('section Section1;\n')).toBe(true);
      expect(text).toContain(`shared #"Say ""hi""" = ${orders}\n;`);
      expect(text.match(/shared #"Server"/g)).toHaveLength(1);
    } finally { Reflect.deleteProperty(navigator, 'clipboard'); url.mockRestore(); click.mockRestore(); }
  });

  it('tells what the migration could not carry over', async () => {
    service();
    await expect(screen.findByRole('heading', { name: 'Review before sharing' })).resolves.toBeTruthy();
    expect(screen.getByText('Filter not applied: totals may differ.')).toBeTruthy();
    expect(screen.getByText(/The filter on Day was not applied/)).toBeTruthy();
  });

  it('keeps showing loaded rows after the login is removed', async () => {
    service({ loaded: true });
    await expect(screen.findAllByText(/^12 rows/)).resolves.toHaveLength(2);
    expect(screen.queryByText('Not loaded')).toBeNull();
  });

  it('reports the columns a test would leave out', async () => {
    service({ signedIn: true });
    fireEvent.click(await screen.findByRole('button', { name: 'Test Orders' }));
    await expect(screen.findByText('The connection works.')).resolves.toBeTruthy();
    expect(screen.getByText('shape: Unsupported type.')).toBeTruthy();
  });

  it('keeps the user name and the focus through a failed, saved, cancelled and removed login', async () => {
    service({ logins: [() => reply({ error: 'EXTERNAL_SOURCE_LOGIN_FAILED' }, 422)] });
    const password = await screen.findByLabelText<HTMLInputElement>('Password');
    const user = screen.getByLabelText<HTMLInputElement>('User name');
    fireEvent.change(user, { target: { value: 'typed-user' } });
    fireEvent.change(password, { target: { value: 'typed-secret' } });
    screen.getByRole('button', { name: 'Save login' }).focus();
    fireEvent.click(screen.getByRole('button', { name: 'Save login' }));
    await screen.findByRole('alert');
    expect([user.value, password.value]).toEqual(['typed-user', '']);
    await waitFor(() => expect(document.activeElement).toBe(password));

    fireEvent.change(password, { target: { value: 'typed-secret' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save login' }));
    await expect(screen.findByText('Login saved.')).resolves.toBeTruthy();
    const change = await screen.findByRole('button', { name: 'Change login' });
    await waitFor(() => expect(document.activeElement).toBe(change));

    fireEvent.click(change);
    expect(document.activeElement).toBe(screen.getByLabelText('User name'));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Change login' }));

    fireEvent.click(screen.getByRole('button', { name: 'Remove login' }));
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText('User name')));
    expect(screen.getByText('Login removed.')).toBeTruthy();
  });
});
