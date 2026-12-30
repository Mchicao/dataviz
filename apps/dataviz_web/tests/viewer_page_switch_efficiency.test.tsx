import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';

import { App } from '../src/app';
import type { RuntimeFetch, RuntimeFetchInit, RuntimePayload, RuntimeResponse } from '../src/runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const FIRST_TOKEN = 'a'.repeat(64);
const UPDATED_TOKEN = 'b'.repeat(64);
function payload(pages = 2): RuntimePayload {
  const visuals = Array.from({ length: pages * 12 }, (_, index) => ({
    name: `visual-${index}`,
    title: `Visual ${index}`,
    page: `Page ${Math.floor(index / 12)}`,
    kind: index % 12 === 0 ? 'slicer' : index % 12 === 1 ? 'bar' : 'card',
    geometry: { x: index % 4 * 300, y: Math.floor(index % 12 / 4) * 240, width: 290, height: 230 },
    data_roles: index % 12 === 0 ? { filter_target: 'field:Category' }
      : index % 12 === 1 ? { y_axis: 'field:Category', x_axis: 'measure:Sales' } : { value: 'measure:Sales' },
    query: { from_datasource: 'synthetic', select: [] },
  }));
  return {
    plan: {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals,
      interactions: [{ name: 'filter-2', source: 'visual-0', target: 'visual-2', kind: 'filter' }],
    },
    results: {
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: Object.fromEntries(visuals.map((visual, index) => [visual.name, {
        'field:Category': Array.from({ length: 40 }, (_, category) => `Category ${category}`),
        'measure:Sales': index % 12 === 1 ? Array.from({ length: 40 }, (_, value) => 100 + value) : 42,
      }])),
    },
  };
}

function pagePayload(report: RuntimePayload, page: string, token = FIRST_TOKEN): RuntimePayload {
  return {
    ...report,
    page_id: page,
    materialization_token: token,
    results: {
      ...report.results,
      visuals: Object.fromEntries(report.plan.visuals.filter((visual) => visual.page === page)
        .map((visual) => [visual.name, report.results.visuals[visual.name]])),
    },
  };
}

function pageResults(report: RuntimePayload, page: string, token = FIRST_TOKEN) {
  const { page_id, materialization_token, results } = pagePayload(report, page, token);
  return { page_id, materialization_token, results };
}

function batch(init: RuntimeFetchInit, sales: (filters: readonly unknown[]) => number): RuntimeResponse {
  const { queries } = JSON.parse(init.body ?? '{}') as { queries: { filters: unknown[] }[] };
  return json({ results: queries.map(({ filters }) => ({ dataset: { rows: [{ Sales: sales(filters) }] }, status: 200 })) });
}

function json(body: unknown): RuntimeResponse {
  return { json: async () => body, ok: true, status: 200, statusText: '' };
}

function navigate(page: number): void {
  fireEvent.click(screen.getByRole('button', { name: `Página ${page}`, exact: true }));
}

test('keeps only the active page mounted without fetching on navigation', () => {
  const fetchImpl = vi.fn();
  const { container } = render(<App initialPayload={payload()} fetchImpl={fetchImpl} />);
  const previous = container.querySelector('.dv-visual');
  const page = [...container.querySelectorAll('.dv-page-nav button')].find((button) => button.textContent === 'Página 1');
  fireEvent.click(page!);
  expect(previous?.isConnected).toBe(false);
  expect(container.querySelector<HTMLElement>('.dv-page')?.dataset.page).toBe('Page 1');
  expect(container.querySelectorAll('.dv-page')).toHaveLength(1);
  expect(container.querySelectorAll('.dv-visual')).toHaveLength(12);
  expect(container.textContent).not.toContain('Visual 0');
  expect(fetchImpl).not.toHaveBeenCalled();
});

