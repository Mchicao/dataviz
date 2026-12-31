import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import type { AuthoringPermission } from '../src/authoring/permissions';
import { AuthoringCanvas } from '../src/authoring/AuthoringCanvas';
import { remoteCanvasRender, renderCanvasVisuals } from '../src/authoring/CanvasVisuals';
import type { CanvasRuntime } from '../src/authoring/AuthoringCanvas';
import { presentationFromIR, presentationToIR } from '../src/authoring/presentationBridge';
import { createVisual } from '../src/authoring/seed';
import type { PresentationSnapshot } from '../src/authoring/types';
import type { RuntimePayload } from '../src/runtime/client';
import type { LoadTotals } from '../src/visuals/base/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); vi.unstubAllGlobals(); window.localStorage.clear(); });

const seed = getHeadVersion(createAuthoringDocument());
const card = createVisual('card', 0, { id: 'kpi-sales', name: 'Ventas', title: 'Ventas' });
const snapshot: PresentationSnapshot = { ...presentationFromIR(seed.presentation_ir), visuals: [card] };
const presentationIR = presentationToIR(snapshot, seed.presentation_ir.doc_id, '', seed.presentation_ir);
const checksum = 'c'.repeat(64);
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

function runtimeBody(value: number): RuntimePayload {
  return {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ data_roles: { value: 'measure:Sales' }, kind: 'card', name: 'kpi-sales', title: 'Ventas' }] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { 'kpi-sales': { 'measure:Sales': value } } },
  };
}

interface Call { url: URL; init?: RequestInit }
type Intercept = (url: URL, init?: RequestInit) => Promise<Response> | undefined;

function service(project: string, startHead = 4, presentation = presentationIR) {
  const calls: Call[] = [];
  let head = startHead;
  let intercept: Intercept | undefined;
  const values = new Map<number, number>([[startHead, 100 * startHead]]);
  const meta = (n: number) => ({ checksum, created_at: '2026-11-10T00:00:00Z', created_by: 'synthetic', id: `${project}-v${n}`, message: `Rev ${n}`, parent_version_id: n > 1 ? `${project}-v${n - 1}` : null, version_number: n });
  const impl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    calls.push({ init, url });
    const hit = intercept?.(url, init);
    if (hit) { return hit; }
    const auth = new Headers(init?.headers).get('Authorization');
    const runtime = url.pathname.match(/^\/api\/versions\/[^/]+-v(\d+)\/runtime$/);
    if (runtime) {
      const n = Number(runtime[1]);
      const value = values.get(n) ?? 100 * n;
      return json(runtimeBody(auth === 'Bearer restricted' ? Math.round(value / 10) : value));
    }
    if (url.pathname.endsWith('/tabular-sources/uploads')) {
      return init?.method === 'DELETE' ? json({ deleted: true }) : json({ size_bytes: 9, upload_key: `${project}/csv/orders.csv` }, 201);
    }
    if (url.pathname.endsWith('/tabular-sources')) {
      return json({ base_checksum: checksum, base_version: head, max_import_bytes: 4096, sources: [{ id: 'orders', name: 'Orders', refresh_modes: ['csv_reimport'], row_count: 2, schema: [{ name: 'amount', nullable: false, physical_type: 'decimal' }] }], status: 'ready' });
    }
    if (url.pathname.endsWith('/reimport') && init?.method === 'POST') {
      head++;
      values.set(head, 9000 + head);
      return json({ replayed: false, source_rows: 2, target_rows: 2, version: { ...meta(head), is_active: true, project_id: project } }, 201);
    }
    const id = url.pathname.match(/\/authoring\/versions\/[^/]+-v(\d+)$/)?.[1];
    if (id) {
      return json({ project_id: project, schema_version: '1.0', version: { ...meta(Number(id)), interaction: seed.interaction_ir, presentation, semantic: { ...seed.model, name: `Modelo ${project}` } } });
    }
    return json({ anchor: { id: `${project}-v${head}`, version_number: head }, has_more: false, next_cursor: null, project_id: project, published_version: null, published_version_id: null, schema_version: '1.0', versions: Array.from({ length: head }, (_, i) => meta(head - i)) });
  }) as typeof fetch;
  return {
    calls,
    impl,
    uploads: () => calls.filter(({ init, url }) => init?.method === 'POST' && url.pathname.endsWith('/uploads')),
    reimports: () => calls.filter(({ init, url }) => init?.method === 'POST' && url.pathname.endsWith('/reimport')),
    runtimeReads: () => calls.filter(({ url }) => url.pathname.endsWith('/runtime')).map(({ init, url }) => ({ auth: new Headers(init?.headers).get('Authorization'), path: url.pathname })),
    setIntercept: (value: Intercept | undefined) => { intercept = value; },
  };
}

