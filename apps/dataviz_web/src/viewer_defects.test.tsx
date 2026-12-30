import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import App from './app';
import { fetchRuntime } from './runtime/client';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import type { InterpretedVisual, RenderPlan, RuntimeResults } from './runtime/types';
import { renderPlan } from './visuals/base/registry';
import { SlicerVisual } from './visuals/base/SlicerVisual';
import { TableVisual } from './visuals/base/TableVisual';

const plan: RenderPlan = {
  schema_version: RENDER_PLAN_SCHEMA_VERSION,
  visuals: [{ name: 'orders', kind: 'table', title: 'Orders', data_roles: { value: 'field:Code' }, geometry: {} }],
} as RenderPlan;

const results = (extra: Partial<RuntimeResults> = {}): RuntimeResults => ({
  schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
  visuals: { orders: { 'field:Code': ['a', 'b', 'c'] } },
  ...extra,
} as RuntimeResults);

const table = (roles: InterpretedVisual['roles']): InterpretedVisual => ({
  geometry: {}, kind: 'table', name: 'orders', roles, supported: true, title: 'Orders',
} as InterpretedVisual);

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('row limit hint', () => {
  it('keeps row_limited from the runtime response and names the visible rows', async () => {
    const runtime = await fetchRuntime({
      endpoint: '/runtime',
      fetchImpl: async () => ({ ok: true, status: 200, statusText: 'OK', json: async () => ({ plan, results: results({ row_limited: ['orders'] }) }) }),
    });
    expect(runtime.results.row_limited).toEqual(['orders']);
    render(<>{renderPlan(plan, runtime.results)}</>);
    expect(screen.getByRole('note').textContent).toBe('Showing the first 3 rows');
  });

  it('stays silent when the visual is complete', () => {
    render(<>{renderPlan(plan, results())}</>);
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('hides browser-computed totals on a row-limited two-dimensional matrix', () => {
    const matrixPlan: RenderPlan = {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{
        name: 'sales_matrix', kind: 'matrix', title: 'Sales Matrix',
        data_roles: { row: 'field:Region', column: 'field:Category', value: 'measure:Sales' },
        geometry: {},
      }],
    } as RenderPlan;
    const matrixData: RuntimeResults = {
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: {
        sales_matrix: {
          'field:Region': ['East', 'West'],
          'field:Category': ['Furniture', 'Office'],
          'measure:Sales': [10, 25],
        },
      },
    };
    const truncated = render(<>{renderPlan(matrixPlan, { ...matrixData, row_limited: ['sales_matrix'] })}</>);
    expect(screen.getByRole('note').textContent).toBe('Showing the first 2 rows');
    expect(truncated.container.querySelector('.dataviz-matrix-total-header')).toBeNull();
    expect(truncated.container.querySelector('.dataviz-matrix-row-total')).toBeNull();
    expect(truncated.container.querySelector('.dataviz-matrix-col-total')).toBeNull();
    expect(truncated.container.querySelector('.dataviz-matrix-grand-total')).toBeNull();
    truncated.unmount();

    const complete = render(<>{renderPlan(matrixPlan, matrixData)}</>);
    expect(complete.container.querySelector('.dataviz-matrix-grand-total')?.textContent).toBe('35');
  });
});

describe('table layout', () => {
  it('right aligns decimals that arrive as strings and leaves text codes alone', () => {
    const { container } = render(<TableVisual visual={table({
      value: { ref: 'field:Price', data: ['10.50', null, '-3.00'] },
      value_2: { ref: 'field:Zip', data: ['00123', '00456', null] },
      value_3: { ref: 'field:Key', data: ['100', '200', '300'] },
    })} />);
    const headers = [...container.querySelectorAll('th')].map((cell) => cell.style.textAlign);
    const firstRow = [...container.querySelectorAll('tbody tr:first-child td')].map((cell) => (cell as HTMLElement).style.textAlign);
    expect(headers).toEqual(['right', 'left', 'left']);
    expect(firstRow).toEqual(['right', '', '']);
  });

  it('ends the visible area on a whole row', () => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(100);
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function height(this: HTMLElement) {
      return this.tagName === 'FIGURE' ? 100 : 30;
    });
    vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockReturnValue(400);
    const { container } = render(<TableVisual visual={table({ value: { ref: 'field:Code', data: Array.from({ length: 101 }, (_, row) => `code ${row}`) } })} />);
    expect(container.querySelector('figure')!.style.maxHeight).toBe('90px');
  });
});

describe('slicer sizing', () => {
  it('lets a short list shrink to its options', () => {
    const { container } = render(<SlicerVisual visual={{
      geometry: {}, kind: 'slicer', name: 'region', supported: true, title: 'Region',
      roles: {
        filter_target: { ref: 'field:Region', data: ['North', 'South'] },
        value: { ref: 'parameter:Region', data: ['North'] },
      },
    } as InterpretedVisual} />);
    const list = container.querySelector('fieldset')!;
    expect(list.style.height).toBe('');
    expect(list.style.maxHeight).toBe('100%');
  });
});

