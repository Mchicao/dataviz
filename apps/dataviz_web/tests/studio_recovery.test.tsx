import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import type { AuthoringPermission } from '../src/authoring/permissions';
import type { Document } from '../src/authoring/types';
import { renderPlanForPresentation } from '../src/authoring/presentationPlan';
import { createVisual } from '../src/authoring/seed';
import { RenderPlanInterpreter } from '../src/runtime/interpreter';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); window.localStorage.clear(); });

const seed = getHeadVersion(createAuthoringDocument());
const checksum = 'b'.repeat(64);
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

interface Call { url: URL; init?: RequestInit }
type Intercept = (url: URL, init?: RequestInit) => Promise<Response> | undefined;

function service(project: string, startHead = 10) {
  const calls: Call[] = [];
  let head = startHead;
  let intercept: Intercept | undefined;
  const meta = (n: number) => ({ checksum, created_at: '2026-11-01T00:00:00Z', created_by: 'synthetic', id: `${project}-v${n}`, message: `Rev ${n}`, parent_version_id: n > 1 ? `${project}-v${n - 1}` : null, version_number: n });
  const impl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input));
    calls.push({ init, url });
    const hit = intercept?.(url, init);
    if (hit) { return hit; }
    if (init?.method === 'POST') {
      head++;
      return json({ ...meta(head), is_active: true, project_id: project }, 201);
    }
    if (/^\/api\/versions\/[^/]+\/runtime$/.test(url.pathname)) {
      return json({ plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } });
    }
    const id = url.pathname.match(/\/versions\/[^/]+-v(\d+)$/)?.[1];
    if (id) {
      return json({ project_id: project, schema_version: '1.0', version: { ...meta(Number(id)), interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: { ...seed.model, name: `Modelo ${project}` } } });
    }
    return json({ anchor: { id: `${project}-v${head}`, version_number: head }, has_more: false, next_cursor: null, project_id: project, published_version: null, published_version_id: null, schema_version: '1.0', versions: Array.from({ length: head }, (_, i) => meta(head - i)) });
  }) as typeof fetch;
  return {
    calls,
    impl,
    posts: () => calls.filter(({ init }) => init?.method === 'POST'),
    setIntercept: (value: Intercept | undefined) => { intercept = value; },
  };
}

type Api = ReturnType<typeof service>;
const remoteOf = (api: Api, projectId: string) => ({ authToken: 'synthetic', endpoint: 'https://synthetic.test', fetchImpl: api.impl, projectId });
const ready = () => waitFor(() => expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio'));
const undoButton = () => screen.getByRole('button', { name: /Ctrl \+ Z/ }) as HTMLButtonElement;
const redoButton = () => screen.getByRole('button', { name: /Ctrl \+ Y/ }) as HTMLButtonElement;
function deferred() {
  let resolve!: (response: Response) => void;
  const promise = new Promise<Response>((_resolve) => { resolve = _resolve; });
  return { promise, resolve };
}

describe('Studio remoto: aislamiento por contexto', () => {
  it('rechaza la carga tardía del proyecto anterior tras cambiar de proyecto', async () => {
    const apiA = service('alpha');
    const apiB = service('beta');
    const lateA = deferred();
    apiA.setIntercept((url) => (url.pathname.endsWith('/versions') ? lateA.promise : undefined));
    const onDocumentChange = vi.fn();
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} remote={remoteOf(apiA, 'alpha')} />);
    await waitFor(() => expect(apiA.calls).toHaveLength(1));
    const signalA = apiA.calls[0].init?.signal;
    view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} remote={remoteOf(apiB, 'beta')} />);
    await ready();
    expect(signalA?.aborted).toBe(true);

    await act(async () => { lateA.resolve(json({ anchor: { id: 'alpha-v10', version_number: 10 }, has_more: false, next_cursor: null, project_id: 'alpha', published_version: null, published_version_id: null, schema_version: '1.0', versions: [] })); });
    expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('Modelo beta');
    expect(apiA.calls.filter(({ url }) => /-v\d+$/.test(url.pathname))).toHaveLength(0);
    expect(onDocumentChange.mock.calls.some(([doc]: [Document]) => getHeadVersion(doc).model.name === 'Modelo alpha')).toBe(false);
  });

  it('ignora la confirmación tardía de un POST del proyecto anterior y no relee su head', async () => {
    const apiA = service('alpha');
    const apiB = service('beta');
    const onDocumentChange = vi.fn();
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} remote={remoteOf(apiA, 'alpha')} />);
    await ready();
    const latePost = deferred();
    apiA.setIntercept((_url, init) => (init?.method === 'POST' ? latePost.promise : undefined));
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(apiA.posts()).toHaveLength(1));
    const readsBefore = apiA.calls.length;

    view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} remote={remoteOf(apiB, 'beta')} />);
    await ready();
    await act(async () => { latePost.resolve(json({ checksum, id: 'alpha-v11', version_number: 11 }, 201)); });

    expect(apiA.calls).toHaveLength(readsBefore);
    expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('Modelo beta');
    expect(onDocumentChange).not.toHaveBeenCalled();
    expect(undoButton().disabled).toBe(true);
    expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio');
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(apiB.posts()).toHaveLength(1));
    expect(apiB.posts()[0].url.pathname).toBe('/api/projects/beta/authoring/drafts');
    expect(JSON.parse(String(apiB.posts()[0].init?.body))).toMatchObject({ base_version: 10 });
  });
});

