import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { App } from '../app';
import type { RuntimePayload } from '../app';
import type { VisualSpec } from '../runtime/types';

afterEach(() => {
  cleanup();
  document.documentElement.lang = '';
});

const box = (x: number, hidden = false) => ({ height: 100, width: 200, x, y: 0, ...(hidden && { visibility: 'hidden' }) });
const card = (name: string, page: string, hidden = false): VisualSpec => ({
  data_roles: { value: 'measure:Sales' }, geometry: box(300, hidden), kind: 'card', name, page, title: name,
  query: { from_datasource: 'Sales', select: [{ alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } }] },
});
const bookmark = (label: string, show: string[], hide: string[], target = 'main') => (
  { action_id: label, kind: 'bookmark', parameters: { hide, label, show }, target_page_id: target, trigger_source_id: 'nav' }
);

function report(navigations: object[], bookmarks?: RuntimePayload['plan']['bookmarks']): RuntimePayload {
  return {
    plan: {
      bookmarks,
      metadata: { interaction_ir: { pages: [{ navigations, page_id: 'main' }], schema_version: '1.1.0' }, origin: 'power_bi' },
      schema_version: '2.1.0',
      visuals: [
        { geometry: box(0), kind: 'custom_visual', name: 'nav', page: 'main', title: 'Bookmark navigator' },
        card('team', 'main'), card('product', 'main', true), card('note', 'notes'),
      ],
    },
    results: { schema_version: '2.0.0', visuals: { note: { 'measure:Sales': [1] }, product: { 'measure:Sales': [2] }, team: { 'measure:Sales': [3] } } },
  };
}
const drawn = (name: string) => document.querySelector(`[data-visual="${name}"]`) !== null;

describe('bookmark navigator', () => {
  it.each([['es', 'Navegador de marcadores'], ['en', 'Bookmark navigator']])('applies each bookmark with its own button (%s)', async (lang, name) => {
    document.documentElement.lang = lang;
    render(<App locale={lang as 'en' | 'es'} initialPayload={report([bookmark('By team', ['team'], ['product']), bookmark('By product', ['product'], ['team']), bookmark('Notes', [], [], 'notes')])} />);
    await screen.findByRole('navigation', { name });
    const press = (label: string) => {
      const button = screen.getByRole('button', { name: label });
      act(() => button.focus());
      fireEvent.click(button);
    };
    press('By product');
    expect([drawn('team'), drawn('product')]).toEqual([false, true]);
    expect(['By team', 'By product'].map((label) => screen.getByRole('button', { name: label }).getAttribute('aria-pressed'))).toEqual(['false', 'true']);
    expect(document.activeElement?.textContent).toBe('By product');
    press('By team');
    expect([drawn('team'), drawn('product')]).toEqual([true, false]);
    press('Notes');
    expect(drawn('note')).toBe(true);
  });

  it('marks only the pressed bookmark when several change nothing or the same visuals', async () => {
    const empty = (label: string, parameters: object) => ({ ...bookmark(label, [], []), parameters: { label, ...parameters }, target_page_id: null });
    render(<App initialPayload={report([empty('First', { hide: null, show: null }), empty('Second', {}), bookmark('Third', ['product'], ['team']), bookmark('Fourth', ['product'], ['team'])])} />);
    const labels = ['First', 'Second', 'Third', 'Fourth'];
    await screen.findByRole('button', { name: 'First' });
    for (const label of labels) {
      fireEvent.click(screen.getByRole('button', { name: label }));
      expect(labels.filter((name) => screen.getByRole('button', { name }).getAttribute('aria-pressed') === 'true')).toEqual([label]);
    }
    expect([drawn('team'), drawn('product')]).toEqual([false, true]);
  });

  it('uses the bookmarks of the report when the navigator has none of its own', async () => {
    render(<App initialPayload={report([], [{ id: 'one', name: 'Open notes', target_page_id: 'notes' }] as unknown as RuntimePayload['plan']['bookmarks'])} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Open notes' }));
    expect(drawn('note')).toBe(true);
  });

  it('says that the bookmarks were not converted when there are none', async () => {
    render(<App initialPayload={report([])} />);
    expect((await screen.findByRole('note')).textContent).toBe('Los marcadores del original no se convirtieron.');
  });
});
