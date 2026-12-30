import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { refreshVisuals } from '../../runtime/query';
import type { RenderPlan, Scalar, VisualSpec } from '../../runtime/types';
import { formatScalar } from './data';
import { renderPlan } from './registry';

type Column = [string, Scalar[]];
type OnSelect = Parameters<typeof renderPlan>[4];

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(cleanup);

function draw(kind: string, roles: Record<string, Column>, spec: Partial<VisualSpec> = {}, onSelect?: OnSelect) {
  const plan = {
    metadata: { origin: 'power_bi' }, schema_version: '2.1.0',
    visuals: [{ data_roles: Object.fromEntries(Object.entries(roles).map(([role, [ref]]) => [role, ref])), kind, name: 'v', title: 'Shown', ...spec }],
  } as unknown as RenderPlan;
  const results = { schema_version: '2.0.0' as const, visuals: { v: Object.fromEntries(Object.values(roles)) } };
  return render(<>{renderPlan(plan, results, undefined, {}, onSelect)}</>).container;
}

const sortedBy = (kind: string, direction = 'asc') => ({ query: { sort_by: [{ direction, expression: { kind, name: 'Any' } }] } });
const titles = (container: HTMLElement, selector: string) => [...container.querySelectorAll(selector)].map((mark) => mark.querySelector('title')?.textContent);
const axisLabels = (container: HTMLElement) => [...container.querySelectorAll('[data-axis-label]')].map((label) => label.textContent);

describe('KPI with a trend axis', () => {
  const months: Column = ['field:Dates.Year Month', ['2013-Nov', '2013-Dec', '2014-Jan']];
  const card = (container: HTMLElement) => container.querySelector('.dv-card')?.getAttribute('aria-label');

  it('shows the last period and the goal of that period', () => {
    const container = draw('kpi', { target_metric: ['measure:Goal', [10, 20, 200]], value: ['measure:Sales', [5, 6, 150]], x_axis: months }, sortedBy('field_ref'));
    expect(card(container)).toBe('Shown: 150 · 2014-Jan · Goal: 200 (-25%)');
  });

  it('uses the order of the dates when the rows come unsorted or sorted by the measure', () => {
    const roles = { value: ['measure:Units', [1, 9, 4]], x_axis: ['field:Date', ['2026-01-01T00:00:00', '2026-12-01T00:00:00', '2026-06-01T00:00:00']] } satisfies Record<string, Column>;
    expect(card(draw('kpi', roles))).toBe('Shown: 9 · 2026-12-01');
    cleanup();
    expect(card(draw('kpi', { value: ['measure:Units', [9, 4, 1]], x_axis: ['field:Years', [2012, 2017, 1980]] }, sortedBy('measure_ref', 'desc')))).toBe('Shown: 4 · 2017');
  });

  it('skips periods without value and goal, and says blank when only the goal exists', () => {
    expect(card(draw('kpi', { value: ['measure:Won', [628, 51, null]], x_axis: ['field:Relative Month', [-3, -2, -1]] }, sortedBy('field_ref')))).toBe('Shown: 51 · -2');
    cleanup();
    expect(card(draw('kpi', { target_metric: ['measure:Goal', [3, 3]], value: ['measure:Won', [51, null]], x_axis: ['field:Years', [2016, 2017]] }))).toBe('Shown: (Blank) · 2017 · Goal: 3');
  });

  it('shows no number when the data does not order the periods', () => {
    const container = draw('kpi', { value: ['measure:Won', [51, 60]], x_axis: ['field:Phase', ['Pilot', 'Launch']] });
    expect(container.querySelector('.dv-card-value')).toBeNull();
    expect(container.textContent).toContain('the data does not say which period is the last one');
  });
});

describe('cards and slices named by their field', () => {
  it('draws one value per row of a card', () => {
    const select = vi.fn();
    const container = draw('kpi', { row: ['field:Channel', ['Online', 'Outlet', null]], value: ['measure:Units', [188, 23, 586]] }, {}, select);
    expect([...container.querySelectorAll('[data-card-row]')].map((row) => row.textContent)).toEqual(['Online188', 'Outlet23', '(Blank)586']);
    fireEvent.click(screen.getByRole('button', { name: 'Select Outlet' }));
    expect(select.mock.calls[0].slice(1)).toEqual(['field:Channel', 'Outlet', 1]);
  });

  it('names donut slices with the series and never with a position', () => {
    const container = draw('donut', { series: ['field:Gender', ['Male', null]], value: ['field:BadHires', [3013, 2643]] });
    expect(container.querySelector('[data-testid="circular-legend"]')?.textContent).toMatch(/^Male.*\(Blank\)/);
  });
});

