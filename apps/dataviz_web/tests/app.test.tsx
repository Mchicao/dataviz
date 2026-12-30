import React from 'react';
import { CanConnectData } from '../src/connections/missingData';
import { describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';

import {
  App,
  deduplicateCompactReplicas,
  geometryBounds,
  interactionIRFromPlan,
} from '../src/app';
import { queryEndpointForRuntime, resultsFromDataset } from '../src/runtime/queryBody';
import { RENDER_PLAN_SCHEMA_VERSION } from '../src/runtime/types';
import type { RuntimePayload } from '../src/app';

function sourcePayload(sourceName: string): RuntimePayload {
  return {
    plan: {
      metadata: {
        source_name: sourceName,
        drill_paths: [{ levels: ['Category', 'Subcategory'] }],
      },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      interactions: [{ name: 'chart->target', source: 'chart', target: 'target', kind: 'filter' }],
      visuals: [
        { name: 'summary', kind: 'text_box', page: 'Summary', title: sourceName },
        {
          name: 'filter', kind: 'slicer', page: 'Details',
          data_roles: { filter_target: 'field:Category' },
          query: { from_datasource: 'orders', select: [] },
        },
        {
          name: 'chart', kind: 'bar', page: 'Details', title: 'Categories',
          data_roles: { y_axis: 'field:Category', y_axis_2: 'field:Subcategory', x_axis: 'measure:Sales' },
          query: { from_datasource: 'orders', select: [] },
        },
        {
          name: 'target', kind: 'card', page: 'Details',
          data_roles: { value: 'measure:Sales' },
          query: { from_datasource: 'orders', select: [] },
        },
      ],
    },
    results: {
      schema_version: '2.0.0',
      visuals: {
        filter: { 'field:Category': ['Furniture', 'Technology'] },
        chart: { 'field:Category': ['Furniture'], 'field:Subcategory': ['Chairs'], 'measure:Sales': [42] },
        target: { 'measure:Sales': 42 },
      },
    },
  };
}

function numericDrivers(outcome: string, values: (number | null)[], format?: string): RuntimePayload {
  const field = (name: string) => ({ kind: 'field_ref', name, entity: 'deals' });
  const fields = [outcome, 'Seller', 'Region'];
  return {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [
      { name: 'drivers', page: 'Sales', kind: 'key_influencers', format_string: format,
        query: { from_datasource: 'deals', group_by: fields.map(field), select: [
          ...fields.map(alias => ({ alias, expression: field(alias) })),
          { alias: 'n', expression: { kind: 'agg', name: 'count', children: [field(outcome)] } },
        ] },
        data_roles: { value: `field:${outcome}`, x_axis: 'field:Seller', x_axis_2: 'field:Region', observations: 'field:n' } },
    ] },
    results: { schema_version: '2.0.0', visuals: { drivers: { [`field:${outcome}`]: values } } },
  };
}

