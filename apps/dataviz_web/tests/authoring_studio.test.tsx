import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, test, vi } from 'vitest';

import AuthoringEntry from '../src/authoring/AuthoringEntry';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import type { PresentationIR, RemoteAuthoringState } from '../src/authoring/types';
import { remoteHeadDocument } from '../src/authoring/versioning';
import { presentationFromIR, presentationToIR, updatePresentationIRFromSnapshot, visualToIR } from '../src/authoring/presentationBridge';
import { CANONICAL_CONTRACT, validateCanonicalInteractionIR, validateCanonicalOperation, validateCanonicalPageInteraction, validateCanonicalPresentationIR, validateRemotePresentationOperation } from '../src/authoring/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

function jsonResponse(status: number, body: unknown): Response {
  return {
    json: async () => body,
    ok: status >= 200 && status < 300,
    status,
  } as unknown as Response;
}

function boundedFixture(transport: typeof fetch): typeof fetch {
  const details = new Map<string, RemoteAuthoringState['head']>();
  return (async (input, init) => {
    const url = new URL(String(input));
    if (/^\/api\/versions\/[^/]+\/runtime$/.test(url.pathname)) {
      return jsonResponse(200, {
        plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] },
        results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
      });
    }
    const scope = `${url.origin}/${url.pathname.split('/')[3]}/${new Headers(init?.headers).get('Authorization')}`;
    const id = url.pathname.match(/\/versions\/([^/]+)$/)?.[1];
    if (id) {
      const version = details.get(`${scope}/${decodeURIComponent(id)}`);
      return jsonResponse(version ? 200 : 404, version
        ? { project_id: url.pathname.split('/')[3], schema_version: '1.0', version }
        : { error: 'RESOURCE_NOT_FOUND' });
    }
    const response = await transport(input, init);
    if (!url.pathname.endsWith('/versions')) { return response; }
    return { ...response, json: async () => {
      const state = await response.json() as RemoteAuthoringState;
      if (!state?.head) { return state; }
      const rows = [...state.history.filter((row) => row.version_number < state.head.version_number), state.head].sort((a, b) => b.version_number - a.version_number);
      for (const row of rows) {
        if (row.semantic && row.presentation && row.interaction) { details.set(`${scope}/${row.id}`, row as RemoteAuthoringState['head']); }
      }
      return {
        anchor: { id: state.head.id, version_number: state.head.version_number }, has_more: false, next_cursor: null,
        project_id: url.pathname.split('/')[3], published_version: state.published_version,
        published_version_id: rows.find((row) => row.version_number === state.published_version)?.id ?? null,
        schema_version: '1.0', versions: rows.map(({ id, version_number, checksum, parent_version_id, created_by, message, created_at }) => ({ id, version_number, checksum, parent_version_id, created_by, message, created_at })),
      };
    } } as Response;
  }) as typeof fetch;
}

function makeScriptedFetch() {
  const calls: { url: string; init?: RequestInit }[] = [];
  let routes: Record<string, (init?: RequestInit) => Response> = {};
  const impl = (async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = String(input);
    calls.push({ init, url });
    const fixtureUrl = url.replace(/\/versions\?limit=50$/, '');
    const match = Object.keys(routes).find((route) => fixtureUrl.endsWith(route));
    if (!match) {return jsonResponse(404, { error: 'NOT_FOUND' });}
    return routes[match](init);
  }) as unknown as typeof fetch;
  return {
    calls,
    impl: boundedFixture(impl),
    setRoutes(next: Record<string, (init?: RequestInit) => Response>): void {
      routes = next;
    },
  };
}

function remoteState(headNumber: number, checksum: string): RemoteAuthoringState {
  const seed = createAuthoringDocument();
  const head = getHeadVersion(seed);
  return {
    head: {
      checksum,
      created_at: '2026-09-07T00:00:00.000Z',
      created_by: 'alice',
      id: `v-head-${headNumber}`,
      interaction: JSON.parse(JSON.stringify(head.interaction_ir)),
      message: 'Estado inicial',
      parent_version_id: null,
      presentation: JSON.parse(JSON.stringify(head.presentation_ir)),
      semantic: JSON.parse(JSON.stringify(head.model)),
      version_number: headNumber,
    },
    history: [],
    project_id: 'p-rem',
    published_version: null,
  };
}

function durableVersion(headNumber: number, checksum: string): unknown {
  return {
    checksum,
    created_at: '2026-09-07T00:00:01.000Z',
    id: `v-${headNumber}`,
    is_active: true,
    project_id: 'p-rem',
    version_number: headNumber,
  };
}

function stateWithVisual(headNumber: number, checksum: string, visualId: string): RemoteAuthoringState {
  const state = remoteState(headNumber, checksum);
  const pages = JSON.parse(JSON.stringify((state.head.presentation as PresentationIR).pages));
  const canvas = (pages as Record<string, unknown>[]).find((p) => p.page_id === 'canvas');
  const target = canvas ?? (pages as Record<string, unknown>[])[0];
  target.visuals = [visualToIR(createVisual('kpi', 0, { id: visualId }))];
  state.head.presentation = { ...state.head.presentation, pages } as RemoteAuthoringState['head']['presentation'];
  return state;
}

function stateWithHistoryEntry(
  headNumber: number,
  checksum: string,
  entryNumber: number,
  entryChecksum: string,
): RemoteAuthoringState {
  const seed = remoteState(entryNumber, entryChecksum);
  return {
    ...remoteState(headNumber, checksum),
    history: [{
      checksum: entryChecksum,
      created_at: '2026-09-07T00:00:00.000Z',
      created_by: 'alice',
      id: `v-${entryNumber}`,
      interaction: seed.head.interaction,
      message: 'Estado inicial',
      parent_version_id: null,
      presentation: seed.head.presentation,
      semantic: seed.head.semantic,
      version_number: entryNumber,
    }],
  };
}

const checksumA = 'a'.repeat(64);
const checksumB = 'b'.repeat(64);
const checksumC = 'c'.repeat(64);
const checksumD = 'd'.repeat(64);

