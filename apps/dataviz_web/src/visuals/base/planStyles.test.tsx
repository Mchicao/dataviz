import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { validateCanonicalExpression } from '../../authoring/types';
import type { InterpretedVisual, RenderPlan, Scalar, VisualSpec } from '../../runtime/types';
import { renderPlan } from './registry';
import { addition } from './RowTotals';
import type { VisualProps } from './types';

type Column = [string, Scalar[]];
type Roles = Record<string, Column>;

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(() => {
  cleanup();
  document.documentElement.lang = '';
});

function draw(origin: 'power_bi' | 'tableau', kind: string, roles: Roles, spec: Partial<VisualSpec> = {}, onFilterChange?: VisualProps['onFilterChange'], filterValue = '', onDataSelect?: VisualProps['onDataSelect']) {
  const plan = {
    metadata: { origin }, schema_version: '2.1.0',
    visuals: [{ data_roles: Object.fromEntries(Object.entries(roles).map(([role, [ref]]) => [role, ref])), kind, name: 'v', title: 'Shown', ...spec }],
  } as unknown as RenderPlan;
  const results = { schema_version: '2.0.0' as const, visuals: { v: Object.fromEntries(Object.values(roles)) } };
  return render(<>{renderPlan(plan, results, onFilterChange, { v: filterValue }, onDataSelect)}</>).container;
}

const attributes = (container: HTMLElement, selector: string, name: string) => [...container.querySelectorAll(selector)].map((mark) => Number(mark.getAttribute(name)));
const columns = (container: HTMLElement) => new Set([...container.querySelectorAll('.dv-bar')].map((mark) => /^M([\d.]+)/.exec(mark.getAttribute('d') ?? '')?.[1] ?? 'unplaced'));
const tips = (container: HTMLElement, selector: string) => [...container.querySelectorAll(selector)].map((mark) => mark.querySelector('title')?.textContent);
const texts = (container: HTMLElement) => [...container.querySelectorAll('svg text')].map((text) => text.textContent);

describe('stacked bars and columns of a Power BI report', () => {
  const months: Column = ['field:Month', ['Jan', 'Feb']];

  it('puts two measures of a column chart in one column', () => {
    const container = draw('power_bi', 'stacked_column', { x_axis: months, y_axis: ['measure:Won', [10, 20]], y_axis_2: ['measure:Lost', [5, 6]] });
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
    expect(columns(container).size).toBe(2);
  });

  it('puts two measures of a bar chart in one bar', () => {
    const container = draw('power_bi', 'stacked_bar', { x_axis: ['measure:Won', [10, 20]], x_axis_2: ['measure:Lost', [5, 6]], y_axis: months });
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
    expect(new Set(attributes(container, '.dv-bar', 'y')).size).toBe(2);
  });

  it('puts the values of a legend in one column', () => {
    const container = draw('power_bi', 'stacked_column', { series: ['field:Kind', ['A', 'B']], x_axis: ['field:Month', ['Jan', 'Jan']], y_axis: ['measure:Won', [10, 20]] });
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(2);
    expect(columns(container).size).toBe(1);
  });
});