describe('Studio remoto: lectura canónica tras un POST confirmado', () => {
  it('no marca guardado ni emite el documento optimista si falla la relectura; recarga por GET sin repetir el POST', async () => {
    const api = service('alpha');
    const onDocumentChange = vi.fn();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} remote={remoteOf(api, 'alpha')} />);
    await ready();
    api.setIntercept((url, init) => (init?.method !== 'POST' && url.pathname.endsWith('/versions') ? Promise.resolve(json({ error: 'READBACK_UNAVAILABLE' }, 503)) : undefined));

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByTestId('remote-save-state').textContent).toContain('Error del servicio'));
    expect(api.posts()).toHaveLength(1);
    expect(onDocumentChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Reintentar sincronización' })).toBeNull();
    expect(undoButton().disabled).toBe(true);

    api.setIntercept(undefined);
    const getsBefore = api.calls.filter(({ init }) => init?.method !== 'POST').length;
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' })); });
    await ready();
    expect(api.posts()).toHaveLength(1);
    expect(api.calls.filter(({ init }) => init?.method !== 'POST').length).toBeGreaterThan(getsBefore);
    expect(onDocumentChange).toHaveBeenCalledOnce();
  });
});

describe('Deshacer/rehacer gobernados', () => {
  const editAndSettle = async (api: Api) => {
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    await ready();
  };

  it('sin permiso revert, deshacer queda deshabilitado y Ctrl+Z no muta el servicio', async () => {
    const api = service('alpha');
    const permissions: AuthoringPermission[] = ['consume', 'author'];
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={permissions} remote={remoteOf(api, 'alpha')} />);
    await ready();
    await editAndSettle(api);
    expect(undoButton().disabled).toBe(true);
    fireEvent.keyDown(window, { ctrlKey: true, key: 'z' });
    expect(api.posts()).toHaveLength(1);
  });

  it('deshace y rehace mediante rollback durable con CAS, Idempotency-Key y relectura canónica', async () => {
    const api = service('alpha');
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remoteOf(api, 'alpha')} />);
    await ready();
    expect(undoButton().disabled).toBe(true);
    await editAndSettle(api);
    expect(redoButton().disabled).toBe(true);

    fireEvent.keyDown(window, { ctrlKey: true, key: 'z' });
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    const undo = api.posts()[1];
    expect(undo.url.pathname).toBe('/api/projects/alpha/authoring/rollback');
    expect(JSON.parse(String(undo.init?.body))).toMatchObject({ base_checksum: checksum, base_version: 11, target_version: 10 });
    expect(new Headers(undo.init?.headers).get('Idempotency-Key')).toBeTruthy();
    await ready();
    const undoIndex = api.calls.indexOf(undo);
    expect(api.calls.slice(undoIndex + 1).some(({ init, url }) => init?.method !== 'POST' && url.pathname.endsWith('/versions'))).toBe(true);

    expect(redoButton().disabled).toBe(false);
    fireEvent.click(redoButton());
    await waitFor(() => expect(api.posts()).toHaveLength(3));
    expect(JSON.parse(String(api.posts()[2].init?.body))).toMatchObject({ base_version: 12, target_version: 11 });
    await ready();
    expect(redoButton().disabled).toBe(true);
    expect(undoButton().disabled).toBe(false);
  });

  it('no ofrece deshacer cambios que esta sesión no hizo (head previo del servicio)', async () => {
    const api = service('alpha');
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remoteOf(api, 'alpha')} />);
    await ready();
    fireEvent.keyDown(window, { ctrlKey: true, key: 'z' });
    expect(undoButton().disabled).toBe(true);
    expect(api.posts()).toHaveLength(0);
  });

  it('en modo local deshacer crea una versión nueva en vez de truncar el linaje inmutable', () => {
    const onDocumentChange = vi.fn();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={onDocumentChange} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const edited: Document = onDocumentChange.mock.calls.at(-1)![0];
    expect(edited.versions).toHaveLength(2);

    fireEvent.click(undoButton());
    const undone: Document = onDocumentChange.mock.calls.at(-1)![0];
    expect(undone.versions).toHaveLength(3);
    expect(getHeadVersion(undone).presentation.visuals).toHaveLength(0);

    fireEvent.keyDown(window, { key: 'y', ctrlKey: true });
    const redone: Document = onDocumentChange.mock.calls.at(-1)![0];
    expect(redone.versions).toHaveLength(4);
    expect(getHeadVersion(redone).presentation.visuals).toHaveLength(1);
  });
});