type Api = ReturnType<typeof service>;
const remoteOf = (api: Api, projectId: string, authToken = 'synthetic') => ({ authToken, endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId });
const ready = () => waitFor(() => expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio'));
const canvas = () => screen.getByRole('region', { name: 'Canvas de autoría' });
const kpiText = () => within(canvas()).getByRole('button', { name: 'Editar Ventas' }).textContent ?? '';
const kpiFigure = () => within(canvas()).queryByRole('figure');
function deferred() {
  let resolve!: (response: Response) => void;
  const promise = new Promise<Response>((_resolve) => { resolve = _resolve; });
  return { promise, resolve };
}
const ALL: readonly AuthoringPermission[] = ['consume', 'author', 'request_publish', 'revert', 'manage_connections'];

async function importCsv() {
  fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
  await screen.findByRole('option', { name: 'Orders' });
  const file = new File(['amount\n2.5\n3.25\n'], 'orders.csv', { type: 'text/csv' });
  fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [file] } });
  fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
}

describe('Studio remoto: datos autorizados del servicio en el lienzo', () => {
  it.each(['table', 'matrix'])('queries exact %s totals with the saved filters and editor session', async (kind) => {
    const data_roles: Record<string, string> = kind === 'table' ? { column: 'field:Region', column_2: 'measure:Sales' } : { row: 'field:Region', value: 'measure:Sales' };
    const visual = createVisual(kind, 0, { id: 'sales', name: 'Ventas', data_roles });
    const api = service('alpha', 4, presentationToIR({ ...snapshot, visuals: [visual] }, seed.presentation_ir.doc_id, '', seed.presentation_ir));
    const region = { kind: 'field_ref', name: 'Region' };
    const measure = { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } };
    const filters = [{ expression: region, op: 'eq', values: ['North'] }];
    const query = { filters, group_by: [region], select: [{ alias: 'Region', expression: region }, measure] };
    const payload = {
      materialization_token: 'snapshot-4',
      plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ name: 'sales', kind, data_roles, query, totals: { columns: [], rows: [0] } }] },
      results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, row_limited: ['sales'], visuals: { sales: { 'field:Region': ['North'], 'measure:Sales': [25] } } },
    };
    const pending = deferred();
    api.setIntercept((url) => {
      if (url.pathname.endsWith('/runtime')) {return Promise.resolve(json(payload));}
      if (url.pathname.endsWith('/queries')) {return pending.promise;}
      return;
    });
    const editor = (permissions: readonly AuthoringPermission[]) => <VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={permissions} remote={remoteOf(api, 'alpha', 'restricted')} />;
    const view = render(editor(ALL));
    const queries = () => api.calls.filter(({ url }) => url.pathname.endsWith('/queries'));
    await waitFor(() => expect(queries()).toHaveLength(1));
    const [{ url, init }] = queries();
    expect(url.pathname + url.search).toBe('/api/versions/alpha-v4/queries?materialization_token=snapshot-4');
    expect(new Headers(init?.headers).get('Authorization')).toBe('Bearer restricted');
    expect(JSON.parse(String(init?.body)).queries).toEqual([{ filters, group_by: [], limit: 5000, select: [measure], sort_by: [] }]);
    pending.resolve(json({ results: [{ status: 200, dataset: { has_more: false, rows: [{ Sales: 73 }] } }] }));
    await waitFor(() => expect(canvas().textContent).toContain('73'));
    expect(canvas().textContent).toContain('Mostrando las primeras 1 filas');
    view.rerender(editor(['author']));
    await waitFor(() => expect(canvas().textContent).toContain('Sin totales'));
    expect(canvas().textContent).not.toContain('73');
    expect(queries()).toHaveLength(1);
    const renewed = deferred();
    api.setIntercept((url) => url.pathname.endsWith('/queries') ? renewed.promise : undefined);
    view.rerender(editor(ALL));
    await waitFor(() => expect(queries()).toHaveLength(2));
    expect(canvas().textContent).not.toContain('73');
    renewed.resolve(json({ results: [{ status: 200, dataset: { has_more: false, rows: [{ Sales: 81 }] } }] }));
    await waitFor(() => expect(canvas().textContent).toContain('81'));
  });

  it('crear una fuente con checksum nuevo recarga el modelo y runtime mediante el transporte remoto', async () => {
    const api = service('alpha');
    const nextChecksum = 'd'.repeat(64);
    const nextMeta = { checksum: nextChecksum, created_at: '2026-11-10T00:00:01Z', created_by: 'synthetic', id: 'alpha-v5', message: 'Crear fuente', parent_version_id: 'alpha-v4', version_number: 5 };
    const semantic = { ...seed.model, entities: [...seed.model.entities, { name: 'new_orders', fields: [{ name: 'amount', data_type: 'decimal' as const }] }] };
    let created = false;
    api.setIntercept((url, init) => {
      if (url.pathname.endsWith('/preview')) {
        return Promise.resolve(json({ row_count: 2, schema: [{ name: 'amount', physical_type: 'string', nullable: true }] }));
      }
      if (url.pathname.endsWith('/create') && init?.method === 'POST') {
        created = true;
        return Promise.resolve(json({ replayed: false, source_rows: 2, target_rows: 2, version: { ...nextMeta, is_active: true, project_id: 'alpha' } }, 201));
      }
      if (!created) { return; }
      if (url.pathname.endsWith('/authoring/versions')) {
        return Promise.resolve(json({ anchor: { id: nextMeta.id, version_number: 5 }, has_more: false, next_cursor: null, project_id: 'alpha', published_version: null, published_version_id: null, schema_version: '1.0', versions: [nextMeta] }));
      }
      if (url.pathname.endsWith('/authoring/versions/alpha-v5')) {
        return Promise.resolve(json({ project_id: 'alpha', schema_version: '1.0', version: { ...nextMeta, interaction: seed.interaction_ir, presentation: presentationIR, semantic } }));
      }
      if (url.pathname.endsWith('/alpha-v5/runtime')) { return Promise.resolve(json(runtimeBody(9500))); }
      return;
    });
    const onDocumentChange = vi.fn();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
    fireEvent.click(await screen.findByText('Nueva fuente CSV'));
    fireEvent.change(screen.getByLabelText('Nombre de la fuente'), { target: { value: 'new_orders' } });
    fireEvent.change(screen.getByLabelText('Archivo CSV'), { target: { files: [new File(['amount\n2.50\n3.25\n'], 'new.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Revisar columnas' }));
    fireEvent.change(await screen.findByLabelText('Tipo: amount'), { target: { value: 'decimal' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear fuente' }));
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/9[.,]?500/));
    const canonical = onDocumentChange.mock.lastCall?.[0];
    expect(getHeadVersion(canonical).number).toBe(5);
    expect(getHeadVersion(canonical).model.entities).toContainEqual(semantic.entities.at(-1));
    expect(api.runtimeReads().some(({ path }) => path === '/api/versions/alpha-v5/runtime')).toBe(true);
    expect(api.calls.filter(({ url }) => url.pathname.endsWith('/create'))).toHaveLength(1);
  });

  it('muestra el resultado del runtime para la versión canónica exacta, nunca muestras mientras carga', async () => {
    const api = service('alpha');
    const pending = deferred();
    api.setIntercept((url) => (url.pathname.endsWith('/runtime') ? pending.promise : undefined));
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiText()).toContain('Cargando datos del servicio'));
    expect(kpiFigure()).toBeNull();
    expect(api.runtimeReads()).toEqual([{ auth: 'Bearer synthetic', path: '/api/versions/alpha-v4/runtime' }]);

    await act(async () => { pending.resolve(json(runtimeBody(400))); });
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/Ventas: .*400/));
  });

  it('un resultado filtrado por RLS se muestra tal cual, sin agregados calculados en el navegador', async () => {
    const api = service('alpha');
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha', 'restricted')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/Ventas: 40$/));
    expect(api.runtimeReads().every(({ auth }) => auth === 'Bearer restricted')).toBe(true);
  });

  it('un fallo del runtime no muestra muestras ni valores previos y se recupera solo por GET', async () => {
    const api = service('alpha');
    api.setIntercept((url) => (url.pathname.endsWith('/runtime') ? Promise.resolve(json({ error: 'SEMANTIC_RLS_UNAVAILABLE' }, 403)) : undefined));
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await screen.findByTestId('remote-runtime-error');
    expect(kpiText()).toContain('Datos del servicio no disponibles');
    expect(kpiFigure()).toBeNull();

    api.setIntercept(undefined);
    fireEvent.click(screen.getByRole('button', { name: 'Reintentar datos' }));
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    expect(screen.queryByTestId('remote-runtime-error')).toBeNull();
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(0);
  });

  it('una respuesta tardía de la sesión anterior (otro token) no llega al lienzo restringido', async () => {
    const api = service('alpha');
    const late = deferred();
    const authOf = (init?: RequestInit) => new Headers(init?.headers).get('Authorization');
    api.setIntercept((url, init) => (url.pathname.endsWith('/runtime') && authOf(init) === 'Bearer synthetic' ? late.promise : undefined));
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(api.runtimeReads()).toHaveLength(1));

    view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha', 'restricted')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/Ventas: 40$/));
    await act(async () => { late.resolve(json(runtimeBody(999_999))); });
    expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/Ventas: 40$/);
    expect(api.calls.find(({ url }) => url.pathname.endsWith('/runtime'))?.init?.signal?.aborted).toBe(true);
  });

  it('una respuesta tardía del proyecto anterior no llega al lienzo del proyecto actual', async () => {
    const apiA = service('alpha');
    const apiB = service('beta', 7);
    const lateA = deferred();
    apiA.setIntercept((url) => (url.pathname.endsWith('/runtime') ? lateA.promise : undefined));
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(apiA, 'alpha')} />);
    await ready();
    await waitFor(() => expect(apiA.runtimeReads()).toHaveLength(1));

    view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(apiB, 'beta')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/700/));
    await act(async () => { lateA.resolve(json(runtimeBody(123_456))); });
    expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/700/);
    expect(document.body.textContent).not.toMatch(/123/);
  });

  it('una versión histórica pide su propio runtime y no reutiliza los datos del head', async () => {
    const api = service('alpha');
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    fireEvent.click(screen.getByRole('button', { name: /Versiones/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Ver versión 2' }));
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/Ventas: 200$/));
    expect(api.runtimeReads().map(({ path }) => path)).toContain('/api/versions/alpha-v2/runtime');
  });
});