test('preserves pending interaction queries, results and slicer state across page switches', async () => {
  let complete: ((response: RuntimeResponse) => void) | undefined;
  const response = new Promise<RuntimeResponse>((resolve) => {complete = resolve;});
  const fetchImpl = vi.fn<RuntimeFetch>(() => response);
  const { container } = render(<App initialPayload={payload()} fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Category 1' } });
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledOnce());
  const signal = fetchImpl.mock.calls[0][1].signal;

  fireEvent.click(screen.getByRole('button', { name: 'Página 1', exact: true }));
  expect(signal?.aborted).toBe(false);
  expect(container.querySelectorAll('.dv-visual')).toHaveLength(12);
  expect(screen.getByRole('status').textContent).toContain('Datos actualizando');
  expect(screen.getByRole('combobox')).toHaveProperty('value', '');

  await act(async () => {
    complete?.({ json: async () => ({ results: [{ dataset: { rows: [{ Sales: 84 }] }, status: 200 }] }), ok: true, status: 200, statusText: '' });
  });
  expect(screen.getByRole('figure', { name: 'Visual 14: 42' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Página 0', exact: true }));
  expect(screen.getByRole('combobox')).toHaveProperty('value', 'Category 1');
  expect(screen.getByRole('figure', { name: 'Visual 2: 84' })).toBeTruthy();
  expect(screen.getByRole('status').textContent).toContain('Datos listos');
  expect(screen.getByRole('status').textContent).toContain('Filtros 1');
  expect(fetchImpl).toHaveBeenCalledOnce();
});

test('opens on the first visible page with one request', async () => {
  const report = payload();
  const data = { ...report, plan: { ...report.plan, metadata: { hidden_pages: ['Page 0'] } } };
  const fetchImpl = vi.fn<RuntimeFetch>(async () => json(pagePayload(data, 'Page 1')));
  render(<App fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);

  await expect(screen.findByRole('figure', { name: 'Visual 14: 42' })).resolves.toBeTruthy();
  expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual(['/api/versions/v1/runtime?first_page=true']);
});

test('loads the first page, deduplicates navigation and retains cross-page filter results', async () => {
  const report = payload();
  const data = { ...report, plan: { ...report.plan, interactions: [
    ...(report.plan.interactions ?? []), { name: 'filter-14', source: 'visual-0', target: 'visual-14', kind: 'filter' },
  ] } };
  let completePage: ((response: RuntimeResponse) => void) | undefined;
  const pendingPage = new Promise<RuntimeResponse>((resolve) => {completePage = resolve;});
  const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
    if (init.method === 'POST') {
      return batch(init, (filters) => (filters.length ? 84 : 42));
    }
    return url.endsWith('?first_page=true') ? json(pagePayload(data, 'Page 0')) : pendingPage;
  });
  const { container } = render(<App fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);

  await expect(screen.findByRole('figure', { name: 'Visual 2: 42' })).resolves.toBeTruthy();
  expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual(['/api/versions/v1/runtime?first_page=true']);
  expect(container.querySelectorAll('.dv-visual')).toHaveLength(12);
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Category 1' } });
  await expect(screen.findByRole('figure', { name: 'Visual 2: 84' })).resolves.toBeTruthy();
  expect(JSON.parse(fetchImpl.mock.calls[1][1].body ?? '').queries[0].filters).toEqual([
    { expression: { kind: 'field_ref', name: 'Category' }, op: 'eq', values: ['Category 1'] },
  ]);

  navigate(1);
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(3));
  expect(container.querySelectorAll('.dv-visual')).toHaveLength(0);
  expect(screen.getByRole('status').textContent).toContain('Datos cargando');
  navigate(0);
  expect(screen.getByRole('combobox')).toHaveProperty('value', 'Category 1');
  navigate(1);
  await act(async () => {completePage?.(json(pageResults(data, 'Page 1')));});
  expect(screen.getByRole('figure', { name: 'Visual 14: 84' })).toBeTruthy();
  expect(screen.getByRole('figure', { name: 'Visual 15: 42' })).toBeTruthy();
  expect(container.querySelectorAll('.dv-page')).toHaveLength(1);
  navigate(0);
  expect(screen.getByRole('combobox')).toHaveProperty('value', 'Category 1');
  expect(screen.getByRole('figure', { name: 'Visual 2: 84' })).toBeTruthy();
  navigate(1);
  expect(screen.getByRole('figure', { name: 'Visual 14: 84' })).toBeTruthy();
  expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
    '/api/versions/v1/runtime?first_page=true',
    `/api/versions/v1/queries?materialization_token=${FIRST_TOKEN}`,
    `/api/versions/v1/runtime?page=Page+1&materialization_token=${FIRST_TOKEN}&results_only=true`,
  ]);

  navigate(0);
  fireEvent.click(screen.getByRole('button', { name: 'Limpiar filtros' }));
  await expect(screen.findByRole('figure', { name: 'Visual 2: 42' })).resolves.toBeTruthy();
  navigate(1);
  expect(screen.getByRole('figure', { name: 'Visual 14: 42' })).toBeTruthy();
  expect(fetchImpl.mock.calls.filter(([, init]) => init.method === 'GET')).toHaveLength(2);
});

test('loads one plan across five pages without query posts or refetching cached pages', async () => {
  const report = payload(5);
  const fetchImpl = vi.fn<RuntimeFetch>(async (url) => {
    const params = new URL(url, 'https://example.test').searchParams;
    const page = params.get('page') ?? 'Page 0';
    return json(params.get('results_only') === 'true' ? pageResults(report, page) : pagePayload(report, page));
  });
  render(<App fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });
  for (const index of [1, 2, 3, 4, 1, 0]) {
    navigate(index);
    await screen.findByRole('figure', { name: `Visual ${index * 12 + 2}: 42` });
  }
  expect(fetchImpl.mock.calls.map(([url, init]) => [init.method, url])).toEqual([
    ['GET', '/api/versions/v1/runtime?first_page=true'],
    ...[1, 2, 3, 4].map((index) => [
      'GET', `/api/versions/v1/runtime?page=Page+${index}&materialization_token=${FIRST_TOKEN}&results_only=true`,
    ]),
  ]);
});

