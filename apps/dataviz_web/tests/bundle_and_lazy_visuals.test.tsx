import React from 'react';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { App } from '../src/app';
import { RenderPlanInterpreter } from '../src/runtime/interpreter';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import type { InterpretedVisual, QueryResults } from '../src/runtime/types';
import type { GeographicPolygonAtlas } from '../src/visuals/advanced/geography';
import { CustomVisual, MapVisualAdvanced } from '../src/visuals/base/deferredVisuals';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const atlas: GeographicPolygonAtlas = {
  regions: {
    'US-CA': { b: [-124.4, 32.5, -114.1, 42], d: 'M-123,-41 L-115,-41 L-115,-33 Z', l: 'us_state' },
    'US-GA': { b: [-85.6, 30.3, -80.8, 35], d: 'M-85,-34 L-81,-34 L-81,-31 Z', l: 'us_state' },
    'US-TX': { b: [-106.6, 25.8, -93.5, 36.5], d: 'M-104,-35 L-94,-35 L-94,-27 Z', l: 'us_state' },
  },
};

function mapVisual(states: string[], sales: number[]): InterpretedVisual {
  return {
    geometry: {},
    kind: 'map',
    name: 'sales_map',
    roles: {
      location: { data: states, ref: 'field:State' },
      value: { data: sales, ref: 'measure:Sales' },
    },
    supported: true,
    title: 'Sales by State',
  };
}

function customVisual(results: QueryResults): InterpretedVisual {
  const interpreter = new RenderPlanInterpreter({ schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { combo: results } });
  const [visual] = interpreter.interpret({
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: [{
      custom_spec: {
        layers: [
          { mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' },
          { mark: 'line', x_role: 'x_axis', y_role: 'comparison_metric', show_points: true },
        ],
        max_data_points: 1000,
        schema_version: '1.0.0',
      },
      data_roles: { comparison_metric: 'measure:Profit', x_axis: 'field:Region', y_axis: 'measure:Sales' },
      kind: 'custom_visual',
      name: 'combo',
      title: 'Sales and Profit',
    }],
  });
  return visual;
}

describe('lazy visual chunks', () => {
  it('mounts the deferred map, draws region polygons and keeps zoom and mode across filtered data', async () => {
    const onDataSelect = vi.fn();
    const props = { initialAtlas: atlas, onDataSelect };
    const { container, rerender } = render(
      <MapVisualAdvanced {...props} visual={mapVisual(['California', 'Texas', 'Georgia'], [500, 350, 220])} />,
    );
    expect(container.querySelector('[aria-busy="true"]')?.textContent).toBe('Sales by State');

    await waitFor(() => expect(container.querySelectorAll('[data-map-layer="polygons"] [data-region-id]')).toHaveLength(3));
    expect(container.querySelector('[aria-busy="true"]')).toBeNull();
    fireEvent.click(container.querySelector('[data-region-id="US-TX"]') as Element);
    expect(onDataSelect).toHaveBeenCalledWith(expect.objectContaining({ name: 'sales_map' }), 'field:State', 'Texas');
    fireEvent.click(screen.getByRole('button', { name: 'Acercar mapa' }));
    expect(screen.getByText('1.5×')).toBeTruthy();

    rerender(<MapVisualAdvanced {...props} visual={mapVisual(['California', 'Texas'], [500, 350])} />);
    expect(container.querySelectorAll('[data-map-layer="polygons"] [data-region-id]')).toHaveLength(2);
    expect(container.querySelector('[data-region-id="US-GA"]')).toBeNull();
    expect(screen.getByText('1.5×')).toBeTruthy();
  });

  it('mounts the deferred custom visual with real SVG marks and redraws them after a filter update', async () => {
    const all = { 'field:Region': ['Norte', 'Centro', 'Sur', 'Oriente'], 'measure:Profit': [24, 31, 22, 44], 'measure:Sales': [182, 224, 198, 276] };
    const { container, rerender } = render(<CustomVisual visual={customVisual(all)} />);
    expect(container.querySelector('[aria-busy="true"]')?.textContent).toBe('Sales and Profit');

    await waitFor(() => expect(container.querySelectorAll('svg rect.dv-bar')).toHaveLength(4));
    expect(container.querySelectorAll('svg polyline')).toHaveLength(1);
    expect(container.querySelectorAll('svg circle')).toHaveLength(4);

    rerender(<CustomVisual visual={customVisual({ 'field:Region': ['Norte', 'Sur'], 'measure:Profit': [24, 22], 'measure:Sales': [182, 198] })} />);
    expect(container.querySelectorAll('svg rect.dv-bar')).toHaveLength(2);
    expect(container.querySelector<HTMLElement>('section.dv-custom')?.dataset.sourceMarkCount).toBe('2');
  });

  it('mounts the lazy hierarchy navigator inside the viewer and keeps its search while filters change', async () => {
    const { container } = render(
      <App initialPayload={{
        plan: {
          metadata: { navigation_contracts: [{
            data: { id_field: 'EmployeeId', label_field: 'EmployeeName', parent_field: 'ManagerId', path_fields: [] },
            filter: { target_field: 'Department', value_field: 'Department' },
            geometry: { height: 400, width: 600, x: 0, y: 200 },
            kind: 'hierarchy',
            mode: 'recursive',
            navigation_id: 'nav-lazy',
            page_id: 'Org',
            path_separator: '|',
            searchable: true,
            selection_parameters: { id: 'Selected ID', label: 'Selected Name' },
            source_selection: { emit_field: 'EmployeeId', listen: true },
            source_visual_id: 'Org::Source',
          }] },
          schema_version: RENDER_PLAN_SCHEMA_VERSION,
          visuals: [{
            data_roles: { label: 'field:EmployeeName', y_axis: 'field:EmployeeId', y_axis_2: 'field:ManagerId' },
            geometry: { height: 400, width: 600, x: 640, y: 200 },
            kind: 'table',
            name: 'Org::Source',
            page: 'Org',
            query: { filters: [], from_datasource: 'Employees', group_by: [], select: [] },
            title: 'Employees',
          }],
        },
        results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
          'Org::Source': {
            'field:Department': ['Executive', 'Sales', 'Operations'],
            'field:EmployeeId': [1, 10, 20],
            'field:EmployeeName': ['President', 'EVP 1', 'EVP 2'],
            'field:ManagerId': [null, 1, 1],
          },
        } },
      }} />,
    );

    const search = await screen.findByRole('searchbox', { name: 'Buscar en la jerarquía' });
    expect(container.querySelector('.dv-hierarchy-navigator')).not.toBeNull();
    fireEvent.change(search, { target: { value: 'EVP' } });
    fireEvent.click(screen.getByRole('button', { name: 'EVP 2' }));
    expect(screen.getByText('Department: Operations')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'EVP 2' }).getAttribute('aria-current')).toBe('true');

    fireEvent.click(container.querySelectorAll('tbody tr')[1]);
    expect(screen.getByText('Department: Sales')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'EVP 1' }).getAttribute('aria-current')).toBe('true');
    expect((screen.getByRole('searchbox', { name: 'Buscar en la jerarquía' }) as HTMLInputElement).value).toBe('EVP');
  });
});
