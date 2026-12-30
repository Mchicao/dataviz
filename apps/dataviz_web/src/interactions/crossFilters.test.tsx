import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { App, interactionIRFromPlan } from '../app';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import { InteractionEngine } from './engine';
import { otherMarkFields } from './markActions';
import { hasInteractionsOff, slicerDefaults } from './slicerDefaults';
import type { RuntimeFetch, RuntimePayload } from '../runtime/client';
import type { InterpretedVisual, VisualSpec } from '../runtime/types';

afterEach(cleanup);

interface SentFilter { expression: { entity?: string; name: string }; op: string; values: unknown[] }

const column = (name: string, entity = '') => ({ entity, kind: 'field_ref', name });
const rule = (kind: string, source: string, target: string) => ({ kind, name: `${kind}:${source}:${target}`, source, target });
const card = (name: string, filters: unknown[] = []): VisualSpec => ({
  data_roles: { value: 'measure:Total' }, kind: 'card', name, page: 'Main', title: name,
  query: { filters, from_datasource: 'orders', select: [{ alias: 'Total', expression: column('Total') }] },
});
const slicer: VisualSpec = {
  data_roles: { filter_target: 'field:Region' }, kind: 'slicer', name: 'slicer', page: 'Main', title: 'Region',
  query: { from_datasource: 'orders', select: [{ alias: 'Region', expression: column('Region') }] },
};
const table = (entity = ''): VisualSpec => ({
  data_roles: { row: 'field:Region', row_2: 'field:Category', value: 'measure:Total' }, kind: 'table', name: 'marks', page: 'Main', title: 'Marks',
  query: {
    from_datasource: 'orders', group_by: [column('Region', entity), column('Category', entity)],
    select: ['Region', 'Category', 'Total'].map((name) => ({ alias: name, expression: column(name, entity) })),
  },
});
const plan = (visuals: VisualSpec[], extra: Partial<RuntimePayload['plan']> = {}): RuntimePayload['plan'] => ({ schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals, ...extra });
const declared = (behavior: string, targets: string[]) => ({
  interaction_ir: { pages: [{ cross_filters: [{ behavior, rule_id: 'r', source_visual_id: 'slicer', target_visual_ids: targets }], page_id: 'Main' }] },
});

function mount(renderPlan: RuntimePayload['plan']) {
  const sent: SentFilter[][] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: { filters: SentFilter[] }[] };
    sent.push(...queries.map(({ filters }) => filters));
    return Response.json({ results: queries.map(() => ({ dataset: { rows: [{ Total: 2 }] }, status: 200 })) });
  });
  const initialPayload: RuntimePayload = {
    plan: renderPlan,
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
      marks: { 'field:Category': ['Furniture', 'Technology'], 'field:Region': ['East', 'East'], 'measure:Total': [1, 2] },
      slicer: { 'field:Region': ['East', 'West'] },
      target: { 'measure:Total': 1 },
    } },
  };
  render(<App fetchImpl={fetchImpl} initialPayload={initialPayload} versionId="v1" />);
  return { fetchImpl, sent };
}

const shown = (filters: SentFilter[]) => filters.map(({ expression, values }) => [expression.entity, expression.name, values])
  .sort((left, right) => String(left[1]).localeCompare(String(right[1])));

test.each([['highlight', 'filter'], ['filter', 'highlight']])('a %s action listed before a %s action keeps the filter', (first, second) => {
  const engine = new InteractionEngine(interactionIRFromPlan(plan([table(), card('target'), card('other')], {
    interactions: [rule(first, 'marks', 'target'), rule(second, 'marks', 'target'), rule('highlight', 'marks', 'other')],
  })));
  engine.select('marks', 'Region', 'East');
  expect(engine.generateAllowlistedQueries('target')).toEqual([{ field: 'Region', operator: 'in', source: 'cross_filter', values: ['East'] }]);
  expect(engine.generateAllowlistedQueries('other')).toEqual([]);
});

