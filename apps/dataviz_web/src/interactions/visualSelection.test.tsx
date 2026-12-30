import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../app';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { RuntimeFetch, RuntimePayload } from '../runtime/client';
import type { QueryResults, VisualSpec } from '../runtime/types';

afterEach(cleanup);

interface SentFilter { expression: { entity?: string; name: string }; op: string; values: unknown[] }

const column = (name: string, entity = '') => ({ entity, kind: 'field_ref', name });
const rule = (source: string, target = 'target') => ({ kind: 'filter', name: `filter:${source}:${target}`, source, target });
const card = (name = 'target'): VisualSpec => ({
  data_roles: { value: 'measure:Total' },
  kind: 'card',
  name,
  page: 'Main',
  title: name,
  query: { from_datasource: 'orders', select: [{ alias: 'Total', expression: column('Total') }] },
});

function mountViewer(
  source: VisualSpec,
  sourceData: QueryResults,
  options: { interactive?: boolean; origin?: string } = {},
) {
  const { interactive = true, origin } = options;
  const sent: SentFilter[][] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: { filters: SentFilter[] }[] };
    sent.push(...queries.map(({ filters }) => filters));
    return Response.json({ results: queries.map(() => ({ dataset: { rows: [{ Total: 5 }] }, status: 200 })) });
  });
  const initialPayload: RuntimePayload = {
    plan: {
      interactions: interactive ? [rule(source.name)] : [],
      ...(origin ? { metadata: { origin } } : {}),
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [source, card()],
    },
    results: {
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: {
        [source.name]: sourceData,
        target: { 'measure:Total': 100 },
      },
    },
  };
  const view = render(<App fetchImpl={fetchImpl} initialPayload={initialPayload} versionId="v1" />);
  return { ...view, fetchImpl, sent };
}

const shown = (filters: SentFilter[]) => filters
  .map(({ expression, values }) => [expression.entity, expression.name, values])
  .sort((left, right) => String(left[1]).localeCompare(String(right[1])));

