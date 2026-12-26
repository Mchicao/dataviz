import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import App from './app';
import { fetchRuntime } from './runtime/client';
import type { RuntimePayload } from './runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import type { InterpretedVisual, RenderPlan, RuntimeResults } from './runtime/types';
import { renderPlan } from './visuals/base/registry';
import { SlicerVisual } from './visuals/base/SlicerVisual';
import { TableVisual } from './visuals/base/TableVisual';

const plan: RenderPlan = {
  schema_version: RENDER_PLAN_SCHEMA_VERSION,
  visuals: [{ name: 'orders', kind: 'table', title: 'Orders', data_roles: { value: 'field:Code' }, geometry: {} }],
} as RenderPlan;

const results = (extra: Partial<RuntimeResults> = {}): RuntimeResults => ({
  schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
  visuals: { orders: { 'field:Code': ['a', 'b', 'c'] } },
  ...extra,
} as RuntimeResults);

const table = (roles: InterpretedVisual['roles']): InterpretedVisual => ({
  geometry: {}, kind: 'table', name: 'orders', roles, supported: true, title: 'Orders',
} as InterpretedVisual);

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('row limit hint', () => {
  it('keeps row_limited from the runtime response and names the visible rows', async () => {
    const runtime = await fetchRuntime({
      endpoint: '/runtime',
      fetchImpl: async () => ({ ok: true, status: 200, statusText: 'OK', json: async () => ({ plan, results: results({ row_limited: ['orders'] }) }) }),
    });
    expect(runtime.results.row_limited).toEqual(['orders']);
    render(<>{renderPlan(plan, runtime.results)}</>);
    expect(screen.getByRole('note').textContent).toBe('Showing the first 3 rows');
  });

  it('stays silent when the visual is complete', () => {
    render(<>{renderPlan(plan, results())}</>);
    expect(screen.queryByRole('note')).toBeNull();
  });
});

describe('table layout', () => {
  it('right aligns decimals that arrive as strings and leaves text codes alone', () => {
    const { container } = render(<TableVisual visual={table({
      value: { ref: 'field:Price', data: ['10.50', null, '-3.00'] },
      value_2: { ref: 'field:Zip', data: ['00123', '00456', null] },
      value_3: { ref: 'field:Key', data: ['100', '200', '300'] },
    })} />);
    const headers = [...container.querySelectorAll('th')].map((cell) => cell.style.textAlign);
    const firstRow = [...container.querySelectorAll('tbody tr:first-child td')].map((cell) => (cell as HTMLElement).style.textAlign);
    expect(headers).toEqual(['right', 'left', 'left']);
    expect(firstRow).toEqual(['right', '', '']);
  });

  it('ends the visible area on a whole row', () => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(100);
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function height(this: HTMLElement) {
      return this.tagName === 'FIGURE' ? 100 : 30;
    });
    vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockReturnValue(400);
    const { container } = render(<TableVisual visual={table({ value: { ref: 'field:Code', data: Array.from({ length: 101 }, (_, row) => `code ${row}`) } })} />);
    expect(container.querySelector('figure')!.style.maxHeight).toBe('90px');
  });
});

describe('slicer sizing', () => {
  it('lets a short list shrink to its options', () => {
    const { container } = render(<SlicerVisual visual={{
      geometry: {}, kind: 'slicer', name: 'region', supported: true, title: 'Region',
      roles: {
        filter_target: { ref: 'field:Region', data: ['North', 'South'] },
        value: { ref: 'parameter:Region', data: ['North'] },
      },
    } as InterpretedVisual} />);
    const list = container.querySelector('fieldset')!;
    expect(list.style.height).toBe('');
    expect(list.style.maxHeight).toBe('100%');
  });
});

describe('report title', () => {
  const payload = (metadata: Record<string, unknown>) => ({
    plan: { ...plan, metadata },
    results: results(),
  }) as unknown as RuntimePayload;

  it.each([
    [{ title: 'Sales overview', source: { artifact_name: 'source.twbx' } }, undefined, 'Sales overview'],
    [{ title: 'Sales overview' }, 'Regional project', 'Regional project'],
    [{ source: { artifact_name: 'Quarterly.pbix' } }, undefined, 'Quarterly'],
  ])('names the viewer after the dashboard or project', async (metadata, reportName, expected) => {
    render(<App initialPayload={payload(metadata)} reportName={reportName} locale="en" shell />);
    await waitFor(() => expect(document.title).toBe(`${expected} · DataVIZ`));
  });
});
