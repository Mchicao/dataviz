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
  ['relative_date', ['periods', 0, 'day', 0], 'Hoy'],
  ['relative_date', ['periods', -6, 'day', 0], 'Últimos 7 días'],
  ['relative_date', ['periods', 0, 'day', 2], 'Próximos 3 días'],
  ['relative_date', ['periods', -2, 'calendar_quarter', -1], 'Últimos 2 trimestres calendario'],
  ['relative_date', ['periods', 1, 'calendar_week_monday', 1], 'Próxima semana de lunes a domingo'],
  ['relative_date', ['periods', -2, 'calendar_month', 1], 'meses calendario -2 a +1'],
  ['relative_date', ['periods', -2, 'calendar_year', -2], 'año calendario -2'],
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

test('a stale bookmark restores only applicable values and targets with one notice', async () => {
  const data = payload('Category', ['A', 'B'], null);
  const bookmarks = [{
    id: 'mixed', name: 'Mixed', target_page_id: 'Main', parameter_states: { Legacy: 1 },
    navigator_selections: { nav_internal: 'x' },
    active_filters: {
      slicer: { filter_id: 'slicer', is_interactive_slicer: true, target_field: 'Category', operator: 'in', values: ['A', 'Obsolete', 42], target_visual_ids: ['target', 'removed'] },
      old: { filter_id: 'old', target_field: 'Vanished', operator: 'equals', values: ['x'] },
    },
  }];
  const { sent } = mount({ ...data, plan: { ...data.plan, bookmarks } });
  fireEvent.click(await screen.findByRole('button', { name: 'Marcadores personales' }));
  fireEvent.click(await screen.findByRole('option', { name: /Mixed/ }));
  const notice = screen.getByText(/Obsolete/, { selector: '.dv-report-notice span' });
  for (const name of ['Category', '42', 'un parámetro', 'un visual', 'un filtro', 'un navegador']) {expect(notice.textContent).toContain(name);}
  for (const id of ['Legacy', 'removed', 'Vanished', 'nav_internal', 'slicer']) {expect(notice.textContent).not.toContain(id);}
  await waitFor(() => expect(sent.at(-1)?.map(({ values }) => values)).toEqual([['West'], ['A']]));
});

test('a deleted bookmark page cannot redirect its filters to the current page', async () => {
  const data = payload('Category', ['A', 'B'], null);
  const bookmarks = [{ id: 'missing', name: 'Lost page', target_page_id: 'ReportSection2', active_filters: {
    old: { filter_id: 'old', scope: 'page', target_field: 'Category', operator: 'equals', values: ['B'] },
    implicit: { filter_id: 'implicit', target_field: 'Category', operator: 'equals', values: ['B'] },
  } }];
  const metadata = { page_titles: { ReportSection2: 'Ventas anteriores' } };
  const { sent } = mount({ ...data, plan: { ...data.plan, bookmarks, metadata } });
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'A' } });
  await waitFor(() => expect(sent).toHaveLength(1));
  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.click(await screen.findByRole('option', { name: /Lost page/ }));
  expect(document.querySelector('.dv-report-notice span')?.textContent).toContain('Ventas anteriores');
  await waitFor(() => expect(sent).toHaveLength(2));
  expect(sent[1].map(({ values }) => values)).toEqual([['West'], ['A']]);
  expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('A');
});

