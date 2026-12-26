import React from 'react';
import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render } from '@testing-library/react';
import { App } from '../src/app';
import type { RuntimePayload } from '../src/runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import { measure, saveMeasurements } from '../scripts/performance/measure';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

afterAll(() => saveMeasurements('viewer-jsdom'));

function viewerPayload(): RuntimePayload {
  const visuals = Array.from({ length: 48 }, (_, i) => ({
    name: `visual-${i}`, title: `Visual ${i}`, page: `Page ${Math.floor(i / 12)}`,
    kind: i % 12 === 0 ? 'slicer' : i % 12 === 1 ? 'bar' : 'card',
    geometry: { x: i % 4 * 300, y: Math.floor(i % 12 / 4) * 240, width: 290, height: 230 },
    data_roles: i % 12 === 0 ? { filter_target: 'field:Category' }
      : i % 12 === 1 ? { y_axis: 'field:Category', x_axis: 'measure:Sales' } : { value: 'measure:Sales' },
    query: { from_datasource: 'synthetic', select: [] },
  }));
  return {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals, interactions: [
      { source: 'visual-1', target: 'visual-2', kind: 'filter' },
    ] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: Object.fromEntries(visuals.map((visual, i) => [visual.name, {
      'field:Category': Array.from({ length: 40 }, (_, n) => `Category ${n}`),
      'measure:Sales': i % 12 === 1 ? Array.from({ length: 40 }, (_, n) => 100 + n) : 42,
    }])) },
  };
}

describe('viewer warm event-to-React-commit CPU budgets (no layout or paint)', () => {
  it('acknowledges filters and category selection while data is still pending', () => {
    vi.stubGlobal('fetch', vi.fn((_url, init: RequestInit) => new Promise<Response>((_resolve, reject) => {
      init.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true });
    })));
    const { container } = render(<App initialPayload={viewerPayload()} versionId="synthetic-perf" />);
    const select = container.querySelector('select')!;
    let toggle = false;
    const filterP95 = measure('viewer-filter-acknowledgment', { pages: 4, visuals: 48, mountedVisuals: 12, categories: 40, request: 'unresolved mock' }, () => {
      toggle = !toggle;
      fireEvent.change(select, { target: { value: toggle ? 'Category 1' : 'Category 2' } });
    });
    expect(select.value).toBe(toggle ? 'Category 1' : 'Category 2');
    expect(container.querySelector('[role="status"]')?.textContent).toContain('Datos actualizando');
    expect(container.querySelector('[role="status"]')?.textContent).not.toContain('Datos listos');
    expect(filterP95).toBeLessThan(100);

    const mark = container.querySelector('[aria-label^="Seleccionar Category "]')!;
    expect(mark).toBeTruthy();
    const selectionP95 = measure('viewer-category-acknowledgment', { visuals: 48, categories: 40, request: 'unresolved mock' }, () => fireEvent.click(mark));
    expect(container.querySelector('[role="status"]')?.textContent).toContain('Filtros 2');
    expect(selectionP95).toBeLessThan(100);
  });

  it('switches pages without fetching or retaining another page canvas', () => {
    const fetch = vi.fn();
    vi.stubGlobal('fetch', fetch);
    const { container } = render(<App initialPayload={viewerPayload()} />);
    let page = 0;
    const p95 = measure('viewer-page-switch', { pages: 4, visuals: 48, mountedVisuals: 12 }, () => {
      page = page === 0 ? 1 : 0;
      fireEvent.click([...container.querySelectorAll('.dv-page-nav button')].find((button) => button.textContent === `Página ${page}`)!);
    });
    expect(container.querySelector<HTMLElement>('.dv-page')?.dataset.page).toBe(`Page ${page}`);
    expect(container.querySelectorAll('.dv-visual')).toHaveLength(12);
    expect(fetch).not.toHaveBeenCalled();
    expect(p95).toBeLessThan(100);
  });
});