describe('Metadatos de render: formato y propiedades', () => {
  const presentation = (formatSettings: Record<string, unknown>) => {
    const visual = createVisual('card', 0, { data_roles: { value: 'measure:Sales' }, id: 'kpi', title: 'Ventas' });
    return { ...seed.presentation, visuals: [{ ...visual, format_settings: { ...visual.format_settings, ...formatSettings } }] };
  };

  it('propaga format_string de la métrica y las banderas de etiquetas hasta el visual interpretado', () => {
    const model = { ...seed.model, metrics: [{ data_type: 'decimal', expression: { kind: 'literal', value: 1 }, format_string: '$#,##0', name: 'Sales' }] } as typeof seed.model;
    const plan = renderPlanForPresentation(presentation({ show_category_labels: true, show_data_labels: false }), model);
    expect(plan.visuals[0]).toMatchObject({ format_string: '$#,##0', properties: { show_category_labels: true, show_data_labels: false } });
    const [visual] = new RenderPlanInterpreter().interpret(plan);
    expect(visual.format_string).toBe('$#,##0');
    expect(visual.properties).toEqual({ show_category_labels: true, show_data_labels: false });
  });

  it('el intérprete conserva sólo las banderas de render conocidas', () => {
    const [visual] = new RenderPlanInterpreter().interpret({
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ kind: 'card', name: 'kpi', properties: { onclick: 'alert(1)', show_data_labels: false } as never }],
    });
    expect(visual.properties).toEqual({ show_data_labels: false });
    const [bare] = new RenderPlanInterpreter().interpret({ schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ kind: 'card', name: 'bare', properties: { junk: 1 } as never }] });
    expect(bare.properties).toBeUndefined();
  });
});