describe('Studio remoto: conexiones de datos', () => {
  it('discovers and imports with the live session token when no static bearer is provided', async () => {
    const api = service('alpha');
    let token = 'session-first';
    const getAccessToken = vi.fn(async () => token);
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL}
      remote={{ endpoint: 'https://synthetic.test', projectId: 'alpha', fetchImpl: api.impl, getAccessToken }} />);
    await ready();
    fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
    await screen.findByRole('option', { name: 'Orders' });
    const discovery = api.calls.find(({ url }) => url.pathname.endsWith('/tabular-sources'));
    expect(new Headers(discovery?.init?.headers).get('Authorization')).toBe('Bearer session-first');
    token = 'session-refreshed';
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2.5\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await waitFor(() => expect(api.reimports()).toHaveLength(1));
    expect(new Headers(api.reimports()[0].init?.headers).get('Authorization')).toBe('Bearer session-refreshed');
    expect(api.calls.filter(({ url }) => url.pathname.includes('/tabular-sources')).every(({ init }) => new Headers(init?.headers).has('Authorization'))).toBe(true);
  });

  it('reimporta, relee el head canónico y el runtime de la nueva versión y muestra los valores importados', async () => {
    const api = service('alpha');
    vi.stubGlobal('fetch', api.impl);
    const onDocumentChange = vi.fn();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));

    await importCsv();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/9[.,]?005/));
    expect(api.reimports()).toHaveLength(1);
    expect(new Headers(api.reimports()[0].init?.headers).get('Authorization')).toBe('Bearer synthetic');
    expect(api.runtimeReads().map(({ path }) => path)).toContain('/api/versions/alpha-v5/runtime');
    expect(api.calls.some(({ init, url }) => init?.method !== 'POST' && url.pathname.endsWith('/authoring/versions/alpha-v5'))).toBe(true);
    expect(onDocumentChange).toHaveBeenCalledOnce();
    expect(getHeadVersion(onDocumentChange.mock.calls[0][0]).number).toBe(5);
    expect(screen.getByRole('button', { name: /Solicitar publicación v5/ })).toBeTruthy();
  });

  it('si la relectura canónica falla tras importar, bloquea sin datos viejos y recarga solo por GET', async () => {
    const api = service('alpha');
    vi.stubGlobal('fetch', api.impl);
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    api.setIntercept((url, init) => (init?.method !== 'POST' && url.pathname.includes('/authoring/versions') ? Promise.resolve(json({ error: 'READBACK_UNAVAILABLE' }, 503)) : undefined));

    await importCsv();
    await waitFor(() => expect(screen.getByTestId('remote-save-state').textContent).toContain('Error del servicio'));
    await expect(screen.findByText(/El borrador se guardó, pero no se pudo recargar/)).resolves.toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Reintentar sincronización' })).toBeNull();
    expect(api.reimports()).toHaveLength(1);

    api.setIntercept(undefined);
    fireEvent.click(within(screen.getByTestId('remote-error-banner')).getByRole('button', { name: 'Recargar desde el servicio' }));
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/9[.,]?005/));
    expect(api.reimports()).toHaveLength(1);
    expect(api.uploads()).toHaveLength(1);
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(2);
  });

  it('un replay idempotente que devuelve la versión vigente vuelve a pedir el runtime de esa versión', async () => {
    const api = service('alpha');
    vi.stubGlobal('fetch', api.impl);
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={ALL} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    api.setIntercept((url, init) => (init?.method === 'POST' && url.pathname.endsWith('/reimport')
      ? Promise.resolve(json({ replayed: true, version: { checksum, created_at: '2026-11-10T00:00:00Z', id: 'alpha-v4', is_active: true, project_id: 'alpha', version_number: 4 } }, 200))
      : undefined));

    await importCsv();
    await waitFor(() => expect(api.runtimeReads().filter(({ path }) => path === '/api/versions/alpha-v4/runtime')).toHaveLength(2));
    await waitFor(() => expect(kpiFigure()?.getAttribute('aria-label')).toMatch(/400/));
    expect(api.reimports()).toHaveLength(1);
  });

  it('respeta permisos: sin manage_connections no abre; sin author no permite importar', async () => {
    const api = service('alpha');
    vi.stubGlobal('fetch', api.impl);
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume', 'author']} remote={remoteOf(api, 'alpha')} />);
    await ready();
    expect((screen.getByRole('button', { name: 'Conexiones' }) as HTMLButtonElement).disabled).toBe(true);
    view.unmount();

    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume', 'manage_connections']} remote={remoteOf(api, 'alpha')} />);
    await ready();
    fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
    await screen.findByRole('option', { name: 'Orders' });
    expect((screen.getByRole('button', { name: 'Reimportar CSV' }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText('Necesitas permiso de edición para actualizar los datos.')).toBeTruthy();
    expect(api.reimports()).toHaveLength(0);
  });

  it('conserva el callback del host para proyectos locales', () => {
    const onManageConnections = vi.fn();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onManageConnections={onManageConnections} permissions={ALL} />);
    fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
    expect(onManageConnections).toHaveBeenCalledOnce();
    expect(screen.queryByRole('region', { name: 'Conexiones de datos' })).toBeNull();
  });
});

