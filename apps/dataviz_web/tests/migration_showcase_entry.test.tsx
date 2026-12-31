import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import MigrationEntry from '../src/demos/migration/MigrationEntry';
import { demoRoute, isClinicDemoLocation } from '../src/demos/routes';
import { parseMigrationShowcase } from '../src/demos/migration/artifact';

const generated: unknown = JSON.parse(readFileSync('public/migration-showcase.json', 'utf8'));
afterEach(() => { cleanup(); vi.unstubAllGlobals(); localStorage.clear(); });

describe('generated migration entry', () => {
  it('resolves its exact route without treating it as the clinic studio', () => {
    expect(demoRoute('/migration/')).toBe('migration');
    expect(demoRoute('/migration-other')).toBeUndefined();
    expect(isClinicDemoLocation(new URL('https://example.test/migration'))).toBe(false);
  });

  it('validates the retained generator output including empty results and native dimensions', async () => {
    const artifact = await parseMigrationShowcase(generated);
    expect(artifact.kind).toBe('migration_artifact');
    expect(artifact.examples).toHaveLength(2);
    for (const example of artifact.examples) {
      expect(example.pages).toHaveLength(2);
      for (const page of example.pages) {
        expect(page.variants).toHaveLength(5);
        expect(page.width).toBe(example.id === 'power-bi' ? 1120 : 1280);
        const empty = page.variants.find((variant) => variant.filter === 'Missing');
        expect(empty?.sourceValues).toEqual([]);
        expect(empty?.runtime.plan.visuals).toHaveLength(2);
      }
    }
  });

  it('loads the generated artifact and updates source totals alongside DataVIZ results without audit slop', async () => {
    const fetch = vi.fn(async () => ({ ok: true, json: async () => generated }));
    vi.stubGlobal('fetch', fetch);
    render(<MigrationEntry />);
    const region = await screen.findByLabelText('Region');
    expect(screen.queryByText(/Evidence & review/i)).toBeNull();
    expect(screen.queryByText(/not independently certified/i)).toBeNull();
    expect(screen.queryByText(/Illustrative source view/i)).toBeNull();
    expect(screen.queryByText(/Canonical render plan/i)).toBeNull();
    const source = screen.getByRole('region', { name: 'Power BI' });
    expect(source.textContent).toContain('3,090');
    fireEvent.change(region, { target: { value: 'North' } });
    expect(source.textContent).toContain('790');
    const destination = screen.getByRole('region', { name: 'DataVIZ' });
    expect(within(destination).getByRole('button', { name: 'Fit to available space' })).toBeTruthy();
    expect(destination.textContent).toContain('790');
    fireEvent.change(region, { target: { value: 'Missing' } });
    expect(within(source).getByText('—')).toBeTruthy();
    expect(destination.textContent).not.toContain('790');
    expect(fetch).toHaveBeenCalledExactlyOnceWith('/migration-showcase.json', expect.objectContaining({ credentials: 'omit', redirect: 'error' }));
  });

  it('renders Tableau numeric text marks as canonical KPI values and localizes zoom controls', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, json: async () => generated })));
    render(<MigrationEntry />);
    await screen.findByLabelText('Region');
    fireEvent.click(screen.getByRole('button', { name: 'Tableau', exact: true }));
    const destination = screen.getByRole('region', { name: 'DataVIZ' });
    expect(destination.querySelector('.dv-card-value')?.textContent).toBe('3,090');
    fireEvent.change(screen.getByLabelText('Region'), { target: { value: 'North' } });
    expect(destination.querySelector('.dv-card-value')?.textContent).toBe('790');
    fireEvent.click(screen.getByRole('button', { name: 'ES', exact: true }));
    expect(within(destination).getByRole('button', { name: 'Ajustar al espacio disponible' })).toBeTruthy();
  });

  it('never silently substitutes a fixture when the generated artifact is unavailable', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false })));
    render(<MigrationEntry />);
    expect((await screen.findByRole('alert')).textContent).toContain('could not be loaded');
    expect(screen.queryByLabelText('Region')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Load synthetic fallback' }));
    await expect(screen.findByLabelText('Region')).resolves.toBeTruthy();
    expect(screen.getByText(/Synthetic fallback demo/)).toBeTruthy();
  });
});
