import { cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual, RenderPlan, RuntimeResults, Scalar, VisualSpec } from '../../runtime/types';
import { swapSheets } from '../../sheetSwap';
import { clusterMapPoints, detectMapCapability } from '../advanced/MapVisualAdvanced';
import { renderPlan, renderVisual } from './registry';
import type { VisualProps } from './types';

type Roles = Record<string, [string, Scalar[]]>;

const item = (alias: string, name = '', distinct = false) => ({ alias, expression: { distinct, kind: name ? 'agg' : 'measure_ref', name: name || alias } });
const visualOf = (kind: string, roles: Roles, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: {}, kind, name: 'v', supported: true, title: 'Shown',
  roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])),
  ...extra,
});
const draw = (kind: string, roles: Roles, extra: Partial<InterpretedVisual> = {}, onDataSelect?: VisualProps['onDataSelect']) => (
  render(renderVisual(visualOf(kind, roles, extra), undefined, undefined, onDataSelect)).container
);
const tips = (container: HTMLElement, mark = '.dv-bar') => [...container.querySelectorAll(`${mark} > title`)].map((node) => node.textContent);
const note = (container: HTMLElement) => container.querySelector('[data-row-note]')?.textContent ?? '';

afterEach(cleanup);
document.documentElement.lang = 'en';

describe('rows that share a mark', () => {
  const stay: Roles = {
    color: ['field:Type', ['ICU', 'ICU', 'Ward', 'ICU']],
    detail: ['field:Doctor', ['a', 'b', 'a', 'a']],
    x_axis: ['measure:Days', [4, 26, 14, 3]],
    y_axis: ['field:Branch', ['Central', 'Central', 'Central', 'East']],
  };

  it('adds every row of a stacked bar segment, says so and keeps the end label equal to the segments', () => {
    const container = draw('stacked_bar', stay, { query: { select: [item('Days')] } });
    expect(tips(container)).toEqual(['Central / ICU: 30', 'Central / Ward: 14', 'East / ICU: 3']);
    expect(note(container)).toBe('Sum of 4 rows');
    expect([...container.querySelectorAll('text')].some((text) => text.textContent === '44')).toBe(true);
  });

  it('adds an explicit sum without a note and refuses averages and distinct counts', () => {
    expect(note(draw('stacked_bar', stay, { query: { select: [item('Days', 'sum')] } }))).toBe('');
    for (const select of [[item('Days', 'avg')], [item('Days', 'count', true)]]) {
      const container = draw('stacked_bar', stay, { query: { select } });
      expect(container.querySelectorAll('.dv-bar')).toHaveLength(0);
      expect(container.textContent).toContain('cannot be added up');
    }
  });

  it.each(['stacked_column', 'percent_stacked_column', 'stacked_area', 'ribbon', 'combo'])('adds the rows of a %s', (kind) => {
    const container = draw(kind, { color: stay.color, detail: stay.detail, x_axis: stay.y_axis, y_axis: stay.x_axis });
    expect(container.innerHTML).toMatch(/Central[^<]*ICU[^<]*: 30/);
  });

  it.each([['pie', 'path'], ['packed_bubbles', '.dv-bubble'], ['pareto', '.dv-bar'], ['funnel', '.dv-funnel-stage']])('draws one mark per name in a %s', (kind, mark) => {
    const container = draw(kind, { category: ['field:Type', ['ICU', 'Ward', 'ICU']], value: ['measure:Days', [20, 14, 10]] });
    expect(tips(container, mark).map((text) => /^(\w+): (\d+)/.exec(text ?? '')?.slice(1))).toEqual([['ICU', '30'], ['Ward', '14']]);
  });

  it('draws one bar per category and a matrix cell with every row', () => {
    expect(tips(draw('bar', { detail: ['field:Discipline', ['a', 'b', 'a']], x_axis: ['measure:Medals', [2, 3, 7]], y_axis: ['field:Year', ['1896', '1896', '1900']] }))).toEqual(['1896: 5', '1900: 7']);
    const matrix = draw('matrix', { column: ['field:C', ['x', 'x', 'y']], row: ['field:R', ['r', 'r', 'r']], value: ['measure:V', [1, 2, 4]] });
    expect([...matrix.querySelectorAll('td')].map((cell) => cell.textContent)).toContain('3');
  });

  it('keeps separate lines per detail instead of joining them in one', () => {
    const container = draw('line', { detail: ['field:Doctor', ['a', 'b', 'a', 'b']], x_axis: ['field:Day', ['2024-01-01', '2024-01-01', '2024-01-02', '2024-01-02']], y_axis: ['measure:Days', [1, 5, 2, 6]] });
    expect(container.querySelectorAll('polyline')).toHaveLength(2);
  });

  it('groups nested marks by the full tuple even when their captions coincide', () => {
    const container = draw('line', {
      x_axis: ['field:Department', ['A / B', 'A', 'A / B']],
      x_axis_2: ['field:Category', ['C', 'B / C', 'C']],
      y_axis: ['measure:Sales', [2, 8, 3]],
    });
    expect(container.querySelector('polyline')?.getAttribute('points')?.trim().split(/\s+/)).toHaveLength(2);
    expect(tips(container, 'circle')).toEqual(['"A / B" / "C": $5', '"A" / "B / C": $8']);
  });

  it('draws one running line across nested categories with a measure on color', () => {
    const container = draw('line', {
      x_axis: ['field:Department', ['Home', 'Home', 'Office']],
      x_axis_2: ['field:Category', ['Tables', 'Chairs', 'Tables']],
      y_axis: ['measure:Running', [2, 8, 11]], color: ['measure:Profit', [2, 6, 3]],
    });
    expect(container.querySelectorAll('polyline')).toHaveLength(1);
    expect(container.textContent).toContain('Home / Tables');
    expect(container.textContent).toContain('Office / Tables');
  });

  it('selects the shared value of joined rows without pointing at one of them', () => {
    const select = vi.fn();
    const container = draw('stacked_bar', stay, {}, select);
    fireEvent.click(container.querySelector('[role="button"]') as Element);
    expect(select).toHaveBeenCalledWith(expect.objectContaining({ name: 'v' }), 'field:Branch', 'Central', undefined);
  });

  it('subtracts negative rows in a treemap and tells what it cannot draw', () => {
    const container = draw('treemap', { color: ['field:Type', ['General', 'General', 'ICU', 'Labs']], size: ['measure:Days', [100, -7, 50, -3]] });
    expect([...container.querySelectorAll('.dv-treemap__tile')].map((tile) => tile.getAttribute('title'))).toEqual(['General: 93', 'ICU: 50']);
    expect(note(container)).toBe('negative rows subtracted in their group: 2 · not drawn, negative total: 1');
  });
});

