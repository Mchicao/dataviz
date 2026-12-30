import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App, interactionIRFromPlan } from './app';
import { InteractionEngine } from './interactions/engine';
import { fetchRuntime } from './runtime/client';
import { deriveBookmarkScopeKey } from './report/bookmarkScope';
import { saveScopedBookmarks } from './report/bookmarks';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION } from './runtime/types';
import type { VisualSpec } from './runtime/types';

afterEach(cleanup);

function fixture(visuals: VisualSpec[], interactions: RuntimePayload['plan']['interactions'], values: RuntimePayload['results']['visuals']): RuntimePayload {
  return {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals, interactions },
    results: { schema_version: '2.0.0', visuals: values },
  };
}

const card = (name: string): VisualSpec => ({
  name, kind: 'card', data_roles: { value: 'measure:Total' }, query: { from_datasource: 'orders', select: [{ alias: name }] },
});
const slicer = (name: string, field: string): VisualSpec => ({
  name, kind: 'slicer', data_roles: { filter_target: `field:${field}` }, query: { from_datasource: 'orders', select: [{ alias: name }] },
});
const filterRule = (source: string, target: string) => ({ kind: 'filter', name: `${source}:${target}`, source, target });
const fieldRef = (name: string) => ({ kind: 'field_ref', name });
const response = (body: unknown, status = 200): Response => Response.json(body, { status });

interface SentQuery {
  select: { alias: string }[];
  filters: { expression: { name: string }; values: unknown[] }[];
  group_by?: { name: string }[];
}

const sentQueries = (init: { body?: string }): SentQuery[] => (JSON.parse(init.body ?? '{}') as { queries: SentQuery[] }).queries;
const datasets = (...rows: unknown[][]): Response => response({
  results: rows.map((dataset) => ({ dataset: { rows: dataset }, status: 200 })),
});

function filterFixture() {
  return fixture(
    [slicer('flag', 'Flag'), slicer('region', 'Region'), card('First Chart'), card('Second Chart')],
    [filterRule('flag', 'First Chart'), filterRule('region', 'Second Chart')],
    { flag: { 'field:Flag': [true, false] }, region: { 'field:Region': ['North', 'South'] }, 'First Chart': { 'measure:Total': 3 }, 'Second Chart': { 'measure:Total': 4 } },
  );
}