describe.each(['pie', 'donut'] as const)('%s cross-filtering', (kind) => {
  const spec: VisualSpec = {
    data_roles: { category: 'field:Region', value: 'measure:Total' },
    kind,
    name: `region_${kind}`,
    page: 'Main',
    title: 'Sales by Region',
    query: {
      from_datasource: 'orders',
      group_by: [column('Region')],
      select: [
        { alias: 'Region', expression: column('Region') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };
  const data: QueryResults = {
    'field:Region': ['East', 'West', null],
    'measure:Total': [40, 60, 10],
  };

  it('click and keyboard select a slice, highlight it, clear on second click, and ignore null slices', async () => {
    const { container, sent } = mountViewer(spec, data);
    const east = screen.getByRole('button', { name: 'Seleccionar East' });
    const paths = () => [...container.querySelectorAll('.dv-circular svg path')].map((el) => el.getAttribute('opacity'));

    expect(screen.queryByRole('button', { name: /En blanco|Blank/ })).toBeNull();
    expect(paths()).toEqual([null, null, null]);

    fireEvent.click(east);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Region', ['East']]]);
    expect(paths()).toEqual([null, '0.3', '0.3']);

    fireEvent.click(east);
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]).toEqual([]);
    expect(paths()).toEqual([null, null, null]);

    const west = screen.getByRole('button', { name: 'Seleccionar West' });
    fireEvent.keyDown(west, { key: 'Enter' });
    await waitFor(() => expect(sent).toHaveLength(3));
    expect(shown(sent[2])).toEqual([[undefined, 'Region', ['West']]]);
    expect(paths()).toEqual(['0.3', null, '0.3']);

    fireEvent.keyDown(west, { key: ' ' });
    await waitFor(() => expect(sent).toHaveLength(4));
    expect(sent[3]).toEqual([]);
  });

  it('is inert when not a selection source', () => {
    const { container, fetchImpl } = mountViewer(spec, data, { interactive: false });
    const svg = container.querySelector('.dv-circular svg')!;
    expect(svg.querySelectorAll('[role="button"], [tabindex]')).toHaveLength(0);
    for (const group of svg.querySelectorAll('g')) {
      expect(group.getAttribute('style')).toBeNull();
    }
    fireEvent.click(svg.querySelector('path')!);
    expect(fetchImpl).not.toHaveBeenCalled();
  });
});

describe('treemap cross-filtering', () => {
  const spec: VisualSpec = {
    data_roles: { label: 'field:Category', size: 'measure:Total' },
    kind: 'treemap',
    name: 'cat_tree',
    page: 'Main',
    title: 'Categories',
    query: {
      from_datasource: 'orders',
      group_by: [column('Category')],
      select: [
        { alias: 'Category', expression: column('Category') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };

  it('selects visible tiles by click and keyboard, leaves Others and null unselectable, and highlights', async () => {
    const categories = [...Array.from({ length: 13 }, (_, index) => `Cat ${index + 1}`), null];
    const totals = [...Array.from({ length: 13 }, (_, index) => (20 - index) * 10), 15];
    const { container, fetchImpl, sent } = mountViewer(spec, { 'field:Category': categories, 'measure:Total': totals });

    const tiles = [...container.querySelectorAll<HTMLElement>('.dv-treemap__tile')];
    expect(tiles).toHaveLength(13);
    const othersTile = tiles.at(-1)!;
    expect(othersTile.textContent).toContain('Otros 2 grupos');
    expect(othersTile.getAttribute('role')).toBeNull();
    expect(othersTile.getAttribute('tabindex')).toBeNull();
    expect(othersTile.style.cursor).toBe('');
    fireEvent.click(othersTile);
    expect(fetchImpl).not.toHaveBeenCalled();

    const first = screen.getByRole('button', { name: 'Seleccionar Cat 1' });
    fireEvent.click(first);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Category', ['Cat 1']]]);
    expect(tiles[0].style.opacity).toBe('');
    expect(tiles[1].style.opacity).toBe('0.3');
    expect(othersTile.style.opacity).toBe('0.3');

    fireEvent.keyDown(first, { key: ' ' });
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]).toEqual([]);
    expect(tiles[1].style.opacity).toBe('');
  });

  it('leaves null category tiles and non-source treemaps inert', () => {
    const nullOnly = mountViewer(spec, { 'field:Category': ['Alpha', null], 'measure:Total': [50, 20] });
    const tiles = [...nullOnly.container.querySelectorAll<HTMLElement>('.dv-treemap__tile')];
    expect(tiles[0].getAttribute('role')).toBe('button');
    expect(tiles[1].getAttribute('role')).toBeNull();
    expect(tiles[1].getAttribute('tabindex')).toBeNull();
    cleanup();

    const inert = mountViewer(spec, { 'field:Category': ['Alpha', 'Beta'], 'measure:Total': [50, 20] }, { interactive: false });
    for (const tile of inert.container.querySelectorAll<HTMLElement>('.dv-treemap__tile')) {
      expect(tile.getAttribute('role')).toBeNull();
      expect(tile.getAttribute('tabindex')).toBeNull();
      expect(tile.style.cursor).toBe('');
    }
  });
});

describe('funnel cross-filtering', () => {
  const spec: VisualSpec = {
    data_roles: { category: 'field:Stage', value: 'measure:Total' },
    kind: 'funnel',
    name: 'sales_funnel',
    page: 'Main',
    title: 'Pipeline',
    query: {
      from_datasource: 'orders',
      group_by: [column('Stage')],
      select: [
        { alias: 'Stage', expression: column('Stage') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };

  it('selects category stages by click and keyboard, highlights, clears, and skips null stages', async () => {
    const { container, sent } = mountViewer(spec, {
      'field:Stage': ['Lead', 'Won', null],
      'measure:Total': [100, 40, 10],
    });
    const stages = () => [...container.querySelectorAll('polygon.dv-funnel-stage')];
    expect(stages()[2].getAttribute('role')).toBeNull();
    expect(stages()[2].getAttribute('tabindex')).toBeNull();

    const won = screen.getByRole('button', { name: 'Seleccionar Won' });
    fireEvent.click(won);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Stage', ['Won']]]);
    expect(stages()[0].getAttribute('fill-opacity')).toBe('0.3');
    expect(stages()[1].getAttribute('fill-opacity')).not.toBe('0.3');

    fireEvent.keyDown(won, { key: 'Enter' });
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]).toEqual([]);
    expect(stages()[0].getAttribute('fill-opacity')).not.toBe('0.3');
  });

  it('is inert when non-source or measure-only', () => {
    const inert = mountViewer(spec, { 'field:Stage': ['Lead', 'Won'], 'measure:Total': [100, 40] }, { interactive: false });
    expect(inert.container.querySelectorAll('.dv-funnel svg [role="button"], .dv-funnel svg [tabindex]')).toHaveLength(0);
    cleanup();

    const measureOnly: VisualSpec = {
      data_roles: { value: 'measure:Leads', value_2: 'measure:Won' },
      kind: 'funnel',
      name: 'measure_funnel',
      page: 'Main',
      title: 'Measure Funnel',
      query: { from_datasource: 'orders', select: [] },
    };
    const mView = mountViewer(measureOnly, { 'measure:Leads': [100], 'measure:Won': [30] });
    expect(mView.container.querySelectorAll('.dv-funnel svg [role="button"], .dv-funnel svg [tabindex]')).toHaveLength(0);
  });
});

describe('ribbon cross-filtering', () => {
  const spec: VisualSpec = {
    data_roles: { category: 'field:Year', series: 'field:Region', value: 'measure:Total' },
    kind: 'ribbon',
    name: 'rank_ribbon',
    page: 'Main',
    title: 'Rank Ribbon',
    query: {
      from_datasource: 'orders',
      group_by: [column('Year'), column('Region')],
      select: [
        { alias: 'Year', expression: column('Year') },
        { alias: 'Region', expression: column('Region') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };
  const data: QueryResults = {
    'field:Region': ['East', 'West', 'East', 'West'],
    'field:Year': [2023, 2023, 2024, 2024],
    'measure:Total': [50, 30, 40, 60],
  };

  it('selects a ribbon column segment by click and keyboard, highlights only that segment, and clears', async () => {
    const { container, sent } = mountViewer(spec, data);
    const mark = screen.getByRole('button', { name: 'Seleccionar 2023 / East' });
    const opacities = () => [...container.querySelectorAll('rect.dv-ribbon-column')].map((rect) => rect.getAttribute('opacity'));
    expect(opacities()).toEqual([null, null, null, null]);

    fireEvent.click(mark);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Region', ['East']], [undefined, 'Year', [2023]]]);
    expect(opacities()).toEqual([null, '0.3', '0.3', '0.3']);

    fireEvent.keyDown(mark, { key: 'Enter' });
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]).toEqual([]);
    expect(opacities()).toEqual([null, null, null, null]);
  });

  it('is inert when not a selection source', () => {
    const { container } = mountViewer(spec, data, { interactive: false });
    expect(container.querySelectorAll('rect.dv-ribbon-column[role], rect.dv-ribbon-column[tabindex]')).toHaveLength(0);
  });
});

describe('2D matrix cross-filtering', () => {
  const spec: VisualSpec = {
    data_roles: { column: 'field:Calendar.Year', row: 'field:Stores.Region', value: 'measure:Total' },
    kind: 'matrix',
    name: 'sales_matrix',
    page: 'Main',
    title: 'Sales Matrix',
    query: {
      from_datasource: 'orders',
      group_by: [column('Region', 'Stores'), column('Year', 'Calendar')],
      select: [
        { alias: 'Stores.Region', expression: column('Region', 'Stores') },
        { alias: 'Calendar.Year', expression: column('Year', 'Calendar') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };
  const data: QueryResults = {
    'field:Calendar.Year': [2023, 2024, 2023, 2023],
    'field:Stores.Region': ['East', 'East', 'West', null],
    'measure:Total': [10, 20, 30, 5],
  };

  it('row header filters by row, column header by column, cell by both, totals/null/empty stay inert', async () => {
    const { container, fetchImpl, sent } = mountViewer(spec, data, { origin: 'power_bi' });

    const eastRow = screen.getByRole('rowheader', { name: 'Seleccionar East' });
    const year2024Col = screen.getByRole('columnheader', { name: 'Seleccionar 2024' });
    const east2023Cell = container.querySelector<HTMLElement>('td[aria-label="Seleccionar East, 2023: 10"]')!;
    const west2024Empty = container.querySelector<HTMLElement>('td[aria-label="West, 2024: -"]')!;

    expect(east2023Cell).toBeTruthy();
    expect(west2024Empty.getAttribute('tabindex')).toBeNull();
    expect(west2024Empty.style.cursor).toBe('');
    expect(screen.queryByRole('rowheader', { name: /Seleccionar.*En blanco|Seleccionar.*Blank/ })).toBeNull();
    for (const total of container.querySelectorAll<HTMLElement>('.dataviz-matrix-total-header, .dataviz-matrix-row-total, .dataviz-matrix-col-total, .dataviz-matrix-grand-total, .dataviz-matrix-header-corner')) {
      expect(total.getAttribute('tabindex')).toBeNull();
      expect(total.style.cursor).toBe('');
      fireEvent.click(total);
    }
    fireEvent.click(west2024Empty);
    expect(fetchImpl).not.toHaveBeenCalled();

    fireEvent.click(eastRow);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([['Stores', 'Region', ['East']]]);
    expect(eastRow.getAttribute('aria-selected')).toBe('true');
    expect(eastRow.classList.contains('dv-table-row--selected')).toBe(true);
    expect(screen.getByRole('rowheader', { name: 'Seleccionar West' }).style.opacity).toBe('0.3');

    fireEvent.click(eastRow);
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1]).toEqual([]);
    expect(eastRow.getAttribute('aria-selected')).toBeNull();

    fireEvent.keyDown(year2024Col, { key: 'Enter' });
    await waitFor(() => expect(sent).toHaveLength(3));
    expect(shown(sent[2])).toEqual([['Calendar', 'Year', [2024]]]);
    expect(year2024Col.getAttribute('aria-selected')).toBe('true');
    expect(screen.getByRole('columnheader', { name: 'Seleccionar 2023' }).style.opacity).toBe('0.3');

    fireEvent.click(east2023Cell);
    await waitFor(() => expect(sent).toHaveLength(4));
    expect(shown(sent[3])).toEqual([['Stores', 'Region', ['East']], ['Calendar', 'Year', [2023]]]);
    expect(east2023Cell.getAttribute('aria-selected')).toBe('true');
    expect(container.querySelector<HTMLElement>('td[aria-label="Seleccionar East, 2024: 20"]')!.style.opacity).toBe('0.3');

    fireEvent.keyDown(east2023Cell, { key: ' ' });
    await waitFor(() => expect(sent).toHaveLength(5));
    expect(sent[4]).toEqual([]);
    expect(east2023Cell.getAttribute('aria-selected')).toBeNull();
  });

  it('switches selection cleanly when row and column share the same value', async () => {
    const squareSpec: VisualSpec = {
      data_roles: { column: 'field:To', row: 'field:From', value: 'measure:Total' },
      kind: 'matrix',
      name: 'flow_matrix',
      page: 'Main',
      title: 'Flow Matrix',
      query: {
        from_datasource: 'orders',
        group_by: [column('From'), column('To')],
        select: [
          { alias: 'From', expression: column('From') },
          { alias: 'To', expression: column('To') },
          { alias: 'Total', expression: column('Total') },
        ],
      },
    };
    const { sent } = mountViewer(squareSpec, {
      'field:From': ['A', 'B'],
      'field:To': ['A', 'B'],
      'measure:Total': [10, 20],
    });
    fireEvent.click(screen.getByRole('rowheader', { name: 'Seleccionar A' }));
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'From', ['A']]]);

    fireEvent.click(screen.getByRole('columnheader', { name: 'Seleccionar A' }));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(shown(sent[1])).toEqual([[undefined, 'To', ['A']]]);
  });

  it('is inert when not a selection source', () => {
    const { container } = mountViewer(spec, data, { interactive: false, origin: 'power_bi' });
    expect(container.querySelectorAll('table [tabindex]')).toHaveLength(0);
    for (const cell of container.querySelectorAll<HTMLElement>('table th, table td')) {
      expect(cell.style.cursor).toBe('');
    }
  });
});

describe('multi-level PivotTable matrix cross-filtering', () => {
  const spec: VisualSpec = {
    data_roles: {
      column: 'field:Year',
      row: 'field:Region',
      row_2: 'field:Category',
      value: 'measure:Sales',
      value_2: 'measure:Profit',
    },
    kind: 'matrix',
    name: 'pivot_matrix',
    page: 'Main',
    title: 'Detailed Matrix',
    query: {
      from_datasource: 'orders',
      group_by: [column('Region'), column('Category'), column('Year')],
      select: [
        { alias: 'Region', expression: column('Region') },
        { alias: 'Category', expression: column('Category') },
        { alias: 'Year', expression: column('Year') },
        { alias: 'Sales', expression: column('Sales') },
        { alias: 'Profit', expression: column('Profit') },
      ],
    },
  };
  const data: QueryResults = {
    'field:Category': ['Chairs', 'Tables', 'Chairs'],
    'field:Region': ['East', 'East', 'West'],
    'field:Year': [2023, 2023, 2024],
    'measure:Profit': [12, 8, 25],
    'measure:Sales': [100, 80, 150],
  };

  it('row header filters by row fields, column header by column field, and cell by both', async () => {
    const { container, sent } = mountViewer(spec, data);

    const eastHeader = screen.getByRole('rowheader', { name: 'Seleccionar East' });
    fireEvent.click(eastHeader);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Region', ['East']]]);
    expect(eastHeader.getAttribute('aria-selected')).toBe('true');

    const tablesHeader = screen.getByRole('rowheader', { name: 'Seleccionar East / Tables' });
    fireEvent.click(tablesHeader);
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(shown(sent[1])).toEqual([[undefined, 'Category', ['Tables']], [undefined, 'Region', ['East']]]);
    expect(tablesHeader.getAttribute('aria-selected')).toBe('true');

    const year2024Header = screen.getByRole('columnheader', { name: 'Seleccionar 2024' });
    fireEvent.click(year2024Header);
    await waitFor(() => expect(sent).toHaveLength(3));
    expect(shown(sent[2])).toEqual([[undefined, 'Year', [2024]]]);

    const westCell = container.querySelector<HTMLElement>('td[aria-label="Seleccionar West / Chairs, 2024: 150"]')!;
    expect(westCell).toBeTruthy();
    fireEvent.click(westCell);
    await waitFor(() => expect(sent).toHaveLength(4));
    expect(shown(sent[3])).toEqual([
      [undefined, 'Category', ['Chairs']],
      [undefined, 'Region', ['West']],
      [undefined, 'Year', [2024]],
    ]);
    expect(westCell.getAttribute('aria-selected')).toBe('true');

    fireEvent.click(westCell);
    await waitFor(() => expect(sent).toHaveLength(5));
    expect(sent[4]).toEqual([]);
  });

  it('is inert when not a selection source', () => {
    const { container } = mountViewer(spec, data, { interactive: false });
    expect(container.querySelectorAll('table [tabindex]')).toHaveLength(0);
    for (const cell of container.querySelectorAll<HTMLElement>('table th, table td')) {
      expect(cell.style.cursor).toBe('');
    }
  });
});

describe('already-selectable category kinds', () => {
  it('heatmap highlights only the clicked (row, column) cell', async () => {
    const spec: VisualSpec = {
      data_roles: { column: 'field:Year', row: 'field:Region', value: 'measure:Total' },
      kind: 'heatmap',
      name: 'sales_heat',
      page: 'Main',
      title: 'Sales Heatmap',
      query: {
        from_datasource: 'orders',
        group_by: [column('Region'), column('Year')],
        select: [
          { alias: 'Region', expression: column('Region') },
          { alias: 'Year', expression: column('Year') },
          { alias: 'Total', expression: column('Total') },
        ],
      },
    };
    const { container, sent } = mountViewer(spec, {
      'field:Region': ['East', 'East', 'West'],
      'field:Year': [2023, 2024, 2023],
      'measure:Total': [10, 20, 30],
    });
    const mark = screen.getByRole('button', { name: 'Seleccionar East / 2023' });
    fireEvent.click(mark);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Region', ['East']], [undefined, 'Year', [2023]]]);
    const cells = [...container.querySelectorAll('rect.dv-heatmap-cell')].map((el) => el.getAttribute('fill-opacity'));
    expect(cells).toEqual([null, '0.3', '0.3']);
  });

  it('small multiples highlights only the clicked panel and mark', async () => {
    const spec: VisualSpec = {
      data_roles: { row: 'field:Region', x_axis: 'field:Month', y_axis: 'measure:Total' },
      kind: 'column',
      name: 'panel_cols',
      page: 'Main',
      title: 'Monthly by Region',
      query: {
        from_datasource: 'orders',
        group_by: [column('Region'), column('Month')],
        select: [
          { alias: 'Region', expression: column('Region') },
          { alias: 'Month', expression: column('Month') },
          { alias: 'Total', expression: column('Total') },
        ],
      },
    };
    const { container, sent } = mountViewer(spec, {
      'field:Month': ['Jan', 'Feb', 'Jan', 'Feb'],
      'field:Region': ['East', 'East', 'West', 'West'],
      'measure:Total': [10, 20, 30, 40],
    }, { origin: 'power_bi' });
    const buttons = screen.getAllByRole('button', { name: 'Seleccionar Jan' });
    fireEvent.click(buttons[0]);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(shown(sent[0])).toEqual([[undefined, 'Month', ['Jan']], [undefined, 'Region', ['East']]]);
    const panels = [...container.querySelectorAll<HTMLElement>('[data-small-multiples] > div')];
    expect(panels.map((panel) => panel.style.opacity)).toEqual(['', '0.3']);
  });

  it('packed bubbles, gantt, pre-binned histogram, and combo filter on click and clear on second click', async () => {
    const cases: { data: QueryResults; label: string; expected: [undefined, string, (string | number)[]][]; spec: VisualSpec }[] = [
      {
        data: { 'field:Region': ['East', 'West'], 'measure:Total': [40, 60] },
        expected: [[undefined, 'Region', ['East']]],
        label: 'Seleccionar East',
        spec: {
          data_roles: { category: 'field:Region', size: 'measure:Total' },
          kind: 'packed_bubbles',
          name: 'bubbles',
          page: 'Main',
          title: 'Bubbles',
          query: { from_datasource: 'orders', group_by: [column('Region')], select: [{ alias: 'Region', expression: column('Region') }, { alias: 'Total', expression: column('Total') }] },
        },
      },
      {
        data: { 'field:Task': ['Alpha', 'Beta'], 'field:Start': ['2026-01-01', '2026-01-05'], 'measure:Days': [3, 4] },
        expected: [[undefined, 'Start', ['2026-01-01']], [undefined, 'Task', ['Alpha']]],
        label: 'Seleccionar Alpha',
        spec: {
          data_roles: { category: 'field:Task', size: 'measure:Days', x_axis: 'field:Start' },
          kind: 'gantt',
          name: 'schedule',
          page: 'Main',
          title: 'Schedule',
          query: { from_datasource: 'orders', group_by: [column('Task'), column('Start')], select: [{ alias: 'Task', expression: column('Task') }, { alias: 'Start', expression: column('Start') }, { alias: 'Days', expression: column('Days') }] },
        },
      },
      {
        data: { 'field:Bin': [10, 20], 'measure:Count': [5, 8] },
        expected: [[undefined, 'Bin', [10]]],
        label: 'Seleccionar 10 – 20',
        spec: {
          data_roles: { x_axis: 'field:Bin', y_axis: 'measure:Count' },
          kind: 'histogram',
          name: 'hist',
          page: 'Main',
          title: 'Bins',
          query: { from_datasource: 'orders', group_by: [column('Bin')], select: [{ alias: 'Bin', expression: column('Bin') }, { alias: 'Count', expression: column('Count') }] },
        },
      },
      {
        data: { 'field:Month': ['Jan', 'Feb'], 'measure:Profit': [10, 20], 'measure:Sales': [100, 140] },
        expected: [[undefined, 'Month', ['Jan']]],
        label: 'Seleccionar Jan',
        spec: {
          data_roles: { category: 'field:Month', comparison_metric: 'measure:Profit', value: 'measure:Sales' },
          kind: 'combo',
          name: 'sales_combo',
          page: 'Main',
          title: 'Combo',
          query: { from_datasource: 'orders', group_by: [column('Month')], select: [{ alias: 'Month', expression: column('Month') }, { alias: 'Sales', expression: column('Sales') }, { alias: 'Profit', expression: column('Profit') }] },
        },
      },
    ];
    for (const item of cases) {
      const { sent } = mountViewer(item.spec, item.data);
      const target = screen.getAllByRole('button', { name: item.label })[0];
      fireEvent.click(target);
      await waitFor(() => expect(sent).toHaveLength(1));
      expect(shown(sent[0])).toEqual(item.expected);
      fireEvent.click(target);
      await waitFor(() => expect(sent).toHaveLength(2));
      expect(sent[1]).toEqual([]);
      cleanup();
    }
  });
});
