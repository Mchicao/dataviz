import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import App from '../../app';
import type { InterpretedVisual, QueryResults, VisualSpec } from '../../runtime/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import { MatrixVisual } from '../advanced/MatrixVisual';
import { TableVisual } from './TableVisual';

afterEach(cleanup);

const field = (name: string) => ({ kind: 'field_ref', name });
const measure = (name: string) => ({ kind: 'measure_ref', name });
const cells = (label: string) => [...screen.getByText(label).closest('tr')!.children].map(({ textContent }) => textContent);

function specOf(roles: Record<string, string>): VisualSpec {
  const refs = Object.values(roles).map((ref) => ref.split(':'));
  const groups = refs.filter(([kind]) => kind === 'field').map(([, name]) => field(name));
  return {
    data_roles: roles,
    kind: 'matrix',
    name: 'sales',
    query: {
      filters: [{ kind: 'binary', left: field('Year'), op: '=', right: { kind: 'literal', value: 2025 } }],
      group_by: groups,
      limit: 100,
      select: refs.map(([kind, name]) => ({ alias: name, expression: kind === 'field' ? field(name) : measure(name) })),
      sort_by: [{ expression: groups[0], direction: 'asc' }],
    },
  } as unknown as VisualSpec;
}

function setup(kind: string, roles: Record<string, string>, data: Record<string, unknown[]>, totals: InterpretedVisual['totals'], answer: (groups: string[]) => QueryResults | Error, cell_formats?: InterpretedVisual['cell_formats']) {
  const visual = {
    cell_formats, geometry: {}, kind, name: 'sales', supported: true, title: 'Sales', totals,
    roles: Object.fromEntries(Object.entries(roles).map(([name, ref]) => [name, { data: data[ref], ref }])),
  } as unknown as InterpretedVisual;
  const loadTotals = vi.fn(async (specs: readonly VisualSpec[]) => specs.map((spec) => {
    const result = answer((spec.query as { group_by: { name: string }[] }).group_by.map(({ name }) => name));
    if (result instanceof Error) {throw result;}
    return result;
  }));
  const totalsSource = { first: data as QueryResults, load: loadTotals, spec: specOf(roles) };
  render(kind === 'table' ? <TableVisual totalsSource={totalsSource} visual={visual} /> : <MatrixVisual totalsSource={totalsSource} visual={visual} />);
  return loadTotals;
}

const tableRoles = { column: 'field:Region', column_2: 'measure:Revenue', column_3: 'measure:Margin' };
const tableData = { 'field:Region': ['North', 'South'], 'measure:Margin': [0.5, 0.1], 'measure:Revenue': [100, 300] };

test('shows the total the measure gives over all rows of a table', async () => {
  const load = setup('table', tableRoles, tableData, { columns: [], rows: [0] }, () => ({ 'measure:Margin': ['0.2'], 'measure:Revenue': ['400'] }));
  await waitFor(() => expect(cells('Total')).toEqual(['Total', '400', '0.2']));
  expect(load).toHaveBeenCalledOnce();
  const [[specs]] = load.mock.calls;
  expect(specs).toHaveLength(1);
  expect(specs[0].query).toMatchObject({ filters: specOf(tableRoles).query!.filters, group_by: [], sort_by: [] });
});

test.each([[undefined], [{ columns: [], rows: [] }]])('asks for no totals when the report hides them', (totals) => {
  const load = setup('table', tableRoles, tableData, totals, () => new Error('unexpected'));
  expect(load).not.toHaveBeenCalled();
  expect(screen.queryByText('Total')).toBeNull();
  expect(screen.queryByText(/No totals|Sin totales/)).toBeNull();
});

test('says why a table has no totals', async () => {
  setup('table', tableRoles, tableData, { columns: [], rows: [], unavailable: true }, () => new Error('unexpected'));
  expect(screen.getByText(/No totals|Sin totales/)).toBeTruthy();
  cleanup();
  setup('table', tableRoles, tableData, { columns: [], rows: [0] }, () => new Error('offline'));
  await waitFor(() => expect(screen.getByText(/No totals|Sin totales/)).toBeTruthy());
  expect(screen.queryByText('Total')).toBeNull();
});