describe('report interactions', () => {
  it('coalesces changes before query dispatch without losing either target or predicate', async () => {
    const calls: SentQuery[][] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      const queries = sentQueries(init);
      calls.push(queries);
      return datasets(...queries.map(() => [{ Total: 12 }]));
    };
    render(<App initialPayload={filterFixture()} versionId="v1" fetchImpl={fetchImpl} />);
    const [flag, region] = screen.getAllByRole('combobox');
    const option = screen.getByRole<HTMLOptionElement>('option', { name: 'true' });
    fireEvent.change(flag, { target: { value: option.value } });
    fireEvent.change(region, { target: { value: 'North' } });
    await screen.findByRole('figure', { name: 'Second Chart: 12' });
    expect(screen.getByRole('figure', { name: 'First Chart: 12' })).toBeTruthy();
    expect(calls).toHaveLength(1);
    expect(calls[0].map(({ select, filters }) => [select[0].alias, filters[0].values[0]])).toEqual([
      ['First Chart', true], ['Second Chart', 'North'],
    ]);
  });

  it('preserves pending targets and their typed predicates when another slicer changes', async () => {
    let finishFirst = (_response: Response): void => {};
    const first = new Promise<Response>((resolve) => {finishFirst = resolve;});
    const calls: { queries: SentQuery[]; signal?: AbortSignal }[] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      const queries = sentQueries(init);
      calls.push({ queries, signal: init.signal });
      if (calls.length === 1) {return first;}
      return datasets(...queries.map((query) => [{ Total: query.select[0].alias === 'First Chart' ? 10 : 20 }]));
    };
    render(<App initialPayload={filterFixture()} versionId="v1" fetchImpl={fetchImpl} />);
    const [flag, region] = screen.getAllByRole('combobox');
    const trueOption = screen.getByRole<HTMLOptionElement>('option', { name: 'true' });
    fireEvent.change(flag, { target: { value: trueOption.value } });
    await waitFor(() => expect(calls).toHaveLength(1));
    fireEvent.change(region, { target: { value: 'North' } });
    await screen.findByRole('figure', { name: 'First Chart: 10' });
    await screen.findByRole('figure', { name: 'Second Chart: 20' });
    expect(calls[0].signal?.aborted).toBe(true);
    expect(calls).toHaveLength(2);
    expect(calls[1].queries.map((query) => [query.select[0].alias, query.filters[0].values[0]])).toEqual([
      ['First Chart', true],
      ['Second Chart', 'North'],
    ]);
    await act(async () => finishFirst(datasets([{ Total: 99 }])));
    expect(screen.getByRole('figure', { name: 'First Chart: 10' })).toBeTruthy();
  });

  it('applies filter behavior only to its declared targets', () => {
    const { plan } = fixture(
      ['A', 'B', 'C', 'D'].map(card),
      [{ ...filterRule('A', 'D'), kind: 'highlight' }, filterRule('A', 'B')],
      {},
    );
    const engine = new InteractionEngine(interactionIRFromPlan(plan));
    engine.select('A', 'Region', 'North');
    expect(engine.generateAllowlistedQueries('B')).toEqual([{ field: 'Region', operator: 'in', source: 'cross_filter', values: ['North'] }]);
    expect(engine.generateAllowlistedQueries('C')).toEqual([]);
    expect(engine.generateAllowlistedQueries('D')).toEqual([]);
  });

  it('combines pending and explicit cross-page predicates and clears only the active page', async () => {
    const payload = filterFixture();
    const plan = {
      ...payload.plan,
      interactions: [...(payload.plan.interactions ?? []), filterRule('flag', 'Second Chart')],
      visuals: payload.plan.visuals.map((visual) => ({
        ...visual, page: visual.name === 'flag' || visual.name === 'First Chart' ? 'Overview' : 'Detail',
      })),
    };
    let complete = (_response: Response): void => {};
    const pending = new Promise<Response>((resolve) => {complete = resolve;});
    const calls: SentQuery[][] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      const queries = sentQueries(init);
      calls.push(queries);
      if (calls.length === 1) {return pending;}
      return datasets(...queries.map(({ filters }) => [{ Total: filters.length * 10 }]));
    };
    render(<App initialPayload={{ ...payload, plan }} versionId="v1" fetchImpl={fetchImpl} />);
    const flag = screen.getByRole<HTMLOptionElement>('option', { name: 'true' }).value;
    fireEvent.change(screen.getByRole('combobox'), { target: { value: flag } });
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0].map((query) => query.filters.map((filter) => filter.values[0]))).toEqual([[true], [true]]);
    fireEvent.click(screen.getByRole('button', { name: 'Detail' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'North' } });
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1].map((query) => query.filters.map((filter) => filter.values[0]))).toEqual([[true], [true, 'North']]);
    await screen.findByRole('figure', { name: 'Second Chart: 20' });
    await act(async () => complete(datasets([{ Total: 99 }], [{ Total: 99 }])));
    fireEvent.click(screen.getByRole('button', { name: 'Limpiar filtros' }));
    await screen.findByRole('figure', { name: 'Second Chart: 10' });
    fireEvent.click(screen.getByRole('button', { name: 'Overview' }));
    expect(screen.getByRole('combobox')).toHaveProperty('value', flag);
    expect(screen.getByRole('figure', { name: 'First Chart: 10' })).toBeTruthy();
  });

  it('keeps a fallback slicer query out of its own filtered targets', async () => {
    const calls: string[] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      calls.push(...sentQueries(init).map((query) => query.select[0].alias));
      return datasets([{ Total: 9 }]);
    };
    const payload = fixture([slicer('flag', 'Flag'), card('Count')], [], {
      flag: { 'field:Flag': [1, 2] }, Count: { 'measure:Total': 2 },
    });
    render(<App initialPayload={payload} versionId="v1" fetchImpl={fetchImpl} />);
    const first = screen.getByRole<HTMLOptionElement>('option', { name: '1' });
    fireEvent.change(screen.getByRole('combobox'), { target: { value: first.value } });
    await screen.findByRole('figure', { name: 'Count: 9' });
    expect(calls).toEqual(['Count']);
    expect(screen.getByRole('option', { name: '2' })).toBeTruthy();
  });

  it.each([false, true])('keeps the drill query aligned before and after visiting its page (cross-page: %s)', async (crossPage) => {
    const chart: VisualSpec = {
      name: 'Sales', kind: 'bar', page: crossPage ? 'Detail' : 'Overview',
      data_roles: { x_axis: 'measure:Total', y_axis: 'field:Category', y_axis_2: 'field:Subcategory' },
      query: {
        from_datasource: 'orders', group_by: ['Category', 'Subcategory'].map(fieldRef),
        select: ['Category', 'Subcategory', 'Total'].map((name) => ({ alias: name, expression: fieldRef(name) })),
      },
    };
    const payload = fixture([slicer('region', 'Region'), chart], [filterRule('region', 'Sales')], {
      region: { 'field:Region': ['North'] },
      Sales: { 'field:Category': ['Furniture'], 'field:Subcategory': ['Chairs'], 'measure:Total': [2] },
    });
    const calls: SentQuery[] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      const queries = sentQueries(init);
      calls.push(...queries);
      return datasets(...queries.map((query) => [{ Category: 'Technology', Subcategory: query.filters.length ? 'Laptops' : 'Chairs', Total: 7 }]));
    };
    render(<App initialPayload={{ ...payload, plan: { ...payload.plan, metadata: { drill_paths: [{ levels: ['Category', 'Subcategory'] }] } } }} versionId="v1" fetchImpl={fetchImpl} />);
    if (!crossPage) {
      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Sales' }));
      await waitFor(() => expect(calls).toHaveLength(1));
      expect(calls[0].group_by?.map((expression) => expression.name)).toEqual(['Subcategory']);
      expect(calls[0].filters).toEqual([]);
    }
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'North' } });
    if (crossPage) {
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
      expect(calls[0].group_by?.map((expression) => expression.name)).toEqual(['Category']);
      fireEvent.click(screen.getByRole('button', { name: 'Detail' }));
      expect(screen.getByText('Technology', { selector: 'text' })).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Sales' }));
    }
    await screen.findByText('Laptops', { selector: 'text' });
    expect(calls[1].group_by?.map((expression) => expression.name)).toEqual(['Subcategory']);
    expect(calls[1].filters[0].values).toEqual(['North']);
  });

  it('removes previously rendered results on an explicit authorization denial', async () => {
    let deny = (_response: Response): void => {};
    const denied = new Promise<Response>((resolve) => {deny = resolve;});
    const sent: string[][] = [];
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      sent.push(sentQueries(init).map((query) => query.select[0].alias));
      return denied;
    };
    const payload = filterFixture();
    const plan = { ...payload.plan, interactions: [filterRule('region', 'First Chart'), filterRule('region', 'Second Chart')] };
    render(<App initialPayload={{ ...payload, plan }} versionId="v1" fetchImpl={fetchImpl} />);
    expect(screen.getByRole('figure', { name: 'First Chart: 3' })).toBeTruthy();
    fireEvent.change(screen.getAllByRole('combobox')[1], { target: { value: 'South' } });
    await act(async () => deny(response({}, 403)));
    await screen.findByRole('alert');
    expect(sent).toEqual([['First Chart', 'Second Chart']]);
    expect(screen.queryByRole('figure', { name: 'First Chart: 3' })).toBeNull();
    expect(screen.queryByRole('figure', { name: 'Second Chart: 4' })).toBeNull();
  });

  it('updates healthy visuals and blanks a visual whose query failed instead of keeping stale numbers', async () => {
    const fetchImpl: RuntimeFetch = async () => response({ results: [
      { dataset: { rows: [{ Total: 11 }] }, status: 200 },
      { error: 'SEMANTIC_RLS_UNAVAILABLE', status: 403 },
    ] });
    const payload = filterFixture();
    const plan = { ...payload.plan, interactions: [filterRule('region', 'First Chart'), filterRule('region', 'Second Chart')] };
    render(<App initialPayload={{ ...payload, plan }} versionId="v1" fetchImpl={fetchImpl} />);
    fireEvent.change(screen.getAllByRole('combobox')[1], { target: { value: 'South' } });
    await screen.findByRole('figure', { name: 'First Chart: 11' });
    expect(screen.getByRole('alert').textContent).toContain('Second Chart');
    expect(screen.queryByRole('figure', { name: 'Second Chart: 4' })).toBeNull();
  });

  it('keeps failed targets blank and reported until those targets refresh successfully', async () => {
    const fetchImpl = vi.fn<RuntimeFetch>().mockResolvedValueOnce(response({}, 503))
      .mockResolvedValueOnce(datasets([{ Total: 12 }])).mockResolvedValueOnce(datasets([{ Total: 21 }]));
    render(<App initialPayload={filterFixture()} versionId="v1" fetchImpl={fetchImpl} />);
    const [flag, region] = screen.getAllByRole('combobox');
    fireEvent.change(region, { target: { value: 'South' } });
    await screen.findByRole('alert');
    expect(screen.queryByRole('figure', { name: 'Second Chart: 4' })).toBeNull();
    expect(fetchImpl).toHaveBeenCalledOnce();
    const trueOption = screen.getByRole<HTMLOptionElement>('option', { name: 'true' });
    fireEvent.change(flag, { target: { value: trueOption.value } });
    await screen.findByRole('figure', { name: 'First Chart: 12' });
    expect(screen.getByRole('alert').textContent).toContain('Second Chart');
    expect(screen.getByRole('status').textContent).toContain('Datos con error');
    fireEvent.change(region, { target: { value: 'North' } });
    await screen.findByRole('figure', { name: 'Second Chart: 21' });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('status').textContent).toContain('Datos listos');
    expect(fetchImpl).toHaveBeenCalledTimes(3);
  });

  it('leaves authenticated bookmarks in memory when no principal scope exists', () => {
    const payload = filterFixture();
    const scope = deriveBookmarkScopeKey({ plan: payload.plan });
    saveScopedBookmarks(scope, [{
      id: 'other-session', name: 'Previous session', parameterStates: {}, targetPageId: 'Overview', createdAt: '2026-01-01T00:00:00Z',
      activeFilters: {}, activeSelections: {}, activeDrills: {},
    }]);
    render(<App initialPayload={payload} authToken="fixture-token" />);
    expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('Marcadores (0)');
    window.localStorage.removeItem(scope);
  });
});

