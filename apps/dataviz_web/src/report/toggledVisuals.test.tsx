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
  it('uses DOM order for Tab, keeps equal layers and phone rows stable, and places revealed visuals', async () => {
    const payload = report();
    const ranks: Record<string, number> = { 'By product': 1, 'By team': 2, chart: -1, Open: -1, product: 3, team: 4 };
    const visuals = payload.plan.visuals.map((spec) => ({ ...spec, tab_order: ranks[spec.name] }));
    const { container } = render(<App initialPayload={{ ...payload, plan: { ...payload.plan, visuals } }} />);
    const articles = () => [...container.querySelectorAll<HTMLElement>('article[data-visual]')];
    const names = () => articles().map((article) => article.dataset.visual);
    expect(names().slice(0, 3)).toEqual(['By product', 'By team', 'team']);
    const [first, second, team] = articles();
    expect(Number(team.style.order)).toBeLessThan(Number(first.style.order));
    expect(Number(team.style.zIndex)).toBeLessThan(Number(first.style.zIndex));
    expect(Number(first.style.zIndex)).toBeLessThan(Number(second.style.zIndex));
    expect(first.tabIndex).toBe(-1);
    expect(screen.getByRole('button', { name: 'By product' }).tabIndex).toBe(0);
    expect(team.tabIndex).toBe(0);
    const open = screen.getByRole('button', { name: 'Open' });
    expect(open.tabIndex).toBe(-1);
    expect(open.closest('[inert], [aria-hidden="true"]')).toBeNull();
    const mark = screen.getAllByRole('button', { name: 'Seleccionar West' })[0];
    expect(mark.tabIndex).toBe(-1);
    mark.tabIndex = 0;
    await waitFor(() => expect(mark.tabIndex).toBe(-1));
    press('By product');
    expect(names().slice(0, 3)).toEqual(['By product', 'By team', 'product']);
    expect(names()).not.toContain('team');
    expect([...container.querySelectorAll<HTMLElement>('[tabindex]')].every((node) => node.tabIndex <= 0)).toBe(true);
  });

  it('keeps overlapping layers and phone rows independent of the compiler plan’s reading order', () => {
    const payload = report();
    const visuals = [
      { ...card('upper', 'main', 0), geometry: { ...box(0), z_index: 1 }, tab_order: 2 },
      { ...card('lower', 'main', 0), geometry: { ...box(0), y: 50, z_index: 9 }, tab_order: 1 },
    ];
    const plan = { ...payload.plan, metadata: { source: { origin: 'power_bi' } }, visuals };
    const view = render(<App initialPayload={{ ...payload, plan }} />);
    const [lower, upper] = view.container.querySelectorAll<HTMLElement>('article[data-visual]');
    expect(lower.dataset.visual).toBe('lower');
    expect(Number(lower.style.zIndex)).toBeGreaterThan(Number(upper.style.zIndex));
    expect(Number(lower.style.order)).toBeGreaterThan(Number(upper.style.order));
  });

  it('leaves room for a visible text box across the top of a slicer', () => {
    const payload = report();
    const visuals: VisualSpec[] = [
      ...[0, 260, 520].map((x) => ({ kind: 'slicer' as const, name: `pick${x}`, page: 'main', geometry: { ...box(x), z_index: 2 } })),
      ...[0, 260, 520].map((x) => ({ kind: 'text_box' as const, title: 'Adjust by 5%', name: `note${x}`, page: 'main',
        geometry: { ...box(x, x === 260), height: 48, z_index: x === 520 ? 1 : 3 } })),
    ];
    const { container } = render(<App initialPayload={{ ...payload, plan: { ...payload.plan, visuals } }} />);
    expect([...container.querySelectorAll<HTMLElement>('[data-captioned]')].map((el) => el.dataset.visual)).toEqual(['pick0']);
  });

  it('silences excluded decoration and keeps meaningful excluded content readable', () => {
    const payload = report();
    const visuals = [
      { geometry: box(0), kind: 'shape', name: 'border', tab_order: -1, title: 'shape' },
      { geometry: box(50), kind: 'image', name: 'texture', tab_order: -1, title: 'image' },
      { geometry: box(100), image: { alt: 'Sales by quarter' }, kind: 'image', name: 'summary', tab_order: -1, title: 'image' },
      { geometry: box(150), kind: 'text_box', name: 'note', tab_order: -1, title: 'Net of returns' },
    ];
    render(<App initialPayload={{ ...payload, plan: { ...payload.plan, visuals } }} />);
    expect(screen.getAllByRole('article').map((node) => node.getAttribute('aria-label'))).toEqual(['Sales by quarter', 'Net of returns']);
    expect(screen.getAllByRole('article', { hidden: true }).map((node) => node.tabIndex)).toEqual([-1, -1, -1, -1]);
  });

  it('uses position for missing and repeated tab order only on Power BI pages', () => {
    const payload = report();
    const visuals = [
      { ...card('bottom', 'main', 0), geometry: { ...box(0), y: 100 } },
      card('right', 'main', 200), card('left', 'main', 0), card('same', 'main', 0),
    ];
    for (const origin of ['power_bi', 'tableau', 'studio']) {
      for (const order of [undefined, 2]) {
        const plan = { ...payload.plan, metadata: { origin }, visuals: visuals.map((spec) => ({ ...spec, tab_order: order })) };
        const view = render(<App initialPayload={{ ...payload, plan }} />);
        const articles = [...view.container.querySelectorAll<HTMLElement>('article[data-visual]')];
        expect(articles.map((node) => node.dataset.visual)).toEqual(origin === 'power_bi' ? ['left', 'same', 'right', 'bottom'] : ['bottom', 'right', 'left', 'same']);
        if (origin !== 'power_bi') {expect(articles.every((node) => !node.hasAttribute('tabindex'))).toBe(true);}
        view.unmount();
      }
    }
  });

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
