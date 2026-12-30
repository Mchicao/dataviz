import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test } from 'vitest';
import { isCellFormats } from '../../runtime/cellFormats';
import type { CellIcons, InterpretedVisual, RenderPlan, VisualSpec } from '../../runtime/types';
import { MatrixVisual } from '../advanced/MatrixVisual';
import { TableVisual } from './TableVisual';
import { cellFormat, cellIcon } from './cellFormat';
import { renderCellIcon } from './cellIcons';
import { renderPlan } from './registry';

afterEach(cleanup);

const bars = { negative: '#990000', positive: '#008844' };
const scale = { max: '#ffffff', min: '#000000' };
const visual: InterpretedVisual = {
  cell_formats: { 'measure:Units': { bars, scale } },
  geometry: {}, kind: 'table', name: 'items', supported: true, title: 'Items',
  roles: {
    category: { data: [1, 2], ref: 'field:Units' },
    value: { data: [2, 4], ref: 'measure:Units' },
  },
};
const spec = {
  data_roles: { value: 'measure:Units' }, kind: 'table', name: 'items',
  query: { group_by: [], select: [{ alias: 'Units', expression: {} }] },
};

test('shares a zero axis across signs and reverses the direction without flipping the scale', () => {
  const paint = cellFormat({ bars, scale }, [-2, 0, 6]);
  expect(paint(-2)?.backgroundImage).toContain('#990000 0%, #990000 25%');
  expect(paint(6)?.backgroundImage).toContain('#008844 25%, #008844 100%');
  expect(paint(0)?.backgroundImage).toBeUndefined();
  expect(paint(-2)).toMatchObject({ backgroundColor: 'rgb(0, 0, 0)', color: '#ffffff' });
  expect(paint(6)).toMatchObject({ backgroundColor: 'rgb(255, 255, 255)', color: '#172536' });
  const reversed = cellFormat({ bars: { positive: bars.positive, reverse: true } }, [-4, -2]);
  expect(reversed(-2)?.backgroundImage).toContain('to left, transparent 50%, #008844 50%, #008844 100%');
});

test('uses the midpoint for ties, includes only explicit nulls as zero when requested and rejects unsafe colors', () => {
  const paint = cellFormat({ bars, scale }, [null, 2, '2', Infinity]);
  expect(paint('2')?.backgroundColor).toBe('rgb(128, 128, 128)');
  for (const value of [undefined, null, '', false, NaN, Infinity]) {expect(paint(value)).toBeNull();}
  const zero = cellFormat({ bars, scale: { ...scale, null_as_zero: true } }, [null, 2]);
  expect(zero(null)).toEqual({ backgroundColor: 'rgb(0, 0, 0)', color: '#ffffff' });
  expect(zero(undefined)).toBeNull();
  expect(cellFormat({ bars }, [0])(0)).toBeNull();
  expect(cellFormat({ bars: { positive: 'url(bad)' }, scale: { ...scale, min: '#abc' } }, [1])(1)).toBeNull();
});

test('formats only matching detail refs, leaving selection and totals visible', async () => {
  const totalsSource = { first: {}, load: async () => [{ 'measure:Units': [6] }], spec };
  const view = render(<TableVisual selectedFieldRef="field:Units" selectedValue={2} totalsSource={totalsSource}
    visual={{ ...visual, totals: { columns: [], rows: [0] } }} />);
  await view.findByText('6');
  const cells = view.container.querySelectorAll<HTMLTableCellElement>('tbody td');
  expect(cells[1].style.backgroundImage).toContain('linear-gradient');
  expect(cells[1].style.backgroundColor).toBe('rgb(0, 0, 0)');
  expect(cells[0].style.backgroundColor).toBe('');
  expect(cells[3].closest('tr')?.getAttribute('aria-selected')).toBe('true');
  expect(cells[3].style.backgroundColor).toBe('');
  expect(view.getByText('6').style.backgroundImage).toBe('');
});

test('fixed table rows hide the rows that scroll behind them on a transparent card', () => {
  const load = () => new Promise<never>(() => {});
  const totalled = { ...visual, totals: { columns: [], rows: [0] } };
  const view = render(<TableVisual totalsSource={{ first: {}, load, spec: { name: 'v', query: { group_by: [], select: [] } } as never }} visual={totalled} />);
  expect(view.container.querySelector<HTMLElement>('tfoot td')!.style.background).toContain('--dv-surface');
});

