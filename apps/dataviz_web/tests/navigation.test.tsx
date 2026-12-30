import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';

import { App, interactionIRFromPlan } from '../src/app';
import {
  derivePageDrills,
  hierarchyLevelsForVisual,
  pageNavWindow,
  visualAtHierarchyLevel,
} from '../src/interactions/navigation';
import { hierarchyFilterValue } from '../src/visuals/advanced/navigatorContract';
import { RENDER_PLAN_SCHEMA_VERSION } from '../src/runtime/types';
import type { VisualSpec } from '../src/runtime/types';

const hierarchicalTable: VisualSpec = {
  data_roles: {
    y_axis: 'field:Category',
    y_axis_2: 'field:Sub-Category',
    y_axis_3: 'field:Product Name (group)',
    y_axis_4: 'field:Product Name',
  },
  kind: 'table',
  name: 'source_sheet',
  page: 'Overview',
  title: 'Source Sheet',
};

const productDrillPath = { levels: ['Category', 'Sub-Category', 'Product Name (group)', 'Product Name'], name: 'Product' } as const;

describe('hierarchyFilterValue ? source-declared filter semantics', () => {
  it('uses the declared filter field value instead of assuming the visible label', () => {
    const navigator = {
      data: { idField: 'EmployeeId', labelField: 'EmployeeName', parentField: 'ManagerId', pathFields: [] }, filter: { targetField: 'Department', valueField: 'Department' }, geometry: {}, kind: 'hierarchy' as const, mode: 'recursive' as const, navigationId: 'nav', pageId: 'Overview', pathSeparator: '|', searchable: false, selectionParameters: { path: [] }, sourceSelection: { listen: false }, sourceVisualId: 'Overview::Employees',
    };
    const results = {
      'field:Department': ['Sales', 'Operations'],
      'field:EmployeeId': [10, 11],
      'field:EmployeeName': ['EVP 1', 'EVP 2'],
    };

    expect(hierarchyFilterValue(navigator, { id: '10', label: 'EVP 1', path: ['EVP 1'] }, results)).toBe('Sales');
  });
});

describe('hierarchyLevelsForVisual — jerarquía derivada del payload', () => {
  it('extrae en orden los niveles field: de los roles axis numerados', () => {
    expect(hierarchyLevelsForVisual(hierarchicalTable, [productDrillPath])).toEqual([
      'Category',
      'Sub-Category',
      'Product Name (group)',
      'Product Name',
    ]);
  });

  it('devuelve vacío cuando no hay al menos dos niveles field: (sin drill, control oculto)', () => {
    expect(hierarchyLevelsForVisual({
      data_roles: { x_axis: 'field:Region', y_axis: 'measure:Sales' }, kind: 'bar', name: 'single',
    })).toEqual([]);
    expect(hierarchyLevelsForVisual({
      data_roles: { filter_target: 'parameter:P 6' }, kind: 'slicer', name: 'params',
    })).toEqual([]);
    expect(hierarchyLevelsForVisual({ kind: 'card', name: 'bare' })).toEqual([]);
  });

  it('ignora refs que no son field: y ordena sufijos numéricamente', () => {
    expect(hierarchyLevelsForVisual({
      data_roles: {
        x_axis: 'measure:Sales',
        y_axis: 'field:One',
        y_axis_10: 'field:Ten',
        y_axis_2: 'parameter:Second',
      },
      kind: 'table',
      name: 'mixed',
    }, [{ levels: ['One', 'Ten'] }])).toEqual(['One', 'Ten']);
  });

  it('elige la familia axis con más niveles (x o y)', () => {
    expect(hierarchyLevelsForVisual({
      data_roles: { x_axis: 'field:Segment', x_axis_2: 'field:Ship Mode', y_axis: 'field:One' },
      kind: 'bar',
      name: 'x_family',
    }, [{ levels: ['Segment', 'Ship Mode'] }])).toEqual(['Segment', 'Ship Mode']);
  });

  it('no inventa drill para un eje compuesto sin drill-path declarado', () => {
    expect(hierarchyLevelsForVisual({
      data_roles: { x_axis: 'measure:Sales', y_axis: 'field:Category', y_axis_2: 'field:Sub-Category' },
      kind: 'bar',
      name: 'plain_composite',
    })).toEqual([]);
  });

});

