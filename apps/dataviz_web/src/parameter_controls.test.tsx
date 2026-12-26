import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, test, vi } from 'vitest';
import { App } from './app';
import type { RuntimePayload } from './app';
import type { RuntimeFetch } from './runtime/client';
import type { ParameterDomain, Scalar, VisualSpec } from './runtime/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';

const REF = 'parameter:Parameter 3';
const METRICS: ParameterDomain = { options: [{ label: 'Sales', value: 1 }, { label: 'Profit', value: 2 }] };
const card = (name: string, page: string): VisualSpec => ({
  data_roles: { value: 'measure:Total' }, kind: 'card', name, page, query: { from_datasource: 'orders', select: [{ alias: name }] }, title: name,
});

function payload(domain: ParameterDomain | undefined, current: Scalar, linked = true): RuntimePayload {
  const rule = (target: string) => ({ data_role: REF, kind: 'filter', name: `control->${target}`, source: 'control', target });
  return {
    plan: {
      interactions: linked ? [rule('linked'), rule('elsewhere')] : [],
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        { data_roles: { filter_target: REF }, kind: 'slicer', name: 'control', page: 'Main', query: null, title: 'Select a metric', ...(domain && { parameter_domain: domain }) },
        card('linked', 'Main'), card('independent', 'Main'), card('elsewhere', 'Other'),
      ],
    },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
      control: { [REF]: current }, elsewhere: { 'measure:Total': 10 }, independent: { 'measure:Total': 10 }, linked: { 'measure:Total': 10 },
    } },
  };
}

interface Batch { queries: { parameters?: Record<string, unknown> }[] }

function service() {
  const batches: Batch[] = [];
  const fetchImpl = vi.fn<RuntimeFetch>(async (_url, init) => {
    const batch = JSON.parse(String(init.body)) as Batch;
    batches.push(batch);
    const results = batch.queries.map(({ parameters }) => ({ dataset: { rows: [{ Total: parameters?.['Parameter 3'] === 2 ? 77 : 10 }] }, status: 200 }));
    return { json: async () => ({ results }), ok: true, status: 200, statusText: '' };
  });
  return { batches, fetchImpl };
}

function mount(domain: ParameterDomain | undefined, current: Scalar, linked = true) {
  const api = service();
  render(<App initialPayload={payload(domain, current, linked)} fetchImpl={api.fetchImpl} versionId="v1" persistBookmarks={false} />);
  return api;
}

test('a listed parameter shows its labels without an All entry and requeries only its dependents', async () => {
  const { batches } = mount(METRICS, 1);
  const control = screen.getByRole('combobox', { name: 'Select a metric' }) as HTMLSelectElement;
  expect([...control.options].map((option) => option.text)).toEqual(['Sales', 'Profit']);
  expect(control.selectedOptions[0].text).toBe('Sales');

  fireEvent.change(control, { target: { value: control.options[1].value } });
  await screen.findByRole('figure', { name: 'linked: 77' });
  expect(control.selectedOptions[0].text).toBe('Profit');
  expect(batches.flatMap(({ queries }) => queries.map(({ parameters }) => parameters))).toEqual([{ 'Parameter 3': 2 }, { 'Parameter 3': 2 }]);
  expect(screen.getByRole('figure', { name: 'independent: 10' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Other' }));
  expect(screen.getByRole('figure', { name: 'elsewhere: 77' })).toBeTruthy();
});

test('clearing restores the default value of the control and its data', async () => {
  const { batches } = mount(METRICS, 1);
  const control = screen.getByRole('combobox', { name: 'Select a metric' }) as HTMLSelectElement;
  fireEvent.change(control, { target: { value: control.options[1].value } });
  await screen.findByRole('figure', { name: 'linked: 77' });
  fireEvent.click(screen.getByRole('button', { name: /Limpiar/ }));
  await screen.findByRole('figure', { name: 'linked: 10' });
  expect(control.selectedOptions[0].text).toBe('Sales');
  expect(batches.at(-1)?.queries.every(({ parameters }) => parameters?.['Parameter 3'] === undefined)).toBe(true);
});

test('a ranged parameter is a bounded number input that only sends valid values', async () => {
  const { batches } = mount({ range: { max: 20, min: 5, step: 5 } }, 10);
  const control = screen.getByRole('spinbutton', { name: 'Select a metric' }) as HTMLInputElement;
  expect([control.min, control.max, control.step, control.value]).toEqual(['5', '20', '5', '10']);
  fireEvent.change(control, { target: { value: '40' } });
  fireEvent.blur(control);
  expect(control.value).toBe('10');
  expect(batches).toEqual([]);
  fireEvent.change(control, { target: { value: '15' } });
  fireEvent.keyDown(control, { key: 'Enter' });
  await waitFor(() => expect(batches[0].queries[0].parameters).toEqual({ 'Parameter 3': 15 }));
});

test.each([
  ['North', 'textbox', 'South', 'South'],
  [4, 'spinbutton', '4.5', 4.5],
] as const)('a parameter without a domain accepts any value of type %s', async (current, role, typed, sent) => {
  const { batches } = mount(undefined, current);
  const control = screen.getByRole(role, { name: 'Select a metric' });
  fireEvent.change(control, { target: { value: typed } });
  fireEvent.blur(control);
  await waitFor(() => expect(batches[0].queries[0].parameters).toEqual({ 'Parameter 3': sent }));
});

test('without dependency information the visuals of the current page are requeried', async () => {
  const { batches } = mount(METRICS, 1, false);
  const control = screen.getByRole('combobox', { name: 'Select a metric' }) as HTMLSelectElement;
  fireEvent.change(control, { target: { value: control.options[1].value } });
  await screen.findByRole('figure', { name: 'independent: 77' });
  expect(batches.flatMap(({ queries }) => queries)).toHaveLength(2);
});

test('a static report keeps the parameter read-only and still shows its label', () => {
  render(<App initialPayload={payload(METRICS, 2)} persistBookmarks={false} />);
  const control = screen.getByRole('combobox', { name: 'Select a metric' }) as HTMLSelectElement;
  expect(control.matches(':disabled')).toBe(true);
  expect(control.selectedOptions[0].text).toBe('Profit');
});