test('formats a single measure across a simple matrix without requested totals', () => {
  const matrix = { ...visual, kind: 'matrix', roles: {
    row: { data: ['A', 'A'], ref: 'field:Item' },
    column: { data: ['East', 'West'], ref: 'field:Region' },
    value: visual.roles.value,
  } };
  const view = render(<MatrixVisual visual={matrix} />);
  expect(view.getByText('2', { selector: 'tbody td' }).style.backgroundImage).toContain('linear-gradient');
  expect(view.getByText('4', { selector: 'tbody td' }).style.backgroundColor).toBe('rgb(255, 255, 255)');
  expect(view.container.querySelector('tfoot')).toBeNull();
  view.rerender(<MatrixVisual visual={{ ...matrix, cell_formats: {} }} />);
  expect(view.container.querySelector('tfoot')).not.toBeNull();
});

test('layers bars over the existing measure tint and keeps its text contrast', () => {
  const tinted = { ...visual, roles: { ...visual.roles, color: visual.roles.value } };
  const view = render(<TableVisual visual={{ ...tinted, cell_formats: {} }} />);
  const { backgroundColor, color } = view.getByText('4').style;
  expect(backgroundColor).toBeTruthy();
  view.rerender(<TableVisual visual={{ ...tinted, cell_formats: { 'measure:Units': { bars } } }} />);
  const cell = view.getByText('4');
  expect(cell.style.backgroundImage).toContain('linear-gradient');
  expect(cell.style.backgroundColor).toBe(backgroundColor);
  expect(cell.style.color).toBe(color);
});

test('waits for the complete domain before coloring paged results', async () => {
  const limited = { ...visual, row_limited: true };
  const view = render(<TableVisual visual={limited} />);
  const cell = () => view.container.querySelectorAll<HTMLTableCellElement>('tbody td')[3];
  expect(cell().style.backgroundColor).toBe('');
  const load = async () => ({ data: { 'field:Units': [3], 'measure:Units': [6] }, hasMore: false });
  view.rerender(<TableVisual paging={{ first: {}, hasMore: true, limit: 2, load, spec }} visual={limited} />);
  expect(cell().style.backgroundImage).toBe('');
  fireEvent.click(view.getByRole('button'));
  await waitFor(() => expect(cell().style.backgroundColor).toBe('rgb(128, 128, 128)'));
});

test('validates icon rules, bounds, counts, names and rejects unknown keys', () => {
  const validRule = { gte: { percent: 0.75 }, icon: 'SignalBarFull' };
  expect(isCellFormats({ 'measure:Units': { icons: { layout: 'before', rules: [validRule] } } })).toBe(true);
  expect(isCellFormats({ 'measure:Units': { icons: { layout: 'after', rules: [{ gt: { value: -5 }, icon: 'Circle25', lte: { percent: 1 } }] } } })).toBe(true);
  expect(isCellFormats({ 'measure:Units': { icons: { layout: 'only', rules: Array.from({ length: 16 }, () => ({ gte: { value: 0 }, icon: `A${'b'.repeat(63)}` })) } } })).toBe(true);
  const badIcons: unknown[] = [
    null,
    { layout: 'before', rules: [] },
    { layout: 'before', rules: Array.from({ length: 17 }, () => validRule) },
    { layout: 'inline', rules: [validRule] },
    { extra: true, layout: 'before', rules: [validRule] },
    { layout: 'before', rules: [{ icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gt: { value: 1 }, gte: { value: 2 }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ icon: 'SignalBarFull', lt: { value: 1 }, lte: { value: 2 } }] },
    { layout: 'before', rules: [{ gte: { percent: -0.01 }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { percent: 1.01 }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { percent: Number.NaN }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { value: Number.POSITIVE_INFINITY }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { percent: 0.5, value: 1 }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: {}, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { other: 1 }, icon: 'SignalBarFull' }] },
    { layout: 'before', rules: [{ gte: { value: 1 }, icon: '9Invalid' }] },
    { layout: 'before', rules: [{ gte: { value: 1 }, icon: 'Bad_Icon' }] },
    { layout: 'before', rules: [{ gte: { value: 1 }, icon: `A${'b'.repeat(64)}` }] },
    { layout: 'before', rules: [{ extra: 1, gte: { value: 1 }, icon: 'SignalBarFull' }] },
  ];
  for (const icons of badIcons) {
    expect(isCellFormats({ 'measure:Units': { icons } })).toBe(false);
  }
});

