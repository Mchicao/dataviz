import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AuthoringEntry from '../src/authoring/AuthoringEntry';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { RemoteHistory } from '../src/authoring/remoteHistory';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); window.localStorage.removeItem('dataviz-demo-lang'); });

const seed = getHeadVersion(createAuthoringDocument());
const checksum = 'a'.repeat(64);
function metadata(number: number) {
  return { checksum, created_at: '2026-11-01T00:00:00Z', created_by: 'synthetic', id: `v${number}`, message: `Revision ${number}`, parent_version_id: number > 1 ? `v${number - 1}` : null, version_number: number };
}
function detail(number: number) {
  return { ...metadata(number), interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: { ...seed.model, name: `Canonical ${number}`, metrics: number === 1 ? [...seed.model.metrics, { expression: { kind: 'literal', value: 7 }, name: 'HistoricalOnly' }] : seed.model.metrics } };
}
function response(body: unknown, status = 200) { return new Response(JSON.stringify(body), { status }); }
function service() {
  const calls: { url: URL; init?: RequestInit }[] = [];
  let head = 1000;
  let published: number | null = 1;
  let unavailable = '';
  let intercept: ((url: URL) => Promise<Response> | undefined) | undefined;
  const impl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    calls.push({ init, url });
    const intercepted = intercept?.(url);
    if (intercepted) { return intercepted; }
    if (url.pathname.endsWith('/drafts') || url.pathname.endsWith('/rollback')) {
      head++;
      return response({ ...metadata(head), is_active: true, project_id: 'project' }, 201);
    }
    if (/^\/api\/versions\/v\d+\/runtime$/.test(url.pathname)) { return response({ plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } }); }
    if (!url.pathname.includes('/authoring/versions')) { return response({ error: 'LEGACY_READ_FORBIDDEN' }, 500); }
    if (unavailable && url.pathname.endsWith(unavailable)) { return response({ error: 'AUTHORING_VERSION_INVALID' }, 409); }
    const id = url.pathname.match(/\/versions\/v(\d+)$/)?.[1];
    if (id) { return response({ project_id: url.pathname.split('/')[3], schema_version: '1.0', version: detail(Number(id)) }); }
    const cursor = url.searchParams.get('cursor');
    const [anchor, before] = cursor ? cursor.split(':').map(Number) : [head, head + 1];
    const versions = Array.from({ length: Math.min(50, before - 1) }, (_, i) => metadata(before - i - 1));
    const last = versions.at(-1)?.version_number ?? 1;
    return response({ anchor: { id: `v${anchor}`, version_number: anchor }, has_more: last > 1, next_cursor: last > 1 ? `${anchor}:${last}` : null, project_id: url.pathname.split('/')[3], published_version: published, published_version_id: published ? `v${published}` : null, schema_version: '1.0', versions });
  }) as typeof fetch;
  return { calls, impl, setHead: (value: number) => { head = value; }, setPublished: (value: number | null) => { published = value; }, fail: (value: string) => { unavailable = value; }, intercept: (value: typeof intercept) => { intercept = value; } };
}
function mount(api: ReturnType<typeof service>, projectId = 'project', authToken = 'synthetic') {
  return render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ authToken, endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId }} />);
}
const authoringCalls = (api: ReturnType<typeof service>) => api.calls.filter(({ url }) => url.pathname.includes('/authoring/'));
const runtimeReads = (api: ReturnType<typeof service>) => api.calls.filter(({ url }) => url.pathname.endsWith('/runtime')).map(({ url }) => url.pathname);
async function ready() { await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy()); }
async function history() {
  fireEvent.click(screen.getByRole('button', { name: /Versiones/ }));
  await screen.findByRole('heading', { name: 'Historial del proyecto' });
}