describe('periods made of several date levels', () => {
  const year: Column = ['field:Date.Year', [2020, 2020, 2021]];

  it('gives each month its own place and selects a level that names it', () => {
    const select = vi.fn();
    const container = draw('line', { x_axis: year, x_axis_2: ['field:Date.Quarter', ['Qtr 3', 'Qtr 4', 'Qtr 1']], x_axis_3: ['field:Date.Month', ['September', 'October', 'January']], y_axis: ['measure:Won', [1, 2, 3]] }, {}, select);
    expect(titles(container, 'circle')).toEqual(['2020 September: 1', '2020 October: 2', '2021 January: 3']);
    fireEvent.click(container.querySelectorAll('circle')[2]);
    expect(select.mock.calls[0].slice(1)).toEqual(['field:Date.Quarter', 'Qtr 1', 2]);
  });

  it('stacks the series of one quarter only', () => {
    const container = draw('stacked_area', {
      series: ['field:Product', ['Lego', 'Dolls', 'Lego']], x_axis: ['field:Date.Year', [2018, 2018, 2018]], x_axis_2: ['field:Date.Quarter', ['Qtr 1', 'Qtr 1', 'Qtr 2']], y_axis: ['measure:Sales', [10, 5, 7]],
    });
    expect(axisLabels(container)).toEqual(['2018 Qtr 1', '2018 Qtr 2']);
    expect(container.querySelector('[data-stacked-area-series="2"]')).not.toBeNull();
  });

  it('offers no selection when no single level names the period', () => {
    const container = draw('line', { x_axis: ['field:Date.Year', [2020, 2020, 2021, 2021]], x_axis_2: ['field:Date.Quarter', ['Qtr 1', 'Qtr 2', 'Qtr 1', 'Qtr 2']], y_axis: ['measure:Won', [1, 2, 3, 4]] }, {}, vi.fn());
    expect(container.querySelectorAll('circle')).toHaveLength(4);
    expect(container.querySelector('[role="button"]')).toBeNull();
  });

  it('runs a numeric axis upwards although the query sorts by the measure', () => {
    const container = draw('area', { x_axis: ['field:Period', [12, 2, 1]], y_axis: ['measure:Actual', [30, 20, 10]] }, sortedBy('measure_ref', 'desc'));
    expect(axisLabels(container)).toEqual(['1', '2', '12']);
  });
});

