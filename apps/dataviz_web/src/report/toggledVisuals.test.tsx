import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';

import { App } from '../app';
import type { RuntimePayload } from '../app';
import type { VisualSpec } from '../runtime/types';

const box = (x: number, hidden = false) => ({ height: 100, width: 200, x, y: 0, ...(hidden && { visibility: 'hidden' }) });
const button = (name: string, page: string, x: number, hidden = false): VisualSpec => (
  { geometry: box(x, hidden), kind: 'custom_visual', name, page, title: name }
);
const card = (name: string, page: string, x: number, hidden = false): VisualSpec => ({
  data_roles: { value: 'measure:Sales' }, geometry: box(x, hidden), kind: 'card', name, page, title: name,
  query: { from_datasource: 'Sales', select: [{ alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } }] },
});
const bookmark = (source: string, show: string[], hide: string[], target: string | null = null) => (
  { action_id: source, kind: 'bookmark', parameters: { hide, show }, target_page_id: target, trigger_source_id: source }
);

function report(token = 'one'): RuntimePayload {
  const visuals: VisualSpec[] = [
    {
      data_roles: { category: 'field:Region', value: 'measure:Sales' }, geometry: box(0), kind: 'bar', name: 'chart', page: 'main', title: 'chart',
      query: { from_datasource: 'Sales', select: [{ alias: 'Region', expression: { entity: 'Sales', kind: 'field_ref', name: 'Region' } }] },
    },
    card('team', 'main', 300), card('product', 'main', 300, true), card('never', 'main', 9000, true),
    button('By product', 'main', 600), button('By team', 'main', 900),
    button('Open', 'main', 1200), button('Close', 'main', 1500, true),
    button('Swap', 'main', 1800), button('Back again', 'main', 1800, true),
    button('Go to notes', 'main', 2100),
    card('note', 'notes', 0, true), button('Return', 'notes', 300),
  ];
  return {
    materialization_token: token,
    plan: {
      interactions: [
        { kind: 'filter', name: 'f1', source: 'chart', target: 'team' },
        { kind: 'filter', name: 'f2', source: 'chart', target: 'product' },
      ],
      metadata: {
        interaction_ir: {
          pages: [
            { navigations: [
              bookmark('By product', ['product'], ['team']), bookmark('By team', ['team'], ['product']),
              bookmark('Open', ['Close'], []), bookmark('Close', [], ['Close']),
              bookmark('Swap', ['Back again'], ['Swap']), bookmark('Back again', ['Swap'], ['Back again']),
              bookmark('Go to notes', ['note'], [], 'notes'),
            ], page_id: 'main' },
            { navigations: [{ action_id: 'r', kind: 'page_nav', target_page_id: 'main', trigger_source_id: 'Return' }], page_id: 'notes' },
          ],
          schema_version: '1.1.0',
        },
        origin: 'power_bi',
      },
      schema_version: '2.1.0',
      visuals,
    },
    results: {
      schema_version: '2.0.0',
      visuals: {
        chart: { 'field:Region': ['East', 'West'], 'measure:Sales': [42, 7] },
        note: { 'measure:Sales': [1] }, product: { 'measure:Sales': [2] }, team: { 'measure:Sales': [3] },
      },
    },
  };
}

const drawn = (name: string) => document.querySelector(`[data-visual="${name}"]`) !== null;
const press = (name: string) => {
  const target = screen.getByRole('button', { name });
  act(() => target.focus());
  fireEvent.click(target);
};
const focused = () => document.activeElement?.textContent;

afterEach(() => vi.unstubAllGlobals());

describe('buttons that show and hide visuals', () => {
  it('switches between two visuals without moving the others', () => {
    render(<App initialPayload={report()} />);
    const place = () => document.querySelector('[data-visual="By team"]')?.getAttribute('style');
    const before = place();
    expect([drawn('team'), drawn('product'), drawn('never')]).toEqual([true, false, false]);
    press('By product');
    expect([drawn('team'), drawn('product')]).toEqual([false, true]);
    expect(place()).toBe(before);
    expect(focused()).toBe('By product');
    press('By team');
    expect([drawn('team'), drawn('product')]).toEqual([true, false]);
  });

  it('returns focus to the opener and follows a button that replaces itself', async () => {
    render(<App initialPayload={report()} />);
    press('Open');
    expect(focused()).toBe('Open');
    press('Close');
    expect(drawn('Close')).toBe(false);
    await waitFor(() => expect(focused()).toBe('Open'));
    press('Swap');
    await waitFor(() => expect(focused()).toBe('Back again'));
    press('Back again');
    await waitFor(() => expect(focused()).toBe('Swap'));
  });

  it('opens a page with its visual shown and starts over when the page or the version changes', () => {
    const { rerender } = render(<App initialPayload={report()} />);
    press('By product');
    press('Go to notes');
    expect(drawn('note')).toBe(true);
    press('Return');
    expect([drawn('team'), drawn('product')]).toEqual([true, false]);
    fireEvent.click(screen.getByRole('button', { name: 'notes' }));
    expect(drawn('note')).toBe(false);
    press('Return');
    press('By product');
    expect(drawn('product')).toBe(true);
    rerender(<App initialPayload={report('two')} />);
    expect([drawn('team'), drawn('product')]).toEqual([true, false]);
  });

  it('queries a hidden visual only when it is shown', async () => {
    const queryFetch = vi.fn().mockImplementation(async () => ({
      json: async () => ({ results: [{ dataset: { rows: [{ Sales: 11 }] }, status: 200 }] }), ok: true, status: 200,
    }));
    vi.stubGlobal('fetch', queryFetch);
    render(<App endpoint="/api/versions/v-1/runtime" initialPayload={report()} />);
    fireEvent.click(screen.getAllByRole('button', { name: 'Seleccionar West' })[0]);
    const sent = (call: number) => JSON.parse(String(queryFetch.mock.calls[call][1].body)).queries;
    await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
    expect(sent(0)).toHaveLength(1);
    await waitFor(() => expect(document.querySelector('[data-visual="team"]')?.textContent).toContain('11'));
    press('By product');
    await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
    expect(sent(1)).toHaveLength(1);
    expect(JSON.stringify(sent(1))).toContain('West');
    await waitFor(() => expect(document.querySelector('[data-visual="product"]')?.textContent).toContain('11'));
    press('By team');
    press('By product');
    expect(queryFetch).toHaveBeenCalledTimes(2);
  });
});
