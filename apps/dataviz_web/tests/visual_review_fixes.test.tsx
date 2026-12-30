import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InteractionEngine } from '../src/interactions/engine';
import { INTERACTION_IR_SCHEMA_VERSION } from '../src/interactions/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import type { InterpretedVisual, RenderPlan, RuntimeResults, Scalar } from '../src/runtime/types';
import type { VisualProps } from '../src/visuals/base/types';
import { CartesianVisual } from '../src/visuals/base/CartesianVisual';
import { dateOrder } from '../src/visuals/base/chartPrimitives';
import { SlicerVisual } from '../src/visuals/base/SlicerVisual';
import { swapSheets } from '../src/sheetSwap';
import { loadGeographyAtlas } from '../src/visuals/advanced/geography';
import { NumberRange } from '../src/visuals/base/SlicerStyles';
import AnalysisVisual from '../src/visuals/advanced/AnalysisVisual';
import { MatrixVisual } from '../src/visuals/advanced/MatrixVisual';
import { CustomVisual } from '../src/visuals/custom/CustomVisual';
import { formatAxisValue, formatScalar } from '../src/visuals/base/data';
import { CircularVisual } from '../src/visuals/base/CircularVisual';
import { FunnelVisual } from '../src/visuals/base/FunnelVisual';
import { TableVisual } from '../src/visuals/base/TableVisual';
import { App } from '../src/app';
import { AnimatedVisual } from '../src/visuals/extended/AnimatedVisual';
import { renderPlan } from '../src/visuals/base/registry';
import { validateCanonicalVisual } from '../src/authoring/types';

afterEach(cleanup);

const make = (kind: string, roles: Record<string, [string, Scalar[]]>, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: { height: 300, width: 480 },
  kind,
  name: 'review',
  properties: {},
  roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])),
  supported: true,
  title: 'Review',
  ...extra,
});

const card = (name: string, ref: string) => ({ data_roles: { value: ref }, geometry: {}, kind: 'card', name, title: name });