test('a limited list of slicer options cannot disprove a bookmark value', async () => {
  const data = payload('Category', ['A'], null);
  const bookmarks = [{ id: 'limited', name: 'Limited', target_page_id: 'Main', active_filters: {
    slicer: { filter_id: 'slicer', is_interactive_slicer: true, target_field: 'Category', operator: 'equals', values: ['B'], target_visual_ids: ['target'] },
  } }];
  const { sent } = mount({ plan: { ...data.plan, bookmarks }, results: { ...data.results, row_limited: ['slicer'] } });
  fireEvent.click(await screen.findByRole('button', { name: 'Marcadores personales' }));
  fireEvent.click(await screen.findByRole('option', { name: /Limited/ }));
  await waitFor(() => expect(sent.at(-1)?.map(({ values }) => values)).toEqual([['West'], ['B']]));
  expect(document.querySelector('.dv-report-notice')).toBeNull();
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

test.each([
  ['every visual', { resets_data: true }, true],
  ['the slicer', { reset_visuals: ['slicer'], resets_data: true }, true],
  ['another visual', { reset_visuals: ['target'], resets_data: true }, false],
  ['no data', {}, false],
])('a bookmark that covers %s decides whether the saved default returns', async (_name, parameters, returns) => {
  const data = payload('Order Date (year)', [2019, 2020, 2021], [2020]);
  const button: VisualSpec = { geometry: { height: 40, width: 100, x: 0, y: 0 }, kind: 'custom_visual', name: 'reset', page: 'Main', title: 'Reset' };
  const navigations = [{ action_id: 'reset', kind: 'bookmark', parameters, target_page_id: 'Main', trigger_source_id: 'reset' }];
  const { last, sent } = mount({ ...data, plan: { ...data.plan, metadata: { interaction_ir: { pages: [{ navigations, page_id: 'Main' }] }, origin: 'power_bi' }, visuals: [...data.plan.visuals, button] } });
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  const press = () => fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
  press();
  expect(sent).toHaveLength(0);
  fireEvent.change(slicer, { target: { value: [...slicer.options].find(({ text }) => text === '2021')!.value } });
  await expect(last(1)).resolves.toContainEqual(['Order Date (year)', 'eq', [2021]]);
  press();
  expect(slicer.selectedOptions[0].text).toBe(returns ? '2020' : '2021');
  if (returns) {await expect(last(2)).resolves.toEqual([['Region', 'eq', ['West']], ['Order Date (year)', 'eq', [2020]]]);}
  press();
  expect(sent).toHaveLength(returns ? 2 : 1);
});

const YEAR = 'Order Date (year)';

function savingReport(extra: Record<string, unknown> = {}): RuntimePayload {
  const data = payload(YEAR, [2019, 2020, 2021], [2020]);
  const button = (name: string): VisualSpec => ({ geometry: { height: 40, width: 100, x: 0, y: 0 }, kind: 'custom_visual', name, page: 'Main', title: name });
  const covered = { reset_visuals: ['slicer', 'target'], resets_data: true };
  const active_filters = [
    { filter_id: 'slicer', is_interactive_slicer: true, name: YEAR, operator: 'in', scope: 'page', target_field: `orders.${YEAR}`, target_visual_ids: ['target'], values: [2021] },
    { filter_id: 'bookmark:target:0', is_interactive_slicer: false, name: 'Rank', operator: 'greater_than', scope: 'visual', target_field: 'orders.Rank', target_visual_ids: ['target'], values: [3] },
  ];
  const navigations = [
    { kind: 'bookmark', parameters: { ...covered, active_filters, replaced: ['slicer'], ...extra }, target_page_id: null, trigger_source_id: 'Save' },
    { kind: 'bookmark', parameters: covered, target_page_id: null, trigger_source_id: 'Reset' },
    { kind: 'bookmark', target_page_id: null, trigger_source_id: 'Held', withheld: 'row_security' },
  ];
  return { ...data, plan: { ...data.plan, metadata: { interaction_ir: { pages: [{ navigations, page_id: 'Main' }] }, origin: 'power_bi' }, visuals: [...data.plan.visuals, button('Save'), button('Reset'), button('Held')] } };
}

test('a bookmark applies the values it saved once and another one brings the published ones back', async () => {
  const { last, sent } = mount(savingReport());
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  const press = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
  const saved = [['Region', 'eq', ['West']], [YEAR, 'in', [2021]], ['Rank', 'gt', [3]]];
  press('Save');
  expect(slicer.selectedOptions[0].text).toBe('2021');
  await expect(last(1)).resolves.toEqual(saved);
  press('Save');
  expect(sent).toHaveLength(1);
  press('Reset');
  expect(slicer.selectedOptions[0].text).toBe('2020');
  await expect(last(2)).resolves.toEqual([['Region', 'eq', ['West']], [YEAR, 'eq', [2020]]]);
  press('Save');
  await expect(last(3)).resolves.toEqual(saved);
  fireEvent.change(slicer, { target: { value: [...slicer.options].find(({ text }) => text === '2019')!.value } });
  await expect(last(4)).resolves.toEqual([['Region', 'eq', ['West']], [YEAR, 'eq', [2019]], ['Rank', 'gt', [3]]]);
});

test('a bookmark sorts only the visual it saved and another one brings the published order back', async () => {
  const measure = { kind: 'measure_ref', name: 'Total' };
  const published = [{ direction: 'asc', expression: { kind: 'field_ref', name: 'Region' } }];
  const saved = [{ direction: 'desc', expression: measure }];
  const data = savingReport({ active_filters: undefined, active_sorts: [{ sort_by: saved, visual_id: 'target' }], replaced: undefined });
  Object.assign(data.plan.visuals[1].query!, { sort_by: published });
  const sorts: unknown[] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: { sort_by?: unknown }[] };
    sorts.push(queries.map(({ sort_by: sort }) => sort));
    return { json: async () => ({ results: queries.map(() => ({ dataset: { rows: [{ Total: 2 }] }, status: 200 })) }), ok: true, status: 200, statusText: '' };
  });
  render(<App initialPayload={data} fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  const press = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
  press('Save');
  await waitFor(() => expect(sorts).toEqual([[saved]]));
  press('Save');
  expect(sorts).toHaveLength(1);
  press('Reset');
  await waitFor(() => expect(sorts).toEqual([[saved], [published]]));
});