describe('production DataVIZ app shell', () => {
  it('displays every independent value in a single-row imported summary', () => {
    const view = render(<App initialPayload={{
      plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, metadata: { origin: 'power_bi' }, visuals: [
        { name: 'summary', title: 'Statistics', kind: 'custom_visual',
          query: { from_datasource: 'events', select: [] },
          data_roles: { value: 'field:Metadata.Count', value_2: 'measure:Actions', value_3: 'measure:Updates' } },
      ] },
      results: { schema_version: '2.0.0', visuals: {
        summary: { 'field:Metadata.Count': [117], 'measure:Actions': [5], 'measure:Updates': [7] },
      } },
    }} />);
    expect([...view.container.querySelectorAll('dl > div')].map(item => item.textContent))
      .toEqual(['Count117', 'Actions5', 'Updates7']);
  });

  it('uses a saved categorical outcome and excludes aggregates without a physical input', { timeout: 10000 }, async () => {
    const view = render(<App initialPayload={{
      plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, metadata: { origin: 'power_bi' }, visuals: [
        { name: 'drivers', kind: 'key_influencers', analysis_target: 'Won',
          query: { from_datasource: 'deals', select: [
            { alias: 'Discount', expression: { kind: 'agg', name: 'avg' } },
            { alias: 'Region', expression: { kind: 'field_ref', name: 'Region' } },
          ] },
          data_roles: { value: 'field:Status', x_axis: 'field:Discount', x_axis_2: 'field:Region',
            observations: 'field:__observations' } },
      ] },
      results: { schema_version: '2.0.0', visuals: {
        drivers: { 'field:Status': ['Open', 'Won'], 'field:Region': ['North', 'South'], 'field:Discount': [3, 4] },
      } },
    }} />);
    const outcome = await view.findByRole('combobox', { name: 'Resultado' }, { timeout: 5000 });
    expect((outcome as HTMLSelectElement).value).toBe('"Won"');
    expect(view.getByText('Factores del análisis (1 de 2)')).toBeTruthy();
    expect(view.getByLabelText('Discount (no compatible)').hasAttribute('disabled')).toBe(true);
    fireEvent.change(outcome, { target: { value: '"Open"' } });
    expect((outcome as HTMLSelectElement).value).toBe('"Open"');
  });

  it('compares numeric means in either direction and retains the exact selection across switches', async () => {
    const fetchImpl = vi.fn().mockImplementation((_url, init) => {
      const { direction } = JSON.parse(init.body);
      const result = direction ? {
        direction, total: 100, mean: 43.96, constant_factors: ['Region'],
        influencers: direction === 'increase' ? [
          { factor: 'Seller', member: 'Anne Weiler', count: 10, mean: 79.59, other_mean: 40, delta: 39.59 },
          { factor: 'Seller', member: 'Sam', count: 10, mean: 44, other_mean: 43.95, delta: 0.05 },
        ] : [{ factor: 'Seller', member: 'Lee', count: 20, mean: 30, other_mean: 47.45, delta: -17.45 }],
      } : { total: 100, hits: 25, base_rate: 0.25, model: { converged: true } };
      return { ok: true, status: 200, json: async () => ({ operation: 'key_influencers', result }) };
    });
    const payload = numericDrivers('Days', [null, 12, 0, 12]);
    render(<App versionId="v1" fetchImpl={fetchImpl} initialPayload={payload} />);
    await screen.findByText('+39.59');
    expect(JSON.parse(fetchImpl.mock.calls[0][1].body)).toEqual({
      operation: 'key_influencers', direction: 'increase', target: null, factors: ['Seller', 'Region'],
      count: 'n', outcome: 'Days', query: { ...payload.plan.visuals[0].query, filters: [], parameters: {} },
    });
    const first = screen.getAllByRole('listitem')[0];
    expect(first.textContent).toContain('Seller es Anne Weiler');
    expect(first.textContent).toContain('n = 10');
    expect(first.textContent).toContain('Grupo79.59Resto40.00');
    expect(screen.getByText(/Sin variación en estos datos: Region/)).toBeTruthy();
    expect(screen.queryByText(/regresión|significativo|convergió|segmentos/i)).toBeNull();
    const mode = screen.getByRole('combobox', { name: 'Comparación' });
    fireEvent.change(mode, { target: { value: 'decrease' } });
    await screen.findByText('-17.45');
    expect(JSON.parse(fetchImpl.mock.calls[1][1].body)).toMatchObject({ direction: 'decrease', target: null });
    expect(screen.queryByText('+39.59')).toBeNull();
    fireEvent.change(mode, { target: { value: 'exact' } });
    await screen.findByText(/Regresión logística/);
    fireEvent.change(screen.getByLabelText('Resultado'), { target: { value: '0' } });
    await screen.findByText(/Se compara el valor exacto/);
    const request = JSON.parse(fetchImpl.mock.calls[3][1].body);
    expect(request.target).toBe(0);
    expect(request).not.toHaveProperty('direction');
    fireEvent.change(mode, { target: { value: 'increase' } });
    await screen.findByText('+39.59');
    fireEvent.change(mode, { target: { value: 'exact' } });
    await screen.findByText(/Se compara el valor exacto/);
    expect((screen.getByLabelText('Resultado') as HTMLSelectElement).value).toBe('0');
  });

  it.each([
    ['0.00%', '+3.43 pp', '14.23 %', '10.80 %'],
    [undefined, '+0.0343', '0.1423', '0.1080'],
  ])('uses percentage points only for percentage metadata (%s)', async (format, delta, mean, other) => {
    const fetchImpl = vi.fn().mockResolvedValue({ ok: true, status: 200, json: async () => ({ operation: 'key_influencers', result: {
      direction: 'increase', total: 100, mean: 0.11143,
      influencers: [{ factor: 'Seller', member: 'Julian Isla', count: 10, mean: 0.1423, other_mean: 0.108, delta: 0.0343 }],
    } }) });
    render(<App versionId="v1" fetchImpl={fetchImpl} initialPayload={numericDrivers('Discount', [0, 0.25], format)} />);
    await screen.findByText(delta);
    expect(screen.getByText(mean)).toBeTruthy();
    expect(screen.getByText(other)).toBeTruthy();
  });

  it('restores exact numeric outcomes from existing bookmarks', async () => {
    const payload = numericDrivers('Days', [10, 20]);
    payload.plan.bookmarks = [{ id: 'days', name: 'Twenty days', target_page_id: 'Sales', analysis: { drivers: { target: '20' } } }];
    render(<App initialPayload={payload} />);
    await screen.findByLabelText('Comparación');
    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    fireEvent.click(await screen.findByRole('option', { name: /Twenty days/ }));
    expect((await screen.findByLabelText('Resultado') as HTMLSelectElement).value).toBe('20');
  });

  it('honors a saved exact target even when the outcome column is numeric', async () => {
    const payload = numericDrivers('Days', [10, 20]);
    payload.plan.visuals[0].analysis_target = '20';
    render(<App initialPayload={payload} />);
    expect((await screen.findByLabelText('Resultado') as HTMLSelectElement).value).toBe('20');
    expect(screen.queryByLabelText('Comparación')).toBeNull();
  });

  it('distinguishes empty mean rankings from mismatched analysis responses', async () => {
    const fetchImpl = vi.fn().mockResolvedValue({ ok: true, status: 200, json: async () => ({
      operation: 'key_influencers', result: { direction: 'increase', total: 10, mean: 15, influencers: [] },
    }) });
    render(<App versionId="v1" fetchImpl={fetchImpl} initialPayload={numericDrivers('Days', [10, 20])} />);
    await screen.findByText(/Ningún grupo comparable/);
    fireEvent.change(screen.getByLabelText('Comparación'), { target: { value: 'decrease' } });
    await screen.findByText('No se pudieron comparar las medias.');
    expect(screen.queryByText(/Media general|significativo/i)).toBeNull();
  });

  it.each(['avg', 'sum'])('requests all eleven factors and preserves the %s source for governed regrouping', async (name) => {
    const fetchImpl = vi.fn().mockResolvedValue({
      ok: true, status: 200,
      json: async () => ({ operation: 'key_influencers', result: {
        hits: 12, total: 24, base_rate: 0.5, numeric_factors: [{ factor: 'Amount' }], constant_factors: ['Group10'],
      } }),
    });
    const field = (column: string) => ({ kind: 'field_ref', name: column, entity: 'orders' });
    const groups = Array.from({ length: 10 }, (_, i) => `Group${i + 1}`);
    const factors = [...groups, 'Amount'];
    const select = [
      ...['Status', ...groups].map(alias => ({ alias, expression: field(alias) })),
      { alias: 'Amount', expression: { kind: 'agg', name, children: [field('amount')] } },
      { alias: 'n', expression: { kind: 'agg', name: 'count', children: [field('Status')] } },
    ];
    const filters = [{ op: 'eq', expression: field('Open'), values: [true] }];
    const query = { from_datasource: 'orders', select, filters, group_by: ['Status', ...groups].map(field) };
    const roles = Object.fromEntries(factors.map((factor, i) => [i ? `x_axis_${i + 1}` : 'x_axis', `field:${factor}`]));
    render(<App versionId="v1" fetchImpl={fetchImpl} initialPayload={{
      plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [
        { name: 'drivers', kind: 'key_influencers', query, data_roles: { ...roles, value: 'field:Status', observations: 'field:n' } },
      ] },
      results: { schema_version: '2.0.0', visuals: { drivers: { 'field:Status': ['Won', 'Lost'] } } },
    }} />);
    await screen.findByText(/Amount: valores por observación/);
    expect(screen.getByText(/Sin variación en estos datos: Group10/)).toBeTruthy();
    expect(JSON.parse(fetchImpl.mock.calls[0][1].body)).toMatchObject({ factors, query, target: 'Won' });
    expect(JSON.parse(fetchImpl.mock.calls[0][1].body)).not.toHaveProperty('direction');
    fireEvent.click(screen.getByText('Factores del análisis (11 de 11)'));
    fireEvent.click(screen.getByLabelText('Group10'));
    await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2));
    expect(JSON.parse(fetchImpl.mock.calls[1][1].body)).toMatchObject({
      factors: factors.filter(factor => factor !== 'Group10'),
      query: { filters, select: select.filter(item => item.alias !== 'Group10'), group_by: query.group_by.slice(0, -1) },
    });
  });

  it.each(['power_bi', 'tableau'])('resolves technical visual titles only for Power BI (%s)', (origin) => {
    render(<App initialPayload={{
      plan: {
        metadata: { origin },
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        visuals: [
          { name: 'sales', title: 'cardVisual', kind: 'kpi', data_roles: { value: 'measure:Revenue', value_2: 'measure:Plan' } },
          { name: 'region', title: 'slicer', kind: 'slicer', data_roles: { value: 'field:Territory' } },
          { name: 'spend', title: 'clusteredColumnChart', kind: 'column', data_roles: {
            tooltip: 'measure:Budget', x_axis: 'field:Department', y_axis: 'measure:Actual Spend',
          } },
          { name: 'custom-title', title: 'My authored title', kind: 'kpi', data_roles: { value: 'measure:Cost' } },
        ],
      },
      results: { schema_version: '2.0.0', visuals: {
        sales: { 'measure:Revenue': 42 },
        region: { 'field:Territory': ['West'] },
        spend: { status: 'data_unavailable', reason: 'executable_query_unavailable' },
        'custom-title': { 'measure:Cost': 30 },
      } },
    }} />);
    const expected = origin === 'power_bi'
      ? ['Revenue', 'Territory', 'Actual Spend · Department']
      : ['cardVisual', 'slicer', 'clusteredColumnChart'];
    for (const title of [...expected, 'My authored title']) {
      expect(screen.getAllByText(title).length).toBeGreaterThan(0);
    }
  });

  it.each(['en', 'es'])('gives connection directions only to editors for missing table data (%s)', (lang) => {
    const previous = document.documentElement.lang;
    document.documentElement.lang = lang;
    try {
      const report = (editable: boolean) => <CanConnectData.Provider value={editable}><App initialPayload={{
        plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ name: 'sales', title: 'Revenue', kind: 'card', data_roles: { value: 'measure:Sales' } }] },
        results: { schema_version: '2.0.0', visuals: { sales: { status: 'data_unavailable', reason: 'external_datasource_requires_connector' } } },
      }} /></CanConnectData.Provider>;
      const view = render(report(false));
      const directions = lang === 'es' ? 'Abre Conexiones' : 'Open Connections';
      expect(screen.getByRole('note').textContent).toContain(lang === 'es' ? 'Faltan datos' : 'Table data is missing');
      expect(screen.getByRole('note').textContent).not.toContain(directions);
      view.rerender(report(true));
      expect(screen.getByRole('note').textContent).toContain(directions);
    } finally { document.documentElement.lang = previous; }
  });

  it.each(['slicer', 'decomposition_tree', 'custom_visual'])('shows when an imported %s query is unavailable', (kind) => {
    render(<App initialPayload={{
      plan: {
        metadata: { origin: 'power_bi' },
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        visuals: [{ name: 'region', title: 'Sales Region', kind, data_roles: { value: 'field:Region' } }],
      },
      results: { schema_version: '2.0.0', visuals: {
        region: { status: 'data_unavailable', reason: 'executable_query_unavailable' },
      } },
    }} />);
    const note = screen.getByRole('note');
    expect(screen.getByText('Sales Region').closest('[role="note"]')).toBe(note);
    expect(screen.getByText('No se pudo convertir la consulta original.').closest('[role="note"]')).toBe(note);
    expect(screen.queryByRole('combobox')).toBeNull();
  });

  it('qualifies a Power BI slicer for explicitly related visuals on another table', async () => {
    const fetchImpl = vi.fn().mockResolvedValue({
      ok: true, status: 200,
      json: async () => ({ results: [{ status: 200, dataset: { rows: [{ Sales: 25 }] } }] }),
    });
    const product = { kind: 'field_ref', entity: 'Products', name: 'Code' };
    render(<App versionId="v-1" fetchImpl={fetchImpl} initialPayload={{
      plan: {
        metadata: { origin: 'power_bi' },
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        interactions: [{ name: 'product-sales', source: 'product', target: 'sales', kind: 'filter' }],
        visuals: [
          { name: 'product', kind: 'slicer', data_roles: { value: 'field:Code' },
            query: { from_datasource: 'Products', select: [{ alias: 'Code', expression: product }] } },
          { name: 'sales', kind: 'kpi', data_roles: { value: 'measure:Sales' },
            query: { from_datasource: 'Orders', select: [] } },
          { name: 'unrelated', kind: 'kpi', data_roles: { value: 'measure:Cost' },
            query: { from_datasource: 'Costs', select: [] } },
        ],
      },
      results: { schema_version: '2.0.0', visuals: {
        product: { 'field:Code': ['A', 'B'] }, sales: { 'measure:Sales': 100 }, unrelated: { 'measure:Cost': 12 },
      } },
    }} />);
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'B' } });
    await screen.findByText('25');
    const { queries } = JSON.parse(fetchImpl.mock.calls[0][1].body);
    expect(queries).toHaveLength(1);
    expect(queries[0].filters).toEqual([{ expression: product, op: 'eq', values: ['B'] }]);
    expect(screen.getByText('12')).toBeTruthy();
  });

  it('discards an in-flight table window when filtering and stops at the last filtered row', async () => {
    const { plan, results } = sourcePayload('Orders');
    const initialPayload: RuntimePayload = {
      plan: { ...plan, visuals: [plan.visuals[1], {
        name: 'orders', kind: 'table', page: 'Details', data_roles: { row: 'field:Order' },
        query: { from_datasource: 'orders', select: [], limit: 2, offset: 0 },
      }] },
      results: { ...results, visuals: { filter: results.visuals.filter, orders: { 'field:Order': [1, 2] } } },
    };
    const window = (orders: number[], more: boolean) => Response.json({
      results: [{ status: 200, dataset: { rows: orders.map((Order) => ({ Order })), has_more: more } }],
    });
    const stale = Promise.withResolvers<Response>();
    const fetchImpl = vi.fn().mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce(window([8, 9], true)).mockResolvedValueOnce(window([10], false));
    render(<App initialPayload={initialPayload} versionId="v1" fetchImpl={fetchImpl} />);
    fireEvent.click(screen.getByRole('button', { name: 'Cargar más filas' }));
    await waitFor(() => expect(fetchImpl).toHaveBeenCalledOnce());
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    await screen.findByRole('cell', { name: '8' });
    expect(fetchImpl.mock.calls[0][1].signal.aborted).toBe(true);
    await act(async () => stale.resolve(window([3, 4], true)));
    fireEvent.click(screen.getByRole('button', { name: 'Cargar más filas' }));
    await screen.findByRole('cell', { name: '10' });
    expect(screen.getAllByRole('cell').map((cell) => cell.textContent)).toEqual(['8', '9', '10']);
    expect(JSON.parse(fetchImpl.mock.calls[2][1].body).queries[0]).toMatchObject({
      offset: 2, filters: [{ expression: { name: 'Category' }, values: ['Technology'] }],
    });
    expect(screen.queryByRole('button', { name: 'Cargar más filas' })).toBeNull();
  });

  it('asks for the totals of a matrix in one request with the filters of the viewer', async () => {
    const { plan, results } = sourcePayload('Orders');
    const expression = (name: string) => ({ kind: 'field_ref', name });
    const select = ['Region', 'City', 'Margin'].map((name) => ({ alias: name, expression: name === 'Margin' ? { kind: 'measure_ref', name } : expression(name) }));
    const initialPayload: RuntimePayload = {
      plan: { ...plan, visuals: [plan.visuals[1], {
        name: 'orders', kind: 'matrix', page: 'Details', totals: { columns: [], rows: [0, 1] },
        data_roles: { row: 'field:Region', row_2: 'field:City', value: 'measure:Margin' },
        query: { from_datasource: 'orders', group_by: [expression('Region'), expression('City')], limit: null, select },
      }] },
      results: { ...results, visuals: { filter: results.visuals.filter, orders: { 'field:City': ['Arica'], 'field:Region': ['North'], 'measure:Margin': [0.5] } } },
    };
    let share = 0.2;
    const fetchImpl = vi.fn(async (_url: unknown, init?: RequestInit) => Response.json({
      results: JSON.parse(String(init?.body)).queries.map(({ group_by }: { group_by: unknown[] }) => ({
        dataset: { has_more: false, rows: [{ City: 'Arica', Margin: share + group_by.length, Region: 'North' }] }, status: 200,
      })),
    }));
    render(<App initialPayload={initialPayload} versionId="v1" fetchImpl={fetchImpl as unknown as typeof fetch} />);
    await screen.findByText('1.2');
    expect(screen.getByText('0.2')).toBeTruthy();
    expect(fetchImpl).toHaveBeenCalledOnce();
    share = 0.3;
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    await screen.findByText('1.3');
    expect(screen.getByText('0.3')).toBeTruthy();
    const { queries } = JSON.parse(String(fetchImpl.mock.calls.at(-1)![1]?.body));
    expect(queries.map(({ group_by }: { group_by: unknown[] }) => group_by.length)).toEqual([0, 1]);
    for (const { filters } of queries) {expect(filters).toMatchObject([{ expression: { name: 'Category' }, values: ['Technology'] }]);}
  });

  it('resets source-owned UI when a replacement plan reuses page and visual IDs', () => {
    const first = sourcePayload('First source');
    const { rerender } = render(<App initialPayload={first} />);
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Categories' }));
    fireEvent.click(screen.getByRole('button', { name: /^Seleccionar Furniture/ }));
    expect(screen.getByRole('status').textContent).toContain('Filtros 2');
    expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy();

    rerender(<App initialPayload={sourcePayload('Second source')} />);

    expect(screen.getByRole('heading', { name: 'Summary' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
    expect(screen.getByRole('status').textContent).toContain('Filtros 0');
    expect(screen.getByText('Nivel actual: Category')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /^Seleccionar Furniture/ }));
    expect(screen.getByRole('status').textContent).toContain('Filtros 1');
  });

  it('preserves interaction state on same-plan rerenders and results replacement', () => {
    const first = sourcePayload('Same source');
    const { rerender } = render(<App initialPayload={first} />);
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Categories' }));
    fireEvent.click(screen.getByRole('button', { name: /^Seleccionar Furniture/ }));

    rerender(<App initialPayload={first} navViewportWidth={512} />);
    rerender(<App initialPayload={{
      ...first,
      results: { ...first.results, visuals: { ...first.results.visuals, target: { 'measure:Sales': 84 } } },
    }} />);

    expect(screen.getByRole('heading', { name: 'Details' })).toBeTruthy();
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('Technology');
    expect(screen.getByRole('status').textContent).toContain('Filtros 2');
    expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy();
    expect(screen.getByRole('figure', { name: 'target: 84' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Summary' }));
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /^Seleccionar Furniture/ }));
    expect(screen.getByRole('status').textContent).toContain('Filtros 1');
  });

  it.each(['plan', 'endpoint', 'version', 'materialization'] as const)('invalidates pending interaction queries when the %s changes', async (replacement) => {
    const first = { ...sourcePayload('First source'), materialization_token: 'a'.repeat(64) };
    const second = replacement === 'plan' ? sourcePayload('Second source')
      : replacement === 'materialization' ? { ...first, materialization_token: 'b'.repeat(64) } : first;
    const originalFetch = globalThis.fetch;
    let resolveQuery: ((response: Response) => void) | undefined;
    const queryFetch = vi.fn().mockImplementation(() => new Promise<Response>((resolve) => {
      resolveQuery = resolve;
    }));
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      const sourceProps = replacement === 'version'
        ? { versionId: 'v-1' }
        : { endpoint: '/api/versions/v-1/runtime' };
      const { rerender } = render(<App initialPayload={first} {...sourceProps} />);
      fireEvent.click(screen.getByRole('button', { name: 'Details' }));
      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      const signal = queryFetch.mock.calls[0][1].signal as AbortSignal;

      rerender(<App initialPayload={second} {...(replacement === 'version'
        ? { versionId: 'v-2' }
        : { endpoint: `/api/versions/${replacement === 'endpoint' ? 'v-2' : 'v-1'}/runtime` })} />);

      expect(signal.aborted).toBe(true);
      await act(async () => {
        resolveQuery?.(Response.json({ results: [{ dataset: { rows: [{ Sales: 999 }] }, status: 200 }] }));
      });
      fireEvent.click(screen.getByRole('button', { name: 'Details' }));
      expect(screen.getByRole('figure', { name: 'target: 42' })).toBeTruthy();
      expect(screen.getByRole('status').textContent).toContain('Datos listos');
      expect(screen.getByRole('status').textContent).toContain('Filtros 0');
      expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('clears hierarchy selections, emitted marks and parameters on plan replacement', async () => {
    const first = sourcePayload('Hierarchy source');
    const payload: RuntimePayload = {
      ...first,
      plan: {
        ...first.plan,
        metadata: {
          ...first.plan.metadata,
          navigation_contracts: [{
            kind: 'hierarchy', navigation_id: 'employees', page_id: 'Details',
            source_visual_id: 'employees', mode: 'recursive', path_separator: '|',
            data: { id_field: 'EmployeeId', label_field: 'EmployeeName', parent_field: 'ManagerId' },
            selection_parameters: { id: 'Selected ID', label: 'Selected Name' },
            source_selection: { emit_field: 'EmployeeId', listen: true },
          }],
        },
        visuals: [...first.plan.visuals, {
          name: 'employees', kind: 'table', page: 'Details',
          data_roles: { label: 'field:EmployeeName', y_axis: 'field:EmployeeId', y_axis_2: 'field:ManagerId' },
          query: { from_datasource: 'employees', select: [] },
        }],
      },
      results: {
        ...first.results,
        visuals: {
          ...first.results.visuals,
          employees: { 'field:EmployeeId': [1], 'field:EmployeeName': ['President'], 'field:ManagerId': [null] },
        },
      },
    };
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ EmployeeId: 1, EmployeeName: 'President', ManagerId: null }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      const { container, rerender } = render(<App initialPayload={payload} versionId="v-1" />);
      fireEvent.click(screen.getByRole('button', { name: 'Details' }));
      fireEvent.click(await screen.findByRole('button', { name: 'President' }));
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
      expect(queryFetch).toHaveBeenCalledOnce();
      expect(JSON.parse(String(queryFetch.mock.calls[0][1].body)).queries[0].parameters).toEqual({
        'Selected ID': '1', 'Selected Name': 'President',
      });
      expect(container.querySelector('tbody tr')?.getAttribute('aria-selected')).toBe('true');

      rerender(<App initialPayload={{ ...payload, results: { ...payload.results } }} versionId="v-1" />);
      expect(screen.getByRole('button', { name: 'President' }).getAttribute('aria-current')).toBe('true');
      expect(container.querySelector('tbody tr')?.getAttribute('aria-selected')).toBe('true');

      rerender(<App initialPayload={{ ...payload, plan: { ...payload.plan } }} versionId="v-1" />);
      fireEvent.click(screen.getByRole('button', { name: 'Details' }));

      expect(screen.getByRole('button', { name: 'President' }).getAttribute('aria-current')).toBeNull();
      expect(container.querySelector('tbody tr')?.getAttribute('aria-selected')).not.toBe('true');
      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Categories' }));
      await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
      expect(JSON.parse(String(queryFetch.mock.calls[1][1].body)).queries[0].parameters).toEqual({});
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('suppresses only much smaller technical replicas with identical content', () => {
    const query = { from_datasource: 'orders', select: [{ alias: 'Sales' }] };
    const visuals = [
      {
        element: 'primary',
        spec: {
          geometry: { height: 240, width: 400, x: 0, y: 0 }, kind: 'bar', name: 'Overview::Sales', query,
        },
      },
      {
        element: 'compact replica',
        spec: {
          geometry: { height: 50, width: 100, x: 410, y: 0 }, kind: 'bar', name: 'Overview::Sales::10', query,
        },
      },
      {
        element: 'distinct content',
        spec: {
          geometry: { height: 50, width: 100, x: 410, y: 60 }, kind: 'bar', name: 'Overview::Sales::11', query: { ...query, limit: 10 },
        },
      },
      {
        element: 'equal-size repeat',
        spec: {
          geometry: { height: 240, width: 400, x: 0, y: 250 }, kind: 'bar', name: 'Overview::Sales::12', query,
        },
      },
    ];

    expect(deduplicateCompactReplicas(visuals).map((visual) => visual.element)).toEqual([
      'primary',
      'distinct content',
      'equal-size repeat',
    ]);
  });

  it('derives page bounds from authored Tableau geometry', () => {
    expect(geometryBounds([
      { spec: { geometry: { height: 100, width: 300, x: 10, y: 20 }, kind: 'card', name: 'left' } },
      { spec: { geometry: { height: 400, width: 600, x: 310, y: 20 }, kind: 'bar', name: 'right' } },
    ])).toEqual({ height: 400, left: 10, top: 20, width: 900 });
  });

  it('derives the allowlisted query endpoint and remaps dataset rows to neutral roles', () => {
    expect(queryEndpointForRuntime('/api/versions/v-1/runtime')).toBe('/api/versions/v-1/queries');
    expect(queryEndpointForRuntime('/api/versions/v-1/runtime#detail')).toBe('/api/versions/v-1/queries');
    expect(resultsFromDataset(
      {
        data_roles: { category: 'field:Category', value: 'measure:Sales' },
        kind: 'bar',
        name: 'sales',
      },
      [{ Category: 'Furniture', Sales: 42 }],
    )).toEqual({ 'field:Category': ['Furniture'], 'measure:Sales': [42] });
    expect(resultsFromDataset(
      { data_roles: { value: 'measure:Sales:USD' }, kind: 'card', name: 'amount' },
      [{ Sales: 17, 'Sales:USD': 0 }, { 'Sales:USD': 42 }],
    )).toEqual({ 'measure:Sales:USD': 0 });
    expect(resultsFromDataset(
      { data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2' }, kind: 'text_box', name: 'winner' },
      [{ __inline_1: '007', __inline_2: '0.692' }],
    )).toEqual({ 'field:__inline_1': '007', 'field:__inline_2': '0.692' });
    expect(resultsFromDataset(
      { data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2' }, kind: 'text_box', name: 'winner' },
      [{ __inline_1: '007' }],
    )).toEqual({ 'field:__inline_1': '007' });
    expect(resultsFromDataset(
      { data_roles: { value: 'field:__inline_1' }, kind: 'text_box', name: 'winner' },
      [{ __inline_1: 'A' }, { __inline_1: 'B' }],
    )).toEqual({ 'field:__inline_1': ['A', 'B'] });
  });

  it('requeries a ranked text box on user filter change without exposing internal aliases', async () => {
    const fetchImpl = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ results: [{ status: 200, dataset: { rows: [{ __inline_1: '007', __inline_2: '0.745' }] } }] }),
    });
    const region = { kind: 'field_ref', entity: 'Sales', name: 'Region' };
    const { container } = render(<App versionId="v-1" fetchImpl={fetchImpl} initialPayload={{
      plan: {
        metadata: { origin: 'power_bi' },
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        interactions: [{ name: 'region-winner', source: 'region', target: 'winner', kind: 'filter' }],
        visuals: [
          {
            name: 'region',
            kind: 'slicer',
            data_roles: { value: 'field:Region' },
            query: { from_datasource: 'Sales', select: [{ alias: 'Region', expression: region }] },
          },
          {
            name: 'winner',
            kind: 'text_box',
            data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2' },
            look: {
              paragraphs: [{
                runs: [
                  { bold: true, text: '…', value_ref: 'field:__inline_1' },
                  { text: ' led Close % at ' },
                  { text: '…', value_ref: 'field:__inline_2' },
                ],
              }],
            },
            query: {
              from_datasource: 'Sales',
              group_by: [],
              select: [
                { alias: '__inline_1', expression: { kind: 'modify', name: 'add_filter', children: [] } },
                { alias: '__inline_2', expression: { kind: 'modify', name: 'add_filter', children: [] } },
              ],
            },
            role_formats: { 'field:__inline_2': '0.0%' },
            title: '… led Close % at …',
          },
        ],
      },
      results: {
        schema_version: '2.0.0',
        visuals: {
          region: { 'field:Region': ['East', 'West'] },
          winner: { 'field:__inline_1': 'Peyton Davis', 'field:__inline_2': '0.692' },
        },
      },
    }} />);
    expect(container.textContent).toContain('Peyton Davis led Close % at 69.2%');
    expect(container.innerHTML).not.toContain('__inline_');
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'West' } });
    await screen.findByText('007');
    expect(container.textContent).toContain('007 led Close % at 74.5%');
    expect(container.innerHTML).not.toContain('__inline_');
    const { queries } = JSON.parse(fetchImpl.mock.calls[0][1].body);
    expect(queries).toHaveLength(1);
    expect(queries[0].filters).toEqual([{ expression: region, op: 'eq', values: ['West'] }]);
  });

  it('derives page interactions from RenderPlan visuals', () => {
    const plan = {
      schema_version: '2.1.0',
      visuals: [
        { kind: 'bar', name: 'chart', page: 'Overview' },
        { kind: 'text_box', name: 'note', page: 'Details' },
        { kind: 'table', name: 'rows', page: 'Details' },
        { geometry: { height: 22 }, kind: 'table', name: 'footer', page: 'Details' },
        { kind: 'bar', liveness_policy: 'allows_empty_state' as const, name: 'conditional', page: 'Details' },
      ],
    };
    expect(interactionIRFromPlan(plan).pages?.map((page) => page.page_id)).toEqual([
      'Overview',
      'Details',
    ]);
  });

  it('derives cross-filter rules from RenderPlan interactions', () => {
    const ir = interactionIRFromPlan({
      interactions: [
        { name: 'source->target', source: 'source', target: 'target', kind: 'filter' },
      ],
      schema_version: '2.1.0',
      visuals: [
        { name: 'source', kind: 'bar', page: 'Overview' },
        { name: 'target', kind: 'bar', page: 'Overview' },
      ],
    });

    expect(ir.pages?.[0].cross_filters).toEqual([{
      behavior: 'filter',
      rule_id: 'Overview:render-plan:0',
      source_visual_id: 'source',
      target_visual_ids: ['target'],
    }]);
  });

  it('shows one report page at a time and navigates without stacking canvases', () => {
    render(
      <App
        initialPayload={{
          plan: {
            schema_version: '2.1.0',
            visuals: [
              { data_roles: { value: 'measure:first' }, kind: 'card', name: 'first_card', page: 'Summary', title: 'First' },
              { data_roles: { value: 'measure:second' }, kind: 'card', name: 'second_card', page: 'Details', title: 'Second' },
            ],
          },
          results: {
            schema_version: '2.0.0',
            visuals: {
              first_card: { 'measure:first': 10 },
              second_card: { 'measure:second': 20 },
            },
          },
        }}
      />,
    );

    expect(screen.getByRole('heading', { name: 'Summary' })).toBeTruthy();
    expect(screen.queryByText('20')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect(screen.getByRole('heading', { name: 'Details' })).toBeTruthy();
    expect(screen.getByText('20')).toBeTruthy();
    expect(screen.queryByText('10')).toBeNull();
  });

  it('shows generic report context, data state, current page and active filters', async () => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ Category: 'Technology', Sales: 99 }] }, status: 200 }] }),
      ok: true,
      status: 200,
    }) as typeof fetch;
    try {
      render(
        <App
          versionId="v-1"
          initialPayload={{
            plan: {
              metadata: { source: { artifact_name: 'Acme Operations.pbix' } },
              schema_version: RENDER_PLAN_SCHEMA_VERSION,
              visuals: [
                {
                  name: 'category_filter', kind: 'slicer', page: 'Overview',
                  data_roles: { filter_target: 'field:Category' },
                  query: { from_datasource: 'orders', select: [] },
                },
                {
                  name: 'sales', kind: 'bar', page: 'Overview',
                  data_roles: { category: 'field:Category', value: 'measure:Sales' },
                  query: { from_datasource: 'orders', select: [] },
                },
              ],
            },
            results: {
              schema_version: '2.0.0',
              visuals: {
                category_filter: { 'field:Category': ['Furniture', 'Technology'] },
                sales: { 'field:Category': ['Furniture'], 'measure:Sales': [42] },
              },
            },
          }}
        />,
      );

      const status = screen.getByRole('status');
      expect(status.textContent).toContain('Acme Operations.pbix');
      expect(status.textContent).toContain('Datos listos');
      expect(status.textContent).toContain('Overview');
      expect(status.textContent).toContain('Filtros 0');

      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
      await waitFor(() => expect(status.textContent).toContain('Filtros 1'));
      expect(screen.getByText('Category: Technology')).toBeTruthy();
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('reports refreshing while an interaction query is in flight', async () => {
    const originalFetch = globalThis.fetch;
    let resolveQuery: (() => void) | undefined;
    globalThis.fetch = vi.fn().mockImplementation(() => new Promise((resolve) => {
      resolveQuery = () => resolve({
        json: async () => ({ results: [{ dataset: { rows: [{ Category: 'Technology', Sales: 99 }] }, status: 200 }] }),
        ok: true,
        status: 200,
      });
    })) as typeof fetch;
    try {
      render(
        <App
          versionId="v-1"
          initialPayload={{
            plan: {
              interactions: [{ name: 'filter->sales', source: 'filter', target: 'sales', kind: 'filter', data_role: 'field:Category' }],
              schema_version: RENDER_PLAN_SCHEMA_VERSION,
              visuals: [
                { name: 'filter', kind: 'slicer', page: 'Overview', data_roles: { filter_target: 'field:Category' }, query: { from_datasource: 'orders', select: [] } },
                { name: 'sales', kind: 'bar', page: 'Overview', data_roles: { category: 'field:Category', value: 'measure:Sales' }, query: { from_datasource: 'orders', select: [] } },
              ],
            },
            results: { schema_version: '2.0.0', visuals: { filter: { 'field:Category': ['Furniture', 'Technology'] }, sales: { 'field:Category': ['Furniture'], 'measure:Sales': [42] } } },
          }}
        />,
      );
      const status = screen.getByRole('status');
      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
      await waitFor(() => expect(status.textContent).toContain('Datos actualizando'));
      resolveQuery?.();
      await waitFor(() => expect(status.textContent).toContain('Datos listos'));
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('posts an allowlisted field predicate and refreshes visuals from query rows', async () => {
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ Category: 'Technology', Sales: 99 }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      render(
        <App
          versionId="v-1"
          initialPayload={{
            plan: {
              interactions: [
                {
                  name: 'category_filter->sales_by_category',
                  source: 'category_filter',
                  target: 'sales_by_category',
                  kind: 'filter',
                  data_role: 'field:Category',
                },
              ],
              schema_version: '2.1.0',
              visuals: [
                {
                  name: 'category_filter',
                  kind: 'slicer',
                  page: 'Overview',
                  data_roles: { filter_target: 'field:Category' },
                  query: { from_datasource: 'orders', select: [] },
                },
                {
                  name: 'sales_by_category',
                  kind: 'bar',
                  page: 'Overview',
                  data_roles: { category: 'field:Category', value: 'measure:Sales' },
                  query: { from_datasource: 'orders', select: [] },
                },
              ],
            },
            results: {
              schema_version: '2.0.0',
              visuals: {
                category_filter: { 'field:Category': ['Furniture', 'Technology'] },
                sales_by_category: { 'field:Category': ['Furniture'], 'measure:Sales': [42] },
              },
            },
          }}
        />,
      );

      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      const [, init] = queryFetch.mock.calls[0];
      expect(queryFetch.mock.calls[0][0]).toBe('/api/versions/v-1/queries');
      expect(JSON.parse(String(init.body)).queries[0].filters).toContainEqual({
        expression: { kind: 'field_ref', name: 'Category' },
        op: 'eq',
        values: ['Technology'],
      });
      await waitFor(() => expect(screen.getByText(/99 – 99/)).toBeTruthy());
      expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('Technology');

      fireEvent.click(screen.getByRole('button', { name: 'Limpiar filtros' }));
      await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
      expect(JSON.parse(String(queryFetch.mock.calls[1][1].body)).queries[0].filters).toEqual([]);
      expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('does not expose inert chart marks as buttons without an outgoing filter interaction', () => {
    render(
      <App
        initialPayload={{
          plan: {
            interactions: [],
            schema_version: '2.1.0',
            visuals: [{
              name: 'plain_chart',
              kind: 'bar',
              page: 'Overview',
              data_roles: { category: 'field:Category', value: 'measure:Sales' },
              query: { from_datasource: 'orders', select: [] },
            }],
          },
          results: {
            schema_version: '2.0.0',
            visuals: { plain_chart: { 'field:Category': ['Furniture'], 'measure:Sales': [42] } },
          },
        }}
      />,
    );

    expect(screen.queryByRole('button', { name: 'Seleccionar Furniture' })).toBeNull();
  });

  it('cross-filters target visuals when a chart mark is selected', async () => {
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ Category: 'Furniture', Sales: 42 }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      render(
        <App
          endpoint="/api/versions/v-1/runtime"
          initialPayload={{
            plan: {
              interactions: [
                {
                  name: 'source_chart->target_chart',
                  source: 'source_chart',
                  target: 'target_chart',
                  kind: 'filter',
                },
              ],
              schema_version: '2.1.0',
              visuals: [
                {
                  name: 'source_chart',
                  kind: 'bar',
                  page: 'Overview',
                  data_roles: { category: 'field:Category', value: 'measure:Sales' },
                  query: { from_datasource: 'orders', select: [] },
                },
                {
                  name: 'target_chart',
                  kind: 'bar',
                  page: 'Overview',
                  data_roles: { category: 'field:Category', value: 'measure:Sales' },
                  query: { from_datasource: 'orders', select: [] },
                },
              ],
            },
            results: {
              schema_version: '2.0.0',
              visuals: {
                source_chart: { 'field:Category': ['Furniture'], 'measure:Sales': [42] },
                target_chart: { 'field:Category': ['Furniture'], 'measure:Sales': [42] },
              },
            },
          }}
        />,
      );

      fireEvent.click(screen.getAllByRole('button', { name: 'Seleccionar Furniture' })[0]);
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      expect(JSON.parse(String(queryFetch.mock.calls[0][1].body)).queries[0].filters).toContainEqual({
        expression: { kind: 'field_ref', name: 'Category' },
        op: 'in',
        values: ['Furniture'],
      });

      fireEvent.click(screen.getAllByRole('button', { name: 'Seleccionar Furniture' })[0]);
      await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
      expect(JSON.parse(String(queryFetch.mock.calls[1][1].body)).queries[0].filters).toEqual([]);
    } finally {
      globalThis.fetch = originalFetch;
    }
  });
});