describe('visual review fixes', () => {
  it.each(['line', 'area'] as const)('bridges blank %s values at the original slots without selectable blanks', (variant) => {
    const visual = make(variant, { x_axis: ['field:Month', ['Jan', 'Feb', 'Mar']], y_axis: ['measure:A', [100, null, 120]] });
    const { container } = render(<CartesianVisual visual={visual} variant={variant} onDataSelect={vi.fn()} />);
    const dots = [...container.querySelectorAll('circle[role="button"]')];
    expect(dots).toHaveLength(2);
    const path = dots.map((dot) => `${dot.getAttribute('cx')},${dot.getAttribute('cy')}`).join(' ');
    expect(container.querySelector('polyline')?.getAttribute('points')).toBe(path);
    if (variant === 'area') {
      expect(container.querySelector('polygon')?.getAttribute('points')?.split(',')[0]).toBe(dots[0].getAttribute('cx'));
    }
  });

  it('excludes empty observations from question line scales and accessible counts', async () => {
    const analyze = async () => ({ result: { status: 'answered', intent: 'line', aliases: ['Month', 'Sales'] },
      data: { Month: ['Jan', 'Feb', 'Mar', 'Apr'], Sales: [10, null, '', 20] } });
    render(<AnalysisVisual plan={{ schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }} analyze={analyze} onChange={vi.fn()}
      spec={{ name: 'ask', kind: 'qna', data_roles: {}, query: { from_datasource: 'sales' } }} state={{ question: 'Sales' }} />);
    const line = await screen.findByRole('img');
    expect(line.querySelector('polyline')?.getAttribute('points')).toBe('0,38 100,2');
    expect(line.getAttribute('aria-label')).toBe('2 puntos');
  });

  it('keeps empty date parts distinct from zero in matrix headers', () => {
    const visual = make('matrix', { row: ['field:Order Date (day)', ['']], column: ['field:Date (month)', [' ']], value: ['measure:A', [4]] });
    render(<MatrixVisual visual={visual} />);
    expect(screen.getAllByText('(En blanco)')).toHaveLength(2);
  });

  it('keeps both custom axis endpoints when zero is close to an extreme', () => {
    const visual = make('custom_visual', { x_axis: ['field:Category', ['A', 'B']], y_axis: ['measure:A', [-100, 1]] }, {
      custom_spec: { schema_version: '1.0.0', max_data_points: 100, layers: [{ mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }] },
    });
    const { container } = render(<CustomVisual visual={visual} />);
    const ticks = [...container.querySelectorAll('[data-axis="left"] text')].map((tick) => tick.textContent);
    expect([ticks[0], ticks.at(-1)]).toEqual(['-100', '1']);
  });

  it('distinguishes an unfinished native number from clearing a range bound', () => {
    const onChange = vi.fn();
    render(<NumberRange enabled from="2" to="8" min={0} max={10} onChange={onChange} title="Range" />);
    const [low] = screen.getAllByRole('spinbutton');
    const validity = { badInput: true };
    Object.defineProperty(low, 'validity', { value: validity });
    fireEvent.input(low, { target: { value: '-' } });
    fireEvent.keyDown(low, { key: 'Enter' });
    fireEvent.blur(low);
    expect(onChange).not.toHaveBeenCalled();
    expect(low.getAttribute('aria-invalid')).toBe('true');
    validity.badInput = false;
    fireEvent.input(low, { target: { value: '' } });
    fireEvent.blur(low);
    expect(onChange).toHaveBeenCalledWith([0, 8]);
  });

  it('keeps focus and the typed text when a question is asked, and follows a restored question', () => {
    const analyze = vi.fn(async () => ({ result: { status: 'unrecognized' } }));
    const props = { analyze, onChange: vi.fn(), plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] },
      spec: { name: 'ask', kind: 'qna', data_roles: {}, query: { from_datasource: 'sales' } } };
    const { rerender } = render(<AnalysisVisual {...props} state={{}} />);
    const input = screen.getByRole<HTMLInputElement>('textbox');
    input.focus();
    fireEvent.change(input, { target: { value: 'Sales' } });
    rerender(<AnalysisVisual {...props} state={{ question: 'Sales' }} />);
    expect(document.activeElement).toBe(screen.getByRole('textbox'));
    rerender(<AnalysisVisual {...props} state={{ question: 'Profit' }} />);
    expect(screen.getByRole<HTMLInputElement>('textbox').value).toBe('Profit');
  });

  it('adds one split per pending recommendation and ignores it after a manual choice', async () => {
    const answers: ((value: Record<string, unknown>) => void)[] = [];
    const signals: AbortSignal[] = [];
    const analyze = vi.fn((_request: unknown, signal: AbortSignal) => {
      signals.push(signal);
      return new Promise<Record<string, unknown>>((resolve) => {answers.push(resolve);});
    });
    const onChange = vi.fn();
    const { unmount } = render(<AnalysisVisual plan={{ schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }} analyze={analyze} onChange={onChange}
      data={{ 'measure:Sales': [10] }} state={{}} spec={{ name: 'tree', kind: 'decomposition_tree', data_roles: { value: 'measure:Sales' },
        explain_by: [{ alias: 'Region', entity: 'Orders', name: 'Region' }], query: { from_datasource: 'sales' } }} />);
    const picker = screen.getByLabelText('Desglosar por');
    const recommendation = { result: { recommendation: { alias: 'Region' } } };
    fireEvent.change(picker, { target: { value: '*' } });
    fireEvent.change(picker, { target: { value: '*' } });
    expect(analyze).toHaveBeenCalledOnce();
    await act(async () => {answers[0](recommendation);});
    expect(onChange).toHaveBeenCalledOnce();
    fireEvent.change(picker, { target: { value: '*' } });
    fireEvent.change(picker, { target: { value: 'Region' } });
    await act(async () => {answers[1](recommendation);});
    expect(onChange).toHaveBeenCalledTimes(2);
    fireEvent.change(picker, { target: { value: '*' } });
    unmount();
    expect(signals[2].aborted).toBe(true);
  });

  it.each(['dv:broken', 'dv:saved:{bad', 'dv:saved:null', 'dv:saved:{"label":1}', 'dv:{"a":1}'])('shows a slicer without selection for the damaged value %s', (filterValue) => {
    const visual = make('slicer', { filter_target: ['field:Code', ['A', 'B']] }, { selection_mode: 'multi', slicer_style: 'list' });
    render(<SlicerVisual visual={visual} filterValue={filterValue} onFilterChange={vi.fn()} />);
    expect(screen.getByText('A')).toBeTruthy();
    expect(screen.queryAllByRole('checkbox', { checked: true }).filter((box) => box.closest('label')?.textContent?.trim() !== 'Todos')).toHaveLength(0);
    expect(screen.queryByText(/dv:|object/)).toBeNull();
  });

  it('joins a chain of hidden sheets in any order and leaves missing geometry alone', () => {
    const sheet = (name: string, geometry: Record<string, number>) => ({ spec: { ...card(name, 'measure:N'), geometry,
      query: { filters: [{ expression: { name: 'Chosen' }, op: 'eq', values: [name] }], parameters: { Sheet: 'C' } } } });
    const results = { schema_version: '2.0.0', visuals: { A: { 'measure:N': [] }, B: { 'measure:N': [] }, C: { 'measure:N': [1] } } } as RuntimeResults;
    const at = (x: number) => ({ height: 100, width: 100, x, y: 0 });
    for (const hidden of [[sheet('A', at(0)), sheet('B', at(100))], [sheet('B', at(100)), sheet('A', at(0))]]) {
      expect(swapSheets([...hidden, sheet('C', at(200))], results).map(({ spec }) => spec.geometry)).toEqual([{ height: 100, width: 300, x: 0, y: 0 }]);
    }
    expect(swapSheets([sheet('A', {}), sheet('B', {}), sheet('C', {})], results).map(({ spec }) => spec.geometry)).toEqual([{}]);
  });

  it('requests the map catalog again after a failure and reuses it after a success', async () => {
    const request = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValue(Response.json({ regions: {} }));
    vi.stubGlobal('fetch', request);
    try {
      await expect(loadGeographyAtlas()).resolves.toBeNull();
      await expect(loadGeographyAtlas()).resolves.toEqual({ regions: {} });
      await loadGeographyAtlas();
      expect(request).toHaveBeenCalledTimes(2);
    } finally {vi.unstubAllGlobals();}
  });

  it('shows one moment of an animated chart at a time and maps marks to their row', () => {
    const select = vi.fn();
    const Chart = ({ visual, onDataSelect }: VisualProps) => (
      <button onClick={() => onDataSelect?.(visual, 'field:Name', 'b', 0)} type="button">{JSON.stringify(visual.roles.y_axis.data)}</button>
    );
    const visual = make('scatter', { play: ['field:Year', [2021, 2020, 2021, 2020]], y_axis: ['measure:A', [1, 2, 3, 4]] });
    render(<AnimatedVisual chart={Chart} onDataSelect={select} visual={visual} />);
    expect(screen.getByText('[1,3]')).toBeTruthy();
    fireEvent.change(screen.getByRole('slider'), { target: { value: '0' } });
    fireEvent.click(screen.getByText('[2,4]'));
    expect(select).toHaveBeenCalledWith(visual, 'field:Name', 'b', 1);
  });

  it('plays an animated chart to its last moment', () => {
    vi.useFakeTimers();
    try {
      const Chart = ({ visual }: VisualProps) => <p>{JSON.stringify(visual.roles.y_axis.data)}</p>;
      render(<AnimatedVisual chart={Chart} visual={make('scatter', { play: ['field:Year', [2020, 2021]], y_axis: ['measure:A', [1, 2]] })} />);
      fireEvent.click(screen.getByRole('button'));
      expect(screen.getByText('[1]')).toBeTruthy();
      act(() => { vi.advanceTimersByTime(1000); });
      expect(screen.getByText('[2]')).toBeTruthy();
      expect(screen.getByRole('slider').getAttribute('aria-valuetext')).toBe('2021');
    } finally {
      vi.useRealTimers();
    }
  });

  it('stacks visuals in the order the report gives them, with slicers on top', () => {
    const at = (name: string, kind: string, z_index: number) => ({ data_roles: { value: 'measure:A' }, geometry: { height: 100, width: 100, x: 0, y: 0, z_index }, kind, name, title: name });
    const plan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [at('front', 'card', 9000), at('back', 'text_box', 0), at('pick', 'slicer', 5)] } as unknown as RenderPlan;
    const results = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { back: {}, front: { 'measure:A': 7 }, pick: { 'measure:A': ['x'] } } } as unknown as RuntimeResults;
    const { container } = render(<App initialPayload={{ plan, results }} persistBookmarks={false} />);
    const layer = (kind: string) => Number(container.querySelector<HTMLElement>(`[data-visual-kind="${kind}"]`)?.style.zIndex);
    expect(layer('card')).toBeGreaterThan(layer('text_box'));
    expect(layer('slicer')).toBeGreaterThan(layer('card'));
  });

  it('draws a report whose visuals repeat a name', () => {
    const plan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [card('Map Layers', 'measure:A'), card('Map Layers', 'measure:A')] } as unknown as RenderPlan;
    const results = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { 'Map Layers': { 'measure:A': 7 } } } as unknown as RuntimeResults;
    const elements = renderPlan(plan, results);
    expect(new Set(elements.map((element) => element.key)).size).toBe(2);
    render(<>{elements}</>);
    expect(screen.getAllByText('7')).toHaveLength(2);
  });

  it('keeps the other visuals when one cannot be drawn', () => {
    const silence = vi.spyOn(console, 'error').mockImplementation(() => {});
    const role_formats = Object.defineProperty({}, 'measure:B', { get() {throw new Error('bad visual');} });
    const plan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [card('Good', 'measure:A'), { ...card('Bad', 'measure:B'), role_formats }] } as unknown as RenderPlan;
    const results = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { Good: { 'measure:A': 7 } } } as unknown as RuntimeResults;
    render(<>{renderPlan(plan, results)}</>);
    expect(screen.getByText('7')).toBeTruthy();
    expect(screen.getByRole('alert').textContent).toMatch(/No se pudo dibujar|could not be drawn/);
    silence.mockRestore();
  });

  it('sends the table of a cross-filter field', () => {
    const engine = new InteractionEngine({ pages: [{ page_id: 'P' }], schema_version: INTERACTION_IR_SCHEMA_VERSION } as unknown as ConstructorParameters<typeof InteractionEngine>[0]);
    engine.select('source', 'Category', 'Devices', 'Products');
    expect(engine.generateAllowlistedQueries('target')).toEqual([
      expect.objectContaining({ entity: 'Products', field: 'Category', source: 'cross_filter', values: ['Devices'] }),
    ]);
  });

  it('sends no filter for the level of a drill', () => {
    const engine = new InteractionEngine({ pages: [{ page_id: 'P', drills: [{ drill_id: 'd', target_visual_id: 'target', hierarchy_levels: ['Category', 'Product'],
      allow_drill_down: true, allow_drill_up: true, drill_through_page_id: null }] }], schema_version: INTERACTION_IR_SCHEMA_VERSION } as unknown as ConstructorParameters<typeof InteractionEngine>[0]);
    engine.drill('target', 1);
    expect(engine.drillForVisual('target', 'P')?.current_level_index).toBe(1);
    expect(engine.generateAllowlistedQueries('target')).toEqual([]);
  });

  it('draws no invalid coordinate when every value is zero', () => {
    const { container } = render(<CartesianVisual variant="bar" visual={make('bar', { x_axis: ['field:Stage', ['A', 'B']], y_axis: ['measure:Amount', [0, 0]] }, { format_string: '$#,##0' })} />);
    expect(container.innerHTML).not.toContain('NaN');
  });

  it('says why a chart without values is empty', () => {
    const { container } = render(<CartesianVisual variant="bar" visual={make('bar', { y_axis: ['field:Stage', ['A']], x_axis: ['measure:Amount', [null]] })} />);
    expect(container.textContent).toMatch(/la consulta no devolvió valores/);
  });

  it('names the second dimension once per group', () => {
    const { container } = render(<CartesianVisual variant="bar" visual={make('bar', {
      row: ['field:Territory', ['South', 'South', 'West', 'West']],
      x_axis: ['measure:Revenue', [9, 7, 5, 3]],
      y_axis: ['field:Category', ['Devices', 'Covers', 'Devices', 'Covers']],
    })} />);
    const labels = [...container.querySelectorAll('text')].map((node) => node.lastChild?.textContent);
    expect(labels.filter((label) => label === 'Devices')).toHaveLength(1);
    expect(labels.filter((label) => label === 'South')).toHaveLength(2);
  });

  it('shows and removes the tooltip of the hovered mark', () => {
    const { container } = render(<CircularVisual variant="pie" visual={make('pie', { category: ['field:Chain', ['A', 'B']], value: ['measure:Sales', [30, 70]] })} />);
    const slice = container.querySelector('svg path')!;
    const text = slice.querySelector('title')?.textContent;
    fireEvent.pointerOver(slice);
    expect(document.querySelector('.dv-mark-tooltip')?.textContent).toBe(text);
    fireEvent.pointerOver(document.body);
    expect(document.querySelector('.dv-mark-tooltip')).toBeNull();
    expect(slice.querySelector('title')?.textContent).toBe(text);
  });

  it('keeps donut labels inside the ring', () => {
    const { container } = render(<CircularVisual variant="donut" visual={make('donut', { category: ['field:Chain', ['A', 'B']], value: ['measure:Sales', [29_000_000, 71_000_000]] })} />);
    const labels = [...container.querySelectorAll('svg g text')].map((node) => node.textContent);
    expect(labels).toEqual(['29%', '71%']);
  });

  it('writes funnel values on the shape or beside it', () => {
    const { container } = render(<FunnelVisual visual={make('funnel', { category: ['field:Stage', ['A', 'B']], value: ['measure:Leads', [1000, 20]] })} />);
    const [wide, narrow] = [...container.querySelectorAll('text')].filter((node) => node.textContent?.includes('%'));
    expect(wide.getAttribute('fill')).toBe('#ffffff');
    expect(narrow.getAttribute('fill')).not.toBe('#ffffff');
  });

  it('writes timestamps without ISO marks', () => {
    render(<TableVisual visual={make('table', { value: ['field:At', ['2024-03-05T13:45:00Z', '2024-03-06T00:00:00']] })} />);
    expect(screen.getByText('2024-03-05 13:45')).toBeTruthy();
    expect(screen.getByText('2024-03-06')).toBeTruthy();
  });

  it('writes the whole value of a one-value table in a small zone', () => {
    const { container } = render(<TableVisual visual={make('table', { detail: ['field:Show', [true]] }, { geometry: { height: 40, width: 44 }, title: 'Icon - Show Tutorial' })} />);
    expect(container.textContent).toBe('true');
  });

  it('names imported visuals and columns by their field, not by table or type', () => {
    const plan = {
      metadata: { origin: 'power_bi' },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ data_roles: { value: 'field:Sales Orders.Region', value_2: 'measure:Net Sales' }, geometry: {}, kind: 'table', name: 't', title: 'tableEx' }],
    } as unknown as RenderPlan;
    const results = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { t: { 'field:Sales Orders.Region': ['North'], 'measure:Net Sales': [5] } } } as RuntimeResults;
    const { container } = render(<div>{renderPlan(plan, results)}</div>);
    expect([...container.querySelectorAll('th')].map((cell) => cell.textContent)).toEqual(['Region', 'Net Sales']);
    expect(container.textContent).not.toMatch(/Sales Orders|tableEx/);
  });

  it('spreads a scatter chart over the names on its X axis', () => {
    const visual = make('scatter', { x_axis: ['field:Band', ['Low', 'High', 'Low']], y_axis: ['measure:Units', [1, 2, 3]] });
    const { container } = render(<CartesianVisual variant="scatter" visual={visual} />);
    const xs = [...container.querySelectorAll('circle')].map((mark) => mark.getAttribute('cx'));
    expect(xs[0]).toBe(xs[2]);
    expect(xs[0]).not.toBe(xs[1]);
    expect(container.textContent).toContain('High');
  });

  it('draws a stacked chart that has a single series', () => {
    const visual = make('stacked_area', { category: ['field:Year', ['a', 'b']], value: ['measure:Units', [1, 2]] });
    const { container } = render(<CartesianVisual variant="stacked_area" visual={visual} />);
    expect(container.querySelector('polygon')).toBeTruthy();
  });

  it('leaves out column labels that would cover each other', () => {
    const days = Array.from({ length: 200 }, (_, index) => `d${index}`);
    const visual = make('column', { category: ['field:Day', days], value: ['measure:Cases', days.map((_, index) => 1000 + index)] });
    const { container } = render(<CartesianVisual variant="column" visual={visual} />);
    expect(container.querySelectorAll('text[font-weight="500"]')).toHaveLength(0);
  });

  it('orders month names with their year in time', () => {
    const months = ['Feb 2021', 'Dec 2020', 'Jan 2021'];
    expect(dateOrder(months).map((index) => months[index])).toEqual(['Dec 2020', 'Jan 2021', 'Feb 2021']);
    expect(dateOrder(['Mar 2021', 'May 21st', 'Abc 2020'])).toEqual([0, 1, 2]);
    expect(dateOrder(['Oct', 'Dec', 'Apr', 'January'])).toEqual([3, 2, 0, 1]);
    expect(dateOrder(['Jul', 'Aug', 'Jan', 'Feb'])).toEqual([0, 1, 2, 3]);
    expect(dateOrder(['Jan', 'Jun', 'Mar'])).toEqual([0, 2, 1]);
    expect(dateOrder(['Marketing', 'April', 'Decor'])).toEqual([0, 1, 2]);
  });

  it('writes enormous axis values in short form', () => {
    expect(formatAxisValue(2e70, '#,##0').length).toBeLessThan(10);
    expect(formatScalar(2139, undefined, '00000')).toBe('02139');
    expect(formatScalar(1234, undefined, '#,##0')).toBe('1,234');
  });

  it('accepts an image in the authoring document', () => {
    const read = (image: unknown) => () => validateCanonicalVisual({
      geometry: { height: 10, width: 10, x: 0, y: 0 }, intent: 'image', properties: { image }, title: 'Logo', visual_id: 'logo',
    });
    expect(read({ alt: 'Logo', content_type: 'image/png', fit: 'contain', href: '/i', sha256: 'a' })).not.toThrow(/scalar/);
    expect(read({ nested: { deep: 1 } })).toThrow(/scalar/);
  });

  it('draws one funnel stage for each measure when there is no category', () => {
    const { container } = render(<FunnelVisual visual={make('funnel', {
      y_axis: ['measure:Sales', [100]], y_axis_2: ['measure:Cost', [90]], y_axis_3: ['measure:Profit', [10]],
    })} />);
    expect([...container.querySelectorAll('title')].map((node) => node.textContent).join(' ')).toMatch(/Sales: .*Cost: .*Profit: /);
  });
});