describe('treemap with a group and a detail', () => {
  const roles = {
    detail: ['field:City', ['Lima', 'Quito', 'Rome', 'Lima']], label: ['field:Region', ['South', 'South', 'North', 'South']], size: ['measure:Days', [30, 20, 40, 10]],
  } satisfies Record<string, [string, Scalar[]]>;
  const details = (container: Element) => [...container.querySelectorAll<HTMLElement>('[data-treemap-detail]')];

  it('draws every detail inside its group', () => {
    const container = draw('treemap', roles);
    const groups = [...container.querySelectorAll('.dv-treemap__tile')];
    expect(groups.map((group) => group.querySelector('strong')?.textContent)).toEqual(['South', 'North']);
    expect(groups.map((group) => details(group).map(({ title }) => title))).toEqual([['South · Lima: 40', 'South · Quito: 20'], ['North · Rome: 40']]);
    const [lima, quito] = details(container).map(({ style }) => Number(style.width.replace('%', '')) * Number(style.height.replace('%', '')));
    expect(lima / quito).toBeCloseTo(2);
  });

  it('keeps one tile per group when each has a single detail', () => {
    const container = draw('treemap', { detail: ['field:Code', ['s', 'n']], label: ['field:Region', ['South', 'North']], size: ['measure:Days', [3, 1]] });
    expect(details(container)).toHaveLength(0);
    expect([...container.querySelectorAll('.dv-treemap__tile')].map((tile) => tile.getAttribute('title'))).toEqual(['South: 3', 'North: 1']);
  });

  it('joins the details beyond the first hundred of a group', () => {
    const rows = Array.from({ length: 103 }, (_, index) => index);
    const drawn = details(draw('treemap', { detail: ['field:Code', rows.map((row) => `c${row}`)], label: ['field:Region', rows.map(() => 'South')], size: ['measure:Days', rows.map((row) => 200 - row)] }));
    expect(drawn).toHaveLength(101);
    expect(drawn.at(-1)?.title).toBe(`South · Other 3: ${100 + 99 + 98}`);
  });

  it('selects the group from its name and the detail from its tile', () => {
    const select = vi.fn();
    const container = draw('treemap', roles, {}, select);
    fireEvent.click(details(container)[1]);
    fireEvent.click(container.querySelector('.dv-treemap__tile [role="button"]') as Element);
    expect(select.mock.calls.map(([, ref, value]) => [ref, value])).toEqual([['field:City', 'Quito'], ['field:Region', 'South']]);
  });
});

