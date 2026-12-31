import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { validateCanonicalExpression } from '../../authoring/types';
import type { InterpretedVisual, RenderPlan, Scalar, VisualSpec } from '../../runtime/types';
import { seriesColor } from './chartPrimitives';
import { inkOn } from './measureColor';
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

describe('Power BI point gradients', () => {
  const names: Column = ['field:Name', ['A', 'B', 'C']];
  const values: Column = ['measure:Sales', [10, 20, 30]];
  const scale = { input: 'measure:Sales', max_color: '#000000', mid_color: '#808080', min_color: '#ffffff', null_as_zero: true };

  it('shades bars without appending a legend or repeating their values', () => {
    const roles = { x_axis: values, y_axis: names };
    const base = draw('power_bi', 'bar', roles);
    const bars = draw('power_bi', 'bar', roles, { look: { color_scale: scale } });
    expect([...bars.querySelectorAll('.dv-bar')].map((bar) => bar.getAttribute('fill'))).toEqual(expect.arrayContaining(['rgb(255, 255, 255)', 'rgb(128, 128, 128)', 'rgb(0, 0, 0)']));
    expect(tips(bars, '.dv-bar')).toEqual(tips(base, '.dv-bar'));
    expect(bars.querySelector('[data-measure-color]')).toBeNull();
  });

  it('uses an aggregate or a separate measure and treats blanks as zero only for shading', () => {
    const roles = { x_axis: names, y_axis: values, tooltip: ['field:Amount', [1, null, 2]] as Column };
    const bars = draw('power_bi', 'column', roles, { look: { color_scale: { ...scale, input: 'field:Amount' } } });
    expect([...bars.querySelectorAll('.dv-bar')].map((bar) => bar.getAttribute('fill'))).toEqual(['rgb(128, 128, 128)', 'rgb(255, 255, 255)', 'rgb(0, 0, 0)']);
  });

  it('shades a line by a measure kept out of the legend and yields to a colour chosen later', () => {
    const roles = { x_axis: names, y_axis: values, color: ['measure:__format_color', [3, 1, 2]] as Column };
    const look = { color_scale: { ...scale, input: 'measure:Goal', supplemental: true } };
    const line = draw('power_bi', 'line', roles, { look });
    expect([...line.querySelectorAll('stop')].map((stop) => stop.getAttribute('stop-color'))).toEqual(['rgb(0, 0, 0)', 'rgb(255, 255, 255)', 'rgb(128, 128, 128)']);
    expect(line.innerHTML).not.toContain('__format_color');
    const chosen = draw('power_bi', 'column', { ...roles, color: ['measure:Other', [1, 2, 3]] }, { look });
    expect(chosen.querySelector('[data-measure-color]')).not.toBeNull();
  });

  it('shades a blank place of a map as zero only when the report asks for it', () => {
    const roles = { latitude: ['field:Lat', [10, 40, 20]] as Column, longitude: ['field:Lon', [-60, 20, 80]] as Column, tooltip: ['measure:Sales', [-10, null, 10]] as Column };
    const marks = (blank: boolean) => {
      const found = [...draw('power_bi', 'map', roles, { look: { color_scale: { ...scale, null_as_zero: blank } } }).querySelectorAll('circle')].map((mark) => mark.getAttribute('fill'));
      cleanup();
      return found;
    };
    expect(marks(true)).toContain('rgb(128, 128, 128)');
    expect(marks(false)).not.toContain('rgb(128, 128, 128)');
  });

  it('keeps the side and contrast of a label inside a shaded bar', () => {
    const roles = { x_axis: values, y_axis: names, label: ['field:Tag', ['x', 'y', 'z']] as Column };
    const labels = (container: HTMLElement) => [...container.querySelectorAll('svg text')].filter((text) => /^[xyz]$/.test(text.textContent ?? ''));
    const plain = labels(draw('power_bi', 'bar', roles));
    const shaded = labels(draw('power_bi', 'bar', roles, { look: { color_scale: scale } }));
    expect(shaded.map((text) => text.getAttribute('text-anchor'))).toEqual(plain.map((text) => text.getAttribute('text-anchor')));
    expect(new Set(shaded.map((text) => text.getAttribute('fill')))).toContain('#ffffff');
  });
});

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

  it('shows the value of each button', () => {
    draw('power_bi', 'slicer', { ...codes, label: ['measure:Sales', [52504260.68, 1500, null]] },
      { format_string: '$#,##0', selection_mode: 'multi', slicer_style: 'buttons' }, vi.fn());
    expect(screen.getAllByRole('button').map((button) => button.textContent)).toEqual(['All', 'A$52.5M', 'B$1,500', 'C—']);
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

describe('the look a workbook declares', () => {
  const fills = (container: HTMLElement, selector = '.dv-bar') => [...container.querySelectorAll(selector)].map((mark) => mark.getAttribute('fill'));
  const regions: Column = ['field:Region', ['East', 'West']];
  const sales: Column = ['measure:Sales', [10, 20]];
  const split: Roles = { series: ['field:Kind', ['A', 'B']], x_axis: ['field:Month', ['Jan', 'Jan']], y_axis: sales };

  it('paints members by name in marks and legend and the rest from the palette', () => {
    const container = draw('tableau', 'stacked_column', split, { look: { color_palette: ['#1F77B4', '#FF7F0E'], series_colors: { A: '#AD631E' } } });
    expect(fills(container)).toEqual(['#AD631E', '#FF7F0E']);
    expect(fills(container, 'rect[width="9"]')).toEqual(['#AD631E', '#FF7F0E']);
  });

  it('paints categories by name', () => {
    expect(fills(draw('tableau', 'bar', { x_axis: sales, y_axis: regions }, { look: { category_colors: { East: '#AD631E', West: '#77B9FF' } } }))).toEqual(['#AD631E', '#77B9FF']);
  });

  it('paints flows and rings with the chosen colors', async () => {
    const chosen = { look: { category_colors: { East: '#AD631E', West: '#F8E9A1' }, color_palette: ['#1F77B4', '#FF7F0E', '#2CA02C'] } };
    const flow = draw('tableau', 'sankey', { row: regions, column: ['field:Kind', ['A', 'A']], value: sales }, chosen);
    await waitFor(() => expect(flow.querySelectorAll('.dv-sankey-node')).toHaveLength(3));
    const nodes = Object.fromEntries([...flow.querySelectorAll<SVGElement>('.dv-sankey-node')].map((node) => [node.dataset.sankeyNode, node.getAttribute('fill')]));
    expect(nodes).toMatchObject({ East: '#AD631E', West: '#F8E9A1' });
    expect(chosen.look.color_palette).toContain(nodes.A);
    const rings = draw('tableau', 'sunburst', { category: regions, value: sales }, chosen);
    await waitFor(() => expect(fills(rings, '.dv-sunburst-arc')).toEqual(['#F8E9A1', '#AD631E']));
    const west = [...rings.querySelectorAll('svg text')].find((label) => label.textContent === 'West');
    expect(west?.getAttribute('fill')).toBe(inkOn('#F8E9A1'));
    expect(inkOn('#F8E9A1')).not.toBe('#ffffff');
  });

  it('paints and names the texts a measure returns', () => {
    const roles: Roles = { color: ['measure:Sign', ['Positive', 'Negative']], x_axis: ['measure:Profit', [10, -20]], y_axis: regions };
    const container = draw('tableau', 'bar', roles, { look: { series_colors: { Negative: '#F28E2B', Positive: '#4E79A7' } } });
    expect(fills(container)).toEqual(['#4E79A7', '#F28E2B']);
    expect(container.querySelector('[data-member-color]')?.textContent).toBe('NegativePositive');
  });

  it('passes through the middle color of a scale with three colors', () => {
    const roles: Roles = { color: ['measure:Rate', [-1, 0, 1]], x_axis: ['measure:Sales', [1, 2, 3]], y_axis: ['field:Region', ['East', 'North', 'West']] };
    const [low, middle, high] = fills(draw('tableau', 'bar', roles, { look: { color_scale: { max_color: '#49525E', mid_color: '#FFFFFF', min_color: '#AE123A' } } }));
    expect([low, middle, high]).toEqual(['rgb(174, 18, 58)', 'rgb(255, 255, 255)', 'rgb(73, 82, 94)']);
  });

  it('shades the numbers of a matrix with the declared scale', () => {
    const roles: Roles = { column: ['field:Kind', ['A', 'B']], row: ['field:Region', ['East', 'East']], value: ['measure:Rate', [-1, 1]] };
    const shaded = (look?: VisualSpec['look']) => [...draw('tableau', 'matrix', roles, { look }).querySelectorAll('td')].map((cell) => cell.style.background).filter(Boolean);
    expect(shaded({ color_scale: { max_color: '#49525E', mid_color: '#FFFFFF', min_color: '#AE123A' } })).toEqual(expect.arrayContaining(['rgb(174, 18, 58)', 'rgb(73, 82, 94)']));
    cleanup();
    expect(shaded()).toEqual([]);
  });

  it('hides the axes and writes the titles the workbook declares', () => {
    const roles: Roles = { x_axis: ['field:Month', ['Jan', 'Feb']], y_axis: sales };
    const plain = texts(draw('tableau', 'column', roles, { properties: { show_data_labels: false } }));
    expect(plain).toContain('Jan');
    cleanup();
    const hidden = draw('tableau', 'column', roles, { look: { axes: { category: { show: false }, value: { show: false } } }, properties: { show_data_labels: false } });
    expect(texts(hidden).filter(Boolean)).toEqual([]);
    cleanup();
    const titled = draw('tableau', 'column', roles, { look: { axes: { category: { title: 'Month of order' }, value: { show_title: false, title: 'Unseen' } } } });
    expect(titled.querySelector('[data-axis-title="bottom"]')?.textContent).toBe('Month of order');
    expect(titled.querySelector('[data-axis-title="side"]')).toBeNull();
  });

  it.each([
    ['pie', 'svg path', (mark: Element) => mark.getAttribute('fill')],
    ['treemap', '[style*="background"]', (mark: Element) => (mark as HTMLElement).style.background],
  ])('paints the members of a %s by name', (kind, selector, colorOf) => {
    const container = draw('tableau', kind, { category: regions, value: sales }, { look: { category_colors: { East: '#AD631E', West: '#77B9FF' } } });
    const drawn = [...container.querySelectorAll(selector)].map(colorOf);
    const [east, west] = kind === 'pie' ? ['#AD631E', '#77B9FF'] : ['rgb(173, 99, 30)', 'rgb(119, 185, 255)'];
    expect(drawn).toEqual(expect.arrayContaining([east, west]));
  });

  it('paints the points of a map by member, by scale and with the mark color', () => {
    const points: Roles = { latitude: ['field:Lat', [10, 40]], longitude: ['field:Lon', [-60, 20]] };
    const drawn = (roles: Roles, look: VisualSpec['look']) => {
      const container = draw('tableau', 'map', { ...points, ...roles }, { look });
      const found = fills(container, 'circle');
      cleanup();
      return found;
    };
    expect(drawn({ color: ['measure:Sign', ['Positive', 'Negative']] }, { series_colors: { Negative: '#F28E2B', Positive: '#4E79A7' } })).toEqual(expect.arrayContaining(['#4E79A7', '#F28E2B']));
    expect(drawn({ color: ['measure:Rate', [1, 2]] }, { color_scale: { max_color: '#FFFFFF', min_color: '#000000' } })).toEqual(expect.arrayContaining(['rgb(0, 0, 0)', 'rgb(255, 255, 255)']));
    expect(drawn({}, { color: '#D0DBE8' })).toContain('#D0DBE8');
  });

  it('leaves a visual without a look as it was', () => {
    const container = draw('power_bi', 'stacked_column', split);
    expect(fills(container)).toEqual([seriesColor(0), seriesColor(1)]);
    expect(container.querySelector('[data-zone-border], [data-axis-title], [data-member-color]')).toBeNull();
  });
});
