import type { ReactElement } from 'react';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, expect, test, vi } from 'vitest';

let ClinicDashboard: () => ReactElement;

beforeAll(async () => {
  vi.stubGlobal('matchMedia', () => ({ addEventListener: vi.fn(), matches: false, removeEventListener: vi.fn() }));
  ({ default: ClinicDashboard } = await import('../src/demos/ClinicDashboard'));
}, 30_000);

afterEach(() => { cleanup(); vi.restoreAllMocks(); window.history.replaceState(null, '', '/'); });

function open(search: string) {
  window.history.replaceState(null, '', `/dashboard${search}`);
  render(<ClinicDashboard />);
}
const tell = (data: string, source: Window | null = window.parent) => act(() => { window.dispatchEvent(new MessageEvent('message', { data, source })); });
const current = () => screen.getByRole('navigation', { name: 'Dashboards' }).querySelector('[aria-current]')?.textContent;

test('the page around the embedded dashboard moves it through every view in a loop', () => {
  const ready = vi.spyOn(window.parent, 'postMessage');
  open('?embed&lang=en');
  expect(screen.queryByRole('navigation', { name: 'DataVIZ demos' })).toBeNull();
  expect(ready).toHaveBeenCalledWith('dataviz-dashboard-ready', '*');
  const seen = Array.from({ length: 5 }, () => {
    const name = current();
    tell('dataviz-dashboard-next');
    return name;
  });
  expect(seen).toEqual(['Executive', 'Finance', 'Logistics', 'Procurement', 'Executive']);
  tell('dataviz-dashboard-previous');
  tell('dataviz-dashboard-previous');
  expect(current()).toBe('Procurement');
  tell('dataviz-dashboard-next', null);
  tell('unknown');
  expect(current()).toBe('Procurement');
});

test('changing the embedded view clears the filters of the previous one', () => {
  open('?embed&lang=en');
  fireEvent.change(screen.getByRole('combobox', { name: 'Branch' }), { target: { value: '1' } });
  fireEvent.click(screen.getByRole('link', { name: 'Finance' }));
  expect(current()).toBe('Finance');
  expect(screen.getByRole<HTMLSelectElement>('combobox', { name: 'Payer' }).value).toBe('');
});

test('clicking a chart enlarges that chart alone and changing the view closes it', () => {
  const sent = vi.spyOn(window.parent, 'postMessage');
  open('?embed&lang=en&view=finance');
  const zoom = () => document.querySelector<HTMLElement>('dialog.report-zoom');
  fireEvent.click(document.querySelector('main [data-visual="kpi-0"]')!);
  expect(zoom()).toBeNull();
  fireEvent.click(document.querySelector('main [data-visual="curves"]')!);
  expect(zoom()!.getAttribute('aria-label')).toBe('Collection curve by payer');
  expect([...zoom()!.querySelectorAll<HTMLElement>('[data-visual]')].map((chart) => chart.dataset.visual)).toEqual(['curves']);
  expect(sent).toHaveBeenLastCalledWith('dataviz-dashboard-zoomed', '*');
  fireEvent.click(zoom()!.querySelector('[aria-label="Close enlarged chart"]')!);
  expect(zoom()).toBeNull();
  fireEvent.click(document.querySelector('main [data-visual="states"]')!);
  tell('dataviz-dashboard-next');
  expect(zoom()).toBeNull();
});

test('the full demo page keeps its menu and ignores messages', () => {
  open('?view=finance&lang=en');
  expect(screen.getByRole('navigation', { name: 'DataVIZ demos' })).toBeTruthy();
  tell('dataviz-dashboard-next');
  expect(current()).toBe('Finance');
});