describe('order, axes and labels', () => {
  it('stacks columns in the order of the legend in every category', () => {
    const container = draw('stacked_column', { color: ['field:B', ['South', 'East', 'East', 'South']], x_axis: ['field:M', ['Feb', 'Feb', 'Jan', 'Jan']], y_axis: ['measure:N', [1, 2, 3, 4]] });
    const order = new Map<string, string[]>();
    for (const bar of container.querySelectorAll<SVGPathElement>('path.dv-bar')) {
      const key = bar.dataset.stackCategory ?? '';
      order.set(key, [...order.get(key) ?? [], bar.getAttribute('fill') ?? '']);
    }
    const [first, second] = [...order.values()];
    expect(first).toHaveLength(2);
    expect(second).toEqual(first);
  });

  it('joins year and numeric quarter in one timeline', () => {
    const container = draw('line', { x_axis: ['field:Admit', [2018, 2018, 2019, 2019]], x_axis_2: ['field:Admit (quarter)', [1, 2, 1, 2]], y_axis: ['measure:N', [4, 2, 5, 1]] });
    expect(container.querySelectorAll('polyline')).toHaveLength(1);
    expect([...container.querySelectorAll('[data-axis-label]')].map((label) => label.textContent)).toEqual(["Q1 '18", "Q2 '18", "Q1 '19", "Q2 '19"]);
  });

  it('draws a panel per period when years and colors share the axis, and a panel per category on the value axis', () => {
    const periods = draw('line', {
      color: ['field:Country', ['A', 'B', 'A', 'B']], x_axis: ['field:Period', ['1960 to 1979', '1960 to 1979', '1980 to 1988', '1980 to 1988']],
      x_axis_2: ['field:Year', [1960, 1960, 1980, 1980]], y_axis: ['measure:Population', [1, 2, 3, 4]],
    });
    expect(periods.querySelector<HTMLElement>('[data-small-multiples]')?.dataset.smallMultiples).toBe('2');
    const rows = draw('line', {
      x_axis: ['field:Month', ['2024-01-01', '2024-01-01', '2024-02-01', '2024-02-01']], y_axis: ['field:Category', ['Paper', 'Labels', 'Paper', 'Labels']], y_axis_2: ['measure:Sales', [1, 2, 3, 4]],
    });
    expect([...rows.querySelectorAll('[data-small-multiples] section h3')].map((title) => title.textContent)).toEqual(['Labels', 'Paper']);
    expect(rows.querySelectorAll('polyline')).toHaveLength(2);
  });

  it('labels waterfall steps with their own name and keeps the parent in the tooltip', () => {
    const container = draw('waterfall', { x_axis: ['field:Department', ['Furniture', 'Furniture']], x_axis_2: ['field:Category', ['Tables', 'Chairs']], y_axis: ['measure:Profit', [-5, 9]] });
    expect([...container.querySelectorAll('[data-axis-label]')].map((label) => label.textContent)).toEqual(['Tables', 'Chairs', 'Total']);
    expect(tips(container)[0]).toContain('Tables · Furniture');
  });

  it('draws a dot per measure and a panel per pair of measures in a scatter', () => {
    const dots = draw('scatter', { x_axis: ['measure:Length', [50]], x_axis_2: ['measure:Width', [16]], y_axis: ['measure:Records', [12]] });
    expect([...dots.querySelectorAll('circle > title')].map((node) => node.textContent)).toEqual(['50, 12 / Length', '16, 12 / Width']);
    const grid = draw('scatter', { x_axis: ['measure:Length', [50]], x_axis_2: ['measure:Width', [16]], y_axis: ['measure:Petal', [12]], y_axis_2: ['measure:Sepal', [9]] });
    expect(grid.querySelector<HTMLElement>('[data-measure-panels]')?.dataset.measurePanels).toBe('4');
    expect(grid.querySelectorAll('circle')).toHaveLength(4);
  });

  it('shows a measure used for color and text once, with the color on its cell', () => {
    const container = draw('table', { color: ['measure:Medals', [1, 9]], label: ['measure:Medals', [1, 9]], y_axis: ['field:Team', ['A', 'B']] });
    expect([...container.querySelectorAll('th')].map((head) => head.textContent)).toEqual(['Medals', 'Team']);
    const shades = [...container.querySelectorAll<HTMLTableCellElement>('tbody td:first-child')].map((cell) => cell.style.backgroundColor);
    expect(shades).toHaveLength(2);
    expect(shades).not.toContain('');
    expect(shades[0]).not.toBe(shades[1]);
  });

  it('writes the value of a bar with one segment once', () => {
    const container = draw('stacked_bar', { color: ['field:G', ['x', 'y']], x_axis: ['measure:N', [40, 30]], y_axis: ['field:D', ['One', 'Two']] });
    expect([...container.querySelectorAll('text[font-weight="600"], text[pointer-events="none"]')].filter((text) => text.textContent === '40')).toHaveLength(1);
  });

  it('keeps the period of a KPI out of the card and in its name', () => {
    const container = draw('kpi', { value: ['measure:Won', [51, 60]], x_axis: ['field:Years', [2016, 2017]] }, { clustered_measures: true });
    expect(container.querySelector('.dv-card')?.getAttribute('aria-label')).toBe('Shown: 60 · 2017');
    expect(container.querySelector('.dv-card')?.textContent).not.toContain('2017');
  });
});

