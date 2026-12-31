import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from './app';
import { DataConnectionsPanel } from './connections/DataConnectionsPanel';
import { fetchMotionArtifact } from './motion/client';
import type { MotionJob } from './motion/client';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION } from './runtime/types';
import type { VisualSpec } from './runtime/types';
import { CartesianVisual } from './visuals/base/CartesianVisual';
import { maxOf, minOf } from './visuals/base/chartPrimitives';
import { buildMatrixPivot } from './visuals/advanced/MatrixVisual';
import { AccessPanel } from './workspaces/AccessPanel';
import { WorkspaceApi } from './workspaces/api';
import { WorkspaceCatalog } from './workspaces/WorkspaceCatalog';

afterEach(() => {
  cleanup();
  document.querySelectorAll('base').forEach((element) => element.remove());
});

const response = (body: unknown, status = 200): Response => Response.json(body, { status });
const flush = () => act(async () => { await new Promise((resolve) => { setTimeout(resolve, 0); }); });

function deferred<T>() {
  const handle: { settle: (value: T) => void } = { settle: () => {} };
  const promise = new Promise<T>((resolve) => { handle.settle = resolve; });
  return { promise, resolve: (value: T) => handle.settle(value) };
}

interface SentQuery { select: { alias: string }[] }

function reportPayload(visuals: VisualSpec[], values: RuntimePayload['results']['visuals']): RuntimePayload {
  return {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals, interactions: [] },
    results: { schema_version: '2.0.0', visuals: values },
  };
}

const card = (name: string, page: string): VisualSpec => ({
  name, kind: 'card', page, data_roles: { value: 'measure:Total' }, query: { from_datasource: 'orders', select: [{ alias: name }] },
});
const regionSlicer: VisualSpec = {
  name: 'region', kind: 'slicer', page: 'Overview', data_roles: { filter_target: 'field:Region' },
  query: { from_datasource: 'orders', select: [{ alias: 'region' }] },
};

function recordingFetch() {
  const aliases: string[] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(init.body ?? '{}') as { queries: SentQuery[] };
    aliases.push(...queries.flatMap((query) => query.select.map((item) => item.alias)));
    return response({ results: queries.map(() => ({ dataset: { rows: [{ Total: 7 }] }, status: 200 })) });
  });
  return { aliases, fetchImpl };
}

describe('FE-01 default slicer targets stay on the source page', () => {
  it('refreshes only same-page visuals when the plan has no explicit interaction rules', async () => {
    const payload = reportPayload(
      [regionSlicer, card('Same Page', 'Overview'), card('Other Page', 'Detail')],
      { region: { 'field:Region': ['North', 'South'] }, 'Same Page': { 'measure:Total': 1 }, 'Other Page': { 'measure:Total': 2 } },
    );
    const { aliases, fetchImpl } = recordingFetch();
    render(<App initialPayload={payload} versionId="v1" fetchImpl={fetchImpl} />);
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'North' } });
    await waitFor(() => expect(aliases).toContain('Same Page'));
    await flush();
    expect(aliases).not.toContain('Other Page');
  });
});

describe('FE-04 bookmark capture does not re-query', () => {
  it('marks the captured bookmark active without sending runtime queries', async () => {
    const payload = reportPayload(
      [regionSlicer, card('Same Page', 'Overview')],
      { region: { 'field:Region': ['North', 'South'] }, 'Same Page': { 'measure:Total': 1 } },
    );
    const { fetchImpl } = recordingFetch();
    render(<App initialPayload={payload} versionId="v1" fetchImpl={fetchImpl} persistBookmarks={false} />);
    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Baseline' } });
    const before = fetchImpl.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
    const option = await screen.findByRole('option', { name: /Baseline/ });
    await flush();
    expect(option.getAttribute('aria-selected')).toBe('true');
    expect(fetchImpl).toHaveBeenCalledTimes(before);
  });
});