describe('small multiples and combined charts', () => {
  const months: Column = ['field:Month', ['Jan', 'Jan', 'Feb', 'Feb']];
  const country: Column = ['field:Country', ['Peru', 'Chile', 'Peru', 'Chile']];

  it('draws one panel per row on one scale and selects the source row', () => {
    const select = vi.fn();
    const container = draw('line', { row: country, x_axis: months, y_axis: ['measure:Sales', [100, 1, 200, 2]] }, {}, select);
    const panels = [...container.querySelectorAll('.dv-cartesian')];
    expect(panels.map((panel) => panel.querySelector('h3')?.textContent)).toEqual(['Chile', 'Peru']);
    const [chile, peru] = panels.map((panel) => panel.querySelectorAll('circle'));
    expect(Number(chile[1].getAttribute('cy')) - Number(peru[1].getAttribute('cy'))).toBeGreaterThan(50);
    fireEvent.click(chile[1]);
    expect(select.mock.calls[0].slice(1)).toEqual(['field:Month', 'Feb', 3]);
  });

  it('gives the line its own axis when its size is far from the columns', () => {
    const formats = { role_formats: { 'measure:Profit': '\\$#,0', 'measure:Sales': '\\$#,0' } };
    const container = draw('combo', { comparison_metric: ['measure:Profit', [2, 3]], x_axis: ['field:Month', ['Jan', 'Feb']], y_axis: ['measure:Sales', [20, 30]] }, formats);
    const ticks = [...container.querySelectorAll('svg text')].map((text) => text.textContent);
    expect(ticks).toContain('$30');
    expect(ticks).toContain('$3');
  });

  it('splits the line by series instead of showing the first value of each month', () => {
    const container = draw('combo', { comparison_metric: ['measure:Profit', [1, 2, 3, 4]], series: ['field:Year', [2025, 2026, 2025, 2026]], x_axis: months, y_axis: ['measure:Sales', [10, 20, 30, 40]] });
    expect(titles(container, '[data-combo-line] circle')).toEqual(['Jan · Profit · 2025: 1', 'Feb · Profit · 2025: 3', 'Jan · Profit · 2026: 2', 'Feb · Profit · 2026: 4']);
  });

  it('names both fields of a waterfall step', () => {
    const container = draw('waterfall', { series: ['field:Segment', ['Government', 'Enterprise']], x_axis: ['field:Year', [2026, 2026]], y_axis: ['measure:Profit', [8, 1]] });
    expect(titles(container, '[data-waterfall-sign]')[0]).toContain('Government · 2026: 8');
  });

  describe('waterfall with a breakdown', () => {
    const roles = {
      series: ['field:Segment', ['A', 'B', 'C', 'A', 'B', 'C']], x_axis: ['field:Year', [2025, 2025, 2025, 2026, 2026, 2026]],
      y_axis: ['measure:Profit', [10, 20, 5, 13, 12, 5]],
    } satisfies Record<string, [string, Scalar[]]>;
    const steps = (container: HTMLElement) => titles(container, '[data-waterfall-step]').map(String);

    it('shows what each part adds between two consecutive categories, increases first', () => {
      const container = draw('waterfall', roles);
      expect(steps(container)).toEqual(['2025: 35', 'A · 2025 → 2026: 3 (running total 38)', 'B · 2025 → 2026: -8 (running total 30)', '2026: 30']);
      const bars = [...container.querySelectorAll('[data-waterfall-step]')].map((bar) => ['y', 'height'].map((name) => Number(bar.getAttribute(name))));
      expect(bars[0][0] + bars[0][1]).toBeCloseTo(bars[3][0] + bars[3][1]);
      expect(bars[1][0] + bars[1][1]).toBeCloseTo(bars[0][0]);
      expect(bars[2][0]).toBeCloseTo(bars[1][0]);
      expect(bars[2][0] + bars[2][1]).toBeCloseTo(bars[3][0]);
      expect([...container.querySelectorAll('[data-axis-label]')].map((label) => label.textContent)).toEqual(['2025', 'A', 'B', '2026']);
      expect(container.querySelector('[data-waterfall-total]')).toBeNull();
    });

    it('counts a part that is missing on one side and joins the smallest changes', () => {
      const names = ['A', 'B', 'C', 'D', 'E', 'F', 'G'];
      const container = draw('waterfall', {
        series: ['field:Segment', ['A', ...names]], x_axis: ['field:Year', [2025, ...names.map(() => 2026)]], y_axis: ['measure:Profit', [70, 0, 60, 50, 40, 30, 20, 10]],
      });
      expect(steps(container).map((text) => text.split(' (')[0])).toEqual([
        '2025: 70', 'B · 2025 → 2026: 60', 'C · 2025 → 2026: 50', 'D · 2025 → 2026: 40', 'E · 2025 → 2026: 30', 'A · 2025 → 2026: -70', 'Other · 2025 → 2026: 30', '2026: 210',
      ]);
    });

    it('orders the categories by their total when the chart is sorted by its value', () => {
      const value = { kind: 'measure_ref', name: 'Profit' };
      const query = { select: [{ alias: 'Profit', expression: value }], sort_by: [{ direction: 'asc', expression: value }] };
      expect(steps(draw('waterfall', roles, { query } as Partial<VisualSpec>)).filter((text) => !text.includes('→'))).toEqual(['2026: 30', '2025: 35']);
    });

    it('selects a category from its total and a part from its change', () => {
      const select = vi.fn();
      const container = draw('waterfall', roles, {}, select);
      const marks = [...container.querySelectorAll('[role="button"]')];
      expect(marks).toHaveLength(4);
      fireEvent.click(marks[3]);
      fireEvent.click(marks[1]);
      expect(select.mock.calls.map(([, ref, value]) => [ref, value])).toEqual([['field:Year', 2026], ['field:Segment', 'A']]);
    });

    it('does not add up a value that cannot be added', () => {
      expect(draw('waterfall', roles, { query: { select: [{ alias: 'Profit', expression: { kind: 'agg', name: 'avg' } }] } } as Partial<VisualSpec>).querySelector('.dv-not-addable')).not.toBeNull();
    });
  });
});