test('matches icon rules by percent extent and values with first-match-wins and blank exclusion', () => {
  const icons: CellIcons = {
    layout: 'before',
    rules: [
      { gte: { percent: 0.75 }, icon: 'SignalBarFull' },
      { gte: { percent: 0.5 }, icon: 'SignalBarMedium2', lt: { percent: 0.75 } },
      { gte: { value: 10 }, icon: 'SignalBarLow' },
    ],
  };
  const pick = cellIcon({ icons, scale: { ...scale, null_as_zero: true } }, [null, 10, 50]);
  expect(pick(40)).toEqual({ icon: 'SignalBarFull', layout: 'before' });
  expect(pick(30)).toEqual({ icon: 'SignalBarMedium2', layout: 'before' });
  expect(pick('10')).toEqual({ icon: 'SignalBarLow', layout: 'before' });
  expect(pick(5)).toBeNull();
  for (const blank of [null, undefined, '', Number.NaN, Number.POSITIVE_INFINITY]) {
    expect(pick(blank)).toBeNull();
  }
});

test('renders Power BI icon families with accessible labels, handles layouts and keeps unknown icons harmless', async () => {
  const names = [
    'SignalBarFull', 'SignalBarMedium2', 'SignalBarMedium1', 'SignalBarLow', 'SignalBarEmpty', 'SignalBarFullColored',
    'CircleFilled', 'Circle75', 'Circle50', 'CircleHalf', 'Circle25', 'CircleEmpty', 'Quadrant50Colored',
    'CircleHigh', 'TrafficLow', 'TrafficBlackRimmed', 'SignLow',
    'TriangleHigh', 'TriangleMedium', 'TriangleLow',
    'FlagHigh', 'FlagBlack',
    'ColoredArrowUp', 'ColoredArrowDownRight', 'GreyArrowDown',
    'SymbolHigh', 'CircleSymbolLow',
    'StarHigh', 'StarMedium', 'StarLow',
  ];
  for (const name of names) {
    const svg = renderCellIcon(name);
    expect(svg).not.toBeNull();
    expect(svg?.props.role).toBe('img');
    expect(svg?.props['aria-label']).toBeTruthy();
  }
  expect(renderCellIcon('UnknownVendorGlyph')).toBeNull();

  const iconRules: CellIcons['rules'] = [
    { gte: { value: 100 }, icon: 'SignalBarFull' },
    { gte: { value: 50 }, icon: 'UnknownVendorGlyph', lt: { value: 100 } },
    { gte: { value: 1 }, icon: 'Circle25' },
  ];
  const totalsSource = { first: {}, load: async () => [{ 'measure:Units': [175] }], spec };
  const tableVisual = (layout: CellIcons['layout']): InterpretedVisual => ({
    cell_formats: { 'measure:Units': { icons: { layout, rules: iconRules } } },
    geometry: {}, kind: 'table', name: 'items', supported: true, title: 'Items',
    totals: { columns: [], rows: [0] },
    roles: {
      category: { data: ['A', 'B', 'C', 'D'], ref: 'field:Item' },
      value: { data: [100, 75, 25, null], ref: 'measure:Units' },
    },
  });

  const view = render(<TableVisual totalsSource={totalsSource} visual={tableVisual('before')} />);
  await view.findByText('175');
  expect(view.getByRole('img', { name: 'Signal Bar Full' })).toBeTruthy();
  expect(view.getByRole('img', { name: 'Circle 25' })).toBeTruthy();
  expect(view.container.querySelectorAll('svg[data-cell-icon]')).toHaveLength(2);
  expect(view.getByText('75').closest('td')?.querySelector('svg')).toBeNull();
  expect(view.getByText('175').closest('td')?.querySelector('svg')).toBeNull();
  const cell100 = view.getByText('100').closest('td')!;
  expect(cell100.firstElementChild?.firstElementChild?.tagName.toLowerCase()).toBe('svg');

  view.rerender(<TableVisual totalsSource={totalsSource} visual={tableVisual('after')} />);
  const afterCell = view.getByText('100').closest('td')!;
  expect(afterCell.firstElementChild?.lastElementChild?.tagName.toLowerCase()).toBe('svg');

  view.rerender(<TableVisual totalsSource={totalsSource} visual={tableVisual('only')} />);
  const only100 = view.getByText('100');
  expect(only100.classList.contains('sr-only')).toBe(true);
  expect(only100.closest('td')?.querySelector('svg[data-cell-icon="SignalBarFull"]')).not.toBeNull();
  const unknown75 = view.getByText('75');
  expect(unknown75.classList.contains('sr-only')).toBe(false);
  expect(unknown75.closest('td')?.querySelector('svg')).toBeNull();
});