describe('bounded remote authoring history', () => {
it.each([502, 503])('explains a non-JSON HTTP %s history error without the status', async (status) => {
  const failing = () => new RemoteHistory(async () => new Response('<html>Unavailable</html>', { status }), 'project', () => true);
  await expect(failing().bootstrap()).rejects.toThrow(/historial|history/);
  await expect(failing().bootstrap()).rejects.not.toThrow(/HTTP|Unavailable/);
});

it.each([
  [403, 'ACCESS_DENIED', 'No tienes permiso para hacer esto'],
  [401, 'OIDC_TOKEN_INVALID', 'Inicia sesión de nuevo'],
  [409, 'AUTHORING_VERSION_INVALID', 'no se puede mostrar'],
  [503, 'AUTHORING_READ_UNAVAILABLE', 'Reintenta en unos minutos'],
])('names the cause of an HTTP %s history read instead of its code', async (status, code, text) => {
  const client = new RemoteHistory(async () => response({ error: code }, status), 'project', () => true);
  const failure = await client.bootstrap().catch((error: unknown) => error as Error);
  expect(failure.message).toContain(text);
  expect(failure.message).not.toMatch(/HTTP|[A-Z_]{4,}/);
});

it('waits for a verified project, retries a failed read and reuses the loaded head for editing', async () => {
  const api = service();
  api.fail('v1000');
  render(<AuthoringEntry remote={{ endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId: 'project' }} />);
  expect((await screen.findByRole('alert')).textContent).toContain('no se puede mostrar');
  expect(screen.queryByRole('alert')?.textContent).not.toContain('AUTHORING_VERSION_INVALID');
  expect(screen.queryByTestId('authoring-editor-root')).toBeNull();
  expect(runtimeReads(api)).toEqual([]);
  api.fail('');
  fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' }));
  await ready();
  expect(authoringCalls(api)).toHaveLength(4);
  fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
  await screen.findByText(/Versión de trabajo v1001/);
  const posts = authoringCalls(api).filter(({ init }) => init?.method === 'POST');
  expect(posts).toHaveLength(1);
  expect(JSON.parse(String(posts[0].init?.body))).toMatchObject({ base_checksum: checksum, base_version: 1000 });
});

it('bootstraps 1000 revisions with one metadata page and only the exact head; published detail is loaded on comparison intent', async () => {
  const api = service();
  mount(api);
  await ready();
  expect(authoringCalls(api).map(({ url }) => url.pathname + url.search)).toEqual(['/api/projects/project/authoring/versions?limit=50', '/api/projects/project/authoring/versions/v1000']);
  await waitFor(() => expect(runtimeReads(api)).toEqual(['/api/versions/v1000/runtime']));
  expect(screen.getByText(/Versión de trabajo v1000/)).toBeTruthy();
  await history();
  expect(screen.getByText('50 versiones cargadas')).toBeTruthy();
  expect(screen.queryByText(/0 visuales · 0 métricas/)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: /Cambios/ }));
  await waitFor(() => expect(authoringCalls(api).at(-1)?.url.pathname).toBe('/api/projects/project/authoring/versions/v1'));
  await waitFor(() => expect(screen.getByText('HistoricalOnly')).toBeTruthy());
  expect(screen.getByText('Versión publicada: v1')).toBeTruthy();
});

it('traverses every anchored page without omissions after a new head and updates publication independently', async () => {
  const api = service();
  const client = new RemoteHistory((path) => api.impl(`https://synthetic.test${path}`), 'project', () => true);
  const head = await client.bootstrap();
  api.setHead(1001);
  api.setPublished(1001);
  for (let page = 2; page <= 20; page++) {
    await client.more();
  }
  expect(client.snapshot().page?.versions.map((row) => row.id)).toEqual(Array.from({ length: 1000 }, (_, i) => `v${1000 - i}`));
  expect(client.snapshot().page).toMatchObject({ anchor: { id: 'v1000', version_number: 1000 }, has_more: false, next_cursor: null, published_version: 1001, published_version_id: 'v1001' });
  expect(head.version_number).toBe(1000);
  expect(client.snapshot().details.size).toBe(1);
  expect(api.calls.filter(({ url }) => url.searchParams.has('cursor')).every(({ url }) => url.searchParams.get('cursor')?.startsWith('1000:'))).toBe(true);
});

