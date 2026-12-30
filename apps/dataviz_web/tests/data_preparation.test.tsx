import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DataConnectionsPanel } from '../src/connections/DataConnectionsPanel';

const state = { status: 'ready', base_checksum: 'a'.repeat(64), base_version: 4, max_import_bytes: 64,
  sources: [{ id: 'sales', name: 'Sales', refresh_modes: ['csv_reimport'], row_count: 1, schema: [] }] };
const version = { project_id: 'demo', id: 'v5', version_number: 5, checksum: 'b'.repeat(64), is_active: false, created_at: '2026-12-01' };
const sample = { schema: [{ name: 'amount', physical_type: 'string', suggested_type: { physical_type: 'int64' }, nullable: true }],
  row_count: 1, rows: [{ amount: '9007199254740993' }], next_offset: null };
const config = { projectId: 'demo', apiBaseUrl: '/local', getAccessToken: () => 'test-token' };
const file = (label: string, text: string) => fireEvent.change(screen.getByLabelText(label), { target: { files: [new File([text], 'data.csv')] } });
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));

async function open(locale: 'en' | 'es' = 'en', canImport = true) {
  const fetchImpl = vi.fn().mockResolvedValueOnce(Response.json(state));
  const onImported = vi.fn();
  const view = render(<DataConnectionsPanel {...config} {...{ locale, canImport, fetchImpl, onImported }} />);
  if (canImport) { fireEvent.click(await screen.findByText(locale === 'es' ? 'Preparar CSV' : 'Prepare CSV')); }
  else { await screen.findByText('New CSV source'); }
  return { fetchImpl, onImported, view, body: (index: number) => JSON.parse(fetchImpl.mock.calls[index][1].body) };
}

afterEach(cleanup);

