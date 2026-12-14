import React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import MigrationShowcase from '../src/demos/migration/MigrationShowcase';
import { syntheticMigrationFixture } from '../src/demos/migration/fixture';

beforeEach(() => { localStorage.clear(); window.history.replaceState({}, '', '/migration'); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

async function ready() {
  await screen.findByRole('heading', { name: 'DataVIZ destination' });
}

describe('migration showcase interactions', () => {
  it('uses canonical renderers, not a destination screenshot or a fake success claim', async () => {
    render(<MigrationShowcase />);
    await ready();
    expect(screen.getByText('Synthetic interaction demo · not a verified migration')).toBeTruthy();
    expect(screen.getByText('Illustrative source view, not a vendor screenshot')).toBeTruthy();
    expect(screen.getByRole('figure', { name: 'Sales (USD): 75,000' })).toBeTruthy();
    expect(screen.getAllByText('Not run')).toHaveLength(5);
    expect(screen.getAllByText('No evidence attached')).toHaveLength(5);
  });

  it('filters every aggregate input, updates source and destination, and resets', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.change(screen.getByLabelText('Region'), { target: { value: 'North' } });
    expect(screen.getByRole('figure', { name: 'Sales (USD): 40,000' })).toBeTruthy();
    const source = screen.getByRole('region', { name: /Power BI/ });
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
    const source = screen.getByRole('region', { name: /Power BI/ });
    expect(within(source).getByText('197')).toBeTruthy();
    expect((screen.getByLabelText('Region') as HTMLSelectElement).value).toBe('South');
  });

  it('changes vendor and mapping definitions without implying parity', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.click(screen.getByRole('button', { name: 'Tableau', exact: true }));
    expect(screen.getByText('SUM([Sales])')).toBeTruthy();
    expect(screen.queryByText('SUM(Orders[Sales])')).toBeNull();
    expect(screen.getByRole('button', { name: 'Tableau', exact: true }).getAttribute('aria-pressed')).toBe('true');
    expect(screen.getAllByText('Not run')).toHaveLength(5);
  });

  it('supports a destination-only reading mode and EN/ES navigation', async () => {
    render(<MigrationShowcase />);
    await ready();
    fireEvent.change(screen.getByLabelText('Comparison view'), { target: { value: 'destination' } });
    expect(screen.queryByText('Illustrative source view, not a vendor screenshot')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'ES', exact: true }));
    expect(screen.getByRole('heading', { name: 'Destino DataVIZ' })).toBeTruthy();
    expect(screen.getByLabelText('Región')).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Estudio' }).getAttribute('href')).toBe('/studio?lang=es');
    expect(screen.getAllByText('Sin ejecutar')).toHaveLength(5);
  });

  it('fails closed on malformed artifacts and offers an explicitly synthetic recovery', async () => {
    render(<MigrationShowcase artifact={{ schema_version: 'bogus' }} />);
    await expect(screen.findByRole('alert')).resolves.toBeTruthy();
    expect(screen.queryByRole('figure')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Use synthetic demo' }));
    await ready();
    expect(screen.getByText('Synthetic interaction demo · not a verified migration')).toBeTruthy();
  });

  it('does not display a previous artifact while its replacement is rejected', async () => {
    const { rerender } = render(<MigrationShowcase />);
    await ready();
    rerender(<MigrationShowcase artifact={{}} />);
    expect(screen.queryByRole('figure')).toBeNull();
    await screen.findByRole('alert');
  });

  it('shows partial and failed evidence honestly, with no overall success verdict', async () => {
    const artifact = structuredClone(syntheticMigrationFixture);
    artifact.kind = 'migration_artifact';
    artifact.examples[0].evidence[0].status = 'partial';
    artifact.examples[0].evidence[1].status = 'failed';
    render(<MigrationShowcase artifact={artifact} />);
    await ready();
    expect(screen.getByText('Partial')).toBeTruthy();
    expect(screen.getByText('Failed')).toBeTruthy();
    expect(screen.getAllByText('Not run')).toHaveLength(3);
    expect(screen.queryByText('Passed (reported)')).toBeNull();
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