describe('remoteCanvasRender: identidad estable y datos nunca obsoletos', () => {
  it('discards late totals when the saved field changes even if the first rows were reused', async () => {
    const first = { 'field:Region': ['North'], 'measure:Sales': [10], 'measure:Orders': [4] };
    const pending = deferred();
    const loadTotals = vi.fn<LoadTotals>(async ([spec]) => {
      if (spec.data_roles?.column_2 === 'measure:Sales') {
        await pending.promise;
        return [{ 'measure:Sales': [918] }];
      }
      return [{ 'measure:Orders': [42] }];
    });
    const draw = (name: string) => {
      const data_roles = { column: 'field:Region', column_2: `measure:${name}` };
      const visual = createVisual('table', 0, { id: 'sales', data_roles });
      const region = { kind: 'field_ref', name: 'Region' };
      const query = { group_by: [region], select: [{ alias: 'Region', expression: region }, { alias: name, expression: { kind: 'measure_ref', name } }] };
      const spec = { data_roles, kind: 'table', name: 'sales', query, totals: { columns: [], rows: [0] } };
      const runtime: CanvasRuntime = { baseline: [visual], status: 'ready', loadTotals, payload: {
        plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [spec] },
        results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { sales: first } },
      } };
      return <>{renderCanvasVisuals({ presentation: { ...snapshot, visuals: [visual] }, model: seed.model, runtime })}</>;
    };
    const view = render(draw('Sales'));
    await waitFor(() => expect(loadTotals).toHaveBeenCalledOnce());
    view.rerender(draw('Orders'));
    await waitFor(() => expect(screen.getByText('42')).toBeTruthy());
    expect(loadTotals.mock.calls[0][1].aborted).toBe(true);
    await act(async () => pending.resolve(json({})));
    expect(screen.queryByText('918')).toBeNull();
    expect(screen.getByText('42')).toBeTruthy();
  });

  const payload = runtimeBody(400);
  const ready = (baseline = [card], modelChanged = false): CanvasRuntime => ({ baseline, modelChanged, payload, status: 'ready' });
  const at = (visuals: PresentationSnapshot['visuals']) => ({ ...snapshot, visuals });

  it('mapea por visual.id aunque el nombre de presentación difiera y usa los roles canónicos', () => {
    const out = remoteCanvasRender(at([{ ...card, geometry: { ...card.geometry, x: card.geometry.x + 40 }, name: 'Otro nombre', title: 'Título nuevo' }]), seed.model, ready());
    expect(out.states).toEqual(['ready']);
    expect(out.plan.visuals[0].data_roles).toEqual({ value: 'measure:Sales' });
    expect(out.results['Otro nombre']).toEqual({ 'measure:Sales': 400 });
  });

  it('un binding cambiado, un visual nuevo o un cambio de modelo no reutilizan datos', () => {
    const rebound = { ...card, data_roles: { value: 'measure:Orders' } };
    const added = createVisual('card', 1, { id: 'nuevo' });
    expect(remoteCanvasRender(at([rebound, added]), seed.model, ready()).states).toEqual(['pending-change', 'no-data']);
    expect(remoteCanvasRender(at([card]), seed.model, ready([card], true)).states).toEqual(['pending-change']);
    expect(remoteCanvasRender(at([card]), seed.model, { status: 'loading' }).plan.visuals).toHaveLength(0);
  });
});