test('loads a report tooltip page on demand and reuses it for navigation', async () => {
  const report = payload();
  const data = { ...report, plan: { ...report.plan, metadata: { tooltips: [
    { source_visual_id: 'visual-2', target_page_id: 'Page 1', kind: 'report_page' },
  ] } } };
  const fetchImpl = vi.fn<RuntimeFetch>(async (url) => json(pagePayload(data, url.endsWith('?first_page=true') ? 'Page 0' : 'Page 1')));
  render(<App fetchImpl={fetchImpl} versionId="v1" />);
  fireEvent.click(await screen.findByRole('button', { name: 'Vista previa de detalle para Visual 2' }));
  await expect(screen.findByRole('figure', { name: 'Visual 14: 42' })).resolves.toBeTruthy();
  expect(screen.getByRole('tooltip').textContent).toContain('Página 1');
  fireEvent.click(screen.getByRole('button', { name: 'Cerrar vista previa' }));
  navigate(1);
  expect(screen.getByRole('figure', { name: 'Visual 14: 42' })).toBeTruthy();
  expect(fetchImpl).toHaveBeenCalledTimes(2);
});

test('aborts page requests and starts a new page cache when the principal changes', async () => {
  const data = payload();
  const alice = pagePayload(data, 'Page 1');
  const bob = { ...alice, results: { ...alice.results, visuals: {
    ...alice.results.visuals, 'visual-14': { 'measure:Sales': 99 },
  } } };
  let complete: ((response: RuntimeResponse) => void) | undefined;
  const pending = new Promise<RuntimeResponse>((resolve) => {complete = resolve;});
  const fetchImpl = vi.fn<RuntimeFetch>((url, init) => {
    if (url.endsWith('?first_page=true')) {return Promise.resolve(json(pagePayload(data, 'Page 0')));}
    return init.headers?.Authorization === 'Bearer alice' ? pending : Promise.resolve(json(bob));
  });
  const { rerender } = render(<App authToken="alice" fetchImpl={fetchImpl} versionId="v1" />);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });
  navigate(1);
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2));
  const signal = fetchImpl.mock.calls[1][1].signal;
  rerender(<App authToken="bob" fetchImpl={fetchImpl} versionId="v1" />);
  expect(signal?.aborted).toBe(true);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });
  navigate(1);
  await expect(screen.findByRole('figure', { name: 'Visual 14: 99' })).resolves.toBeTruthy();
  await act(async () => {complete?.(json(alice));});
  expect(screen.getByRole('figure', { name: 'Visual 14: 99' })).toBeTruthy();
  expect(screen.queryByRole('figure', { name: 'Visual 14: 42' })).toBeNull();
  expect(fetchImpl).toHaveBeenCalledTimes(4);
});

test('discards cached pages and reopens the report after same-version rematerialization', async () => {
  const original = payload();
  const replacement = {
    ...original,
    plan: { ...original.plan, visuals: original.plan.visuals.map((visual) => ({ ...visual, title: `New ${visual.title}` })) },
    results: { ...original.results, visuals: { ...original.results.visuals, 'visual-14': { 'measure:Sales': 99 } } },
  };
  let materialized = false;
  const fetchImpl = vi.fn<RuntimeFetch>(async (url) => {
    const page = url.endsWith('?first_page=true') ? 'Page 0' : 'Page 1';
    if (page === 'Page 1') {return json(pageResults(replacement, page, UPDATED_TOKEN));}
    return json(materialized ? pagePayload(replacement, page, UPDATED_TOKEN) : pagePayload(original, page));
  });
  render(<App fetchImpl={fetchImpl} versionId="v1" />);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });

  materialized = true;
  navigate(1);
  await expect(screen.findByRole('figure', { name: 'New Visual 2: 42' })).resolves.toBeTruthy();
  expect(screen.queryByRole('figure', { name: 'Visual 14: 99' })).toBeNull();
  navigate(1);
  await expect(screen.findByRole('figure', { name: 'New Visual 14: 99' })).resolves.toBeTruthy();
  expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
    '/api/versions/v1/runtime?first_page=true', `/api/versions/v1/runtime?page=Page+1&materialization_token=${FIRST_TOKEN}&results_only=true`,
    '/api/versions/v1/runtime?first_page=true', `/api/versions/v1/runtime?page=Page+1&materialization_token=${UPDATED_TOKEN}&results_only=true`,
  ]);
});