describe('plan styles', () => {
  it('keeps every style of a visual when the plan is read', async () => {
    const payload = filterFixture();
    const styles = {
      connect_by: 'field:Year', horizontal: true, role_aggregations: { 'measure:Total': 'sum' }, second_axis: { end: 1.5, show: true, start: 0 }, totals: { columns: [], rows: [0, 1] },
      selection_mode: 'multi', slicer_style: 'buttons', stacked: true,
    };
    const [first, ...others] = payload.plan.visuals;
    const plan = { ...payload.plan, visuals: [{ ...first, ...styles }, ...others] };
    const read = await fetchRuntime({ endpoint: 'https://api.example.test/runtime', fetchImpl: async () => response({ ...payload, plan }) });
    expect(read.plan.visuals[0]).toMatchObject(styles);
  });
});

describe('legacy bearer requests', () => {
  it('rejects an endpoint override before sending credentials and accepts a configured API origin', async () => {
    const fetchImpl = vi.fn<RuntimeFetch>(async () => response(filterFixture()));
    const baseUrl = 'https://api.example.test';
    const untrusted = fetchRuntime({ authToken: 'fixture-token', baseUrl, endpoint: 'https://other.example.test/runtime', fetchImpl });
    await expect(untrusted).rejects.toMatchObject({ code: 'config' });
    expect(fetchImpl).not.toHaveBeenCalled();
    const endpoint = `${baseUrl}/runtime`;
    await expect(fetchRuntime({ authToken: 'fixture-token', baseUrl, endpoint, fetchImpl })).resolves.toEqual(filterFixture());
    expect(fetchImpl).toHaveBeenCalledWith(endpoint, expect.objectContaining({
      headers: expect.objectContaining({ Authorization: 'Bearer fixture-token' }),
      redirect: 'error',
    }));
  });
});