describe('derivePageDrills — DrillSpecs deterministas por página', () => {
  it('deriva un DrillSpec por visual con jerarquía y omite los demás', () => {
    const drills = derivePageDrills('Overview', [
      hierarchicalTable,
      { kind: 'card', name: 'plain' },
    ], [productDrillPath]);
    expect(drills).toEqual([{
      current_level_index: 0,
      drill_id: 'Overview:derived-drill:source_sheet',
      hierarchy_levels: ['Category', 'Sub-Category', 'Product Name (group)', 'Product Name'],
      target_visual_id: 'source_sheet',
    }]);
  });
});

describe('interactionIRFromPlan — emite drills derivados del plan', () => {
  it('adjunta drills por página y no inventa drills para páginas planas', () => {
    const ir = interactionIRFromPlan({
      metadata: { drill_paths: [productDrillPath] },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        hierarchicalTable,
        { name: 'flat_note', kind: 'text_box', page: 'Flat page' },
      ],
    });
    expect(ir.pages?.[0].drills).toHaveLength(1);
    expect(ir.pages?.[0].drills?.[0].target_visual_id).toBe('source_sheet');
    expect(ir.pages?.[1].drills ?? []).toEqual([]);
  });
});

describe('visualAtHierarchyLevel ? reagrupaci?n ejecutable', () => {
  it('reemplaza los niveles de jerarqu?a en group_by/select por el nivel activo', () => {
    const visual: VisualSpec = {
      data_roles: { x_axis: 'measure:Sales', y_axis: 'field:Category', y_axis_2: 'field:Sub-Category' },
      kind: 'bar',
      name: 'product',
      query: {
        filters: [{ op: 'eq', expression: { kind: 'field_ref', name: 'Region' }, values: ['West'] }],
        from_datasource: 'Orders',
        group_by: [
          { kind: 'field_ref', name: 'Category' },
          { kind: 'field_ref', name: 'Sub-Category' },
        ],
        select: [
          { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } },
          { alias: 'Category', expression: { kind: 'field_ref', name: 'Category' } },
          { alias: 'Sub-Category', expression: { kind: 'field_ref', name: 'Sub-Category' } },
        ],
      },
    };

    const drilled = visualAtHierarchyLevel(visual, ['Category', 'Sub-Category'], 1);
    const query = drilled.query as Record<string, unknown>;
    expect(query.group_by).toEqual([{ kind: 'field_ref', name: 'Sub-Category' }]);
    expect(query.select).toEqual([
      { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } },
      { alias: 'Sub-Category', expression: { kind: 'field_ref', name: 'Sub-Category' } },
    ]);
    expect(query.filters).toEqual([{ expression: { kind: 'field_ref', name: 'Region' }, op: 'eq', values: ['West'] }]);
  });

  it('rewrites sort_by keys that reference removed hierarchy levels', () => {
    const base: VisualSpec = {
      data_roles: { x_axis: 'measure:Sales', y_axis: 'field:Category', y_axis_2: 'field:Sub-Category' },
      kind: 'bar',
      name: 'product',
      query: {
        from_datasource: 'Orders',
        group_by: [
          { entity: 'Orders', kind: 'field_ref', name: 'Category' },
          { entity: 'Orders', kind: 'field_ref', name: 'Sub-Category' },
        ],
        select: [
          { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } },
          { alias: 'Cat', expression: { entity: 'Orders', kind: 'field_ref', name: 'Category' } },
          { alias: 'Sub-Category', expression: { entity: 'Orders', kind: 'field_ref', name: 'Sub-Category' } },
        ],
        sort_by: [
          { direction: 'desc', expression: { kind: 'measure_ref', name: 'Sales' } },
          { direction: 'asc', expression: { entity: 'Orders', kind: 'field_ref', name: 'Category' } },
          { direction: 'desc', expression: { entity: 'Orders', kind: 'field_ref', name: 'Sub-Category' } },
        ],
      },
    };

    const atLevel0 = visualAtHierarchyLevel(base, ['Category', 'Sub-Category'], 0).query as Record<string, unknown>;
    expect(atLevel0.sort_by).toEqual([
      { direction: 'desc', expression: { kind: 'measure_ref', name: 'Sales' } },
      { direction: 'asc', expression: { entity: 'Orders', kind: 'field_ref', name: 'Category' } },
    ]);

    const atLevel1 = visualAtHierarchyLevel(base, ['Category', 'Sub-Category'], 1).query as Record<string, unknown>;
    expect(atLevel1.sort_by).toEqual([
      { direction: 'desc', expression: { kind: 'measure_ref', name: 'Sales' } },
      { direction: 'desc', expression: { entity: 'Orders', kind: 'field_ref', name: 'Sub-Category' } },
    ]);

    const topOnly: VisualSpec = {
      ...base,
      query: {
        ...base.query,
        sort_by: [{ direction: 'asc', expression: { kind: 'field_ref', name: 'Cat' } }],
      },
    };
    const drilledTopOnly = visualAtHierarchyLevel(topOnly, ['Category', 'Sub-Category'], 1).query as Record<string, unknown>;
    expect(drilledTopOnly.sort_by).toEqual([
      { direction: 'asc', expression: { entity: 'Orders', kind: 'field_ref', name: 'Sub-Category' } },
    ]);
  });
});