test('a clicked mark filters by every field it groups by and a second click clears them all', async () => {
  const { sent } = mount(plan([table(), card('target')], { interactions: [rule('filter', 'marks', 'target')] }));
  const [furniture, technology] = screen.getAllByText('East');
  fireEvent.click(furniture);
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(shown(sent[0])).toEqual([[undefined, 'Category', ['Furniture']], [undefined, 'Region', ['East']]]);
  fireEvent.click(technology);
  await waitFor(() => expect(sent).toHaveLength(2));
  expect(shown(sent[1])).toEqual([[undefined, 'Category', ['Technology']], [undefined, 'Region', ['East']]]);
  fireEvent.click(technology);
  await waitFor(() => expect(sent).toHaveLength(3));
  expect(sent[2]).toEqual([]);
});

test('a Power BI mark names the table of each field and round-trips through a bookmark', async () => {
  const sent: SentFilter[][] = [];
  const savedStates: Record<string, unknown>[] = [];
  let savedBookmark: Record<string, unknown> | null = null;
  const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
    if (String(url).endsWith('/bookmarks') && init.method === 'POST') {
      const body = JSON.parse(String(init.body)) as { name: string; state: Record<string, unknown> };
      savedStates.push(body.state);
      savedBookmark = {
        created_at: '2026-12-27T00:00:00Z',
        description: null,
        id: `bm_${String(savedStates.length).padStart(32, '0')}`,
        is_owner: true,
        name: body.name,
        owner_principal_id: 'alice',
        project_id: 'proj-1',
        shared_with: [],
        state: body.state,
        updated_at: '2026-12-27T00:00:00Z',
        values_withheld: false,
        version_id: 'v1',
        visibility: 'private',
      };
      return Response.json(savedBookmark, { status: 201 });
    }
    if (String(url).includes('/bookmarks')) {
      return Response.json({ items: savedBookmark ? [savedBookmark] : [] });
    }
    const { queries } = JSON.parse(String(init.body)) as { queries: { filters: SentFilter[] }[] };
    sent.push(...queries.map(({ filters }) => filters));
    return Response.json({ results: queries.map(() => ({ dataset: { rows: [{ Total: 2 }] }, status: 200 })) });
  });
  render(<App fetchImpl={fetchImpl} remoteBookmarks versionId="v1" initialPayload={{
    plan: plan([table('Stores'), card('target')], {
      interactions: [rule('filter', 'marks', 'target')], metadata: { origin: 'power_bi' },
    }),
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
      marks: { 'field:Category': ['Furniture', 'Technology'], 'field:Region': ['East', 'East'], 'measure:Total': [1, 2] },
      target: { 'measure:Total': 1 },
    } },
  }} />);

  fireEvent.click(screen.getAllByText('East')[0]);
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(shown(sent[0])).toEqual([['Stores', 'Category', ['Furniture']], ['Stores', 'Region', ['East']]]);

  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Stores East' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
  await waitFor(() => expect(savedStates).toHaveLength(1));
  expect(savedStates[0].active_selections).toMatchObject({
    marks: { target_entity: 'Stores', target_field: 'Region', selected_values: ['East'] },
    'marks::field:1': { target_entity: 'Stores', target_field: 'Category', selected_values: ['Furniture'] },
  });

  fireEvent.click(screen.getAllByText('East')[0]);
  await waitFor(() => expect(sent).toHaveLength(2));
  expect(sent[1]).toEqual([]);

  fireEvent.change(screen.getByLabelText('Nombre del marcador nuevo'), { target: { value: 'Cleared' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
  await waitFor(() => expect(savedStates).toHaveLength(2));
  expect(savedStates[1].active_selections).toEqual({});

  fireEvent.click(await screen.findByRole('option', { name: /Stores East/i }));
  await waitFor(() => expect(sent.length).toBeGreaterThanOrEqual(3));
  expect(shown(sent.at(-1)!)).toEqual([['Stores', 'Category', ['Furniture']], ['Stores', 'Region', ['East']]]);
});

test('only grouped plain fields of an identified row join the clicked field', () => {
  const visual = { kind: 'table', name: 'marks', roles: {
    row: { data: ['East', 'East'], ref: 'field:Region' }, row_2: { data: [null, 'Chairs'], ref: 'field:Category' },
    row_3: { data: [2020, 2021], ref: 'field:Day (year)' }, value: { data: [1.5, 2], ref: 'field:Price' },
  } } as unknown as InterpretedVisual;
  const year = { children: [column('Day')], kind: 'func', name: 'year' };
  const query = {
    group_by: [column('Region'), column('Category'), year],
    select: [...['Region', 'Category', 'Price'].map((name) => ({ alias: name, expression: column(name) })), { alias: 'Day (year)', expression: year }],
  };
  const names = (rowIndex?: number) => otherMarkFields(visual, query, { fieldRef: 'field:Region', rowIndex, value: 'East' })
    .map(({ name, value }) => [name, value]);
  expect(names(0)).toEqual([['Category', null]]);
  expect(names(1)).toEqual([['Category', 'Chairs']]);
  expect(names()).toEqual([]);
});

test.each([
  ['none', 0], ['highlight', 0], ['filter', 1],
] as const)('a slicer without targets whose only rule is %s adds %i filters', (behavior, count) => {
  const engine = new InteractionEngine({
    pages: [{ cross_filters: [{ behavior, rule_id: 'r', source_visual_id: 'slicer', target_visual_ids: ['target'] }], page_id: 'Main' }],
    schema_version: '1.1.0',
  });
  const filter = { is_interactive_slicer: true, operator: 'equals' as const, target_field: 'Region', target_visual_ids: [], values: ['East'] };
  engine.applyFilter({ ...filter, filter_id: 'slicer' });
  expect(engine.generateAllowlistedQueries('target')).toHaveLength(count);
  engine.applyFilter({ ...filter, filter_id: 'slicer::1' });
  expect(engine.generateAllowlistedQueries('target')).toHaveLength(count * 2);
  engine.applyFilter({ ...filter, filter_id: 'unknown' });
  expect(engine.generateAllowlistedQueries('target')).toHaveLength(count * 2 + 1);
});

test('a slicer with every interaction off queries nothing, one without rules filters the page', async () => {
  const off = mount(plan([slicer, card('target')], { metadata: declared('none', ['target']) }));
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'East' } });
  await waitFor(() => expect(screen.getByRole<HTMLSelectElement>('combobox').value).toBe('East'));
  expect(off.fetchImpl).not.toHaveBeenCalled();
  cleanup();
  const free = mount(plan([slicer, card('target')]));
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'East' } });
  await waitFor(() => expect(free.sent).toHaveLength(1));
  expect(shown(free.sent[0])).toEqual([[undefined, 'Region', ['East']]]);
});