describe('report title', () => {
  const payload = (metadata: Record<string, unknown>) => ({
    plan: { ...plan, metadata },
    results: results(),
  }) as unknown as RuntimePayload;

  it.each([
    [{ title: 'Sales overview', source: { artifact_name: 'source.twbx' } }, undefined, 'Sales overview'],
    [{ title: 'Sales overview' }, 'Regional project', 'Regional project'],
    [{ source: { artifact_name: 'Quarterly.pbix' } }, undefined, 'Quarterly'],
  ])('names the viewer after the dashboard or project', async (metadata, reportName, expected) => {
    render(<App initialPayload={payload(metadata)} reportName={reportName} locale="en" shell />);
    await waitFor(() => expect(document.title).toBe(`${expected} · DataVIZ`));
  });
});

describe('failed interactive queries', () => {
  it('shows failure state on failed visuals, preserves slicer options, and retries without a new filter', async () => {
    const field = (name: string) => ({ kind: 'field_ref', name });
    const interactivePayload: RuntimePayload = {
      plan: {
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        interactions: [
          { kind: 'filter', name: 'f1', source: 'region_slicer', target: 'sales_card' },
          { kind: 'filter', name: 'f2', source: 'region_slicer', target: 'sales_bar' },
          { kind: 'filter', name: 'f3', source: 'region_slicer', target: 'orders_table' },
          { kind: 'filter', name: 'f4', source: 'region_slicer', target: 'city_slicer' },
        ],
        visuals: [
          {
            name: 'region_slicer', kind: 'slicer', title: 'Region', page: 'Overview',
            data_roles: { filter_target: 'field:Region' },
            query: { from_datasource: 'orders', select: [{ alias: 'Region', expression: field('Region') }] },
          },
          {
            name: 'city_slicer', kind: 'slicer', title: 'City', page: 'Overview',
            data_roles: { filter_target: 'field:City' },
            query: { from_datasource: 'orders', select: [{ alias: 'City', expression: field('City') }] },
          },
          {
            name: 'sales_card', kind: 'card', title: 'Revenue', page: 'Overview',
            data_roles: { value: 'measure:Sales' },
            query: { from_datasource: 'orders', select: [{ alias: 'Sales', expression: field('Sales') }] },
          },
          {
            name: 'sales_bar', kind: 'bar', title: 'By Category', page: 'Overview',
            data_roles: { category: 'field:Category', value: 'measure:Sales' },
            query: { from_datasource: 'orders', select: [{ alias: 'Category', expression: field('Category') }, { alias: 'Sales', expression: field('Sales') }] },
          },
          {
            name: 'orders_table', kind: 'table', title: 'Orders', page: 'Overview',
            data_roles: { value: 'field:Code' },
            query: { from_datasource: 'orders', select: [{ alias: 'Code', expression: field('Code') }] },
          },
        ],
      },
      results: {
        schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
        visuals: {
          region_slicer: { 'field:Region': ['North', 'South'] },
          city_slicer: { 'field:City': ['Austin', 'Boston'] },
          sales_card: { 'measure:Sales': 100 },
          sales_bar: { 'field:Category': ['Furniture'], 'measure:Sales': [100] },
          orders_table: { 'field:Code': ['A-1'] },
        },
      },
    };
    const fetchImpl = vi.fn<RuntimeFetch>()
      .mockResolvedValueOnce(Response.json({
        results: [
          { error: 'QUERY_FAILED', status: 500 },
          { error: 'QUERY_FAILED', status: 500 },
          { error: 'QUERY_FAILED', status: 500 },
          { error: 'QUERY_FAILED', status: 500 },
        ],
      }))
      .mockResolvedValueOnce(Response.json({
        results: [
          { status: 200, dataset: { rows: [{ City: 'Boston' }] } },
          { status: 200, dataset: { rows: [{ Sales: 42 }] } },
          { status: 200, dataset: { rows: [{ Category: 'Office', Sales: 42 }] } },
          { status: 200, dataset: { rows: [{ Code: 'B-2' }] } },
        ],
      }));

    render(<App initialPayload={interactivePayload} versionId="v1" fetchImpl={fetchImpl} locale="en" />);
    const [regionSelect] = screen.getAllByRole<HTMLSelectElement>('combobox');
    fireEvent.change(regionSelect, { target: { value: 'South' } });

    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('Filter not applied:');
    expect(alert.textContent).toContain('Revenue (500)');
    expect(alert.textContent).toContain('City (500)');

    const notes = screen.getAllByRole('note');
    expect(notes.map((node) => node.textContent)).toEqual([
      'Revenue The query failed.',
      'By Category The query failed.',
      'Orders The query failed.',
    ]);
    expect(screen.queryByText('100')).toBeNull();
    expect(screen.queryByText('—')).toBeNull();
    expect(screen.queryByText(/returned no values/i)).toBeNull();
    expect(screen.queryByText('No rows.')).toBeNull();
    expect(screen.queryByText('A-1')).toBeNull();

    expect(screen.getByRole('option', { name: 'Austin' })).toBeTruthy();
    expect(screen.getByRole('option', { name: 'Boston' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByRole('figure', { name: 'Revenue: 42' });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('cell', { name: 'B-2' })).toBeTruthy();
    expect(fetchImpl).toHaveBeenCalledTimes(2);
    const retryBody = JSON.parse(String(fetchImpl.mock.calls[1][1].body)) as { queries: { filters: { values: unknown[] }[] }[] };
    expect(retryBody.queries).toHaveLength(4);
    expect(retryBody.queries.every((q) => q.filters.some((f) => f.values.includes('South')))).toBe(true);
  });
});