const connectionState = {
  base_version: 2, base_checksum: 'a'.repeat(64), status: 'ready', max_import_bytes: 1024,
  sources: [{ id: 'orders', name: 'Orders', row_count: 2, refresh_modes: ['csv_reimport'],
    schema: [{ name: 'amount', physical_type: 'decimal', nullable: false }] }],
};
const importedVersion = { id: 'draft-3', project_id: 'project', version_number: 3, checksum: 'a'.repeat(64),
  is_active: true, created_at: '2026-11-10T12:00:00Z' };
const connectionToken = () => 'test-token';

describe('FE-02 language toggles never restart side effects', () => {
  it('keeps an in-flight CSV import alive when the locale changes', async () => {
    const pendingImport = deferred<Response>();
    const signals: (AbortSignal | null | undefined)[] = [];
    const fetchImpl = vi.fn(async (_url: string | URL | Request, init?: RequestInit) => {
      const url = String(_url);
      if (url.endsWith('/tabular-sources/uploads')) { return response({ upload_key: 'project/csv/orders.csv', size_bytes: 9 }, 201); }
      if (init?.method === 'DELETE') { return response({ deleted: true }); }
      if (url.includes('/reimport')) { signals.push(init?.signal); return pendingImport.promise; }
      return response(connectionState);
    });
    const onImported = vi.fn();
    const props = { apiBaseUrl: 'https://api.example.test', projectId: 'project', getAccessToken: connectionToken,
      fetchImpl: fetchImpl as unknown as typeof fetch, canImport: true, onImported };
    const view = render(<DataConnectionsPanel {...props} locale="es" />);
    await screen.findByRole('option', { name: 'Orders' });
    fireEvent.change(screen.getByLabelText('CSV de reemplazo'), { target: { files: [new File(['amount\n2\n'], 'orders.csv')] } });
    fireEvent.click(screen.getByRole('button', { name: 'Reimportar CSV' }));
    await waitFor(() => expect(signals).toHaveLength(1));
    const before = fetchImpl.mock.calls.length;
    view.rerender(<DataConnectionsPanel {...props} locale="en" />);
    await flush();
    expect(signals[0]?.aborted).toBe(false);
    expect(fetchImpl).toHaveBeenCalledTimes(before);
    pendingImport.resolve(response({ version: importedVersion, replayed: false, source_rows: 2, target_rows: 2 }, 201));
    await waitFor(() => expect(onImported).toHaveBeenCalledWith(importedVersion));
  });

  it('does not reload the workspace catalog when the locale changes', async () => {
    const service = workspaceService();
    const view = render(<WorkspaceCatalog api={service.api} locale="en" />);
    await screen.findByText('Revenue');
    const before = service.fetchImpl.mock.calls.length;
    view.rerender(<WorkspaceCatalog api={service.api} locale="es" />);
    await flush();
    expect(service.fetchImpl).toHaveBeenCalledTimes(before);
    expect(screen.getByText('Revenue')).toBeTruthy();
  });

  it('does not reload the access panel or steal focus when the locale changes', async () => {
    const service = workspaceService();
    const props = { api: service.api, target: { workspaceId: 'tenant_a' }, title: 'Access', onClose: () => {} };
    const view = render(<AccessPanel {...props} locale="en" />);
    await screen.findByText('owner-sub');
    const field = screen.getAllByRole('textbox')[0];
    field.focus();
    const before = service.fetchImpl.mock.calls.length;
    view.rerender(<AccessPanel {...props} locale="es" />);
    await flush();
    expect(service.fetchImpl).toHaveBeenCalledTimes(before);
    expect(document.activeElement).toBe(field);
  });
});

const ownerCaps = { edit: true, manage: true, publish: true, request_publish: true, view: true };
const catalogProject = (id: string, name: string) => ({
  capabilities: ownerCaps, created_at: '2026-11-01T00:00:00Z', description: null, draft: null, id, name, published: null, role: 'owner',
});