describe('pageNavWindow — ventana e indicador de overflow', () => {
  const ninePages = Array.from({ length: 9 }, (_, index) => `Page ${index + 1}`);

  it('sin overflow muestra todas las páginas', () => {
    const result = pageNavWindow(['A', 'B'], 'A', 8);
    expect(result).toEqual({
      canNext: false,
      canPrev: false,
      hasOverflow: false,
      position: 1,
      total: 2,
      visible: ['A', 'B'],
    });
  });

  it('con overflow acota la ventana y habilita la navegación adjacente', () => {
    const first = pageNavWindow(ninePages, 'Page 1', 4);
    expect(first.visible).toEqual(['Page 1', 'Page 2', 'Page 3', 'Page 4']);
    expect(first.hasOverflow).toBe(true);
    expect(first.canPrev).toBe(false);
    expect(first.canNext).toBe(true);

    const last = pageNavWindow(ninePages, 'Page 9', 4);
    expect(last.visible).toEqual(['Page 6', 'Page 7', 'Page 8', 'Page 9']);
    expect(last.canPrev).toBe(true);
    expect(last.canNext).toBe(false);

    const middle = pageNavWindow(ninePages, 'Page 5', 4);
    expect(middle.visible).toEqual(['Page 4', 'Page 5', 'Page 6', 'Page 7']);
    expect(middle.canPrev).toBe(true);
    expect(middle.canNext).toBe(true);
    expect(middle.position).toBe(5);
  });

  it('exige al menos una página visible aunque el ancho disponible sea cero', () => {
    const result = pageNavWindow(['A', 'B', 'C'], 'B', 0);
    expect(result.visible).toEqual(['B']);
    expect(result.hasOverflow).toBe(true);
  });
});

