import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, test, vi } from 'vitest';
import { App } from './app';
import type { RuntimePayload } from './app';
import type { RuntimeFetch } from './runtime/client';
import type { SelectionMode, VisualSpec } from './runtime/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';

interface Filter { expression: { name?: string }; op: string; values: unknown[] }

function payload(field: string, options: (number | string)[], baked: unknown[] | null, selection_mode?: SelectionMode): RuntimePayload {
  const expression = { entity: 'orders', kind: 'field_ref', name: field };
  const region = { expression: { entity: 'orders', kind: 'field_ref', name: 'Region' }, op: 'eq', values: ['West'] };
  const slicer: VisualSpec = { data_roles: { filter_target: `field:${field}` }, kind: 'slicer', name: 'slicer', page: 'Main', title: field, selection_mode,
    query: { from_datasource: 'orders', select: [{ alias: field, expression }] } };
  const target: VisualSpec = { data_roles: { value: 'measure:Total' }, kind: 'card', name: 'target', page: 'Main', title: 'target',
    query: { filters: [region, ...(baked ? [{ expression, op: baked.length > 1 ? 'in' : 'eq', values: baked }] : [])], from_datasource: 'orders', select: [] } };
  return {
    plan: { interactions: [{ data_role: `field:${field}`, kind: 'filter', name: 'r', source: 'slicer', target: 'target', values: baked ?? [] }],
      schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [slicer, target] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { slicer: { [`field:${field}`]: options }, target: { 'measure:Total': 1 } } },
  };
}

function mount(data: RuntimePayload) {
  const sent: Filter[][] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: { filters: Filter[] }[] };
    sent.push(...queries.map(({ filters }) => filters));
    return { json: async () => ({ results: queries.map(() => ({ dataset: { rows: [{ Total: 2 }] }, status: 200 })) }), ok: true, status: 200, statusText: '' };
  });
  render(<App initialPayload={data} fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  const last = async (count: number) => {
    await waitFor(() => expect(sent).toHaveLength(count));
    return sent[count - 1].map(({ expression, op, values }) => [expression.name, op, values]);
  };
  return { last, sent };
}

test('a saved default is shown and changing or clearing it replaces the saved filter', async () => {
  const { last } = mount(payload('Order Date (year)', [2019, 2020, 2021], [2020]));
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  expect(slicer.selectedOptions[0].text).toBe('2020');
  fireEvent.change(slicer, { target: { value: [...slicer.options].find(({ text }) => text === '2021')!.value } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']], ['Order Date (year)', 'eq', [2021]]]);
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(2)).resolves.toEqual([['Region', 'eq', ['West']]]);
});

test('a slicer filters a chart that also reads its table as a second fact', async () => {
  const data = payload('Region', ['East', 'West'], null);
  const [slicer, target] = data.plan.visuals;
  const plan = { ...data.plan, interactions: [], visuals: [slicer, { ...target, query: { facts: ['returns', 'orders'], filters: [], from_datasource: 'returns', select: [] } }] };
  const { last } = mount({ ...data, plan });
  const select = screen.getByRole('combobox') as HTMLSelectElement;
  fireEvent.change(select, { target: { value: [...select.options].find(({ text }) => text === 'East')!.value } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['East']]]);
});

test('several saved values are shown together and month numbers use month names', () => {
  mount(payload('Order Date (month)', [1, 2, 3], [1, 3]));
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  expect(slicer.selectedOptions[0].text).toBe('enero, marzo');
  expect([...slicer.options].map(({ text }) => text)).toEqual(['Todos', 'enero, marzo', 'enero', 'febrero', 'marzo']);
});