function workspaceService(options: { firstPage?: unknown[]; cursor?: string | null; nextPage?: Promise<Response> } = {}) {
  const pageSignals: (AbortSignal | null | undefined)[] = [];
  const fetchImpl = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
    const path = String(url).replace('https://api.test', '');
    if (path === '/api/workspaces') {
      return response({ items: [{ can_create_project: true, capabilities: ownerCaps, id: 'tenant_a', name: 'Acme', role: 'owner' }] });
    }
    if (path.startsWith('/api/workspaces/tenant_a/projects?') && path.includes('cursor=')) {
      pageSignals.push(init?.signal);
      return options.nextPage ?? response({ items: [], next_cursor: null, workspace_id: 'tenant_a' });
    }
    if (path.startsWith('/api/workspaces/tenant_a/projects')) {
      return response({ items: options.firstPage ?? [catalogProject('p1', 'Revenue')], next_cursor: options.cursor ?? null, workspace_id: 'tenant_a' });
    }
    if (path.split('?')[0].endsWith('/members')) {
      return response({ items: [{ granted_at: null, is_self: true, permissions: [], principal_id: 'owner-sub', role: 'owner' }], next_cursor: null });
    }
    if (path.split('?')[0].endsWith('/invitations')) { return response({ items: [] }); }
    return response({ error: 'NOT_FOUND' }, 404);
  });
  const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test/', fetchImpl: fetchImpl as unknown as typeof fetch, getAccessToken: () => 'access-token' });
  return { api, fetchImpl, pageSignals };
}

describe('WorkspaceCatalog load more', () => {
  it('deduplicates repeated projects across pages', async () => {
    const service = workspaceService({
      cursor: 'c1',
      nextPage: Promise.resolve(response({ items: [catalogProject('p1', 'Revenue'), catalogProject('p3', 'Costs')], next_cursor: null, workspace_id: 'tenant_a' })),
    });
    render(<WorkspaceCatalog api={service.api} locale="en" />);
    await screen.findByText('Revenue');
    fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await screen.findByText('Costs');
    expect(screen.getAllByText('Revenue')).toHaveLength(1);
  });

  it('aborts and ignores a stale page when the catalog reloads for another API', async () => {
    const stalePage = deferred<Response>();
    const first = workspaceService({ cursor: 'c1', nextPage: stalePage.promise });
    const view = render(<WorkspaceCatalog api={first.api} locale="en" />);
    await screen.findByText('Revenue');
    fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => expect(first.pageSignals).toHaveLength(1));
    const second = workspaceService({ firstPage: [catalogProject('p2', 'Margin')] });
    view.rerender(<WorkspaceCatalog api={second.api} locale="en" />);
    await screen.findByText('Margin');
    expect(first.pageSignals[0]?.aborted).toBe(true);
    stalePage.resolve(response({ items: [catalogProject('p9', 'Stale')], next_cursor: null, workspace_id: 'tenant_a' }));
    await flush();
    expect(screen.queryByText('Stale')).toBeNull();
  });
});