describe('App — controles de navegación sin causa muerta', () => {
  it('oculta Limpiar filtros cuando la página nunca puede tener filtros', () => {
    const { container } = render(
      <App
        initialPayload={{
          plan: {
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [{ kind: 'text_box', name: 'note', page: 'Overview', title: 'You are currently viewing:' }],
          },
          results: { schema_version: '2.0.0', visuals: {} },
        }}
      />,
    );
    expect(screen.queryByRole('button', { name: 'Limpiar filtros' })).toBeNull();
    expect(container.querySelector('.dv-clear-filters')).toBeNull();
  });

  it('muestra Limpiar filtros con razón accesible cuando está deshabilitado y con slicer de campo puede actuar', () => {
    render(
      <App
        initialPayload={{
          plan: {
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [{
              data_roles: { filter_target: 'field:Category' },
              kind: 'slicer',
              name: 'category_filter',
              page: 'Overview',
            }],
          },
          results: {
            schema_version: '2.0.0',
            visuals: { category_filter: { 'field:Category': ['Furniture'] } },
          },
        }}
      />,
    );
    const clear = screen.getByRole('button', { name: 'Limpiar filtros' }) as HTMLButtonElement;
    expect(clear.disabled).toBe(true);
    expect(clear.title).toContain('Sin filtros activos');
  });

  it('renderiza drill jerárquico que sube y baja con límites y razón accesible', () => {
    const { container } = render(
      <App
        initialPayload={{
          plan: {
            metadata: { drill_paths: [productDrillPath] },
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [hierarchicalTable],
          },
          results: { schema_version: '2.0.0', visuals: {} },
        }}
      />,
    );

    expect(container.querySelector('.dv-drill-bar')).not.toBeNull();
    expect(screen.getByText('Nivel actual: Category')).toBeTruthy();

    const down = screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }) as HTMLButtonElement;
    const up = screen.getByRole('button', { name: 'Subir nivel Source Sheet' }) as HTMLButtonElement;
    expect(up.disabled).toBe(true);
    expect(up.title).toContain('nivel superior');

    fireEvent.click(down);
    expect(screen.getByText('Nivel actual: Sub-Category')).toBeTruthy();
    expect((screen.getByRole('button', { name: 'Subir nivel Source Sheet' }) as HTMLButtonElement).disabled).toBe(false);

    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }));
    fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }));
    expect(screen.getByText('Nivel actual: Product Name')).toBeTruthy();
    const deepest = screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }) as HTMLButtonElement;
    expect(deepest.disabled).toBe(true);
    expect(deepest.title).toContain('nivel más profundo');
  });

  it('reconsulta el visual con el siguiente group_by al hacer drill down', async () => {
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ 'Sub-Category': 'Chairs', Sales: 42 }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      render(
        <App
          endpoint="/api/versions/v-1/runtime"
          initialPayload={{
            plan: {
              metadata: { drill_paths: [{ ...productDrillPath, datasource: 'Orders' }] },
              schema_version: RENDER_PLAN_SCHEMA_VERSION,
              visuals: [{
                ...hierarchicalTable,
                kind: 'bar',
                data_roles: { y_axis: 'field:Category', y_axis_2: 'field:Sub-Category', x_axis: 'measure:Sales' },
                query: {
                  from_datasource: 'Orders',
                  filters: [],
                  group_by: [
                    { kind: 'field_ref', name: 'Category' },
                    { kind: 'field_ref', name: 'Sub-Category' },
                  ],
                  select: [
                    { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } },
                    { alias: 'Category', expression: { kind: 'field_ref', name: 'Category' } },
                    { alias: 'Sub-Category', expression: { kind: 'field_ref', name: 'Sub-Category' } },
                  ],
                  sort_by: [
                    { direction: 'asc', expression: { kind: 'field_ref', name: 'Category' } },
                  ],
                },
              }],
            },
            results: {
              schema_version: '2.0.0',
              visuals: {
                source_sheet: {
                  'field:Category': ['Furniture'],
                  'field:Sub-Category': ['Chairs'],
                  'measure:Sales': [42],
                },
              },
            },
          }}
        />,
      );

      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }));
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      const body = JSON.parse(String(queryFetch.mock.calls[0][1].body)).queries[0];
      expect(body.group_by).toEqual([{ kind: 'field_ref', name: 'Sub-Category' }]);
      expect(body.select).toEqual([
        { alias: 'Sales', expression: { kind: 'measure_ref', name: 'Sales' } },
        { alias: 'Sub-Category', expression: { kind: 'field_ref', name: 'Sub-Category' } },
      ]);
      expect(body.sort_by).toEqual([{ direction: 'asc', expression: { kind: 'field_ref', name: 'Sub-Category' } }]);
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('preserves drill position across query-result refresh and page round trips', async () => {
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ 'Sub-Category': 'Chairs', 'Product Name (group)': 'Home' }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    try {
      render(<App
        endpoint="/api/versions/v-1/runtime"
        initialPayload={{
          plan: {
            metadata: { drill_paths: [productDrillPath] },
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [{
              ...hierarchicalTable,
              query: {
                filters: [],
                from_datasource: 'Orders',
                group_by: productDrillPath.levels.map((name) => ({ kind: 'field_ref', name })),
                select: productDrillPath.levels.map((name) => ({ alias: name, expression: { kind: 'field_ref', name } })),
              },
            }, { kind: 'text_box', name: 'detail_note', page: 'Detail', title: 'Details' }],
          },
          results: { schema_version: '2.0.0', visuals: {} },
        }}
      />);

      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }));
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
      expect(queryFetch).toHaveBeenCalledOnce();
      expect(screen.getByText('Nivel actual: Sub-Category')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Detail' }));
      expect(screen.queryByRole('button', { name: 'Bajar nivel Source Sheet' })).toBeNull();
      fireEvent.click(screen.getByRole('button', { name: 'Overview' }));
      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Source Sheet' }));

      expect(screen.getByText('Nivel actual: Product Name (group)')).toBeTruthy();
      await waitFor(() => expect(queryFetch).toHaveBeenCalledTimes(2));
      expect(JSON.parse(String(queryFetch.mock.calls[1][1].body)).queries[0].group_by).toEqual([
        { kind: 'field_ref', name: 'Product Name (group)' },
      ]);
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('sincroniza Hierarchy Navigator al seleccionar una fila cuando dashboard listeners estan habilitados', async () => {
    const { container } = render(
      <App initialPayload={{
        plan: {
          metadata: { navigation_contracts: [{
            kind: 'hierarchy', navigation_id: 'nav-1', page_id: 'Example 4',
            source_visual_id: 'Example 4::Hierarchy Source', mode: 'recursive', path_separator: '|',
            geometry: { x: 0, y: 200, width: 600, height: 400 },
            data: { id_field: 'EmployeeId', label_field: 'EmployeeName', parent_field: 'ManagerId', path_fields: [] },
            selection_parameters: { id: 'Selected ID', label: 'Selected Name' },
            filter: { target_field: 'Department', value_field: 'Department' },
            source_selection: { emit_field: 'EmployeeId', listen: true }, searchable: true,
          }] },
          schema_version: RENDER_PLAN_SCHEMA_VERSION,
          visuals: [{
            name: 'Example 4::Hierarchy Source',
            kind: 'table',
            page: 'Example 4',
            title: 'Hierarchy',
            geometry: { x: 640, y: 200, width: 600, height: 400 },
            data_roles: { label: 'field:EmployeeName', y_axis: 'field:EmployeeId', y_axis_2: 'field:ManagerId' },
            query: { from_datasource: 'Employees', select: [], group_by: [], filters: [] },
          }, {
            name: 'selected-id', kind: 'slicer', page: 'Example 4', title: 'Selected ID',
            data_roles: { filter_target: 'parameter:Selected ID' },
          }, {
            name: 'selected-name', kind: 'slicer', page: 'Example 4', title: 'Selected Name',
            data_roles: { filter_target: 'parameter:Selected Name' },
          }],
        },
        results: { schema_version: '2.0.0', visuals: {
          'Example 4::Hierarchy Source': {
            'field:Department': ['Executive', 'Sales', 'Operations'],
            'field:EmployeeId': [1, 10, 20],
            'field:EmployeeName': ['President', 'EVP 1', 'EVP 2'],
            'field:ManagerId': [null, 1, 1],
          },
          'selected-id': { 'parameter:Selected ID': '' },
          'selected-name': { 'parameter:Selected Name': '' },
        } },
      }} />
    );
    const rows = container.querySelectorAll('tbody tr');
    expect(rows).toHaveLength(3);
    fireEvent.click(rows[1]);
    expect((await screen.findByRole('button', { name: 'EVP 1' })).getAttribute('aria-current')).toBe('true');
    expect(rows[1].getAttribute('aria-selected')).toBe('true');
    expect((screen.getByRole('textbox', { name: 'Selected ID' }) as HTMLInputElement).value).toBe('10');
    expect((screen.getByRole('textbox', { name: 'Selected Name' }) as HTMLInputElement).value).toBe('EVP 1');
    expect(screen.getByText('Department: Sales')).toBeTruthy();
  });

  it('no renderiza controles de drill cuando ningún visual tiene jerarquía', () => {
    const { container } = render(
      <App
        initialPayload={{
          plan: {
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [{ data_roles: { value: 'measure:Sales' }, kind: 'card', name: 'card_only' }],
          },
          results: { schema_version: '2.0.0', visuals: { card_only: { 'measure:Sales': 10 } } },
        }}
      />,
    );
    expect(container.querySelector('.dv-drill-bar')).toBeNull();
  });
});