describe('imported decorations in the editor', () => {
  it('fits inert navigation and labels without displacing the next note or slicer', async () => {
    const nav = createVisual('custom_visual', 0, { data_roles: {}, id: 'nav', title: 'Detail' });
    const label = createVisual('custom_visual', 1, { data_roles: {}, id: 'label', title: 'Summary' });
    const slicer = createVisual('slicer', 2, { data_roles: { filter_target: 'field:Region' }, id: 'filter', title: 'Region' });
    const visuals = [nav, label, card, slicer];
    const ir = presentationToIR({ ...snapshot, visuals }, 'pbi');
    ir.metadata = { pbi_backgrounds: true };
    ir.pages[0].visuals[0].properties.display_style = { font_size_pt: 18, text_align: 'left', bold: false };
    ir.pages[0].visuals[2].style.primary_color = '#111827';
    const presentation = presentationFromIR(ir);
    const payload: RuntimePayload = {
      plan: {
        schema_version: RENDER_PLAN_SCHEMA_VERSION, metadata: { origin: 'power_bi', pbi_backgrounds: true },
        interactions: [{ kind: 'page_navigation', name: 'open', source: 'nav', target: 'detail' }],
        visuals: visuals.map(({ id, kind, title, data_roles }) => ({ data_roles, kind, name: id, page: 'detail', title })),
      },
      results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
        [card.id]: { status: 'data_unavailable', reason: 'query_unavailable' }, filter: { 'field:Region': ['East'] },
      } },
    };
    const { container } = render(<AuthoringCanvas canEdit model={seed.model} onAdd={vi.fn()} onDeselect={vi.fn()}
      onMove={vi.fn()} onResize={vi.fn()} onSelect={vi.fn()} onVisualContextMenu={vi.fn()} onZoomChange={vi.fn()}
      presentation={presentation} proposalPreview={false} runtime={{ baseline: presentation.visuals, payload, status: 'ready' }}
      selectedId={null} viewportRef={React.createRef<HTMLDivElement>()} zoom={100} />);
    await waitFor(() => expect(container.querySelector('[data-action-kind="page"][inert] > span')?.textContent).toBe('Detail'));
    const style = container.querySelector<HTMLElement>('#dv-visual-nav')!.style;
    expect(style.getPropertyValue('--pbi-size')).toBe('18pt');
    expect(style.getPropertyValue('--pbi-align')).toBe('left');
    expect(container.querySelector('.dv-text-box')?.textContent).toBe('Summary');
    expect(container.querySelector<HTMLElement>('#dv-visual-kpi-sales')!.style.getPropertyValue('--dv-accent')).toBe('');
    expect(container.querySelector('.dv-visual-data-unavailable strong + span')?.textContent).toContain('consulta original');
    expect(container.querySelector('[data-visual-kind="slicer"] .dv-slicer')).toBeTruthy();
  });

  it('shows neither an error nor an internal type name for shapes, and keeps button labels', async () => {
    const decorations = ['basicShape', 'Drill through to Detail'].map((title, index) =>
      createVisual('custom_visual', index, { data_roles: {}, id: `decoration-${index}`, name: title, title }));
    const payload: RuntimePayload = {
      plan: {
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        visuals: decorations.map(({ id, title }) => ({ data_roles: {}, kind: 'custom_visual', name: id, title })),
      },
      results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { 'decoration-0': {}, 'decoration-1': {} } },
    };
    const { container } = render(<AuthoringCanvas canEdit model={seed.model} onAdd={vi.fn()} onDeselect={vi.fn()}
      onMove={vi.fn()} onResize={vi.fn()} onSelect={vi.fn()} onVisualContextMenu={vi.fn()} onZoomChange={vi.fn()}
      presentation={{ ...snapshot, visuals: decorations }} proposalPreview={false}
      runtime={{ baseline: decorations, modelChanged: false, payload, status: 'ready' }} selectedId={null}
      viewportRef={React.createRef<HTMLDivElement>()} zoom={100} />);
    await waitFor(() => { expect(container.querySelectorAll('[data-data-state="decorative"]')).toHaveLength(2); });
    expect(screen.queryByRole('alert')).toBeNull();
    const text = [...container.querySelectorAll('[data-data-state="decorative"]')].map((node) => node.textContent);
    expect(text).toEqual(['', 'Drill through to Detail']);
  });
});

