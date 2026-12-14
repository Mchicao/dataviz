import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';

import {
  App,
  deduplicateCompactReplicas,
  geometryBounds,
  interactionIRFromPlan,
  queryEndpointForRuntime,
  resultsFromDataset,
} from '../src/app';
import { buildLivenessManifest } from '../src/runtime/liveness';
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

describe('production DataVIZ app shell', () => {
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

  it('resets source-owned UI when a replacement plan reuses page and visual IDs', () => {
    const first = sourcePayload('First source');
    const { rerender } = render(<App initialPayload={first} />);
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Categories' }));
    fireEvent.click(screen.getByRole('button', { name: /^Select Furniture/ }));
    expect(screen.getByRole('status').textContent).toContain('Filtros 2');
    expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy();

    rerender(<App initialPayload={sourcePayload('Second source')} />);

    expect(screen.getByRole('heading', { name: 'Summary' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
    expect(screen.getByRole('status').textContent).toContain('Filtros 0');
    expect(screen.getByText('Nivel actual: Category')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /^Select Furniture/ }));
    expect(screen.getByRole('status').textContent).toContain('Filtros 1');
  });

  it('preserves interaction state on same-plan rerenders and results replacement', () => {
    const first = sourcePayload('Same source');
    const { rerender } = render(<App initialPayload={first} />);
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Categories' }));
    fireEvent.click(screen.getByRole('button', { name: /^Select Furniture/ }));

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
    fireEvent.click(screen.getByRole('button', { name: /^Select Furniture/ }));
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
      fireEvent.click(screen.getByRole('button', { name: 'President' }));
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
  });

  it('derives page interactions and a per-visual liveness manifest', () => {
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
    expect(buildLivenessManifest(plan, {
      schema_version: '2.0.0',
      visuals: {
        chart: { value: [10, 20] },
        conditional: {},
        footer: { values: Array.from({ length: 150 }, (_, index) => index) },
        note: {},
        rows: { values: Array.from({ length: 150 }, (_, index) => index) },
      },
    })).toEqual([
      {
        error: '', mark_count: 2, policy: 'requires_marks', row_count: 2, visual_id: 'chart',
      },
      {
        error: '', mark_count: 1, policy: 'decorative', row_count: 0, visual_id: 'note',
      },
      {
        error: '', mark_count: 100, policy: 'requires_marks', row_count: 150, visual_id: 'rows',
      },
      {
        error: '', mark_count: 1, policy: 'decorative', row_count: 150, visual_id: 'footer',
      },
      {
        error: '', mark_count: 0, policy: 'allows_empty_state', row_count: 0, visual_id: 'conditional',
      },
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
      expect(screen.getByText('Category equals Technology')).toBeTruthy();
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
      await waitFor(() => expect(screen.getByText(/range 99 to 99/)).toBeTruthy());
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

    expect(screen.queryByRole('button', { name: 'Select Furniture' })).toBeNull();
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

      fireEvent.click(screen.getAllByRole('button', { name: 'Select Furniture' })[0]);
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      expect(JSON.parse(String(queryFetch.mock.calls[0][1].body)).queries[0].filters).toContainEqual({
        expression: { kind: 'field_ref', name: 'Category' },
        op: 'in',
        values: ['Furniture'],
      });

      fireEvent.click(screen.getAllByRole('button', { name: 'Select Furniture' })[0]);
      await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
      expect(JSON.parse(String(queryFetch.mock.calls[1][1].body)).queries[0].filters).toEqual([]);
    } finally {
      globalThis.fetch = originalFetch;
    }
  });
});
