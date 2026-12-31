import React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import MigrationShowcase from '../src/demos/migration/MigrationShowcase';

beforeEach(() => { localStorage.clear(); window.history.replaceState({}, '', '/migration'); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

async function ready() {
  await screen.findByRole('heading', { name: 'DataVIZ' });
}

describe('migration showcase interactions', () => {
  it('presents all three migration capabilities and renders canonical visuals without audit slop', async () => {
    render(<MigrationShowcase />);
    await ready();
    expect(screen.getByText(/Synthetic fallback demo/)).toBeTruthy();
    expect(screen.getByRole('list', { name: 'Supported migration paths' })).toBeTruthy();
    expect(screen.getByRole('heading', { name: /Convert Tableau/ })).toBeTruthy();
    expect(screen.getByRole('figure', { name: 'Sales (USD): 75,000' })).toBeTruthy();
    expect(screen.queryByText(/Evidence & review/i)).toBeNull();
    expect(screen.queryByText(/Illustrative source view/i)).toBeNull();
    expect(screen.queryByText(/Canonical render plan/i)).toBeNull();
  });

  it('filters every aggregate input, updates source and destination, and resets', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.change(screen.getByLabelText('Region'), { target: { value: 'North' } });
    expect(screen.getByRole('figure', { name: 'Sales (USD): 40,000' })).toBeTruthy();
    const source = screen.getByRole('region', { name: 'Power BI' });
    expect(within(source).getByText('40,000')).toBeTruthy();
    expect(screen.getByRole('figure', { name: 'Orders: 248' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Reset filters' }));
    expect(screen.getByRole('figure', { name: 'Sales (USD): 75,000' })).toBeTruthy();
  });

  it('switches pages meaningfully and preserves the selected filter', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.change(screen.getByLabelText('Region'), { target: { value: 'South' } });
    fireEvent.change(screen.getByLabelText('Report page'), { target: { value: 'orders' } });
    expect(screen.getByRole('img', { name: /Orders by category/ })).toBeTruthy();
    const source = screen.getByRole('region', { name: 'Power BI' });
    expect(within(source).getByText('197')).toBeTruthy();
    expect((screen.getByLabelText('Region') as HTMLSelectElement).value).toBe('South');
  });

  it('switches vendor and updates the metrics, fields & filters translation table', async () => {
    render(<MigrationShowcase />);
    await ready();
    const mappingsSection = screen.getByRole('region', { name: 'Metrics, fields & filters' });
    expect(within(mappingsSection).getByText('SUM(Orders[Sales])')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Tableau', exact: true }));
    expect(within(mappingsSection).getByText('SUM([Sales])')).toBeTruthy();
    expect(within(mappingsSection).queryByText('SUM(Orders[Sales])')).toBeNull();
    expect(screen.getByRole('button', { name: 'Tableau', exact: true }).getAttribute('aria-pressed')).toBe('true');
  });

  it('supports a DataVIZ-only focus mode and EN/ES switching', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.click(screen.getByRole('button', { name: 'DataVIZ only', exact: true }));
    expect(screen.queryByRole('region', { name: 'Power BI' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'ES', exact: true }));
    expect(screen.getByRole('heading', { name: 'Métricas, campos y filtros' })).toBeTruthy();
    expect(screen.getByLabelText('Región')).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Abrir creador de dashboards' }).getAttribute('href')).toBe('/studio?lang=es');
  });

  it('fails closed on malformed artifacts and offers an explicitly synthetic recovery', async () => {
    render(<MigrationShowcase artifact={{ schema_version: 'bogus' }} />);
    await expect(screen.findByRole('alert')).resolves.toBeTruthy();
    expect(screen.queryByRole('figure')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Load synthetic fallback' }));
    await ready();
    expect(screen.getByText(/Synthetic fallback demo/)).toBeTruthy();
  });

  it('does not display a previous artifact while its replacement is rejected', async () => {
    const { rerender } = render(<MigrationShowcase />);
    await ready();
    rerender(<MigrationShowcase artifact={{}} />);
    expect(screen.queryByRole('figure')).toBeNull();
    await screen.findByRole('alert');
  });

  it('settles repeated essential interactions without extra network work', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('Unexpected external request'));
    render(<MigrationShowcase />);
    await ready();
    for (let index = 0; index < 10; index += 1) {
      fireEvent.change(screen.getByLabelText('Region'), { target: { value: index % 2 ? 'North' : 'South' } });
      fireEvent.change(screen.getByLabelText('Report page'), { target: { value: index % 2 ? 'overview' : 'orders' } });
    }
    await waitFor(() => expect(screen.getByRole('figure', { name: 'Sales (USD): 40,000' })).toBeTruthy());
    expect(fetch).not.toHaveBeenCalled();
  });
});