it.each(['v999', 'versions'])('keeps the working head on failed %s reads and supports an explicit retry', async (failed) => {
  const api = service();
  mount(api);
  await ready();
  await history();
  api.fail(failed);
  fireEvent.click(screen.getByRole('button', { name: failed === 'versions' ? 'Cargar más versiones' : 'Ver versión 999' }));
  await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('no se puede mostrar'));
  expect(screen.getByText(/Versión de trabajo v1000/)).toBeTruthy();
  expect(api.calls.some(({ init }) => init?.method === 'POST')).toBe(false);
  api.fail('');
  fireEvent.click(screen.getByRole('button', { name: 'Reintentar historial' }));
  await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
});

it('loads a historical canonical preview lazily and restores against the exact current CAS base', async () => {
  const api = service();
  mount(api);
  await ready();
  await history();
  expect(authoringCalls(api)).toHaveLength(2);
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  await waitFor(() => expect(screen.getByText('Vista previa de v999')).toBeTruthy());
  expect(authoringCalls(api).at(-1)?.url.pathname).toBe('/api/projects/project/authoring/versions/v999');
  await waitFor(() => expect(runtimeReads(api)).toContain('/api/versions/v999/runtime'));
  expect(screen.getByText(/Versión de trabajo v1000/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Restaurar versión 999' }));
  await ready();
  const posts = api.calls.filter(({ init }) => init?.method === 'POST');
  expect(posts).toHaveLength(1);
  expect(JSON.parse(String(posts[0].init?.body))).toEqual({ base_checksum: checksum, base_version: 1000, message: 'Restaurar v999', target_version: 999 });
  expect(screen.getByText(/Versión de trabajo v1001/)).toBeTruthy();
});

it('never edits the current head from an empty historical canvas', async () => {
  const api = service();
  mount(api);
  await ready();
  await history();
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  await screen.findByText('Vista previa de v999');
  const add = screen.queryByRole('button', { name: 'Agregar un KPI' });
  if (add) { fireEvent.click(add); }
  fireEvent.click(screen.getByRole('button', { name: 'KPI', exact: true }));
  expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(0);
});

it('uses only GET recovery after a successful POST with an unreadable body', async () => {
  const api = service();
  api.intercept((url) => {
    if (!url.pathname.endsWith('/drafts')) { return; }
    api.setHead(1001);
    return Promise.resolve(new Response('truncated json', { status: 201 }));
  });
  mount(api);
  await ready();
  fireEvent.click(screen.getByRole('button', { name: 'KPI', exact: true }));
  await screen.findByText('Error del servicio');
  expect(screen.queryByRole('button', { name: 'Reintentar sincronización' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' }));
  await ready();
  expect(screen.getByText(/Versión de trabajo v1001/)).toBeTruthy();
  expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(1);
});

it('does not restore a cached comparison that fails the selected metadata checksum', async () => {
  const api = service();
  api.setPublished(999);
  api.intercept((url) => url.pathname.endsWith('/v999') ? Promise.resolve(response({
    project_id: 'project', schema_version: '1.0', version: { ...detail(999), checksum: 'b'.repeat(64) },
  })) : undefined);
  mount(api);
  await ready();
  fireEvent.click(screen.getByRole('button', { name: /Cambios/ }));
  await waitFor(() => expect(screen.queryByText('Cargando comparación…')).toBeNull());
  await history();
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('El detalle no coincide'));
  expect(screen.queryByText('Vista previa de v999')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Restaurar versión 999' })).toBeNull();
  expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(0);
});

it('navigates every historical page without offering head page edits', async () => {
  const api = service();
  const version = detail(999);
  const page = version.presentation.pages[0];
  api.intercept((url) => url.pathname.endsWith('/v999') ? Promise.resolve(response({
    project_id: 'project', schema_version: '1.0', version: { ...version, presentation: {
      ...version.presentation, pages: [
        { ...page, page_id: 'old-first', name: 'Old first', display_name: 'Old first', visuals: [] },
        { ...page, page_id: 'old-second', name: 'Old second', display_name: 'Old second', visuals: [] },
      ],
    } },
  })) : undefined);
  mount(api);
  await ready();
  await history();
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  await screen.findByText('Vista previa de v999');
  const tab = screen.getByRole('tab', { name: 'Old second' });
  fireEvent.click(tab);
  expect(tab.getAttribute('aria-selected')).toBe('true');
  expect(screen.getByRole('tab', { name: 'Old first' }).getAttribute('aria-selected')).toBe('false');
  fireEvent.contextMenu(tab);
  fireEvent.doubleClick(tab);
  expect(screen.queryByRole('menu')).toBeNull();
  expect(screen.queryByRole('textbox', { name: 'Nombre de la página' })).toBeNull();
  expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(0);
});

it.each(['checksum', 'version_number'] as const)('checks each pending detail caller’s %s constraint', async (constraint) => {
  const api = service();
  let release!: (value: Response) => void;
  api.intercept((url) => url.pathname.endsWith('/v999') ? new Promise((resolve) => { release = resolve; }) : undefined);
  const client = new RemoteHistory((path) => api.impl(`https://synthetic.test${path}`), 'project', () => true);
  await client.bootstrap();
  const comparison = client.detail({ id: 'v999', version_number: 999 });
  const selected = client.inspect({ ...metadata(999), ...(constraint === 'version_number' ? { version_number: 998 } : { checksum: 'b'.repeat(64) }) });
  release(response({ project_id: 'project', schema_version: '1.0', version: detail(999) }));
  await Promise.all([comparison, selected]);
  expect(client.snapshot().error).toContain('El detalle no coincide');
  expect(client.snapshot().retry).not.toBeNull();
  expect(api.calls.filter(({ url }) => url.pathname.endsWith('/v999'))).toHaveLength(1);
});

it.each(['missing', 'semantic', 'presentation', 'interaction', 'checksum', 'identity', 'project'] as const)('does not offer restoration for a %s detail and retries without a mutation', async (failure) => {
  const api = service();
  mount(api);
  await ready();
  await history();
  const version = detail(999);
  api.intercept((url) => {
    if (!url.pathname.endsWith('/v999')) { return; }
    const damaged = { ...version, ...(failure === 'checksum' ? { checksum: 'b'.repeat(64) } : {}), ...(failure === 'identity' ? { id: 'other-version' } : {}), ...(['semantic', 'presentation', 'interaction'].includes(failure) ? { [failure]: null } : {}) };
    return Promise.resolve(failure === 'missing' ? response({ error: 'RESOURCE_NOT_FOUND' }, 404) : response({ project_id: failure === 'project' ? 'wrong-project' : 'project', schema_version: '1.0', version: damaged }));
  });
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  await waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
  expect(screen.queryByRole('button', { name: 'Restaurar versión 999' })).toBeNull();
  expect(screen.queryByText('Vista previa de v999')).toBeNull();
  expect(screen.getByText(/Versión de trabajo v1000/)).toBeTruthy();
  api.intercept(undefined);
  fireEvent.click(screen.getByRole('button', { name: 'Reintentar historial' }));
  await waitFor(() => expect(screen.getByText('Vista previa de v999')).toBeTruthy());
  expect(api.calls.some(({ init }) => init?.method === 'POST')).toBe(false);
});

it('reloads an acknowledged save using a fresh anchor and GET-only recovery when its canonical detail fails', async () => {
  const api = service();
  const changed = vi.fn();
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={changed} remote={{ endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId: 'project' }} />);
  await ready();
  api.fail('v1001');
  fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
  await waitFor(() => expect(screen.getByText('Error del servicio')).toBeTruthy());
  expect(changed).not.toHaveBeenCalled();
  expect(screen.queryByRole('button', { name: 'Reintentar sincronización' })).toBeNull();
  expect((screen.getByRole('button', { name: 'Solicitar publicación v1001' }) as HTMLButtonElement).disabled).toBe(true);
  api.fail('');
  fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' }));
  await ready();
  expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(1);
  const authoringReads = api.calls.filter(({ url }) => url.pathname.includes('/authoring/'));
  expect(authoringReads.slice(-2).map(({ url }) => url.pathname + url.search)).toEqual(['/api/projects/project/authoring/versions?limit=50', '/api/projects/project/authoring/versions/v1001']);
  await waitFor(() => expect(api.calls.at(-1)?.url.pathname).toBe('/api/versions/v1001/runtime'));
  expect(getHeadVersion(changed.mock.calls[0][0]).model.name).toBe('Canonical 1001');
  expect(changed.mock.calls[0][0].versions).toHaveLength(1);
});

it('refreshes to a fresh anchor and ignores an older continuation still in flight', async () => {
  const api = service();
  mount(api);
  await ready();
  await history();
  let release!: (response: Response) => void;
  api.intercept((url) => url.searchParams.has('cursor') ? new Promise((resolve) => { release = resolve; }) : undefined);
  fireEvent.click(screen.getByRole('button', { name: 'Cargar más versiones' }));
  api.setHead(1001);
  fireEvent.click(screen.getByRole('button', { name: 'Actualizar historial' }));
  await ready();
  await act(async () => { release(response({ error: 'OLD_ANCHOR' }, 409)); });
  expect(screen.getByText(/Versión de trabajo v1001/)).toBeTruthy();
  expect(screen.getByText('50 versiones cargadas')).toBeTruthy();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.getByText('v1001 · Revision 1001')).toBeTruthy();
});

it('supports keyboard focus into a read-only preview and Escape back to the originating version', async () => {
  const api = service();
  mount(api);
  await ready();
  await history();
  const button = screen.getByRole('button', { name: 'Ver versión 999' });
  button.focus();
  fireEvent.click(button);
  await waitFor(() => expect(screen.getByText('Vista previa de v999')).toBeTruthy());
  const preview = screen.getByText('Vista previa de v999').parentElement!;
  expect(document.activeElement).toBe(preview);
  fireEvent.keyDown(preview, { key: 'Escape' });
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Ver versión 999' }));
  expect(api.calls.some(({ init }) => init?.method === 'POST')).toBe(false);
});

it('does not silently fall back when bounded history capability is unavailable', async () => {
  const api = service();
  api.fail('versions');
  mount(api);
  await waitFor(() => expect(screen.getByText('Error del servicio')).toBeTruthy());
  expect(api.calls.map(({ url }) => url.pathname + url.search)).toEqual(['/api/projects/project/authoring/versions?limit=50']);
  expect(screen.getByRole('button', { name: 'Recargar desde el servicio' })).toBeTruthy();
});

it.each(['project', 'auth'] as const)('ignores late colliding-ID details and pages after a %s switch', async (change) => {
  const api = service();
  const view = mount(api);
  await ready();
  await history();
  let releaseDetail!: (response: Response) => void;
  let releasePage!: (response: Response) => void;
  api.intercept((url) => url.pathname.endsWith('/v999') ? new Promise((resolve) => { releaseDetail = resolve; }) : url.searchParams.has('cursor') ? new Promise((resolve) => { releasePage = resolve; }) : undefined);
  fireEvent.click(screen.getByRole('button', { name: 'Ver versión 999' }));
  fireEvent.click(screen.getByRole('button', { name: 'Cargar más versiones' }));
  const oldSignals = api.calls.slice(-2).map(({ init }) => init?.signal);
  api.intercept(undefined);
  view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ authToken: change === 'auth' ? 'next' : 'synthetic', endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId: change === 'project' ? 'next' : 'project' }} />);
  await ready();
  await act(async () => {
    releaseDetail(response({ project_id: 'project', schema_version: '1.0', version: { ...detail(999), semantic: { ...seed.model, name: 'OLD PRIVATE MODEL' } } }));
    releasePage(response({ schema_version: '1.0', project_id: 'project', versions: [metadata(1)] }));
  });
  expect(oldSignals.every((signal) => signal?.aborted)).toBe(true);
  expect(screen.queryByText('OLD PRIVATE MODEL')).toBeNull();
  expect(screen.queryByText('Vista previa de v999')).toBeNull();
  expect(screen.getByText('50 versiones cargadas')).toBeTruthy();
});
});