describe('VisualAuthoringEditor user flows', () => {
  it.each([
    ['?version=v-123', '?version=v-123&mode=viewer'],
    ['?endpoint=%2Fapi%2Fruntime%2Fcurrent', '?endpoint=%2Fapi%2Fruntime%2Fcurrent&mode=viewer'],
    ['?version=v-123&endpoint=%2Fapi%2Fruntime%2Fcurrent', '?version=v-123&endpoint=%2Fapi%2Fruntime%2Fcurrent&mode=viewer'],
    ['', '?mode=viewer&localVersion=1'],
  ])('preserves viewer runtime identity from %s', (search, expectedHref) => {
    window.history.replaceState({}, '', `/${search}`);

    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);

    expect(screen.getByRole('link', { name: 'Vista' }).getAttribute('href')).toBe(expectedHref);
  });

  it('creates and configures a visual manually', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/^1 visual · 3 métricas · 0 filtros$/)).toBeTruthy();
    expect(screen.getByRole('button', { name: /Editar Ventas totales/ })).toBeTruthy();

    const inspector = screen.getByRole('complementary', { name: 'Propiedades y modelo' });
    const title = await within(inspector).findByLabelText('Título');
    fireEvent.change(title, { target: { value: 'Ingresos netos' } });
    fireEvent.blur(title);
    expect(screen.getByRole('button', { name: /Editar Ingresos netos/ })).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('applies the selected accent color to the rendered visual', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const inspector = screen.getByRole('complementary', { name: 'Propiedades y modelo' });
    fireEvent.change(await within(inspector).findByLabelText('Color principal'), {
      target: { value: '#b42318' },
    });

    expect(screen.getByRole('button', { name: /Editar Ventas totales/ }).getAttribute('style'))
      .toContain('--dv-accent: #b42318');
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('creates a compound metric through the shared versioned formula editor', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));

    const inspector = screen.getByRole('complementary', { name: 'Propiedades y modelo' });
    fireEvent.change(await within(inspector).findByLabelText('Nombre de métrica'), { target: { value: 'Margen' } });
    fireEvent.change(within(inspector).getByLabelText('Fórmula'), {
      target: { value: 'SUM([sales.Profit]) / SUM([sales.Sales])' },
    });
    fireEvent.click(within(inspector).getByRole('button', { name: 'Crear métrica' }));
    expect(within(inspector).getByRole('button', { name: 'Editar métrica Margen' })).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('previews, rejects, and applies an agent proposal explicitly', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Diseña un resumen ejecutivo' }));
    expect(screen.getByText('Vista previa, sin aplicar')).toBeTruthy();
    expect(screen.getByText('Publicación no disponible')).toBeTruthy();
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(4);
    expect(screen.getByText(/0 visuales/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Rechazar' }));
    expect(screen.queryByText('Vista previa, sin aplicar')).toBeNull();
    expect(screen.queryAllByRole('button', { name: /Editar / })).toHaveLength(0);

    fireEvent.click(screen.getByRole('button', { name: 'Diseña un resumen ejecutivo' }));
    fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
    expect(screen.queryByText('Vista previa, sin aplicar')).toBeNull();
    expect(screen.getByText(/4 visuales/)).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('keeps visuals inside the canvas when geometry is edited', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const inspector = screen.getByRole('complementary', { name: 'Propiedades y modelo' });
    const x = await within(inspector).findByLabelText('X');
    fireEvent.change(x, { target: { value: '5000' } });
    fireEvent.blur(x);
    const boundedX = Number((within(inspector).getByLabelText('X') as HTMLInputElement).value);
    const width = Number((within(inspector).getByLabelText('Ancho') as HTMLInputElement).value);
    expect(boundedX + width).toBeLessThanOrEqual(1200);
  });

  it('selects an editable visual with the keyboard', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const frame = screen.getByRole('button', { name: /Editar Ventas totales/ });
    fireEvent.keyDown(frame, { key: 'Enter' });
    expect(frame.getAttribute('aria-pressed')).toBe('true');
    expect(frame.dataset.selected).toBe('true');
  });

  it('blocks manual mutations while an agent proposal is being reviewed', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Diseña un resumen ejecutivo' }));
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));

    expect(screen.getByRole('alert').textContent).toMatch(/Aplica o rechaza/);
    expect(screen.getByText('Vista previa, sin aplicar')).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
  });

  it('requests governed publication without mutating local version status', async () => {
    const requested: number[] = [];
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        onRequestPublication={(version) => requested.push(version)}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v2 · borrador/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v2' }));
    expect(requested).toEqual([2]);
    expect(screen.getByText('Versión publicada: ninguna')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /Versiones 2/ }));
    await waitFor(() => expect(screen.getAllByText('borrador')).toHaveLength(2));
  });
});