describe('matrix with columns', () => {
  it('crosses rows and columns with one cell per measure', () => {
    const container = draw('matrix', {
      column: ['field:Group', ['B', 'A', 'A']], row: ['field:Region', ['North', 'North', 'South']], row_2: ['field:VP', ['Ann', 'Ann', 'Bob']],
      value: ['measure:Hires', [1, 2, 3]], value_2: ['measure:Actives', [10, 20, null]],
    });
    const rows = [...container.querySelectorAll('tr')].map((row) => [...row.children].map((cell) => cell.textContent));
    expect(rows).toEqual([
      ['', 'Group', 'A', 'B'], ['Region', 'VP', 'Hires', 'Actives', 'Hires', 'Actives'], ['North', 'Ann', '2', '20', '1', '10'], ['South', 'Bob', '3', '', '', ''],
    ]);
  });

  it('lists the values of a matrix without rows or columns', () => {
    const container = draw('matrix', { value: ['field:Reseller', ['Rally']], value_2: ['field:City', ['Chandler']] });
    expect(container.textContent).toContain('Rally');
    expect(container.textContent).not.toContain('(Blank)');
  });

  it('keeps the months in order beside a blank row', () => {
    const container = draw('matrix', { column: ['field:Area', ['BU', 'BU', 'BU', 'BU', 'BU']], row: ['field:Month', ['Dec', 'Apr', null, 'Oct', 'Feb']], value: ['measure:Var', [1, 2, 3, 4, 5]] });
    expect([...container.querySelectorAll('tbody th')].map((cell) => cell.textContent)).toEqual(['Feb', 'Apr', 'Oct', 'Dec', '(Blank)']);
  });
});

describe('formats, bubbles and addresses', () => {
  it('drops binary noise and keeps the real decimals', () => {
    expect(formatScalar(28681229.115399998, undefined, '\\$#,0.###############')).toBe('$28,681,229.1154');
  });

  it('writes each measure with its own format', () => {
    const container = draw('bar', { x_axis: ['measure:Profit', [11]], x_axis_2: ['measure:Units', [47]], y_axis: ['field:Segment', ['Government']] }, { role_formats: { 'measure:Profit': '\\$#,0', 'measure:Units': '#,0' } });
    expect(titles(container, 'rect.dv-bar')).toEqual(['Government / Profit: $11', 'Government / Units: 47']);
  });

  it('sizes and names bubbles, with labels only when the plan asks for them', () => {
    const roles = { detail: ['field:Category', ['Home', 'Mens']], size: ['measure:Sales', [100, 25]], x_axis: ['measure:Var', [1, 2]], y_axis: ['measure:Price', [3, 4]] } satisfies Record<string, Column>;
    const container = draw('scatter', roles);
    expect([...container.querySelectorAll('circle')].map((mark) => mark.getAttribute('r'))).toEqual(['14', '7']);
    expect(titles(container, 'circle')[0]).toMatch(/^Home: .*Sales: \$100$/);
    expect(container.querySelector('[data-point-label]')).toBeNull();
    cleanup();
    expect(draw('scatter', roles, { properties: { show_category_labels: true } }).querySelectorAll('[data-point-label]')).toHaveLength(2);
  });

  it('links an image address instead of printing it', () => {
    draw('table', { value: ['field:Image', ['https://example.com/a.png']] });
    expect(screen.getByRole('link', { name: 'View image' }).getAttribute('href')).toBe('https://example.com/a.png');
  });
});

describe('a viewer without a data role', () => {
  const refused = { reason: 'data_role_required', status: 'data_unavailable' };

  it.each([
    ['en', 'You have no data role in this dashboard, so its rows are hidden. Ask the project owner to add you to one.'],
    ['es', 'No tienes un rol de datos en este tablero, por eso sus filas están ocultas. Pide al dueño del proyecto que te agregue a uno.'],
  ])('explains it in %s', (lang, message) => {
    document.documentElement.lang = lang;
    const plan = { schema_version: '2.1.0', visuals: [{ data_roles: { value: 'measure:Sales' }, kind: 'table', name: 'v', title: 'Shown' }] } as unknown as RenderPlan;
    render(<>{renderPlan(plan, { schema_version: '2.0.0', visuals: { v: refused } })}</>);
    expect(screen.getByRole('note').textContent).toContain(message);
  });

  it('keeps the reason when a filter refreshes the visual', async () => {
    const visual = (name: string): VisualSpec => ({ data_roles: { value: 'measure:Sales' }, kind: 'table', name, query: { filters: [], from_datasource: name, group_by: [], limit: null, parameters: [], select: [{ alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } }], selections: [], sort_by: [] } });
    const fetchImpl = vi.fn(async () => Response.json({ results: [{ error: 'DATA_ROLE_REQUIRED', status: 403 }, { error: 'OTHER', status: 403 }] }));
    const { failures, updates } = await refreshVisuals({ fetchImpl, predicatesFor: () => [], runtimeEndpoint: 'http://localhost/api/versions/v/runtime', visuals: [visual('a'), visual('b')] });
    expect(updates).toEqual([['a', refused]]);
    expect(failures).toEqual([{ code: 'OTHER', status: 403, visuals: ['b'] }]);
  });
});