test('fills data bars across cell height behind text and keeps contrast readable', () => {
  const light = cellFormat({ bars: { positive: '#f0e199' } }, [0, 100]);
  const lightStyle = light(50);
  expect(lightStyle?.backgroundSize).toBe('calc(100% - 4px) calc(100% - 4px)');
  expect(lightStyle?.backgroundPosition).toBe('center');
  expect(lightStyle?.backgroundImage).toBe('linear-gradient(to right, transparent 0%, #f0e199 0%, #f0e199 50%, transparent 50%)');

  const dark = cellFormat({ bars: { negative: '#990000', positive: '#008844', reverse: true } }, [-50, 50]);
  const darkPos = dark(50);
  expect(darkPos?.backgroundSize).toBe('calc(100% - 4px) calc(100% - 4px)');
  expect(darkPos?.backgroundImage).toContain('rgb(255 255 255 / 65%)');
  expect(darkPos?.backgroundImage).toContain('to left, transparent 50%, #008844 50%, #008844 100%');
  const darkNeg = dark(-50);
  expect(darkNeg?.backgroundImage).toContain('rgb(255 255 255 / 65%)');
  expect(darkNeg?.backgroundImage).toContain('#990000 0%, #990000 50%');
});

test('renders icons on matrix detail cells only and styles Power BI matrices without changing Tableau or native visuals', async () => {
  const roles = {
    column: 'field:Seg', row: 'field:Year', row_2: 'field:Month', value: 'measure:Units',
  };
  const data = {
    'field:Month': ['Jan', 'Feb', 'Mar'],
    'field:Seg': ['A', 'A', 'A'],
    'field:Year': [2025, 2025, 2026],
    'measure:Units': [100, 50, null],
  };
  const matrixSpec = (extra: Partial<VisualSpec> = {}): VisualSpec => ({
    cell_formats: {
      'measure:Units': {
        icons: {
          layout: 'before',
          rules: [{ gte: { percent: 0.75 }, icon: 'SignalBarFull' }, { gte: { percent: 0 }, icon: 'Circle25' }],
        },
      },
    },
    data_roles: roles,
    kind: 'matrix',
    name: 'm',
    query: {
      group_by: ['Year', 'Month', 'Seg'].map((name) => ({ kind: 'field_ref', name })),
      select: [
        ...['Year', 'Month', 'Seg'].map((name) => ({ alias: name, expression: { kind: 'field_ref', name } })),
        { alias: 'Units', expression: { kind: 'measure_ref', name: 'Units' } },
      ],
    },
    title: 'Units',
    totals: { columns: [0], row_position: 'top', rows: [0, 1] },
    ...extra,
  } as unknown as VisualSpec);

  const answers: Record<string, Record<string, unknown[]>> = {
    '': { 'measure:Units': [150] },
    'Seg': { 'field:Seg': ['A'], 'measure:Units': [150] },
    'Year': { 'field:Year': [2025, 2026], 'measure:Units': [150, 0] },
    'Year,Month': { 'field:Month': ['Jan', 'Feb', 'Mar'], 'field:Year': [2025, 2025, 2026], 'measure:Units': [100, 50, null] },
    'Year,Seg': { 'field:Seg': ['A', 'A'], 'field:Year': [2025, 2026], 'measure:Units': [150, 0] },
  };
  const loadTotals = async (specs: readonly VisualSpec[]) => specs.map((item) => {
    const groups = (item.query as { group_by: { name: string }[] }).group_by.map(({ name }) => name).join(',');
    return answers[groups];
  });

  const mount = (origin?: 'power_bi' | 'tableau', extra: Partial<VisualSpec> = {}) => {
    const plan: RenderPlan = {
      ...(origin && { metadata: { origin } }),
      schema_version: '2.1.0',
      visuals: [matrixSpec(extra)],
    };
    return render(<>{renderPlan(plan, { schema_version: '2.0.0', visuals: { m: data } }, undefined, {}, undefined, undefined, undefined, undefined, undefined, undefined, loadTotals as never)}</>);
  };

  const pbi = mount('power_bi');
  await waitFor(() => expect(screen.getAllByText('150').length).toBeGreaterThan(0));
  expect(pbi.container.querySelectorAll('svg[data-cell-icon]')).toHaveLength(2);
  const bodyTrs = [...pbi.container.querySelectorAll<HTMLTableRowElement>('tbody tr')];
  expect(bodyTrs[0].querySelector('th')?.style.fontWeight).toBe('700');
  expect(bodyTrs[0].querySelector('td')?.style.fontWeight).toBe('700');
  expect(bodyTrs[1].querySelector('th')?.style.fontWeight).toBe('400');
  expect(bodyTrs[1].style.backgroundColor).toContain('--dv-row-band');
  expect(bodyTrs[0].style.backgroundColor).toBe('');
  const grandRow = bodyTrs.at(-1)!;
  expect(grandRow.querySelector('th')?.textContent).toBe('Total');
  expect(grandRow.querySelector('th')?.style.fontWeight).toBe('700');
  expect(grandRow.style.backgroundColor).toBe('');
  expect(pbi.container.querySelector('thead th:last-child')?.getAttribute('style')).toContain('font-weight: 700');
  cleanup();

  const noBoldOrBand = mount('power_bi', { properties: { background_color: '#eef6fc', bold: false } });
  await waitFor(() => expect(screen.getAllByText('150').length).toBeGreaterThan(0));
  const overriddenTrs = [...noBoldOrBand.container.querySelectorAll<HTMLTableRowElement>('tbody tr')];
  expect(overriddenTrs[0].querySelector('th')?.style.fontWeight).toBe('400');
  expect(overriddenTrs[0].querySelector('td')?.style.fontWeight).toBe('');
  expect(overriddenTrs[1].style.backgroundColor).toBe('');
  cleanup();

  for (const origin of ['tableau', undefined] as const) {
    const other = mount(origin);
    await waitFor(() => expect(screen.getAllByText('150').length).toBeGreaterThan(0));
    const trs = [...other.container.querySelectorAll<HTMLTableRowElement>('tbody tr')];
    expect(trs[0].querySelector('th')?.style.fontWeight).toBe('600');
    expect(trs[1].style.backgroundColor).toBe('');
    cleanup();
  }
});