describe('Remote Studio mode (CMVP-04B)', () => {
  it.each(['project', 'endpoint', 'auth', 'transport'] as const)('ignores a late load after the remote %s changes', async (change) => {
    let resolveOld!: (response: Response) => void;
    const oldLoad = new Promise<Response>((resolve) => { resolveOld = resolve; });
    let calls = 0;
    const signals: (AbortSignal | null | undefined)[] = [];
    const impl = boundedFixture((async (_input: RequestInfo | URL, init?: RequestInit) => {
      signals.push(init?.signal);
      return ++calls === 1 ? oldLoad : jsonResponse(200, remoteState(7, checksumC));
    }) as typeof fetch);
    const remote = { authToken: 'synthetic-old-context', endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' };
    const { rerender } = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remote} />);
    await waitFor(() => expect(calls).toBe(1));
    rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{
      ...remote,
      ...(change === 'project' ? { projectId: 'p-next' } : {}),
      ...(change === 'endpoint' ? { endpoint: 'https://other.example.com' } : {}),
      ...(change === 'auth' ? { authToken: 'synthetic-new-context' } : {}),
      ...(change === 'transport' ? { fetchImpl: ((input, init) => impl(input, init)) as typeof fetch } : {}),
    }} />);
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy());
    await act(async () => { resolveOld(jsonResponse(200, remoteState(1, checksumA))); });
    expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy();
    expect(signals[0]?.aborted).toBe(true);
    expect(screen.queryByTestId('remote-error-banner')).toBeNull();
  });

  it.each([201, 409, 500])('ignores a late draft response (%s) after switching projects', async (status) => {
    let resolvePost!: (response: Response) => void;
    const oldPost = new Promise<Response>((resolve) => { resolvePost = resolve; });
    const calls: { url: string; init?: RequestInit }[] = [];
    const impl = boundedFixture((async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ init, url });
      if (init?.method === 'POST') {return oldPost;}
      return jsonResponse(200, remoteState(url.includes('p-next') ? 7 : 1, checksumC));
    }) as typeof fetch);
    const changed = vi.fn();
    const remote = { endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' };
    const { rerender } = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={changed} remote={remote} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(calls).toHaveLength(2));
    rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={changed} remote={{ ...remote, projectId: 'p-next' }} />);
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy());
    await act(async () => { resolvePost(jsonResponse(status, status === 201 ? durableVersion(2, checksumB) : { error: 'OLD_CONTEXT' })); });
    expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy();
    expect(screen.getByText('Guardado en el servicio')).toBeTruthy();
    expect(calls).toHaveLength(3);
    expect(calls[1].init?.signal?.aborted).toBe(true);
    expect(changed).not.toHaveBeenCalled();
    expect(screen.queryByTestId('remote-error-banner')).toBeNull();
    expect(screen.queryByTestId('remote-stale-banner')).toBeNull();
  });

  it('ignores an old load that finishes decoding after switching projects', async () => {
    let resolveBody!: (body: unknown) => void;
    const body = new Promise<unknown>((resolve) => { resolveBody = resolve; });
    let decoding = false;
    let calls = 0;
    const impl = boundedFixture((async () => ++calls === 1
      ? { ...jsonResponse(200, null), json: () => { decoding = true; return body; } }
      : jsonResponse(200, remoteState(7, checksumC))) as typeof fetch);
    const remote = { endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' };
    const { rerender } = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remote} />);
    await waitFor(() => expect(decoding).toBe(true));
    rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ ...remote, projectId: 'p-next' }} />);
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy());
    await act(async () => { resolveBody(remoteState(1, checksumA)); });
    expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy();
  });

  it('ignores an old publication response and resets its busy state on project switch', async () => {
    let resolvePublication!: (response: Response) => void;
    const oldPublication = new Promise<Response>((resolve) => { resolvePublication = resolve; });
    const impl = boundedFixture((async (input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.method === 'POST') {return oldPublication;}
      return jsonResponse(200, remoteState(String(input).includes('p-next') ? 7 : 1, checksumC));
    }) as typeof fetch);
    const remote = { endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' };
    const { rerender } = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remote} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v1' }));
    rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ ...remote, projectId: 'p-next' }} />);
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy());
    expect((screen.getByRole('button', { name: 'Solicitar publicación v7' }) as HTMLButtonElement).disabled).toBe(false);
    await act(async () => { resolvePublication(jsonResponse(201, { id: 'old-candidate', target_version: 1 })); });
    expect(screen.queryByTestId('remote-notice-banner')).toBeNull();
    expect(screen.getByText(/Versión de trabajo v7/)).toBeTruthy();
  });

  it('aborts requests on unmount and never notifies a late saved document', async () => {
    let resolvePost!: (response: Response) => void;
    let postSignal: AbortSignal | null | undefined;
    const oldPost = new Promise<Response>((resolve) => { resolvePost = resolve; });
    const changed = vi.fn();
    const impl = boundedFixture((async (_input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.method === 'POST') {postSignal = init.signal; return oldPost;}
      return jsonResponse(200, remoteState(1, checksumA));
    }) as typeof fetch);
    const { unmount } = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={changed} remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' }} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(postSignal).toBeTruthy());
    unmount();
    expect(postSignal?.aborted).toBe(true);
    await act(async () => { resolvePost(jsonResponse(201, durableVersion(2, checksumB))); });
    expect(changed).not.toHaveBeenCalled();
  });

  it('loads a usable remote session under StrictMode effect replay', async () => {
    const signals: (AbortSignal | null | undefined)[] = [];
    const impl = boundedFixture((async (_input: RequestInfo | URL, init?: RequestInit) => {
      signals.push(init?.signal);
      return jsonResponse(200, remoteState(1, checksumA));
    }) as typeof fetch);
    render(<React.StrictMode><VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: impl, projectId: 'p-rem' }} /></React.StrictMode>);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(signals.every((signal) => signal && !signal.aborted)).toBe(true);
    expect(signals.at(-1)?.aborted).toBe(false);
  });

  it('loads the durable head and saves a typed batch with Idempotency-Key on the next CAS base', async () => {
    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1 ? remoteState(1, checksumA) : remoteState(2, checksumB)),
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
    });
    const changed: unknown[] = [];
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        onDocumentChange={(doc) => changed.push(getHeadVersion(doc).number)}
        remote={{ authToken: 'tok-1', endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );

    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    expect(screen.getByTestId('remote-save-state')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText('Guardando en el servicio…')).toBeTruthy();
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();

    expect(script.calls).toHaveLength(3);
    const [getCall, postCall, reloadCall] = script.calls;
    expect(getCall.url).toContain('/api/projects/p-rem/authoring');
    expect(postCall.url).toContain('/api/projects/p-rem/authoring/drafts');
    expect(reloadCall.url).toContain('/api/projects/p-rem/authoring');
    expect(reloadCall.url).not.toContain('/drafts');
    const headers = new Headers(postCall.init?.headers);
    expect(headers.get('authorization')).toBe('Bearer tok-1');
    expect(headers.get('content-type')).toContain('application/json');
    expect(headers.get('idempotency-key')).toBeTruthy();
    const body = JSON.parse(String(postCall.init?.body));
    expect(body.base_version).toBe(1);
    expect(body.base_checksum).toBe(checksumA);
    expect(body.semantic_ops).toEqual([]);
    expect(body.interaction_ops).toEqual([]);
    expect(body.presentation_ops).toHaveLength(1);
    expect(body.presentation_ops[0]).toMatchObject({ kind: 'add', name: 'visual-1', page_id: 'canvas', target: 'visual' });
    expect(body.presentation_ops[0].payload.visual_id).toBe('visual-1');
    expect(changed).toEqual([2]);
  });

  it('advances base_version/base_checksum from the confirmed durable version', async () => {
    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => {
        authoringGets += 1;
        if (authoringGets === 1) {return jsonResponse(200, remoteState(1, checksumA));}
        if (authoringGets === 2) {return jsonResponse(200, stateWithVisual(2, checksumB, 'visual-1'));}
        return jsonResponse(200, remoteState(3, checksumC));
      },
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy());

    const secondDraft = script.calls[3];
    const body = JSON.parse(String(secondDraft.init?.body));
    expect(body.base_version).toBe(2);
    expect(body.base_checksum).toBe(checksumB);
    expect(body.presentation_ops[0].name).toBe('visual-2');
  });

  it('mantiene saving hasta que aterriza la recarga canonica y preserva la seleccion', async () => {
    const script = makeScriptedFetch();
    let authoringGets = 0;
    let releaseReload: (() => void) | undefined;
    const reloadGate = new Promise<void>((resolve) => { releaseReload = resolve; });
    script.setRoutes({
      '/authoring': () => {
        authoringGets += 1;
        if (authoringGets === 1) {return jsonResponse(200, remoteState(1, checksumA));}
        if (authoringGets === 2) {return jsonResponse(200, stateWithVisual(2, checksumB, 'visual-1'));}
        return reloadGate.then(() => jsonResponse(200, stateWithVisual(4, checksumD, 'visual-1')));
      },
      '/authoring/drafts': (init) => {
        const base = JSON.parse(String(init?.body)).base_version as number;
        return jsonResponse(201, durableVersion(base + 1, [checksumB, checksumC, checksumD][base - 1]));
      },
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Editar Indicador principal' })).toBeTruthy());
    const frame = screen.getByRole('button', { name: 'Editar Indicador principal' });
    fireEvent.click(frame);
    fireEvent.keyDown(frame, { key: 'ArrowRight' });

    await waitFor(() => expect(script.calls).toHaveLength(5));
    expect(screen.getByText('Guardando en el servicio…')).toBeTruthy();

    fireEvent.keyDown(frame, { key: 'ArrowRight' });
    expect(screen.queryByText('Espera a que el servicio confirme el guardado actual.')).toBeNull();
    await waitFor(() => expect(script.calls).toHaveLength(7));
    expect(screen.getByText('Guardando en el servicio…')).toBeTruthy();
    const body = JSON.parse(String(script.calls[5].init?.body));
    expect(body).toMatchObject({ base_checksum: checksumC, base_version: 3 });
    expect(body.presentation_ops[0].payload.geometry.x)
      .toBe(JSON.parse(String(script.calls[3].init?.body)).presentation_ops[0].payload.geometry.x + 8);

    releaseReload!();
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(script.calls).toHaveLength(7);
    expect(screen.getByRole('button', { name: 'Editar Indicador principal' }).getAttribute('aria-pressed')).toBe('true');
    expect(screen.queryByTestId('remote-stale-banner')).toBeNull();
  });

  it('closes visual menus when switching projects with the same visual ID', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({ '/authoring': () => jsonResponse(200, stateWithVisual(7, checksumA, 'visual-1')) });
    const remote = { endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'project-a' };
    const initialDocument = createAuthoringDocument();
    const view = render(<VisualAuthoringEditor initialDocument={initialDocument} remote={remote} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    fireEvent.contextMenu(screen.getByRole('button', { name: /^Editar / }));
    expect(screen.getByRole('menuitem', { name: 'Eliminar visual' })).toBeTruthy();
    view.rerender(<VisualAuthoringEditor initialDocument={initialDocument} remote={{ ...remote, projectId: 'project-b' }} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.queryByRole('menuitem', { name: 'Eliminar visual' })).toBeNull();
    expect(script.calls.filter((call) => call.init?.method === 'POST')).toHaveLength(0);
  });

  it('offers a reload after an initial load failure and resumes authoring', async () => {
    const script = makeScriptedFetch();
    let unavailable = true;
    script.setRoutes({
      '/authoring': () => unavailable ? jsonResponse(503, { error: 'UNAVAILABLE' }) : jsonResponse(200, remoteState(4, checksumA)),
    });
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }} />);
    await waitFor(() => expect(screen.getByText('Error del servicio')).toBeTruthy());
    expect(screen.queryByText('Guardado en el servicio')).toBeNull();
    unavailable = false;
    fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' }));
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.getByText(/Versión de trabajo v4/)).toBeTruthy();
    expect(script.calls).toHaveLength(2);
    expect(script.calls.every((call) => !call.init?.method || call.init.method === 'GET')).toBe(true);
  });

  it.each(['http', 'network', 'invalid'] as const)('blocks edits and publication after a %s failure reloading an acknowledged save', async (failure) => {
    const script = makeScriptedFetch();
    const changed = vi.fn();
    let authoringGets = 0;
    let unavailable = true;
    script.setRoutes({
      '/authoring': () => {
        if (++authoringGets === 1) {return jsonResponse(200, remoteState(1, checksumA));}
        if (unavailable) {
          if (failure === 'network') {throw new TypeError('Network unavailable');}
          if (failure === 'invalid') {return jsonResponse(200, { invalid: true });}
          return jsonResponse(503, { error: 'UNAVAILABLE' });
        }
        return jsonResponse(200, stateWithVisual(2, checksumB, 'server-canonical-visual'));
      },
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
    });
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} onDocumentChange={changed} remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }} />);
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(script.calls).toHaveLength(3));
    await waitFor(() => expect(screen.getByText('Error del servicio')).toBeTruthy());
    expect(screen.queryByText('Guardado en el servicio')).toBeNull();
    expect(changed).not.toHaveBeenCalled();
    expect((screen.getByRole('button', { name: 'Solicitar publicación v2' }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
    expect(script.calls).toHaveLength(3);
    expect(screen.queryByRole('button', { name: 'Reintentar sincronización' })).toBeNull();

    unavailable = false;
    fireEvent.click(screen.getByRole('button', { name: 'Recargar desde el servicio' }));
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(script.calls).toHaveLength(4);
    expect(script.calls.filter((call) => call.init?.method === 'POST')).toHaveLength(1);
    expect(changed).toHaveBeenCalledOnce();
    expect(getHeadVersion(changed.mock.calls[0][0]).presentation.visuals[0].id).toBe('server-canonical-visual');
    expect(screen.queryByTestId('remote-error-banner')).toBeNull();
    expect((screen.getByRole('button', { name: 'Solicitar publicación v2' }) as HTMLButtonElement).disabled).toBe(false);
  });

  it('surfaces a 409 as a stale conflict, reloads the vigent head and resumes on explicit action', async () => {
    let authoringGets = 0;
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1 ? remoteState(1, checksumA) : remoteState(2, checksumB)),
      '/authoring/drafts': () => jsonResponse(409, { error: 'IDEMPOTENCY_CONFLICT' }),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByTestId('remote-stale-banner')).toBeTruthy());
    expect(screen.getByTestId('remote-stale-banner').textContent).toMatch(/Conflicto de versión/);
    expect(authoringGets).toBe(2);
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Usar versión vigente' }));
    await waitFor(() => expect(screen.queryByTestId('remote-stale-banner')).toBeNull());
    expect(screen.getByText('Guardado en el servicio')).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('keeps the same Idempotency-Key when retrying a 500 and adopts the confirmed durable head', async () => {
    const script = makeScriptedFetch();
    let failed = true;
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1 ? remoteState(1, checksumA) : remoteState(2, checksumB)),
      '/authoring/drafts': () => failed
        ? jsonResponse(500, { error: 'INTERNAL' })
        : jsonResponse(201, durableVersion(2, checksumB)),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByTestId('remote-error-banner')).toBeTruthy());
    expect(screen.getByText('Error del servicio')).toBeTruthy();

    const keyBefore = new Headers(script.calls[1].init?.headers).get('idempotency-key');
    expect(keyBefore).toBeTruthy();

    failed = false;
    fireEvent.click(screen.getByRole('button', { name: 'Reintentar sincronización' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());
    expect(screen.getByText('Guardado en el servicio')).toBeTruthy();

    const keyAfter = new Headers(script.calls[2].init?.headers).get('idempotency-key');
    expect(keyAfter).toBe(keyBefore);
  });

  it('performs a durable rollback to an earlier version', async () => {
    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => {
        authoringGets += 1;
        if (authoringGets === 1) {return jsonResponse(200, remoteState(1, checksumA));}
        if (authoringGets === 2) {return jsonResponse(200, stateWithHistoryEntry(2, checksumB, 1, checksumA));}
        return jsonResponse(200, remoteState(3, checksumC));
      },
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
      '/authoring/rollback': () => jsonResponse(201, durableVersion(3, checksumC)),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: /Versiones 2/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Ver versión 1' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Restaurar versión 1' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Restaurar versión 1' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy());

    const rollbackCall = script.calls[3];
    expect(rollbackCall.url).toContain('/authoring/rollback');
    const body = JSON.parse(String(rollbackCall.init?.body));
    expect(body).toEqual({ base_checksum: checksumB, base_version: 2, message: 'Restaurar v1', target_version: 1 });
  });

  it('requests durable publication and never approves locally', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, remoteState(1, checksumA)),
      '/publication-requests': () => jsonResponse(201, {
        diff_sha256: 'd'.repeat(64),
        expected_published_version: null,
        id: 'cand-abc123',
        kind: 'publish',
        project_id: 'p-rem',
        requested_at: '2026-09-07T00:00:02.000Z',
        requested_by: 'alice',
        target_checksum: checksumA,
        target_version: 1,
      }),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v1' }));
    await waitFor(() => expect(screen.getByTestId('remote-notice-banner')).toBeTruthy());
    expect(screen.getByTestId('remote-notice-banner').textContent).toMatch(/Publicación solicitada para v1/);
    expect(screen.getByTestId('remote-notice-banner').textContent).toMatch(/pendiente de aprobación/);
    expect(screen.queryByRole('button', { name: /Aprobar/ })).toBeNull();
  });

  it('never stores local drafts nor applies agent proposals in remote mode', async () => {
    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1 ? remoteState(1, checksumA) : remoteState(2, checksumB)),
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
    });
    const preExisting = JSON.stringify({ doc_id: 'legacy-doc', versions: [] });
    window.localStorage.setItem('iso-remote', preExisting);

    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        storageKey="iso-remote"
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Diseña un resumen ejecutivo' }));
    expect(screen.getByText('Vista previa, sin aplicar')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
    expect(screen.getByRole('alert').textContent).toMatch(/pero no aplicar directamente/);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: /Rechazar/ }));
    expect(screen.queryByText('Vista previa, sin aplicar')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());
    expect(window.localStorage.getItem('iso-remote')).toBe(preExisting);
    expect(window.localStorage.getItem('iso-remote.dataset')).toBeNull();
  });

  it('warns before leaving a failed local save and retries the current version', () => {
    const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {throw new Error('quota');});
    try {
      render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="quota-draft" />);
      fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
      expect(screen.getByText(/Borrador sin guardar/)).toBeTruthy();
      expect(screen.queryByText('Guardado local')).toBeNull();
      expect(window.dispatchEvent(new Event('beforeunload', { cancelable: true }))).toBe(false);
      write.mockRestore();
      fireEvent.click(screen.getByRole('button', { name: 'Reintentar guardado' }));
      expect(JSON.parse(window.localStorage.getItem('quota-draft')!).versions).toHaveLength(2);
      expect(screen.getByText('Guardado local')).toBeTruthy();
      expect(window.dispatchEvent(new Event('beforeunload', { cancelable: true }))).toBe(true);
    } finally {write.mockRestore();}
  });

  it('persists local drafts to localStorage in local mode', async () => {
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument('local-doc')}
        storageKey="test-local"
      />,
    );
    expect(screen.getByText('Guardado local')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());

    const saved = window.localStorage.getItem('test-local');
    expect(saved).not.toBeNull();
    const parsed = JSON.parse(saved!);
    expect(parsed.doc_id).toBe('local-doc');
    expect(parsed.versions).toHaveLength(2);
  });

  it('disables the local CSV import in remote mode', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, remoteState(1, checksumA)),
    });
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    const fileInput = screen.getByLabelText('Importar archivo CSV local') as HTMLInputElement;
    expect(fileInput.disabled).toBe(true);
    expect(screen.getByText('No disponible: los datos de este proyecto se administran en el servicio.')).toBeTruthy();
    expect(screen.getByText('Versión publicada: ninguna')).toBeTruthy();
  });

  it('preserves multi-page PresentationIR when updating presentation snapshot', () => {
    const multiPageIR = {
      doc_id: 'doc-multi',
      metadata: { authoring_surface: 'studio' },
      pages: [
        {
          page_id: 'p1',
          name: 'Page 1',
          display_name: 'First Page',
          is_hidden: false,
          width: 1280,
          height: 720,
          theme: { background_color: '#FAFAFA' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [],
          properties: {},
        },
        {
          page_id: 'p2',
          name: 'Page 2',
          display_name: 'Second Page',
          is_hidden: false,
          width: 1920,
          height: 1080,
          theme: { background_color: '#000000' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [],
          properties: {},
        },
      ],
      schema_version: '1.0.0',
      theme: { background_color: '#FFFFFF' },
      title: 'Multi Page Report',
    };

    const snap1 = presentationFromIR(multiPageIR as any, 'p1');
    expect(snap1.canvas.width).toBe(1280);
    const snap2 = presentationFromIR(multiPageIR as any, 'p2');
    expect(snap2.canvas.width).toBe(1920);

    const updated = updatePresentationIRFromSnapshot(
      multiPageIR as any,
      { canvas: { background_color: '#111827', height: 900, width: 1400 }, visuals: [] },
      'doc-multi',
      'p1',
    );
    expect(updated.pages).toHaveLength(2);
    expect(updated.title).toBe('Multi Page Report');
    expect(updated.pages[0].width).toBe(1400);
    expect(updated.pages[0].display_name).toBe('First Page');
    expect(updated.pages[1].width).toBe(1920);
    expect(updated.pages[1].name).toBe('Page 2');
  });

  it('presentationToIR preserves multipage, page ids, and title when a canonical base IR exists', () => {
    const baseIR = {
      doc_id: 'doc-multi',
      metadata: { authoring_surface: 'studio' },
      pages: [
        {
          page_id: 'page-kpi',
          name: 'Resumen KPI',
          display_name: 'Resumen KPI',
          is_hidden: false,
          width: 1280,
          height: 720,
          theme: { background_color: '#FAFAFA' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [visualToIR(createVisual('kpi', 0))],
          properties: {},
        },
        {
          page_id: 'page-details',
          name: 'Detalle de Ventas',
          display_name: 'Detalle de Ventas',
          is_hidden: false,
          width: 1920,
          height: 1080,
          theme: { background_color: '#1E293B' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [],
          properties: {},
        },
      ],
      schema_version: '1.0.0',
      theme: { background_color: '#FFFFFF' },
      title: 'Reporte Trimestral',
    } as PresentationIR;

    const rebuilt = presentationToIR(
      { canvas: { background_color: '#111827', height: 480, width: 640 }, visuals: [] },
      'doc-multi',
      '',
      baseIR,
    );
    expect(rebuilt.pages).toHaveLength(2);
    expect(rebuilt.pages.map((p) => p.page_id)).toEqual(['page-kpi', 'page-details']);
    expect(rebuilt.title).toBe('Reporte Trimestral');
    expect(rebuilt.pages[1].name).toBe('Detalle de Ventas');

    const plain = presentationToIR(
      { canvas: { background_color: '#111827', height: 480, width: 640 }, visuals: [] },
      'doc-plain',
      'Sin base',
    );
    expect(plain.pages).toHaveLength(1);
    expect(plain.pages[0].page_id).toBe('canvas');
    expect(plain.title).toBe('Sin base');
  });

  it('keeps metadata-only history out of the editable remoteHeadDocument', () => {
    const baseState = remoteState(3, checksumA);
    baseState.history = [
      {
        checksum: checksumA,
        created_at: new Date().toISOString(),
        created_by: 'author',
        id: 'v-1',
        message: 'v1 initial',
        parent_version_id: null,
        version_number: 1,
      },
      {
        checksum: checksumB,
        created_at: new Date().toISOString(),
        created_by: 'author',
        id: 'v-2',
        message: 'v2 added kpi',
        parent_version_id: 'v-1',
        version_number: 2,
      },
      {
        checksum: checksumA,
        created_at: new Date().toISOString(),
        created_by: 'author',
        id: 'v-3',
        message: 'v3 head',
        parent_version_id: 'v-2',
        version_number: 3,
      },
    ];

    const doc = remoteHeadDocument(baseState);
    expect(doc.versions).toHaveLength(1);
    expect(doc.versions.map((v) => v.number)).toEqual([3]);
  });

  it('preserves multi-page PresentationIR title, untouched pages, and active page in remote draft commit', async () => {
    const multiPageIR = {
      doc_id: 'doc-rem-multi',
      metadata: { authoring_surface: 'studio' },
      pages: [
        {
          page_id: 'page-kpi',
          name: 'Resumen KPI',
          display_name: 'Resumen KPI',
          is_hidden: false,
          width: 1280,
          height: 720,
          theme: { background_color: '#FAFAFA' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [visualToIR(createVisual('kpi', 0))],
          properties: {},
        },
        {
          page_id: 'page-details',
          name: 'Detalle de Ventas',
          display_name: 'Detalle de Ventas',
          is_hidden: false,
          width: 1920,
          height: 1080,
          theme: { background_color: '#1E293B' },
          accessibility: { alt_text: '', aria_label: '', tab_index: 0, screen_reader_summary: '', high_contrast_aware: true },
          visuals: [],
          properties: {},
        },
      ],
      schema_version: '1.0.0',
      theme: { background_color: '#FFFFFF' },
      title: 'Reporte Trimestral',
    };

    const state: RemoteAuthoringState = {
      head: {
        checksum: checksumA,
        created_at: '2026-09-07T00:00:00.000Z',
        created_by: 'alice',
        id: 'v-head-1',
        interaction: { ...getHeadVersion(createAuthoringDocument()).interaction_ir, doc_id: 'doc-rem-multi' },
        message: 'Initial multi-page',
        parent_version_id: null,
        presentation: multiPageIR as any,
        semantic: JSON.parse(JSON.stringify(getHeadVersion(createAuthoringDocument()).model)),
        version_number: 1,
      },
      history: [],
      project_id: 'p-rem',
      published_version: null,
    };

    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1
        ? state
        : {
            ...state,
            head: {
              ...state.head,
              checksum: checksumB,
              id: 'v-head-2',
              version_number: 2,
            },
          }),
      '/authoring/drafts': () => jsonResponse(201, durableVersion(2, checksumB)),
    });

    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

    expect(screen.getByText('Reporte Trimestral')).toBeTruthy();

    const kpiBtn = screen.getByRole('tab', { name: 'Resumen KPI' });
    const detailsBtn = screen.getByRole('tab', { name: 'Detalle de Ventas' });
    expect(kpiBtn).toBeTruthy();
    expect(detailsBtn).toBeTruthy();

    fireEvent.click(detailsBtn);
    fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy());

    const draftCall = script.calls.find((c) => c.url.includes('/authoring/drafts'));
    expect(draftCall).toBeDefined();
    const draftBody = JSON.parse(String(draftCall!.init?.body));
    expect(draftBody.presentation_ops[0].page_id).toBe('page-details');
    expect(draftBody.presentation_ops[0].kind).toBe('add');
    expect(draftBody.presentation_ops[0].target).toBe('visual');

    expect(screen.getByText('Reporte Trimestral')).toBeTruthy();
  });

  it('allows rolling back prior versions on a reopened remote project with durable history', async () => {
    const reopenedState: RemoteAuthoringState = {
      head: {
        checksum: checksumC,
        created_at: '2026-09-07T00:00:03.000Z',
        created_by: 'alice',
        id: 'v-head-3',
        interaction: JSON.parse(JSON.stringify(getHeadVersion(createAuthoringDocument()).interaction_ir)),
        message: 'v3 head message',
        parent_version_id: 'v-head-2',
        presentation: JSON.parse(JSON.stringify(getHeadVersion(createAuthoringDocument()).presentation_ir)),
        semantic: JSON.parse(JSON.stringify(getHeadVersion(createAuthoringDocument()).model)),
        version_number: 3,
      },
      history: [
        {
          id: 'v-head-1',
          version_number: 1,
          checksum: checksumA,
          parent_version_id: null,
          created_by: 'alice',
          message: 'v1 initial message',
          created_at: '2026-09-07T00:00:01.000Z',
        },
        {
          id: 'v-head-2',
          version_number: 2,
          checksum: checksumB,
          parent_version_id: 'v-head-1',
          created_by: 'alice',
          message: 'v2 added chart',
          created_at: '2026-09-07T00:00:02.000Z',
        },
        {
          id: 'v-head-3',
          version_number: 3,
          checksum: checksumC,
          parent_version_id: 'v-head-2',
          created_by: 'alice',
          message: 'v3 head message',
          created_at: '2026-09-07T00:00:03.000Z',
        },
      ],
      project_id: 'p-rem',
      published_version: null,
    };
    reopenedState.history = reopenedState.history.map((row) => ({ ...remoteState(row.version_number, row.checksum).head, ...row }));

    const script = makeScriptedFetch();
    let authoringGets = 0;
    script.setRoutes({
      '/authoring': () => jsonResponse(200, ++authoringGets === 1
        ? reopenedState
        : {
            ...reopenedState,
            head: {
              ...reopenedState.head,
              checksum: checksumA,
              id: 'v-head-4',
              version_number: 4,
            },
          }),
      '/authoring/rollback': () => jsonResponse(201, durableVersion(4, checksumA)),
    });

    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: /Versiones 3/ }));
    expect(screen.getByText(/v1 initial message/)).toBeTruthy();
    expect(screen.getByText(/v2 added chart/)).toBeTruthy();
    expect(screen.getByText(/v3 head message/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Ver versión 1' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Restaurar versión 1' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Restaurar versión 1' }));
    await waitFor(() => expect(screen.getByText(/Versión de trabajo v4/)).toBeTruthy());

    const rollbackCall = script.calls.find((c) => c.url.includes('/authoring/rollback'));
    expect(rollbackCall).toBeDefined();
    const rollbackBody = JSON.parse(String(rollbackCall!.init?.body));
    expect(rollbackBody).toEqual({
      base_checksum: checksumC,
      base_version: 3,
      message: 'Restaurar v1',
      target_version: 1,
    });
  });

  it('generates remote viewer links with project, version, and publication identity and strictly no localVersion', async () => {
    const originalUrl = window.location.href;
    window.history.replaceState(null, '', '/?localVersion=999&other=test');

    try {
      const stateWithPublished = remoteState(1, checksumA);
      stateWithPublished.published_version = 1;
      const script = makeScriptedFetch();
      script.setRoutes({
        '/authoring': () => jsonResponse(200, stateWithPublished),
      });

      render(
        <VisualAuthoringEditor
          initialDocument={createAuthoringDocument()}
          remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-rem' }}
        />,
      );
      await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());

      const viewLink = screen.getByText('Vista') as HTMLAnchorElement;
      expect(viewLink.tagName.toLowerCase()).toBe('a');
      const href = viewLink.getAttribute('href') ?? '';

      expect(href).toContain('mode=viewer');
      expect(href).toContain('project=p-rem');
      expect(href).toContain('version=v-head-1');
      expect(href).toContain('endpoint=https%3A%2F%2Fdataviz.example.com%2Fapi%2Fversions%2Fv-head-1%2Fruntime');
      expect(href).toContain('publication=1');
      expect(href).not.toContain('localVersion');
    } finally {
      window.history.replaceState(null, '', originalUrl);
    }
  });

  it('rejects unknown fields in operations across semantic and presentation boundaries', () => {
    expect(() =>
      validateCanonicalOperation({
        extra_carrier: 'MALICIOUS',
        kind: 'add',
        name: 'Sales',
        payload: { data_type: 'decimal', expression: { kind: 'literal', value: 1 }, name: 'Sales' },
        target: 'metric',
      }),
    ).toThrow(/unknown field "extra_carrier"/);

    expect(() =>
      validateRemotePresentationOperation({
        injected: true,
        kind: 'remove',
        name: 'vis-1',
        target: 'visual',
      }),
    ).toThrow(/unknown field "injected"/);
  });

  it('rejects forbidden carrier keys inside PresentationIR metadata, InteractionIR metadata, and navigation parameters', () => {
    expect(() =>
      validateCanonicalPresentationIR({
        metadata: { raw_sql: 'SELECT 1' },
        schema_version: CANONICAL_CONTRACT.presentation.schema_version,
      }),
    ).toThrow(/presentation metadata properties contains forbidden carrier key\(s\): raw_sql/);

    expect(() =>
      validateCanonicalInteractionIR({
        metadata: { password: 'hunter2' },
        schema_version: CANONICAL_CONTRACT.interaction.schema_version,
      }),
    ).toThrow(/interaction metadata properties contains forbidden carrier key\(s\): password/);

    expect(() =>
      validateCanonicalPageInteraction({
        navigations: [{ action_id: 'a1', trigger_source_id: 'v1', kind: 'page_nav', parameters: { token: 'abc' } }],
        page_id: 'p1',
      }),
    ).toThrow(/navigation parameters properties contains forbidden carrier key\(s\): token/);
  });

  it('rejects nested objects inside metadata and navigation parameters', () => {
    expect(() =>
      validateCanonicalPresentationIR({
        metadata: { nested: { sub: 1 } },
        schema_version: CANONICAL_CONTRACT.presentation.schema_version,
      }),
    ).toThrow(/presentation metadata property "nested" must be a scalar or list of scalars/);

    expect(() =>
      validateCanonicalInteractionIR({
        metadata: { nested: { sub: 1 } },
        schema_version: CANONICAL_CONTRACT.interaction.schema_version,
      }),
    ).toThrow(/interaction metadata property "nested" must be a scalar or list of scalars/);

    expect(() =>
      validateCanonicalPageInteraction({
        navigations: [{ action_id: 'a1', trigger_source_id: 'v1', kind: 'page_nav', parameters: { nested: { sub: 1 } } }],
        page_id: 'p1',
      }),
    ).toThrow(/navigation parameters property "nested" must be a scalar or list of scalars/);
  });

  it('accepts importer provenance but rejects carriers inside it', () => {
    const source = { artifact_hash: 'a'.repeat(64), artifact_path: 'source.twbx', origin: 'tableau', source_ast_schema_version: '2.0.0' };
    const presentation = (metadata: unknown) => () => validateCanonicalPresentationIR({
      metadata, schema_version: CANONICAL_CONTRACT.presentation.schema_version,
    });
    const interaction = (metadata: unknown) => () => validateCanonicalInteractionIR({
      metadata, schema_version: CANONICAL_CONTRACT.interaction.schema_version,
    });
    for (const validate of [presentation, interaction]) {
      expect(validate({ origin: 'tableau', source })).not.toThrow();
      expect(validate({ source: { ...source, password: 'x' } })).toThrow(/property "source"/);
      expect(validate({ source: { ...source, nested: {} } })).toThrow(/property "source"/);
    }
  });

  it('accepts the null targets that the contract serializes', () => {
    const page = (target: unknown) => () => validateCanonicalPageInteraction({
      navigations: [{ action_id: 'a1', kind: 'back', target_page_id: target, target_url: target, trigger_source_id: 'v1' }],
      page_id: 'p1',
      tooltips: [{ source_visual_id: 'v1', target_page_id: target, tooltip_id: 't1' }],
    });
    expect(page(null)).not.toThrow();
    expect(page(7)).toThrow(/target_page_id must be a string/);
  });

  it('accepts scalar metadata and navigation parameters', () => {
    expect(() =>
      validateCanonicalPresentationIR({
        metadata: { locale: 'es', migrated_from: 'tableau' },
        schema_version: CANONICAL_CONTRACT.presentation.schema_version,
      }),
    ).not.toThrow();
    expect(() =>
      validateCanonicalInteractionIR({
        metadata: { origin: 'sample-superstore' },
        schema_version: CANONICAL_CONTRACT.interaction.schema_version,
      }),
    ).not.toThrow();
    expect(() =>
      validateCanonicalPageInteraction({
        navigations: [{ action_id: 'a1', trigger_source_id: 'v1', kind: 'page_nav', parameters: { delay_ms: 250 } }],
        page_id: 'p1',
      }),
    ).not.toThrow();
  });
});