test('a slicer that only highlights does not adopt the filters of its page', () => {
  const visuals = [slicer, card('target', [{ expression: column('Region'), op: 'eq', values: ['East'] }])];
  expect(slicerDefaults(plan(visuals))).toHaveLength(1);
  const highlighting = plan(visuals, { interactions: [rule('highlight', 'slicer', 'target')] });
  expect(hasInteractionsOff(highlighting, slicer)).toBe(true);
  expect(slicerDefaults(highlighting)).toEqual([]);
});

test('clicking a cross-filtering bar highlights the clicked mark, including qualified Power BI roles, and clears on second click', async () => {
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: unknown[] };
    return Response.json({ results: queries.map(() => ({ dataset: { rows: [{ Total: 5 }] }, status: 200 })) });
  });
  const bar: VisualSpec = {
    data_roles: { category: 'field:Stores.Region', value: 'measure:Total' },
    kind: 'bar',
    name: 'region_bar',
    page: 'Main',
    title: 'By Region',
    query: {
      from_datasource: 'orders',
      select: [
        { alias: 'Stores.Region', expression: column('Region', 'Stores') },
        { alias: 'Total', expression: column('Total') },
      ],
    },
  };
  const { container } = render(<App fetchImpl={fetchImpl} versionId="v1" initialPayload={{
    plan: plan([bar, card('target')], {
      interactions: [rule('filter', 'region_bar', 'target')],
      metadata: { origin: 'power_bi' },
    }),
    results: {
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: {
        region_bar: { 'field:Stores.Region': ['East', 'West'], 'measure:Total': [10, 20] },
        target: { 'measure:Total': 30 },
      },
    },
  }} />);

  const opacities = () => [...container.querySelectorAll('rect.dv-bar')].map((rect) => rect.getAttribute('opacity'));
  expect(opacities()).toEqual([null, null]);

  fireEvent.click(screen.getByRole('button', { name: 'Seleccionar East' }));
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledOnce());
  expect(opacities()).toEqual([null, '0.3']);

  fireEvent.click(screen.getByRole('button', { name: 'Seleccionar East' }));
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2));
  expect(opacities()).toEqual([null, null]);
});
