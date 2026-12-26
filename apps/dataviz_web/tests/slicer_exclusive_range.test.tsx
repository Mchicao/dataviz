import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, test, vi } from 'vitest';
import { App } from '../src/app';
import type { RuntimePayload } from '../src/app';
import { slicerDefaults } from '../src/interactions/slicerDefaults';
import type { RuntimeFetch } from '../src/runtime/client';
import type { SelectionMode, VisualSpec } from '../src/runtime/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

const column = (name: string) => ({ entity: 'orders', kind: 'field_ref', name });
const on = (name: string, op: string, value: unknown) => ({ expression: column(name), op, values: [value] });
const region = on('Region', 'eq', 'West');
const saved = [on('Day', 'gte', '2024-03-01'), on('Day', 'lt', '2024-05-01')];
const days = ['2024-02-10', '2024-03-05', '2024-04-30', '2024-05-01'];
const times = ['2024-03-05T09:00:00', '2024-04-30T18:00:00'];

function payload(filters: unknown[], options: (number | string)[] = days, selection_mode?: SelectionMode): RuntimePayload {
  const query = { from_datasource: 'orders', select: [{ alias: 'Day', expression: column('Day') }] };
  const slicer: VisualSpec = { data_roles: { filter_target: 'field:Day' }, kind: 'slicer', name: 'slicer', page: 'Main', query, selection_mode, title: 'Day' };
  const target: VisualSpec = { data_roles: { value: 'measure:Total' }, kind: 'card', name: 'target', page: 'Main', title: 'target',
    query: { filters, from_datasource: 'orders', select: [{ alias: 'Total', expression: column('Total') }] } };
  return {
    plan: { interactions: [{ data_role: 'field:Day', kind: 'filter', name: 'rule', source: 'slicer', target: 'target', values: [] }],
      schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [slicer, target] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { slicer: { 'field:Day': options }, target: { 'measure:Total': 1 } } },
  };
}

function mount(data: RuntimePayload) {
  const sent: unknown[][] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const { queries } = JSON.parse(String(init.body)) as { queries: { filters: { expression: { name: string }; op: string; values: unknown[] }[] }[] };
    sent.push(...queries.map(({ filters }) => filters.map(({ expression, op, values }) => [expression.name, op, ...values])));
    return { json: async () => ({ results: queries.map(() => ({ dataset: { rows: [{ Total: 2 }] }, status: 200 })) }), ok: true, status: 200, statusText: '' };
  });
  render(<App initialPayload={data} fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  return async (count: number) => {
    await waitFor(() => expect(sent).toHaveLength(count));
    return sent[count - 1];
  };
}

const bound = (name: string) => screen.getByLabelText<HTMLInputElement>(`Day: ${name}`);
const clearButton = () => screen.getByRole('button', { name: /^Quitar filtro/ });

test('a date range control shows the last included day and replaces both saved bounds', async () => {
  const last = mount(payload([region, ...saved], days, 'range'));
  expect([bound('desde').value, bound('hasta').value]).toEqual(['2024-03-01', '2024-04-30']);
  expect(screen.getByRole('status').textContent).toContain('Day: 2024-03-01 – 2024-04-30');
  fireEvent.change(bound('desde'), { target: { value: '2024-04-01' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', 'West'], ['Day', 'between', '2024-04-01', '2024-04-30']]);
});

test('a list control names the saved days, replaces them and clears them', async () => {
  const last = mount(payload([region, ...saved], times));
  const slicer = screen.getByRole<HTMLSelectElement>('combobox');
  expect(slicer.selectedOptions[0].text).toBe('2024-03-01 – 2024-04-30');
  fireEvent.change(slicer, { target: { value: times[1] } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', 'West'], ['Day', 'eq', times[1]]]);
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(2)).resolves.toEqual([['Region', 'eq', 'West']]);
});

test('restoring the saved selection sends its exclusive end again', async () => {
  const last = mount(payload([region, ...saved], times));
  const slicer = screen.getByRole<HTMLSelectElement>('combobox');
  fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
  fireEvent.change(await screen.findByLabelText('Nombre del marcador nuevo'), { target: { value: 'Saved view' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
  fireEvent.change(slicer, { target: { value: '' } });
  await expect(last(1)).resolves.toEqual([['Region', 'eq', 'West']]);
  fireEvent.click(screen.getByRole('option', { name: /Saved view/ }));
  await expect(last(2)).resolves.toEqual([['Region', 'eq', 'West'], ['Day', 'gte', '2024-03-01'], ['Day', 'lt', '2024-05-01']]);
});

test.each([
  ['one day', '2024-04-30', '2024-05-01', ['2024-04-30', '2024-04-30']],
  ['a leap day', '2024-02-01', '2024-03-01', ['2024-02-01', '2024-02-29']],
  ['a year', '2023-01-01T00:00:00', '2024-01-01T00:00:00', ['2023-01-01T00:00:00', '2023-12-31']],
])('%s is read as whole days', (_name, low, end, values) => {
  const [entry] = slicerDefaults(payload([on('Day', 'lt', end), on('Day', 'gte', low)]).plan);
  expect(entry).toMatchObject({ operator: 'between', values });
});

test.each([
  ['numbers', 5, 10],
  ['a time inside the day', '2024-04-01', '2024-04-30T18:00:00'],
  ['an empty window', '2024-05-01', '2024-05-01'],
])('%s are not turned into an inclusive day range', (_name, low, end) => {
  expect(slicerDefaults(payload([on('Day', 'gte', low), on('Day', 'lt', end)]).plan)).toEqual([]);
});