test('styles simple Power BI PivotMatrix totals and row banding without changing Tableau or native matrices', () => {
  const simplePlan = (origin?: 'power_bi' | 'tableau', extra: Partial<VisualSpec> = {}): RenderPlan => ({
    ...(origin && { metadata: { origin } }),
    schema_version: '2.1.0',
    visuals: [{
      data_roles: { column: 'field:Region', row: 'field:Item', value: 'measure:Units' },
      kind: 'matrix', name: 'm', title: 'Units', ...extra,
    }],
  });
  const simpleResults = {
    schema_version: '2.0.0' as const,
    visuals: { m: { 'field:Item': ['A', 'B'], 'field:Region': ['East', 'East'], 'measure:Units': [10, 20] } },
  };
  const pbi = render(<>{renderPlan(simplePlan('power_bi'), simpleResults)}</>);
  const rows = [...pbi.container.querySelectorAll<HTMLTableRowElement>('tbody tr')];
  expect(rows[0].style.backgroundColor).toBe('');
  expect(rows[1].style.backgroundColor).toContain('--dv-row-band');
  expect(pbi.container.querySelector<HTMLElement>('.dataviz-matrix-grand-total')?.style.fontWeight).toBe('700');
  expect(pbi.container.querySelector<HTMLElement>('.dataviz-matrix-row-total')?.style.fontWeight).toBe('700');
  cleanup();

  const tableau = render(<>{renderPlan(simplePlan('tableau'), simpleResults)}</>);
  expect(tableau.container.querySelectorAll<HTMLElement>('tbody tr')[1].style.backgroundColor).toBe('');
  expect(tableau.container.querySelector<HTMLElement>('.dataviz-matrix-grand-total')?.style.fontWeight).toBe('');
});

test('bands Power BI tables and leaves other tables, colored backgrounds and selected rows alone', () => {
  const rowsOf = (extra: Partial<InterpretedVisual> = {}, selected?: number) => {
    const { container } = render(<TableVisual selectedFieldRef={selected === undefined ? undefined : 'field:Units'} selectedValue={selected} visual={{ ...visual, ...extra }} />);
    const bands = [...container.querySelectorAll<HTMLTableRowElement>('tbody tr')].map((row) => row.style.backgroundColor);
    cleanup();
    return bands;
  };
  const banded = ['', 'var(--dv-row-band, #f3f2f1)'];
  expect(rowsOf({ clustered_measures: true })).toEqual(banded);
  expect(rowsOf({ clustered_measures: true, properties: { background_color: '#FFFFFF' } })).toEqual(banded);
  expect(rowsOf({ clustered_measures: true, properties: { background_color: '#eef6fc' } })).toEqual(['', '']);
  expect(rowsOf({ clustered_measures: true }, 2)).toEqual(['', '']);
  expect(rowsOf()).toEqual(['', '']);
});