describe('AuthoringCanvas analysis preview', () => {
  const questions = createVisual('qna', 0, { id: 'ask', name: 'Preguntas', title: 'Preguntas' });
  const query = { filters: [], from_datasource: 'sales' } as unknown as NonNullable<RuntimePayload['plan']['visuals'][number]['query']>;
  const payload: RuntimePayload = {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ data_roles: {}, kind: 'qna', name: 'ask', query, title: 'Preguntas' }] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  };
  const renderQuestions = (analyze: ReturnType<typeof vi.fn>, selectedId: string | null = null) => {
    const handleMove = vi.fn();
    const handleSelect = vi.fn();
    render(<AuthoringCanvas analyze={analyze} canEdit model={seed.model} onAdd={vi.fn()} onDeselect={vi.fn()}
      onMove={handleMove} onResize={vi.fn()} onSelect={handleSelect} onVisualContextMenu={vi.fn()} onZoomChange={vi.fn()}
      presentation={{ ...snapshot, visuals: [questions] }} proposalPreview={false}
      runtime={{ baseline: [questions], modelChanged: false, payload, status: 'ready' }} selectedId={selectedId}
      viewportRef={React.createRef<HTMLDivElement>()} zoom={100} />);
    return { onMove: handleMove, onSelect: handleSelect };
  };

  it('lets a selected visual take typing and drags inside its controls without moving the frame', async () => {
    const handlers = renderQuestions(vi.fn(), questions.id);
    const input = await screen.findByLabelText('Pregunta sobre el informe');
    expect(fireEvent.keyDown(input, { key: ' ' })).toBe(true);
    expect(handlers.onSelect).not.toHaveBeenCalled();
    fireEvent.pointerDown(input, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 80, clientY: 40, pointerId: 1 });
    fireEvent.pointerUp(window, { clientX: 80, clientY: 40, pointerId: 1 });
    expect(handlers.onMove).not.toHaveBeenCalled();
  });

  it('keeps question state so a submitted question reaches the analysis service', async () => {
    const analyze = vi.fn(async () => ({ result: { status: 'unrecognized', suggestions: [] } }));
    renderQuestions(analyze);
    fireEvent.change(await screen.findByLabelText('Pregunta sobre el informe'), { target: { value: 'ventas por región' } });
    fireEvent.click(screen.getByRole('button', { name: 'Preguntar' }));
    await waitFor(() => expect(analyze).toHaveBeenCalledOnce());
    expect(analyze.mock.calls[0][0]).toMatchObject({ datasource: 'sales', operation: 'ask', question: 'ventas por región' });
    await expect(screen.findByText('No reconocí la pregunta. Prueba con una métrica:')).resolves.toBeTruthy();
  });
});