describe('App — overflow explícito de páginas', () => {
  const fourPages = ['Alpha', 'Beta', 'Gamma', 'Delta'];

  const overflowPayload = {
    plan: {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: fourPages.map((page, index) => ({
        data_roles: { value: `measure:v${index}` },
        kind: 'card',
        name: `card_${index}`,
        page,
      })),
    },
    results: {
      schema_version: '2.0.0',
      visuals: Object.fromEntries(fourPages.map((_, index) => [`card_${index}`, { [`measure:v${index}`]: index }])),
    },
  } as const;

  it('muestra prev/next e indicador cuando hay más páginas que ancho disponible', () => {
    render(<App initialPayload={overflowPayload} navViewportWidth={256} />);

    expect(screen.getByText('Página 1 de 4')).toBeTruthy();
    const prev = screen.getByRole('button', { name: 'Ir a la página anterior' }) as HTMLButtonElement;
    const next = screen.getByRole('button', { name: 'Ir a la página siguiente' }) as HTMLButtonElement;
    expect(prev.disabled).toBe(true);
    expect(prev.title).toContain('primera página');
    expect(next.disabled).toBe(false);

    expect(screen.queryByRole('button', { name: 'Gamma' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Alpha' })).toBeTruthy();

    fireEvent.click(next);
    expect(screen.getByRole('heading', { name: 'Beta' })).toBeTruthy();
    expect(screen.getByText('Página 2 de 4')).toBeTruthy();
    expect((screen.getByRole('button', { name: 'Ir a la página anterior' }) as HTMLButtonElement).disabled).toBe(false);

    expect(screen.getByRole('button', { name: 'Gamma' })).toBeTruthy();
  });

  it('no muestra controles de overflow cuando todas las páginas caben', () => {
    render(<App initialPayload={overflowPayload} navViewportWidth={1024} />);
    expect(screen.queryByRole('button', { name: 'Ir a la página anterior' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Ir a la página siguiente' })).toBeNull();
    expect(screen.queryByText('Página 1 de 4')).toBeNull();
    for (const page of fourPages) {
      expect(screen.getByRole('button', { name: page })).toBeTruthy();
    }
  });
});