describe('combined charts', () => {
  const bySeries: Roles = {
    comparison_metric: ['measure:Rate', [1, 1, 2, 2]], series: ['field:Kind', ['A', 'B', 'A', 'B']],
    x_axis: ['field:Month', ['Jan', 'Jan', 'Feb', 'Feb']], y_axis: ['measure:Won', [10, 20, 30, 40]],
  };
  const places = (container: HTMLElement) => new Set(attributes(container, '.dv-bar', 'x')).size;

  it('stacks the columns only when the report says so and leaves Tableau charts stacked', () => {
    expect(places(draw('power_bi', 'combo', bySeries))).toBe(4);
    cleanup();
    expect(places(draw('power_bi', 'combo', bySeries, { stacked: true }))).toBe(2);
    cleanup();
    expect(places(draw('tableau', 'combo', bySeries))).toBe(2);
  });

  it('stacks two column measures without a legend', () => {
    const container = draw('power_bi', 'combo', { comparison_metric: ['measure:Rate', [1, 2]], x_axis: ['field:Month', ['Jan', 'Feb']], y_axis: ['measure:Won', [10, 20]], y_axis_2: ['measure:Lost', [5, 6]] }, { stacked: true });
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
    expect(places(container)).toBe(2);
  });

  const plain: Roles = { comparison_metric: ['measure:Units', [20, 80]], x_axis: ['field:Month', ['Jan', 'Feb']], y_axis: ['measure:Won', [100, 200]] };
  const lineTicks = (container: HTMLElement) => [...container.querySelectorAll('svg text')]
    .filter((text) => text.getAttribute('text-anchor') === null).map((text) => text.textContent);

  it('uses the limits the author gave to the second axis', () => {
    const shown = lineTicks(draw('power_bi', 'combo', plain, { second_axis: { end: 100, show: true, start: 0 } }));
    expect(shown).toEqual(expect.arrayContaining(['0', '100']));
  });

  it('hides the second axis and uses the scale of the columns when it is turned off', () => {
    const container = draw('power_bi', 'combo', plain, { second_axis: { end: 1.5, show: false, start: 0 } });
    const [line] = attributes(container, '[data-combo-line] circle', 'cy').slice(-1);
    const [column] = attributes(container, '.dv-bar', 'y').slice(-1);
    expect(line).toBeGreaterThan(column);
    expect(texts(container)).not.toContain('1.5');
  });

  it('does not draw line marks outside the limits of the second axis', () => {
    const container = draw('power_bi', 'combo', plain, { second_axis: { end: 50, start: 0 } });
    expect(tips(container, '[data-combo-line] circle')).toEqual(['Jan · Units: 20']);
    expect(container.querySelector('[data-combo-line] path')?.getAttribute('clip-path')).toMatch(/^url\(#/);
  });

  const total: Roles = {
    color: ['field:Kind', ['A', 'B', 'A', 'B']], comparison_metric: ['measure:Sales', [10, 20, 30, 40]],
    x_axis: ['field:Month', ['Jan', 'Jan', 'Feb', 'Feb']], y_axis: ['measure:Sales', [10, 20, 30, 40]],
  };

  it('draws one plain total per category and one line per series of the same measure', () => {
    const select = vi.fn();
    const container = draw('tableau', 'combo', total, { role_aggregations: { 'measure:Sales': 'sum' } }, undefined, '', select);
    expect(tips(container, '.dv-bar')).toEqual(['Jan · Sales: $30', 'Feb · Sales: $70']);
    expect(container.querySelectorAll('[data-combo-line]')).toHaveLength(2);
    expect(tips(container, '[data-combo-line] circle')).toEqual(['Jan · A: $10', 'Feb · A: $30', 'Jan · B: $20', 'Feb · B: $40']);
    fireEvent.click(container.querySelectorAll('.dv-bar')[1]);
    expect(select.mock.calls[0].slice(1)).toEqual(['field:Month', 'Feb']);
  });

  it('refuses the total of a value that cannot be added up', () => {
    const container = draw('tableau', 'combo', total, { role_aggregations: { 'measure:Sales': 'avg' } });
    expect(container.querySelector('.dv-bar')).toBeNull();
    expect(container.textContent).toContain('cannot be added up');
  });
});

describe('how a value was added up', () => {
  const visual = (role_aggregations: Record<string, string>): InterpretedVisual => ({
    geometry: {}, kind: 'column', name: 'v', role_aggregations, roles: {}, supported: true, title: 'v',
  });

  it('uses what the plan says before the name of the measure', () => {
    expect(addition(visual({ 'measure:Average of teams': 'sum' }), 'measure:Average of teams')).toBe('yes');
    expect(['min', 'max', 'avg', 'count_distinct', 'ratio'].map((name) => addition(visual({ 'measure:Sales': name }), 'measure:Sales'))).toEqual(Array.from({ length: 5 }, () => 'no'));
    expect(addition(visual({}), 'measure:Median price')).toBe('no');
  });
});

describe('slicers drawn as the author chose', () => {
  const codes: Roles = { filter_target: ['field:Code', ['A', 'B', 'C']] };

  it('shows a list with one choice', () => {
    const change = vi.fn();
    draw('power_bi', 'slicer', codes, { selection_mode: 'single', slicer_style: 'list' }, change, 'B');
    expect(screen.getAllByRole<HTMLInputElement>('radio').map(({ checked }) => checked)).toEqual([false, false, true, false]);
    fireEvent.click(screen.getByRole('radio', { name: 'C' }));
    fireEvent.click(screen.getByRole('radio', { name: 'All' }));
    expect(change.mock.calls.map((call) => call.slice(1))).toEqual([['C', 'C'], ['', null]]);
  });

  it('adds and removes values of a list with several choices', () => {
    const change = vi.fn();
    draw('power_bi', 'slicer', codes, { selection_mode: 'multi', slicer_style: 'list' }, change, 'dv:["A","B"]');
    fireEvent.click(screen.getByRole('checkbox', { name: 'C' }));
    fireEvent.click(screen.getByRole('checkbox', { name: 'A' }));
    expect(change.mock.calls.map((call) => call.slice(1))).toEqual([['dv:["A","B","C"]', { in: ['A', 'B', 'C'] }], ['B', 'B']]);
  });

  it.each([['en', 'All'], ['es', 'Todos']])('shows buttons and marks the chosen one (%s)', (lang, all) => {
    document.documentElement.lang = lang;
    const change = vi.fn();
    draw('power_bi', 'slicer', codes, { selection_mode: 'single', slicer_style: 'buttons' }, change, 'A');
    expect(screen.getAllByRole('button').map((button) => [button.textContent, button.getAttribute('aria-pressed')])).toEqual([[all, 'false'], ['A', 'true'], ['B', 'false'], ['C', 'false']]);
    fireEvent.click(screen.getByRole('button', { name: 'B' }));
    fireEvent.click(screen.getByRole('button', { name: 'A' }));
    expect(change.mock.calls.map((call) => call.slice(1))).toEqual([['B', 'B'], ['', null]]);
  });

  it('opens a dropdown with several choices and names the chosen ones', () => {
    const container = draw('power_bi', 'slicer', codes, { selection_mode: 'multi', slicer_style: 'dropdown' }, vi.fn(), 'dv:["A","C"]');
    const button = container.querySelector<HTMLButtonElement>('.dv-slicer-open');
    expect(button?.getAttribute('aria-label')).toBe('Shown: A, C');
    expect(container.querySelector('[popover]')?.id).toBe(button?.getAttribute('popovertarget'));
    expect(container.querySelectorAll('[popover] input[type="checkbox"]')).toHaveLength(4);
  });

  it('keeps the usual control for one choice in a dropdown and when no style is given', () => {
    draw('power_bi', 'slicer', codes, { selection_mode: 'single', slicer_style: 'dropdown' }, vi.fn());
    expect(screen.getAllByRole('combobox')).toHaveLength(1);
    cleanup();
    draw('power_bi', 'slicer', codes, { selection_mode: 'multi' }, vi.fn());
    expect(screen.getAllByRole('combobox')).toHaveLength(1);
  });

  it('filters numbers between two limits and refuses reversed ones', () => {
    const change = vi.fn();
    draw('power_bi', 'slicer', { filter_target: ['field:Price', [5, 1, 9]] }, { selection_mode: 'range', slicer_style: 'range' }, change);
    const from = screen.getByLabelText('Shown: from');
    fireEvent.change(from, { target: { value: '12' } });
    fireEvent.blur(from);
    expect(from.getAttribute('aria-invalid')).toBe('true');
    expect(change).not.toHaveBeenCalled();
    fireEvent.change(from, { target: { value: '3' } });
    fireEvent.keyDown(from, { key: 'Enter' });
    expect(change.mock.calls.map((call) => call.slice(1))).toEqual([['3..9', [3, 9]]]);
  });

  it('shows the saved limits of a number range', () => {
    draw('power_bi', 'slicer', { filter_target: ['field:Price', [5, 1, 9]] }, { selection_mode: 'range', slicer_style: 'range' }, vi.fn(), '2..8');
    expect(['from', 'to'].map((side) => (screen.getByLabelText(`Shown: ${side}`) as HTMLInputElement).value)).toEqual(['2', '8']);
  });

  it('names a saved exclusion that the list cannot mark and clears it', () => {
    const change = vi.fn();
    draw('power_bi', 'slicer', codes, { selection_mode: 'multi', slicer_style: 'list' }, change, 'dv:saved:{"label":"≠ A"}');
    expect(screen.getAllByRole<HTMLInputElement>('checkbox').some(({ checked }) => checked)).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Clear filter: ≠ A' }));
    expect(change.mock.calls[0].slice(1)).toEqual(['', null]);
  });
});

describe('labels and formats of single charts', () => {
  const stages: Roles = { category: ['field:Stage', ['Lead', 'Deal']], value: ['measure:Won', [2000, 1000]] };

  it('hides the names of the funnel stages when the author hid them and keeps the format', () => {
    expect(texts(draw('power_bi', 'funnel', stages, { format_string: '0.0,"K"' }))).toContain('LeadLead');
    cleanup();
    const shown = texts(draw('power_bi', 'funnel', stages, { format_string: '$#,##0', properties: { show_category_labels: false } }));
    expect(shown.some((text) => text?.includes('Lead'))).toBe(false);
    expect(shown).toContain('$2,000 · 100%');
  });

  it('writes the value of a gauge with its format', () => {
    expect(texts(draw('power_bi', 'gauge', { value: ['measure:Won', [2000]] }, { format_string: '$#,##0' }))).toContain('$2,000');
  });
});

describe('charts of a Tableau sheet', () => {
  it('joins the circles of one row and runs them sideways', () => {
    const roles: Roles = { color: ['field:Year', ['2020', '2021', '2020']], value: ['measure:Units', [10, 30, 20]], x_axis: ['field:City', ['Lima', 'Lima', 'Quito']] };
    const container = draw('tableau', 'circle_view', roles, { connect_by: 'field:Year', horizontal: true });
    const [first, second, third] = [...container.querySelectorAll('.dv-circle-mark')].map((mark) => [Number(mark.getAttribute('cx')), Number(mark.getAttribute('cy'))]);
    expect(first[1]).toBe(second[1]);
    expect(second[0]).toBeGreaterThan(first[0]);
    expect(third[1]).toBeGreaterThan(first[1]);
    const joins = [...container.querySelectorAll('[data-circle-join]')];
    expect(joins.map((join) => ['x1', 'x2', 'y1', 'y2'].map((name) => Number(join.getAttribute(name))))).toEqual([[first[0], second[0], first[1], first[1]]]);
    cleanup();
    expect(draw('tableau', 'circle_view', roles).querySelector('[data-circle-join]')).toBeNull();
  });

  it('draws one panel of points per row header on the same axes', () => {
    const select = vi.fn();
    const container = draw('tableau', 'scatter', {
      detail: ['field:Room', ['a', 'b', 'c', 'd']], row: ['field:Floor', ['1', '1', '2', '2']], x_axis: ['measure:Across', [0, 100, 50, 60]], y_axis: ['measure:Down', [0, 100, 50, 60]],
    }, {}, undefined, '', select);
    const panels = [...container.querySelectorAll<HTMLElement>('[data-small-multiples] .dv-cartesian')];
    expect(panels.map((panel) => panel.querySelector('h3')?.textContent)).toEqual(['1', '2']);
    const across = panels.map((panel) => attributes(panel, 'circle', 'cx'));
    expect(across[1][0]).toBeCloseTo((across[0][0] + across[0][1]) / 2, 3);
    fireEvent.click(panels[1].querySelectorAll('circle')[1]);
    expect(select.mock.calls[0].slice(1)).toEqual(['field:Room', 'd', 3]);
  });
});

describe('stored window expressions', () => {
  const one = { children: [], kind: 'measure_ref', name: 'Sales' };
  const lookup = (value: unknown) => ({ children: [one], kind: 'window', name: 'lookup', value });

  it('accepts table calculation settings and rejects any other value', () => {
    expect(() => validateCanonicalExpression(lookup({ addressing: ['Month'] }))).not.toThrow();
    expect(() => validateCanonicalExpression(lookup(null))).not.toThrow();
    for (const value of [1, 'x', [1]]) {
      expect(() => validateCanonicalExpression(lookup(value))).toThrow(/window value/);
    }
    expect(() => validateCanonicalExpression({ ...one, value: {} })).toThrow('measure_ref expression must not have a value');
  });
});