describe('AuthoringEntry entrypoints and remote detection', () => {
  it('activates remote mode when projectId prop is provided', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, remoteState(1, checksumA)),
    });

    render(
      <AuthoringEntry
        projectId="p-prop"
        endpoint="https://dataviz.example.com"
        remote={{ endpoint: 'https://dataviz.example.com', fetchImpl: script.impl, projectId: 'p-prop' }}
      />,
    );
    await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
    expect(screen.getByText('No disponible: los datos de este proyecto se administran en el servicio.')).toBeTruthy();
  });

  it('activates remote mode via window.__DATAVIZ_CONFIG__', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, remoteState(1, checksumA)),
    });
    const originalFetch = window.fetch;
    window.fetch = script.impl;
    (window as any).__DATAVIZ_CONFIG__ = {
      authoring: {
        endpoint: 'https://dataviz.example.com',
        projectId: 'p-global',
      },
    };

    try {
      render(<AuthoringEntry />);
      await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
      expect(screen.getByText('No disponible: los datos de este proyecto se administran en el servicio.')).toBeTruthy();
    } finally {
      delete (window as any).__DATAVIZ_CONFIG__;
      window.fetch = originalFetch;
    }
  });

  it('activates remote mode via URL query param ?project=p-url', async () => {
    const script = makeScriptedFetch();
    script.setRoutes({
      '/authoring': () => jsonResponse(200, remoteState(1, checksumA)),
    });
    const originalFetch = window.fetch;
    window.fetch = script.impl;

    const originalUrl = window.location.href;
    window.history.replaceState(null, '', '/?project=p-url&endpoint=https%3A%2F%2Fdataviz.example.com');

    try {
      render(<AuthoringEntry />);
      await waitFor(() => expect(screen.getByText('Guardado en el servicio')).toBeTruthy());
      expect(screen.getByText('No disponible: los datos de este proyecto se administran en el servicio.')).toBeTruthy();
    } finally {
      window.history.replaceState(null, '', originalUrl);
      window.fetch = originalFetch;
    }
  });

  it('falls back to local/demo mode when no remote configuration is present', async () => {
    render(<AuthoringEntry />);
    await expect(screen.findByText('Guardado local')).resolves.toBeTruthy();
    const fileInput = screen.getByLabelText('Importar archivo CSV local') as HTMLInputElement;
    expect(fileInput.disabled).toBe(false);
  });
});