const matrixRoles = { row: 'field:Region', row_2: 'field:City', column: 'field:Year', value: 'measure:Margin' };
const matrixData = {
  'field:City': ['Arica', 'Iquique', 'Osorno'], 'field:Region': ['North', 'North', 'South'], 'field:Year': [2024, 2025, 2024], 'measure:Margin': [0.5, 0.1, 0.3],
};
const answers: Record<string, QueryResults> = {
  '': { 'measure:Margin': ['0.25'] },
  'Region': { 'field:Region': ['North', 'South'], 'measure:Margin': [0.21, 0.31] },
  'Region,City': { 'field:City': ['Arica', 'Iquique', 'Osorno'], 'field:Region': ['North', 'North', 'South'], 'measure:Margin': [0.51, 0.11, 0.32] },
  'Region,Year': { 'field:Region': ['North', 'North', 'South'], 'field:Year': [2024, 2025, 2024], 'measure:Margin': [0.52, 0.12, 0.33] },
  'Year': { 'field:Year': [2024, 2025], 'measure:Margin': [0.41, 0.13] },
};

test('places subtotals and grand totals of a matrix without adding its cells', async () => {
  const load = setup('matrix', matrixRoles, matrixData, { columns: [0], rows: [0, 1] }, (groups) => answers[groups.join(',')]);
  await waitFor(() => expect(screen.getByText('0.25')).toBeTruthy());
  const rows = screen.getAllByRole('row').map((row) => [...row.children].map(({ textContent }) => textContent));
  expect(rows.slice(1)).toEqual([
    ['North', 'Arica', '0.5', '', '0.51'],
    ['', 'Iquique', '', '0.1', '0.11'],
    ['', 'Total', '0.52', '0.12', '0.21'],
    ['South', 'Osorno', '0.3', '', '0.32'],
    ['', 'Total', '0.33', '', '0.31'],
    ['Total', '', '0.41', '0.13', '0.25'],
  ]);
  expect(load.mock.calls[0][0]).toHaveLength(5);
});

const bodyRows = () => screen.getAllByRole('row').slice(1).map((row) => [...row.children].map(({ textContent }) => textContent));

test('leads each group with its subtotal and keeps the grand totals last', async () => {
  setup('matrix', matrixRoles, matrixData, { columns: [0], row_position: 'top', rows: [0, 1] }, (groups) => answers[groups.join(',')], {
    'measure:Margin': { bars: { positive: '#0077cc' }, scale: { max: '#ffffff', min: '#000000', null_as_zero: true } },
  });
  await waitFor(() => expect(screen.getByText('0.25')).toBeTruthy());
  expect(screen.getAllByRole('cell').filter((cell) => cell.style.backgroundImage).map((cell) => cell.textContent)).toEqual(['0.5', '0.1', '0.3']);
  expect(screen.getAllByRole('cell').filter((cell) => cell.style.backgroundColor)).toHaveLength(3);
  expect(screen.getByText('0.5').style.backgroundColor).toBe('rgb(255, 255, 255)');
  expect(bodyRows()).toEqual([
    ['North', '', '0.52', '0.12', '0.21'],
    ['', 'Arica', '0.5', '', '0.51'],
    ['', 'Iquique', '', '0.1', '0.11'],
    ['South', '', '0.33', '', '0.31'],
    ['', 'Osorno', '0.3', '', '0.32'],
    ['Total', '', '0.41', '0.13', '0.25'],
  ]);
});

test('keeps group totals below their rows when the report asks for it', async () => {
  setup('matrix', matrixRoles, matrixData, { columns: [0], row_position: 'bottom', rows: [0, 1] }, (groups) => answers[groups.join(',')]);
  await waitFor(() => expect(screen.getByText('0.25')).toBeTruthy());
  expect(bodyRows().map(([region, city]) => [region, city])).toEqual([['North', 'Arica'], ['', 'Iquique'], ['', 'Total'], ['South', 'Osorno'], ['', 'Total'], ['Total', '']]);
});