test('a date control filters by a range limited to the available dates', async () => {
  const { last } = mount(payload('Order Date', ['2020-01-05', '2020-03-01', '2020-02-10'], null, 'range'));
  const from = screen.getByLabelText('Order Date: desde') as HTMLInputElement;
  const to = screen.getByLabelText('Order Date: hasta') as HTMLInputElement;
  expect([from.min, from.max, to.min, to.max]).toEqual(['2020-01-05', '2020-03-01', '2020-01-05', '2020-03-01']);
  fireEvent.change(from, { target: { value: '2020-02-01' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']], ['Order Date', 'between', ['2020-02-01', '2020-03-01']]]);
});

test('a control that declares a single value keeps one choice', () => {
  mount(payload('Order Date', ['2020-01-05', '2020-03-01'], null, 'single'));
  expect(screen.getAllByRole('combobox')).toHaveLength(1);
  expect(screen.queryByLabelText('Order Date: hasta')).toBeNull();
});

const column = (name: string, entity = 'orders') => ({ entity, kind: 'field_ref', name });

const on = (name: string, op: string, ...values: unknown[]) => ({ expression: column(name), op, values });

function dashboard(field: string, options: (number | string)[], targets: Record<string, unknown[] | { from: string; filters: unknown[] }>,
  { selection_mode, ruleValues }: { selection_mode?: SelectionMode; ruleValues?: unknown[] } = {}): RuntimePayload {
  const slicer: VisualSpec = { data_roles: { filter_target: `field:${field}` }, kind: 'slicer', name: 'slicer', page: 'Main', title: field, selection_mode,
    query: { from_datasource: 'orders', select: [{ alias: field, expression: column(field) }] } };
  const visuals = Object.entries(targets).map(([name, spec]): VisualSpec => {
    const { from, filters } = Array.isArray(spec) ? { filters: spec, from: 'orders' } : spec;
    return { data_roles: { value: 'measure:Total' }, kind: 'card', name, page: 'Main', title: name,
      query: { filters, from_datasource: from, select: [{ alias: 'Total', expression: column('Total', from) }] } };
  });
  return {
    plan: {
      interactions: ruleValues && visuals.map(({ name }) => ({ kind: 'filter', name, source: 'slicer', target: name, values: ruleValues })),
      schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [slicer, ...visuals],
    },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
      slicer: { [`field:${field}`]: options }, ...Object.fromEntries(visuals.map(({ name }) => [name, { 'measure:Total': 1 }])),
    } },
  };
}

const region = on('Region', 'eq', 'West');

test.each([
  ['not_in', ['A', 'B'], '≠ A, B'],
  ['ne', ['A'], '≠ A'],
  ['gt', [5], '> 5'],
  ['gte', [5], '≥ 5'],
  ['lt', [5], '< 5'],
  ['lte', [5], '≤ 5'],
  ['between', [2, 8], '2 – 8'],
  ['relative_date', ['last', 3, 'month', false], 'Últimos 3 meses'],
])('a saved %s selection is named and can be cleared', async (op, values, label) => {
  const { last } = mount(dashboard('Code', ['A', 'B', 'C'], { target: [region, on('Code', op, ...values)] }));
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  expect(slicer.selectedOptions[0].text).toBe(label);
  expect(screen.getByRole('status').textContent).toContain('Filtros 1');
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']]]);
  expect([...slicer.options].map(({ text }) => text)).toEqual(['Todos', 'A', 'B', 'C']);
});

test('a saved exclusion can be replaced by one value', async () => {
  const { last } = mount(dashboard('Code', ['A', 'B', 'C'], { target: [on('Code', 'not_in', 'A', 'B'), region] }));
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'C' } });
  await expect(last(1)).resolves.toEqual([['Code', 'eq', ['C']], ['Region', 'eq', ['West']]]);
});

const days = ['2020-01-05', '2020-02-10', '2020-03-01'];
const bounds = (title: string) => [screen.getByLabelText(`${title}: desde`), screen.getByLabelText(`${title}: hasta`)] as HTMLInputElement[];

