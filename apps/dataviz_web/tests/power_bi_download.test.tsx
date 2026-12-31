import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AuthController } from '../src/auth/controller';
import ProjectPage from '../src/saas/ProjectPage';

vi.mock(import('../src/authoring/AuthoringEntry'), () => ({ default: () => <p>editor</p> }));

const POWER_BI = '/versions/v2/power-bi';
const reply = (body: unknown, status = 200): Response => Response.json(body, { status });
const summary = {
  file_name: 'Sales.zip', media_type: 'application/zip', api_path: `/api/projects/project${POWER_BI}/file`, next_step: 'Unzip it.',
  notices: [{ code: 'POWER_BI_EXPORT_NOTE', message: 'Not exported to Power BI: 2 filters (Sales).', params: { kind: 'filter', count: 2, names: ['Sales'], more: 0 } }],
};

function service(routes: Record<string, (() => Response)[]> = {}, permissions = ['author'], locale: 'en' | 'es' = 'en') {
  const calls: string[] = [];
  const defaults: Record<string, () => Response> = {
    '/access': () => reply({ schema_version: '1.0', project_id: 'project', permissions, principal: { id: 'p', tenant_id: 't', organization_id: 'o' } }),
    '/authoring/versions?limit=1': () => reply({ anchor: { id: 'v2', version_number: 2 } }),
    [POWER_BI]: () => reply(summary),
    [`${POWER_BI}/file`]: () => new Response('PK-content', { headers: { 'content-type': 'application/zip' } }),
  };
  const fetchImpl = async (input: RequestInfo | URL) => {
    const path = String(input).replace('https://api.test/api/projects/project', '');
    calls.push(path);
    return (routes[path]?.shift() ?? defaults[path] ?? (() => reply({ error: 'UNEXPECTED' }, 500)))();
  };
  const controller = { fetch: fetchImpl, getAccessToken: async () => 'token' } as unknown as AuthController;
  render(<ProjectPage api={{} as never} controller={controller} apiBase="https://api.test" projectId="project" review={false} locale={locale} epoch={1} />);
  return calls;
}

const open = async (name = 'Download for Power BI') => { fireEvent.click(await screen.findByRole('button', { name })); };

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('Power BI download', () => {
  it('shows what changes and the refresh step, then saves the file of the current draft', async () => {
    const saved: string[] = [];
    const made = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:file');
    vi.spyOn(URL, 'revokeObjectURL').mockReturnValue();
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function click(this: HTMLAnchorElement) { saved.push(this.download); });
    const calls = service();
    await open();
    await expect(screen.findByText(/press Refresh to load the data/)).resolves.toBeTruthy();
    expect(within(screen.getByRole('dialog', { name: 'Download for Power BI' })).getByRole('status').textContent).toBe('Sales.zip');
    expect(screen.getByRole('region', { name: 'Different in Power BI' }).textContent).toContain('2 filters (Sales)');
    expect(calls).not.toContain(`${POWER_BI}/file`);
    fireEvent.click(screen.getByRole('button', { name: 'Download' }));
    await waitFor(() => expect(saved).toEqual(['Sales.zip']));
    expect((made.mock.calls[0][0] as Blob).size).toBe(10);
    expect(calls.filter((path) => path === `${POWER_BI}/file`)).toHaveLength(1);
  });

  it('explains a refusal in Spanish without offering a retry', async () => {
    service({ [POWER_BI]: [() => reply({ error: 'POWER_BI_EXPORT_ROW_SECURITY', detail: 'English reason.' }, 409)] }, ['author'], 'es');
    await open('Descargar para Power BI');
    expect((await screen.findByRole('alert')).textContent).toBe('Este dashboard limita las filas que ve cada persona. El archivo llevaría todas las filas, así que no se puede descargar.');
    expect(screen.queryByRole('button', { name: 'Reintentar' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Descargar' })).toBeNull();
  });

  it('gives the refresh step in Spanish', async () => {
    service({}, ['author'], 'es');
    await open('Descargar para Power BI');
    await expect(screen.findByText(/En Power BI Desktop, pulsa Actualizar para cargar los datos\./)).resolves.toBeTruthy();
    expect(screen.getByText('Filtros omitidos: 2 (Sales).')).toBeTruthy();
    expect(screen.queryByText(/2 filters/)).toBeNull();
    expect(screen.queryByText('Detalle del servicio, en inglés')).toBeNull();
  });

  it.each([
    ['unreadable', 'Gráficos con ajustes que no se pudieron leer; sus números pueden cambiar'],
    ['hidden_sort', 'Gráficos que pierden el orden por un campo que no muestran'],
    ['relationship', 'Relaciones omitidas o incompletas que pueden cambiar los totales'],
    ['interaction_bookmark', 'Páginas sin botones de marcadores'],
    ['interaction_selection', 'Páginas sin acciones de selección'],
    ['interaction_tooltip', 'Páginas sin acciones de información emergente'],
    ['inline_text', 'Textos que pierden valores calculados'],
  ])('tells the %s change in Spanish', async (kind, label) => {
    const notices = [{ code: 'POWER_BI_EXPORT_NOTE', message: 'English.', params: { kind, count: 1, names: ['Ventas'], more: 0 } }];
    service({ [POWER_BI]: [() => reply({ ...summary, notices })] }, ['author'], 'es');
    await open('Descargar para Power BI');
    await expect(screen.findByText(`${label}: 1 (Ventas).`)).resolves.toBeTruthy();
    expect(screen.queryByText('English.')).toBeNull();
  });

  it('keeps unknown service details separate from translated notices', async () => {
    const notices = [
      { ...summary.notices[0], params: { kind: 'formula_blank', count: 10, names: ['Margen'], more: 9 } },
      { code: 'POWER_BI_EXPORT_NOTE', message: 'New change.', params: { kind: 'future' } },
    ];
    service({ [POWER_BI]: [() => reply({ ...summary, notices })] }, ['author'], 'es');
    await open('Descargar para Power BI');
    await expect(screen.findByText('Campos calculados con parte de la fórmula en blanco: 10 (Margen y 9 más).')).resolves.toBeTruthy();
    expect(screen.getByText('New change.').closest('details')).toBeTruthy();
  });

  it('names the tables without data and retries when the service is busy', async () => {
    service({ [POWER_BI]: [
      () => reply({ error: 'POWER_BI_EXPORT_BUSY', detail: 'Busy.' }, 429),
      () => reply({ error: 'POWER_BI_EXPORT_DATA_NOT_LOADED', detail: 'Load the data of these tables first: people.' }, 409),
    ] });
    await open();
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    await expect(screen.findByText('Load the data of these tables first: people.')).resolves.toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('names the calculation that cannot be exported', async () => {
    const detail = 'The dashboard uses a calculation or feature that cannot be exported to Power BI: column T.c.';
    service({ [POWER_BI]: [() => reply({ error: 'POWER_BI_EXPORT_UNSUPPORTED', detail }, 409)] }, ['author'], 'es');
    await open('Descargar para Power BI');
    await expect(screen.findByText(detail)).resolves.toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Reintentar' })).toBeNull();
  });

  it('is only for people who can edit the project', async () => {
    service({}, ['read']);
    await screen.findByText(/You cannot edit this project/);
    expect(screen.queryByRole('button', { name: 'Download for Power BI' })).toBeNull();
  });
});