test('a bookmark checks a lazy page slicer before sending its first query', async () => {
  const report = payload();
  const bookmarks = [{ id: 'saved', name: 'Saved detail', target_page_id: 'Page 1', active_filters: {
    'visual-12': { filter_id: 'visual-12', is_interactive_slicer: true, target_field: 'Category', operator: 'equals', values: ['Gone'] },
  } }];
  const data = { ...report, plan: { ...report.plan, bookmarks } };
  const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => init.method === 'POST'
    ? batch(init, (filters) => filters.length ? 0 : 42)
    : json(pagePayload(data, url.endsWith('?first_page=true') ? 'Page 0' : 'Page 1')));
  render(<App fetchImpl={fetchImpl} versionId="v1" />);
  fireEvent.click(await screen.findByRole('button', { name: 'Marcadores personales' }));
  fireEvent.click(await screen.findByRole('option', { name: /Saved detail/ }));
  await screen.findByText(/Gone/, { selector: '.dv-report-notice span' });
  await screen.findByRole('figure', { name: 'Visual 14: 42' });
  const requests = fetchImpl.mock.calls.filter(([, init]) => init.method === 'POST');
  expect(requests.length).toBeGreaterThan(0);
  for (const [, init] of requests) {expect(init.body).not.toContain('Gone');}
});

test('restoring a bookmark from another page refreshes previously filtered cached pages', async () => {
  const report = payload();
  const data = { ...report, plan: { ...report.plan, interactions: [
    ...(report.plan.interactions ?? []), { name: 'filter-14', source: 'visual-0', target: 'visual-14', kind: 'filter' },
  ] } };
  const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
    if (init.method === 'POST') {
      return batch(init, (filters) => (filters.length ? 84 : 42));
    }
    return json(pagePayload(data, url.endsWith('?first_page=true') ? 'Page 0' : 'Page 1'));
  });
  render(<App fetchImpl={fetchImpl} versionId="v1" />);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });
  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Unfiltered' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));

  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Category 1' } });
  await screen.findByRole('figure', { name: 'Visual 2: 84' });
  navigate(1);
  await screen.findByRole('figure', { name: 'Visual 14: 84' });
  fireEvent.click(screen.getByRole('option', { name: /Unfiltered/ }));
  await screen.findByRole('figure', { name: 'Visual 2: 42' });
  navigate(1);
  expect(screen.getByRole('figure', { name: 'Visual 14: 42' })).toBeTruthy();
  expect(fetchImpl.mock.calls.filter(([, init]) => init.method === 'GET')).toHaveLength(2);
});

test.each(['page', 'query', 'query item'] as const)('reopens the report when a stale %s read is rejected with 412', async (stale) => {
  const original = payload();
  const replacement = {
    ...original,
    plan: { ...original.plan, visuals: original.plan.visuals.map((visual) => ({ ...visual, title: `New ${visual.title}` })) },
    results: { ...original.results, visuals: { ...original.results.visuals, 'visual-14': { 'measure:Sales': 99 } } },
  };
  let materialized = false;
  const rejected: RuntimeResponse = { json: async () => ({ error: 'RUNTIME_MATERIALIZATION_CHANGED' }), ok: false, status: 412, statusText: '' };
  const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
    const current = !materialized || !url.includes(FIRST_TOKEN);
    if (init.method === 'POST') {
      if (current) {return batch(init, () => 84);}
      return stale === 'query item' ? json({ results: [{ error: 'RUNTIME_MATERIALIZATION_CHANGED', status: 412 }] }) : rejected;
    }
    if (!current) {return rejected;}
    const page = url.endsWith('?first_page=true') ? 'Page 0' : 'Page 1';
    return json(materialized ? pagePayload(replacement, page, UPDATED_TOKEN) : pagePayload(original, page));
  });
  render(<App fetchImpl={fetchImpl} versionId="v1" />);
  await screen.findByRole('figure', { name: 'Visual 2: 42' });

  materialized = true;
  if (stale === 'page') {navigate(1);}
  else {fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Category 1' } });}
  await expect(screen.findByRole('figure', { name: 'New Visual 2: 42' })).resolves.toBeTruthy();
  navigate(1);
  await expect(screen.findByRole('figure', { name: 'New Visual 14: 99' })).resolves.toBeTruthy();
  expect(fetchImpl.mock.calls.filter(([, init]) => init.method === 'POST')).toHaveLength(stale === 'page' ? 0 : 1);
  expect(fetchImpl.mock.calls.map(([url]) => url).slice(-2)).toEqual([
    '/api/versions/v1/runtime?first_page=true', `/api/versions/v1/runtime?page=Page+1&materialization_token=${UPDATED_TOKEN}&results_only=true`,
  ]);
});