test('nests leading subtotals and selects a group from its own header', () => {
  const data = {
    'field:City': ['Arica', 'Iquique', 'Osorno'], 'field:Region': ['North', 'North', 'North'], 'field:Year': [2024, 2024, 2025], 'measure:Margin': [0.5, 0.1, 0.3],
  };
  const roles = { row: 'field:Region', row_2: 'field:Year', row_3: 'field:City', value: 'measure:Margin' };
  const visual = {
    geometry: {}, kind: 'matrix', name: 'sales', supported: true, title: 'Sales', totals: { columns: [], row_position: 'top', rows: [0, 1, 2] },
    roles: Object.fromEntries(Object.entries(roles).map(([name, ref]) => [name, { data: data[ref as keyof typeof data], ref }])),
  } as unknown as InterpretedVisual;
  const onDataSelect = vi.fn();
  render(<MatrixVisual onDataSelect={onDataSelect} totalsSource={{ first: data as QueryResults, load: () => new Promise(() => {}), spec: specOf(roles) }} visual={visual} />);
  expect(bodyRows().map((row) => row.slice(0, 3))).toEqual([
    ['North', '', ''], ['', '2024', ''], ['', '', 'Arica'], ['', '', 'Iquique'], ['', '2025', ''], ['', '', 'Osorno'], ['Total', '', ''],
  ]);
  const [first, second] = screen.getAllByRole('row').slice(1);
  fireEvent.click(first.children[1]);
  expect(onDataSelect).not.toHaveBeenCalled();
  fireEvent.click(first.children[0]);
  expect(onDataSelect).toHaveBeenLastCalledWith(visual, 'field:Region', 'North', undefined, []);
  fireEvent.click(second.children[1]);
  expect(onDataSelect).toHaveBeenLastCalledWith(visual, 'field:Region', 'North', undefined, [{ fieldRef: 'field:Year', value: 2024 }]);
});

test('does not duplicate detail rows for stale subtotals at the leaf level', async () => {
  const roles = { row: 'field:City', value: 'measure:Margin' };
  setup('matrix', roles, matrixData, { columns: [], row_position: 'top', rows: [0, 1] }, () => answers['']);
  await screen.findByText('0.25');
  expect(bodyRows().map(([city]) => city)).toEqual(['Arica', 'Iquique', 'Osorno', 'Total']);
});

test('names the value of a matrix that has only rows', async () => {
  const { column: _column, ...roles } = matrixRoles;
  setup('matrix', roles, matrixData, { columns: [], rows: [1] }, (groups) => answers[groups.join(',')]);
  await waitFor(() => expect(screen.getByText('0.21')).toBeTruthy());
  expect(screen.getByRole('columnheader', { name: 'Margin' })).toBeTruthy();
  expect(screen.getAllByText('Total')).toHaveLength(2);
});

test.each([[false, 5000, true], [true, 2, false]])('trusts the server about missing rows (%s) and not their number', async (hasMore, count, isShown) => {
  const { column: _column, ...roles } = matrixRoles;
  const groupsOf = (query: { group_by: unknown[] }) => query.group_by.length;
  const row = (index: number) => ({ City: `C${index}`, Margin: 0.31, Region: `R${index}` });
  const fetchImpl = vi.fn(async (_url: string, init?: RequestInit) => Response.json({
    results: JSON.parse(String(init?.body)).queries.map((query: { group_by: unknown[] }) => ({
      dataset: groupsOf(query) ? { has_more: hasMore, rows: Array.from({ length: count }, (_, index) => row(index)) } : { has_more: false, rows: [{ Margin: 0.77 }] },
      status: 200,
    })),
  }));
  const plan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ ...specOf(roles), title: 'Sales', totals: { columns: [], rows: [0, 1] } }] };
  const data = { 'field:City': ['C0'], 'field:Region': ['R0'], 'measure:Margin': [0.5] };
  render(<App endpoint="https://api.example.test/api/versions/v1/runtime" fetchImpl={fetchImpl as never} initialPayload={{ plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { sales: data } } } as never} />);
  await waitFor(() => expect(screen.getByText(isShown ? '0.77' : /No totals|Sin totales/)).toBeTruthy());
  expect(fetchImpl).toHaveBeenCalledOnce();
});
