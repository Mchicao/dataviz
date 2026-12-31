import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';

beforeEach(() => {
  vi.stubGlobal('matchMedia', () => ({ addEventListener: vi.fn(), matches: false, removeEventListener: vi.fn() }));
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); window.history.replaceState(null, '', '/'); });

async function open(search: string) {
  window.history.replaceState(null, '', `/dashboard${search}`);
  const { default: ClinicDashboard } = await import('../src/demos/ClinicDashboard');
  render(<ClinicDashboard />);
}
const current = () => screen.getByRole('navigation', { name: 'Dashboards' }).querySelector('[aria-current]')?.textContent;

test('the embedded dashboard hides the demo menu and moves through every view in a loop', async () => {
  const ready = vi.spyOn(window.parent, 'postMessage');
  await open('?embed&lang=en');
  expect(screen.queryByRole('navigation', { name: 'DataVIZ demos' })).toBeNull();
  expect(ready).toHaveBeenCalledWith('dataviz-dashboard-ready', '*');
  const seen = Array.from({ length: 5 }, () => {
    const name = current();
    fireEvent.click(screen.getByRole('button', { name: 'Next dashboard' }));
    return name;
  });
  expect(seen).toEqual(['Executive', 'Finance', 'Logistics', 'Procurement', 'Executive']);
  fireEvent.click(screen.getByRole('button', { name: 'Previous dashboard' }));
  fireEvent.click(screen.getByRole('button', { name: 'Previous dashboard' }));
  expect(current()).toBe('Procurement');
});

test('changing the embedded view clears the filters of the previous one', async () => {
  await open('?embed&lang=en');
  fireEvent.change(screen.getByRole('combobox', { name: 'Branch' }), { target: { value: '1' } });
  fireEvent.click(screen.getByRole('link', { name: 'Finance' }));
  expect(current()).toBe('Finance');
  expect(screen.getByRole<HTMLSelectElement>('combobox', { name: 'Payer' }).value).toBe('');
});

test('the full demo page keeps its menu and has no arrows', async () => {
  await open('?view=finance&lang=en');
  expect(screen.getByRole('navigation', { name: 'DataVIZ demos' })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Next dashboard' })).toBeNull();
});