describe('CSV preparation', () => {
  it('previews exact strings, applies the suggested type, and retries the same authenticated draft', async () => {
    const { fetchImpl, body, onImported } = await open();
    fetchImpl.mockResolvedValueOnce(Response.json(sample))
      .mockResolvedValueOnce(Response.json({ ...sample, schema: [{ ...sample.schema[0], physical_type: 'int64' }] }))
      .mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(Response.json({ version, replayed: true }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 5 }));
    change('Destination name', 'totals');
    file('Primary CSV', 'amount\n9007199254740993');
    click('Preview');
    await screen.findByText('9007199254740993');
    expect(screen.getByText('Applied: Text')).toBeTruthy();
    expect(screen.getByText('Inferred: Integer')).toBeTruthy();
    click('amount'); click('Apply step');
    await screen.findByText('Applied: Integer');
    click('Save draft');
    await screen.findByRole('alert');
    expect(onImported).not.toHaveBeenCalled();
    click('Save draft');
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    expect(fetchImpl.mock.calls[3][0]).toBe('/local/api/projects/demo/tabular-sources/prepare');
    expect(body(3)).toEqual({ action: 'create', source_id: 'totals', base_version: 4, base_checksum: state.base_checksum,
      csv_text: 'amount\n9007199254740993', tables: {}, steps: [{ op: 'change_type', column: 'amount', physical_type: 'int64', nullable: true }] });
    const headers = fetchImpl.mock.calls[3][1].headers;
    expect(headers.Authorization).toBe('Bearer test-token');
    expect(headers['Idempotency-Key']).toMatch(/^[a-f0-9-]{36}$/);
    expect(fetchImpl.mock.calls[4][1].headers).toEqual(headers);
  });

  it('keeps the steps after a conflict and saves on the current version', async () => {
    const { fetchImpl, body, onImported } = await open();
    fetchImpl.mockResolvedValueOnce(Response.json(sample))
      .mockResolvedValueOnce(Response.json({ ...sample, schema: [{ ...sample.schema[0], physical_type: 'int64' }] }))
      .mockResolvedValueOnce(Response.json({ error: 'TABULAR_CONFLICT' }, { status: 409 }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 7 }))
      .mockResolvedValueOnce(Response.json({ version, replayed: true }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 8 }));
    change('Destination name', 'totals');
    file('Primary CSV', 'amount\n9007199254740993');
    click('Preview');
    await screen.findByText('9007199254740993');
    click('amount'); click('Apply step');
    await screen.findByText('Applied: Integer');
    click('Save draft');
    expect((await screen.findByRole('alert')).textContent).toContain('conflicted with the project state');
    click('Save draft');
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    expect(body(5)).toEqual({ ...body(3), base_version: 7 });
    expect(fetchImpl.mock.calls[5][1].headers['Idempotency-Key']).not.toBe(fetchImpl.mock.calls[3][1].headers['Idempotency-Key']);
  });

  it('loads a saved recipe, edits, moves and deletes steps, then reuses it with replacement files', async () => {
    const { fetchImpl, body, onImported } = await open('es');
    const append = { op: 'append', table: 'extra' };
    fetchImpl.mockResolvedValueOnce(Response.json({ source_id: 'sales', steps: [{ op: 'skip', count: 1 }, append] }))
      .mockResolvedValueOnce(Response.json({ error: 'type_mismatch', step_index: 0 }, { status: 422 }))
      .mockResolvedValueOnce(Response.json(sample)).mockResolvedValueOnce(Response.json(sample))
      .mockResolvedValueOnce(Response.json({ version, replayed: false, source_rows: 1, target_rows: 1 }))
      .mockResolvedValueOnce(Response.json({ ...state, base_version: 5 }));
    change('Destino', 'sales'); click('Cargar pasos guardados');
    await screen.findByText('Anexar tabla: extra');
    expect(body(1)).toEqual({ action: 'recipe', source_id: 'sales' });
    click('Omitir primeras filas: 1'); change('Número de filas', '2'); click('Aplicar paso');
    click('Subir: 2');
    file('CSV principal', 'amount\n1'); click('Añadir tabla CSV'); change('Alias 1', 'extra'); file('CSV secundario 1', 'amount\n2');
    click('Vista previa');
    expect((await screen.findByRole('alert')).textContent).toBe('Paso 1: El paso no admite el tipo de esta columna.');
    expect(body(2).steps).toEqual([append, { op: 'skip', count: 2 }]);
    click('Eliminar: 2'); await screen.findByText('9007199254740993');
    file('CSV principal', 'amount\n3');
    expect(screen.queryByText('9007199254740993')).toBeNull();
    expect(screen.getByRole('button', { name: 'Reimportar en borrador' }).matches(':disabled')).toBe(true);
    click('Vista previa'); await screen.findByText('9007199254740993'); click('Reimportar en borrador');
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(version));
    expect(body(5)).toEqual({ action: 'reimport', source_id: 'sales', base_version: 4, base_checksum: state.base_checksum,
      csv_text: 'amount\n3', tables: { extra: 'amount\n2' }, steps: [append] });
  });

  it('guards combined size, cancels stale responses, and rejects malformed samples', async () => {
    const { fetchImpl } = await open();
    file('Primary CSV', 'a'.repeat(40)); click('Add CSV table'); change('Alias 1', 'more'); file('Secondary CSV 1', 'b'.repeat(25));
    expect(screen.getByRole('alert').textContent).toContain('64');
    expect(screen.getByRole('button', { name: 'Preview' }).matches(':disabled')).toBe(true);
    click('Remove table');
    const pending = Promise.withResolvers<Response>();
    fetchImpl.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(Response.json({ ...sample, rows: [{ amount: 999 }] }));
    click('Preview'); await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2)); click('Cancel request');
    expect(fetchImpl.mock.calls[1][1].signal.aborted).toBe(true);
    await act(async () => { pending.resolve(Response.json(sample)); });
    expect(screen.queryByText('9007199254740993')).toBeNull();
    click('Preview'); expect((await screen.findByRole('alert')).textContent).toContain('invalid connection schema');
  });

  it('does not expose file selection or recipe requests to read-only users', async () => {
    const { fetchImpl } = await open('en', false);
    expect(screen.queryByLabelText('Primary CSV')).toBeNull();
    expect(screen.queryByLabelText('Destination')).toBeNull();
    expect(fetchImpl).toHaveBeenCalledOnce();
  });

  it('follows server offsets, distinguishes nulls, and rejects unexpected recipe fields', async () => {
    const { fetchImpl, body } = await open();
    const first = { ...sample, row_count: 2, next_offset: 1 };
    fetchImpl.mockResolvedValueOnce(Response.json(first))
      .mockResolvedValueOnce(Response.json({ ...sample, row_count: 2, rows: [{ amount: null }] }))
      .mockResolvedValueOnce(Response.json(first))
      .mockResolvedValueOnce(Response.json({ source_id: 'sales', steps: [{ op: 'trim', column: 'amount', columns: 4 }] }));
    file('Primary CSV', 'amount\n9007199254740993\n'); click('Preview');
    await screen.findByText('9007199254740993'); click('Next');
    await screen.findByText('Null');
    expect(body(2).offset).toBe(1);
    click('Previous'); await screen.findByText('9007199254740993');
    expect(body(3).offset).toBe(0);
    change('Destination', 'sales'); click('Load saved steps');
    expect((await screen.findByRole('alert')).textContent).toContain('invalid connection schema');
    expect(screen.getByText('Steps (0/64)')).toBeTruthy();
  });
});