test.each([
  ['between', [on('Day', 'between', '2019-01-01', '2020-02-10')], ['2019-01-01', '2020-02-10']],
  ['gte and lte', [on('Day', 'lte', '2020-02-10'), on('Day', 'gte', '2019-01-01')], ['2019-01-01', '2020-02-10']],
  ['gte', [on('Day', 'gte', '2020-02-10')], ['2020-02-10', '']],
  ['lte', [on('Day', 'lte', '2020-02-10')], ['', '2020-02-10']],
])('a date range slicer shows saved %s bounds and replaces them', async (_name, saved, shown) => {
  const { last } = mount(dashboard('Day', days, { target: [region, ...saved] }, { selection_mode: 'range' }));
  expect(bounds('Day').map(({ value }) => value)).toEqual(shown);
  fireEvent.change(bounds('Day')[1], { target: { value: '2020-03-01' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']], ['Day', 'between', [shown[0] || '2020-01-05', '2020-03-01']]]);
});

test.each([
  ['relative_date', on('Day', 'relative_date', 'this', 1, 'calendar_year', true), 'Este año calendario'],
  ['gt', on('Day', 'gt', '2020-01-05'), '> 2020-01-05'],
  ['in', on('Day', 'in', '2020-01-05', '2020-03-01'), '2020-01-05, 2020-03-01'],
])('a date control names a saved %s selection it cannot draw and clears it', async (_op, saved, label) => {
  const { last } = mount(dashboard('Day', days, { target: [region, saved] }, { selection_mode: 'range' }));
  expect(bounds('Day').map(({ value }) => value)).toEqual(['', '']);
  fireEvent.click(screen.getByRole('button', { name: `Quitar filtro: ${label}` }));
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']]]);
  expect(screen.queryByRole('button', { name: `Quitar filtro: ${label}` })).toBeNull();
});

test('a saved value outside the offered ones stays visible so it can be cleared', async () => {
  const { last } = mount(dashboard('Code', ['A', 'B'], { target: [on('Code', 'eq', 'Z')] }));
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  expect(slicer.selectedOptions[0].text).toBe('Z');
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(1)).resolves.toEqual([]);
});

test('a filter that a visual keeps for itself on the slicer field survives', async () => {
  const { last, sent } = mount(dashboard('Code', ['A', 'B', 'C'], {
    first: [on('Code', 'ne', 'C'), on('Code', 'eq', 'A')],
    second: [on('Code', 'eq', 'A')],
  }));
  fireEvent.change(screen.getByRole('combobox'), { target: { value: '' } });
  await expect(last(2)).resolves.toEqual([]);
  expect(sent[0].map(({ expression, op, values }) => [expression.name, op, values])).toEqual([['Code', 'ne', ['C']]]);
});

test('a list with several choices filters by all of them and by one when one is left', async () => {
  const data = dashboard('Code', ['A', 'B', 'C'], { target: [region] }, { selection_mode: 'multi' });
  const [slicer, ...others] = data.plan.visuals;
  const { last } = mount({ ...data, plan: { ...data.plan, visuals: [{ ...slicer, slicer_style: 'list' }, ...others] } });
  const box = (name: string) => screen.getByRole<HTMLInputElement>('checkbox', { name });
  fireEvent.click(box('A'));
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']], ['Code', 'eq', ['A']]]);
  fireEvent.click(box('C'));
  await expect(last(2)).resolves.toEqual([['Region', 'eq', ['West']], ['Code', 'in', ['A', 'C']]]);
  expect(['A', 'B', 'C'].map((name) => box(name).checked)).toEqual([true, false, true]);
  fireEvent.click(box('Todos'));
  await expect(last(3)).resolves.toEqual([['Region', 'eq', ['West']]]);
});

test('a visual on an unrelated table does not hide the saved selection, a related one does', () => {
  mount(dashboard('Code', ['A', 'B'], { sales: [on('Code', 'eq', 'A')], targets: { filters: [], from: 'budget' } }));
  expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('A');
  cleanup();
  mount(dashboard('Code', ['A', 'B'], { sales: [on('Code', 'eq', 'A')], returns: [] }));
  expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
});

test('declared rule values pick the saved selection and reject other filters', () => {
  mount(dashboard('Code', ['A', 'B'], { target: [on('Code', 'ne', 'B'), on('Code', 'eq', 'A')] }, { ruleValues: ['A'] }));
  expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('A');
  cleanup();
  mount(dashboard('Code', ['A', 'B'], { target: [on('Code', 'eq', 'B')] }, { ruleValues: ['A'] }));
  expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('');
});

test('a bookmark brings back a saved selection with its own label', async () => {
  const { last } = mount(dashboard('Code', ['A', 'B', 'C'], { target: [region, on('Code', 'not_in', 'A', 'B')] }));
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Saved view' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']]]);
  fireEvent.click(screen.getByRole('option', { name: /Saved view/ }));
  await expect(last(2)).resolves.toEqual([['Region', 'eq', ['West']], ['Code', 'not_in', ['A', 'B']]]);
  expect(slicer.selectedOptions[0].text).toBe('≠ A, B');
});