describe('FE-03 cartesian scale safety', () => {
  it('finds extrema of arrays too large for argument spreading', () => {
    const values = Array.from({ length: 500_000 }, (_, index) => index % 1000);
    values[250_000] = 5000;
    values[1] = -3;
    expect(() => Math.max(...values)).toThrow(RangeError);
    expect(maxOf(values)).toBe(5000);
    expect(minOf(values)).toBe(-3);
    expect(maxOf([], 0)).toBe(0);
    expect(maxOf([])).toBe(Number.NEGATIVE_INFINITY);
    expect(minOf([])).toBe(Number.POSITIVE_INFINITY);
  });

  it('renders a very large horizontal bar dataset', () => {
    const size = 300_000;
    const { container } = render(<CartesianVisual variant="bar" visual={{
      geometry: {}, kind: 'bar', name: 'big', supported: true, title: 'Big',
      roles: {
        category: { data: Array.from({ length: size }, (_, index) => `c${index}`), ref: 'field:Name' },
        x_axis: { data: Array.from({ length: size }, (_, index) => index), ref: 'measure:Sales' },
      },
    }} />);
    expect(container.textContent).toContain(`Top 30 de ${size} por valor`);
  });

  it('adds rows that share a category and a series and stacks them in one series order', () => {
    const { container } = render(<CartesianVisual variant="stacked_column" visual={{
      geometry: {}, kind: 'stacked_column', name: 'stack', supported: true, title: 'Stack',
      roles: {
        x_axis: { data: ['A', 'A', 'B', 'A', 'B'], ref: 'field:Region' },
        y_axis: { data: [10, 5, 4, 99, 6], ref: 'measure:Units' },
        series: { data: ['s1', 's2', 's1', 's1', 's2'], ref: 'field:Segment' },
      },
    }} />);
    const bars = [...container.querySelectorAll<SVGPathElement>('path.dv-bar')];
    expect(bars.map((bar) => bar.querySelector('title')?.textContent)).toEqual(['A / s1: 109', 'B / s1: 4', 'A / s2: 5', 'B / s2: 6']);
    const stackHeights = bars.map((bar) => {
      const numbers = (bar.getAttribute('d') ?? '').match(/-?\d+(?:\.\d+)?/g)?.map(Number) ?? [];
      return (numbers[3] ?? 0) - (numbers[1] ?? 0);
    });
    const unit = stackHeights[0] / 109;
    expect(stackHeights.map((height) => Math.round(height / unit))).toEqual([109, 4, 5, 6]);
    expect(new Set(bars.filter((bar) => bar.dataset.stackCategory === 'A').map((bar) => /^M([\d.]+),/.exec(bar.getAttribute('d') ?? '')?.[1])).size).toBe(1);
    const horizontal = render(<CartesianVisual variant="stacked_bar" visual={{
      geometry: {}, kind: 'stacked_bar', name: 'hstack', supported: true, title: 'HStack',
      roles: {
        category: { data: ['A', 'A', 'A'], ref: 'field:Region' },
        x_axis: { data: [10, 99, 5], ref: 'measure:Units' },
        series: { data: ['s1', 's1', 's2'], ref: 'field:Segment' },
      },
    }} />);
    const segments = [...horizontal.container.querySelectorAll('rect.dv-bar > title')].map((node) => node.textContent);
    expect(segments).toEqual(['A / s1: 109', 'A / s2: 5']);
  });
});

describe('MatrixVisual pivot keys', () => {
  it('never collides labels that contain the old separator', () => {
    const pivot = buildMatrixPivot([
      { row: 'a:::b', col: 'c', value: 1 },
      { row: 'a', col: 'b:::c', value: 2 },
    ], 'row', 'col', 'value');
    const cell = (row: string, col: string) => pivot.cells[pivot.rowHeaders.indexOf(row)]?.[pivot.colHeaders.indexOf(col)]?.value;
    expect(cell('a:::b', 'c')).toBe(1);
    expect(cell('a', 'b:::c')).toBe(2);
    expect(cell('a:::b', 'b:::c')).toBeNull();
    expect(pivot.grandTotal).toBe(3);
  });
});

describe('motion artifact bearer requests', () => {
  const job: MotionJob = { job_id: 'job-1', status: 'completed', snapshot_id: 'snap-1', spec_hash: 'b'.repeat(64) };

  it('refuses to send the bearer token when the document base points to another origin', async () => {
    const base = document.createElement('base');
    base.href = 'https://evil.example/';
    document.head.append(base);
    const fetchImpl = vi.fn(async () => new Response('video'));
    await expect(fetchMotionArtifact({ projectId: 'p1', authToken: 'fixture-token' }, job, 'video', undefined, fetchImpl as unknown as typeof fetch))
      .rejects.toMatchObject({ kind: 'config' });
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it('keeps sending authorized requests to the configured API origin', async () => {
    const fetchImpl = vi.fn(async () => new Response('video'));
    const blob = await fetchMotionArtifact({ projectId: 'p1', authToken: 'fixture-token', baseUrl: 'https://api.example.test' }, job, 'video', undefined, fetchImpl as unknown as typeof fetch);
    await expect(blob.text()).resolves.toBe('video');
    expect(fetchImpl).toHaveBeenCalledWith('https://api.example.test/api/projects/p1/motion/job-1/video', expect.objectContaining({
      headers: { Authorization: 'Bearer fixture-token' }, redirect: 'error',
    }));
  });
});