describe('maps and swapped sheets', () => {
  it('fits nearby points and only groups those that overlap', () => {
    const near: Roles = {
      detail: ['field:Address', Array.from({ length: 16 }, (_, index) => `Street ${index}`)],
      x_axis: ['measure:Longitude', Array.from({ length: 16 }, (_, index) => -97.2 + (index % 4) * 0.08)],
      y_axis: ['measure:Latitude', Array.from({ length: 16 }, (_, index) => 32.5 + Math.floor(index / 4) * 0.05)],
    };
    const container = draw('map', near);
    expect(container.querySelectorAll('[data-map-cluster]')).toHaveLength(0);
    expect(container.querySelectorAll('[data-map-layer="clusters"] circle')).toHaveLength(16);
    const { points } = detectMapCapability(visualOf('map', near));
    expect(clusterMapPoints([...points, points[0]], 0.01).map((cluster) => cluster.points.length).sort()).toEqual([...Array.from({ length: 15 }, () => 1), 2].sort());
  });

  const sheet = (name: string, geometry: Record<string, number>, value: string): VisualSpec => ({
    data_roles: { value: 'measure:N' }, geometry, kind: 'card', name, page: 'P', title: name,
    query: { filters: [{ expression: { kind: 'field_ref', name: 'Chosen' }, op: 'eq', values: [value] }], parameters: { Sheet: 'Map' } },
  });
  const swap = (specs: VisualSpec[], filled: Record<string, Scalar[]>) => swapSheets(
    specs.map((spec) => ({ spec })),
    { schema_version: '1', visuals: Object.fromEntries(specs.map(({ name }) => [name, { 'measure:N': filled[name] ?? [] }])) } as unknown as RuntimeResults,
  ).map(({ spec }) => [spec.name, spec.geometry?.width]);

  it('gives the space of the hidden sheet to the chosen one', () => {
    const bar = sheet('Bar', { height: 280, width: 0, x: 8, y: 8 }, 'Bar');
    const map = sheet('Map', { height: 280, width: 624, x: 8, y: 8 }, 'Map');
    expect(swap([bar, map], { Map: [1] })).toEqual([['Map', 624]]);
    expect(swap([bar, map], { Bar: [1] })).toEqual([['Bar', 624]]);
    expect(swap([bar, map], {})).toHaveLength(2);
    expect(swap([bar, map], { Bar: [1], Map: [1] })).toHaveLength(2);
  });

  it('draws a whole plan with joined rows', () => {
    const plan = { description: '', schema_version: '2.1.0', visuals: [{ data_roles: { color: 'field:T', x_axis: 'measure:Days', y_axis: 'field:B' }, geometry: {}, kind: 'stacked_bar', name: 'v', page: 'P', title: 'v' }] } as unknown as RenderPlan;
    const results = { schema_version: '2.0.0', visuals: { v: { 'field:B': ['c', 'c'], 'field:T': ['i', 'i'], 'measure:Days': [4, 14] } } } as unknown as RuntimeResults;
    expect(tips(render(<>{renderPlan(plan, results)}</>).container)).toEqual(['c / i: 18']);
  });
});
