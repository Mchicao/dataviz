import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { refreshVisuals } from '../../runtime/query';
import type { VisualSpec } from '../../runtime/types';
import { renderPlan } from './registry';
import type { LoadWindow } from './types';

afterEach(() => {cleanup(); document.documentElement.lang = '';});

const expression = { kind: 'field_ref', name: 'Day', entity: 'Orders' };
const spec: VisualSpec = {
  kind: 'slicer', name: 'days', data_roles: { filter_target: 'field:Day' },
  query: { from_datasource: 'Orders', select: [{ expression }], group_by: [expression], sort_by: [{ expression }],
    filters: [{ expression, op: 'is_not_null' }], limit: 200, offset: 0 },
};

test('requests both endpoints once after applying page and other slicer filters', async () => {
  const row = { min: '2024-01-01', max: '2024-12-31' };
  const fetchImpl = vi.fn(async (_url: string, init?: RequestInit) => {
    const [q] = JSON.parse(String(init?.body)).queries;
    expect(q).toMatchObject({ group_by: [], sort_by: [], limit: 1,
      filters: [{ op: 'is_not_null' }, { op: 'eq', values: ['North'] }],
      select: ['min', 'max'].map((name) => ({ alias: name, expression: { kind: 'agg', name, children: [expression] } })) });
    return Response.json({ results: [{ status: 200, dataset: { rows: [row], has_more: false } }] });
  });
  const result = await refreshVisuals({ visuals: [{ ...spec, selection_mode: 'range' }], fetchImpl,
    runtimeEndpoint: 'http://localhost/api/versions/v/runtime',
    predicatesFor: () => [{ field: 'Region', operator: 'equals', source: 'filter', values: ['North'] }] });
  expect(fetchImpl).toHaveBeenCalledOnce();
  expect(result.updates[0][1]['field:Day']).toEqual([row.min, row.max]);
});

function show(visual: VisualSpec, days: (number | string)[], load: LoadWindow, selected = '') {
  document.documentElement.lang = 'en';
  const plan = { schema_version: '2.1.0', visuals: [visual] };
  const results = { schema_version: '2.0.0' as const, visuals: { days: { 'field:Day': days } } };
  return render(<>{renderPlan(plan, results, vi.fn(), { days: selected }, undefined, undefined, undefined, load)}</>);
}

test('pages a stored list and pins the off-page selection even during search', async () => {
  const load = vi.fn(async () => ({ data: { 'field:Day': ['1234'] }, hasMore: false }));
  show({ ...spec, slicer_style: 'list', selection_mode: 'multi' }, Array.from({ length: 200 }, (_, i) => String(i)), load, 'Last');
  expect(load).not.toHaveBeenCalled();
  expect(screen.getByRole<HTMLInputElement>('checkbox', { name: 'Last' }).checked).toBe(true);
  fireEvent.click(screen.getByText('More values'));
  await screen.findByText('Previous');
  expect(screen.getByRole<HTMLInputElement>('checkbox', { name: '1234' }).checked).toBe(false);
  expect(load).toHaveBeenCalledWith(expect.objectContaining({ name: 'days' }), 200, expect.any(AbortSignal));
  expect(screen.getByRole<HTMLInputElement>('checkbox', { name: 'Last' }).checked).toBe(true);
});

test('debounces server search, cancels stale results and pages the filtered query', async () => {
  const load = vi.fn<LoadWindow>().mockReturnValueOnce(new Promise(() => {}))
    .mockResolvedValueOnce({ data: { 'field:Day': ['Straße'] }, hasMore: true })
    .mockResolvedValueOnce({ data: { 'field:Day': ['Hauptstraße'] }, hasMore: false });
  show({ ...spec, slicer_style: 'list', selection_mode: 'multi' }, Array.from({ length: 200 }, (_, i) => `Name ${i}`), load, 'Last');
  const input = screen.getByRole('searchbox', { name: /Search all values/ });
  fireEvent.change(input, { target: { value: 'a' } });
  fireEvent.change(input, { target: { value: 'ab' } });
  expect(load).not.toHaveBeenCalled();
  await vi.waitFor(() => expect(load).toHaveBeenCalledOnce());
  fireEvent.change(input, { target: { value: 'STRASSE' } });
  expect(load.mock.calls[0][2].aborted).toBe(true);
  await screen.findByText('Straße');
  fireEvent.click(screen.getByText('More values'));
  await screen.findByText('Hauptstraße');
  expect(load.mock.calls.map(([, offset]) => offset)).toEqual([0, 0, 1]);
  for (const [request] of load.mock.calls.slice(1)) {
    expect(request.query).toMatchObject({ limit: 200, filters: [{ op: 'is_not_null' }, { expression, op: 'contains', values: ['STRASSE'] }] });
  }
  expect(screen.getByRole<HTMLInputElement>('checkbox', { name: 'Last' }).checked).toBe(true);
  fireEvent.change(input, { target: { value: '' } });
  expect(screen.getByText('Name 0')).toBeTruthy();
  expect(load).toHaveBeenCalledTimes(3);
});

test('searches a complete list locally', () => {
  const load = vi.fn();
  show({ ...spec, slicer_style: 'list' }, Array.from({ length: 90 }, (_, i) => `Name ${i}`), load);
  fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'name 89' } });
  expect(screen.getByText('Name 89')).toBeTruthy();
  expect(screen.queryByText('Name 0')).toBeNull();
  expect(load).not.toHaveBeenCalled();
});

test.each(['date', 'number'])('keeps %s list search scoped to the page', (kind) => {
  const load = vi.fn();
  const values = Array.from({ length: 200 }, (_, i) => kind === 'number' ? i : new Date(Date.UTC(2024, 0, i + 1)).toISOString().slice(0, 10));
  show({ ...spec, slicer_style: 'list' }, values, load);
  fireEvent.change(screen.getByRole('searchbox', { name: /Search this page/ }), { target: { value: '19' } });
  expect(screen.queryByText(String(values[0]))).toBeNull();
  expect(screen.getByText('More values')).toBeTruthy();
  expect(load).not.toHaveBeenCalled();
});

test('recovers an old full date window without querying a short list', async () => {
  const load = vi.fn(async () => ({ data: { slicer_mode: 'range', 'field:Day': ['2024-01-01', '2024-12-31'] }, hasMore: false }));
  show(spec, ['A', 'B'], load).unmount();
  expect(load).not.toHaveBeenCalled();
  show(spec, Array.from({ length: 200 }, (_, i) => new Date(Date.UTC(2024, 0, i + 1)).toISOString().slice(0, 10)), load);
  expect((await screen.findByLabelText<HTMLInputElement>(/: to$/)).max).toBe('2024-12-31');
  expect(load).toHaveBeenCalledOnce();
});