test('a bookmark that sorts a visual the report no longer has is off', () => {
  mount(savingReport({ active_sorts: [{ sort_by: [], visual_id: 'gone' }] }));
  expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(true);
});

test('a bookmark that opens another page applies its values there once', async () => {
  const data = savingReport();
  const [slicer, target, save] = data.plan.visuals;
  const [navigation] = (data.plan.metadata as { interaction_ir: { pages: { navigations: object[] }[] } }).interaction_ir.pages[0].navigations;
  const metadata = { interaction_ir: { pages: [{ navigations: [{ ...navigation, target_page_id: 'Main' }], page_id: 'Start' }] }, origin: 'power_bi' };
  const { last, sent } = mount({ ...data, plan: { ...data.plan, metadata, visuals: [{ ...save, page: 'Start' }, slicer, target] } });
  expect(screen.queryByRole('combobox')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect((screen.getByRole('combobox') as HTMLSelectElement).selectedOptions[0].text).toBe('2021');
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']], [YEAR, 'in', [2021]], ['Rank', 'gt', [3]]]);
  expect(sent).toHaveLength(1);
});

test('a personal bookmark keeps the values a report bookmark applied', async () => {
  const { last } = mount(savingReport());
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await last(1);
  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Mine' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
  fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
  await last(2);
  fireEvent.click(screen.getByRole('option', { name: /Mine/ }));
  await expect(last(3)).resolves.toEqual([['Region', 'eq', ['West']], [YEAR, 'in', [2021]], ['Rank', 'gt', [3]]]);
  expect(document.querySelector('.dv-report-notice')).toBeNull();
});

test.each([
  ['a published choice it cannot replace', { replaced: ['slicer', 'other'] }],
  ['a slicer that is gone', { active_filters: [{ filter_id: 'gone', is_interactive_slicer: true, operator: 'in', scope: 'page', target_field: 'orders.Region', values: ['East'] }] }],
  ['a field it cannot address', { active_filters: [{ filter_id: 'slicer', is_interactive_slicer: true, operator: 'in', scope: 'page', target_field: 'orders.a.b', values: ['East'] }] }],
])('a bookmark with %s is off and changes nothing', (_name, extra) => {
  const { sent } = mount(savingReport(extra));
  for (const name of ['Save', 'Held']) {
    const button = screen.getByRole('button', { name }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(button.title).toBe('No disponible en este informe');
    fireEvent.click(button);
  }
  expect((screen.getByRole('button', { name: 'Reset' }) as HTMLButtonElement).disabled).toBe(false);
  expect(sent).toHaveLength(0);
});

test('a clear button empties every slicer and an apply button says why it is off', async () => {
  const data = payload('Order Date (year)', [2019, 2020, 2021], [2020]);
  const button = (name: string, title: string): VisualSpec => ({ geometry: { height: 40, width: 100, x: 0, y: 0 }, kind: 'custom_visual', name, page: 'Main', title });
  const navigations = ['clear', 'apply'].map((name) => ({ action_id: name, kind: `${name}_filters`, target_page_id: null, trigger_source_id: name }));
  const visuals = [...data.plan.visuals, button('clear', 'Clear'), button('apply', 'Apply')];
  const { last, sent } = mount({ ...data, plan: { ...data.plan, metadata: { interaction_ir: { pages: [{ navigations, page_id: 'Main' }] }, origin: 'power_bi' }, visuals } });
  const slicer = screen.getByRole('combobox') as HTMLSelectElement;
  const clear = screen.getByRole('button', { name: 'Clear' });
  fireEvent.click(clear);
  await expect(last(1)).resolves.toEqual([['Region', 'eq', ['West']]]);
  expect(slicer.value).toBe('');
  fireEvent.change(slicer, { target: { value: [...slicer.options].find(({ text }) => text === '2021')!.value } });
  await expect(last(2)).resolves.toContainEqual(['Order Date (year)', 'eq', [2021]]);
  fireEvent.click(clear);
  await expect(last(3)).resolves.toEqual([['Region', 'eq', ['West']]]);
  const apply = screen.getByRole('button', { name: 'Apply' }) as HTMLButtonElement;
  expect(apply.disabled).toBe(true);
  expect(apply.title).toBe('Las segmentaciones ya se aplican al elegir un valor');
  expect(sent).toHaveLength(3);
});
