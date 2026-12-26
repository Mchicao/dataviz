import { describe, expect, it } from 'vitest';
import React from 'react';
import { renderToString } from 'react-dom/server';

import { App, type RuntimePayload } from '../../../apps/dataviz_web/src/app';
import {
  RENDER_PLAN_SCHEMA_VERSION,
  SUPPORTED_VISUAL_KINDS,
  type RenderPlan,
  type RuntimeResults,
} from '../../../apps/dataviz_web/src/runtime/types';
import { renderPlan } from '../../../apps/dataviz_web/src/visuals/base/registry';
import {
  InteractionEngine,
  INTERACTION_IR_SCHEMA_VERSION,
  type InteractionIR,
} from '../../../apps/dataviz_web/src/interactions';
import { MapVisualAdvanced } from '../../../apps/dataviz_web/src/visuals/advanced/MapVisualAdvanced';
import { MatrixVisual } from '../../../apps/dataviz_web/src/visuals/advanced/MatrixVisual';
import { PageTooltipOverlay } from '../../../apps/dataviz_web/src/visuals/advanced/PageTooltip';

describe('DataVIZ Web Runtime E2E Path & Service Contract Validation', () => {
  const fullVisualPlan: RenderPlan = {
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: [
      { name: 'v_card', kind: 'card', data_roles: { value: 'measure:total_sales' }, page: 'Overview', geometry: { x: 0, y: 0, width: 200, height: 100 } },
      { name: 'v_kpi', kind: 'kpi', data_roles: { value: 'measure:kpi_metric' }, page: 'Overview', geometry: { x: 210, y: 0, width: 200, height: 100 } },
      { name: 'v_table', kind: 'table', data_roles: { region: 'entity:sales.region', amount: 'measure:sales' }, page: 'Overview', geometry: { x: 0, y: 110, width: 400, height: 200 } },
      { name: 'v_matrix', kind: 'matrix', data_roles: { entity: 'entity:matrix_sales' }, page: 'Overview', geometry: { x: 410, y: 110, width: 400, height: 200 } },
      { name: 'v_bar', kind: 'bar', data_roles: { category: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_column', kind: 'column', data_roles: { category: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_line', kind: 'line', data_roles: { category: 'entity:sales.month', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_area', kind: 'area', data_roles: { category: 'entity:sales.month', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_pie', kind: 'pie', data_roles: { category: 'entity:sales.region', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_donut', kind: 'donut', data_roles: { category: 'entity:sales.region', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_scatter', kind: 'scatter', data_roles: { category: 'entity:sales.category', value: 'measure:profit' }, page: 'Overview' },
      { name: 'v_treemap', kind: 'treemap', data_roles: { label: 'entity:sales.category', size: 'measure:sales' }, page: 'Overview' },
      { name: 'v_stacked_bar', kind: 'stacked_bar', data_roles: { category: 'entity:sales.category', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_stacked_column', kind: 'stacked_column', data_roles: { category: 'entity:sales.category', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_waterfall', kind: 'waterfall', data_roles: { category: 'entity:sales.category', value: 'measure:delta' }, page: 'Overview' },
      { name: 'v_funnel', kind: 'funnel', data_roles: { category: 'entity:sales.region', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_gauge', kind: 'gauge', data_roles: { value: 'measure:kpi_metric', target_metric: 'measure:target' }, page: 'Overview' },
      { name: 'v_heatmap', kind: 'heatmap', data_roles: { row: 'entity:sales.region', column: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_histogram', kind: 'histogram', data_roles: { value: 'measure:prices' }, page: 'Overview' },
      { name: 'v_boxplot', kind: 'box_plot', data_roles: { category: 'entity:sales.region', value: 'measure:prices' }, page: 'Overview' },
      { name: 'v_bullet', kind: 'bullet', data_roles: { category: 'entity:sales.region', value: 'measure:sales', comparison_metric: 'measure:target' }, page: 'Overview' },
      { name: 'v_pareto', kind: 'pareto', data_roles: { category: 'entity:sales.region', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_lollipop', kind: 'lollipop', data_roles: { category: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_combo', kind: 'combo', data_roles: { category: 'entity:sales.month', value: 'measure:sales', comparison_metric: 'measure:profit' }, page: 'Overview' },
      { name: 'v_percent_bar', kind: 'percent_stacked_bar', data_roles: { category: 'entity:sales.category', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_percent_column', kind: 'percent_stacked_column', data_roles: { category: 'entity:sales.category', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_stacked_area', kind: 'stacked_area', data_roles: { category: 'entity:sales.month', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_ribbon', kind: 'ribbon', data_roles: { category: 'entity:sales.category', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_bubbles', kind: 'packed_bubbles', data_roles: { category: 'entity:sales.region', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_gantt', kind: 'gantt', data_roles: { category: 'entity:sales.region', x_axis: 'entity:sales.month', value: 'measure:prices' }, page: 'Overview' },
      { name: 'v_percent_area', kind: 'percent_stacked_area', data_roles: { category: 'entity:sales.month', value: 'measure:sales', series: 'entity:sales.region' }, page: 'Overview' },
      { name: 'v_multi_card', kind: 'multi_row_card', data_roles: { value: 'measure:sales', value_1: 'measure:profit' }, page: 'Overview' },
      { name: 'v_circles', kind: 'circle_view', data_roles: { category: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_density', kind: 'density', data_roles: { x_axis: 'measure:sales', y_axis: 'measure:profit' }, page: 'Overview' },
      { name: 'v_radar', kind: 'radar', data_roles: { x_axis: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_sankey', kind: 'sankey', data_roles: { row: 'entity:sales.region', column: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_words', kind: 'word_cloud', data_roles: { x_axis: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_sunburst', kind: 'sunburst', data_roles: { row: 'entity:sales.region', row_1: 'entity:sales.category', value: 'measure:sales' }, page: 'Overview' },
      { name: 'v_polygon', kind: 'polygon', data_roles: { x_axis: 'measure:x', y_axis: 'measure:y', series: 'entity:sales.region', path: 'measure:order' }, page: 'Overview' },
      { name: 'v_shape', kind: 'shape', shape: { form: 'ellipse', fill: '#336699' }, page: 'Overview' },
      { name: 'v_map', kind: 'map', data_roles: { data: 'entity:stores' }, page: 'Overview' },
      { name: 'v_text', kind: 'text_box', page: 'Overview' },
      { name: 'v_image', kind: 'image', image: { href: 'https://example.com/', alt: 'Site' }, page: 'Overview' },
      { name: 'v_slicer', kind: 'slicer', data_roles: { filter_target: 'entity:sales.region' }, page: 'Overview' },
      {
        name: 'v_custom',
        kind: 'custom_visual',
        data_roles: {
          x_axis: 'entity:sales.region',
          y_axis: 'measure:sales',
          comparison_metric: 'measure:profit',
        },
        custom_spec: {
          schema_version: '1.0.0',
          max_data_points: 100,
          layers: [
            { mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' },
            { mark: 'line', x_role: 'x_axis', y_role: 'comparison_metric', show_points: true },
          ],
        },
        page: 'Overview',
      },
      { name: 'v_tree', kind: 'decomposition_tree', page: 'Overview' },
      { name: 'v_influencers', kind: 'key_influencers', page: 'Overview' },
      { name: 'v_questions', kind: 'qna', page: 'Overview' },
      { name: 'v_unsupported', kind: 'unsupported_custom_kind', page: 'Overview' },
    ],
  };

  const fullRuntimeResults: RuntimeResults = {
    schema_version: '2.0.0',
    visuals: {
      v_card: { 'measure:total_sales': 1250000 },
      v_kpi: { 'measure:kpi_metric': 98.4 },
      v_table: { 'entity:sales.region': ['North', 'South'], 'measure:sales': [700000, 550000] },
      v_matrix: {
        'entity:matrix_sales': [
          { region: 'North', year: '2025', sales: 700000 },
          { region: 'South', year: '2025', sales: 550000 },
        ],
      },
      v_bar: { 'entity:sales.category': ['Tech', 'Furniture'], 'measure:sales': [800000, 450000] },
      v_column: { 'entity:sales.category': ['Tech', 'Furniture'], 'measure:sales': [800000, 450000] },
      v_line: { 'entity:sales.month': ['Jan', 'Feb'], 'measure:sales': [600000, 650000] },
      v_area: { 'entity:sales.month': ['Jan', 'Feb'], 'measure:sales': [600000, 650000] },
      v_pie: { 'entity:sales.region': ['North', 'South'], 'measure:sales': [700000, 550000] },
      v_donut: { 'entity:sales.region': ['North', 'South'], 'measure:sales': [700000, 550000] },
      v_scatter: { 'entity:sales.category': ['Tech', 'Furniture'], 'measure:profit': [200000, 90000] },
      v_treemap: { 'entity:sales.category': ['Tech', 'Furniture'], 'measure:sales': [800000, 450000] },
      v_stacked_bar: { 'entity:sales.category': ['Tech', 'Furniture'], 'entity:sales.region': ['North', 'North'], 'measure:sales': [800000, 450000] },
      v_stacked_column: { 'entity:sales.category': ['Tech', 'Furniture'], 'entity:sales.region': ['North', 'North'], 'measure:sales': [800000, 450000] },
      v_waterfall: { 'entity:sales.category': ['Start', 'Tech', 'Furniture'], 'measure:delta': [700000, 200000, -120000] },
      v_funnel: { 'entity:sales.region': ['North', 'South', 'West'], 'measure:sales': [700000, 550000, 300000] },
      v_gauge: { 'measure:kpi_metric': 84, 'measure:target': 100 },
      v_heatmap: { 'entity:sales.region': ['North', 'South'], 'entity:sales.category': ['Tech', 'Furniture'], 'measure:sales': [700000, 200000, 300000, 100000] },
      v_histogram: { 'measure:prices': [12, 18, 25, 31, 44, 52, 61, 73, 88, 95] },
      v_boxplot: { 'entity:sales.region': ['North', 'North', 'North', 'South', 'South', 'South'], 'measure:prices': [10, 12, 20, 8, 14, 30] },
      v_bullet: { 'entity:sales.region': ['North', 'South'], 'measure:sales': [700000, 550000], 'measure:target': [650000, 650000] },
      v_pareto: { 'entity:sales.region': ['North', 'South', 'West'], 'measure:sales': [700000, 550000, 300000] },
      v_lollipop: { 'entity:sales.category': ['Tech', 'Furniture'], 'measure:sales': [800000, 450000] },
      v_combo: { 'entity:sales.month': ['Jan', 'Feb'], 'measure:sales': [600000, 650000], 'measure:profit': [200000, 90000] },
      v_percent_bar: { 'entity:sales.category': ['Tech', 'Furniture'], 'entity:sales.region': ['North', 'North'], 'measure:sales': [800000, 450000] },
      v_percent_column: { 'entity:sales.category': ['Tech', 'Furniture'], 'entity:sales.region': ['North', 'North'], 'measure:sales': [800000, 450000] },
      v_stacked_area: { 'entity:sales.month': ['Jan', 'Feb', 'Mar'], 'entity:sales.region': ['North', 'North', 'North'], 'measure:sales': [600000, 650000, 700000] },
      v_ribbon: { 'entity:sales.category': ['Tech', 'Tech', 'Furniture', 'Furniture'], 'entity:sales.region': ['North', 'South', 'North', 'South'], 'measure:sales': [800000, 200000, 300000, 250000] },
      v_bubbles: { 'entity:sales.region': ['North', 'South', 'West'], 'measure:sales': [700000, 550000, 300000] },
      v_gantt: { 'entity:sales.region': ['North', 'South'], 'entity:sales.month': ['2025-01-01', '2025-02-01'], 'measure:prices': [30, 45] },
      v_percent_area: { 'entity:sales.month': ['Jan', 'Feb', 'Mar'], 'entity:sales.region': ['North', 'North', 'North'], 'measure:sales': [800000, 450000, 300000] },
      v_multi_card: { 'measure:sales': [800000], 'measure:profit': [200000] },
      v_circles: { 'entity:sales.category': ['Tech', 'Furniture', 'Office'], 'measure:sales': [800000, 450000, 300000] },
      v_density: { 'measure:sales': [800000, 450000, 300000], 'measure:profit': [200000, 90000, 40000] },
      v_radar: { 'entity:sales.category': ['Tech', 'Furniture', 'Office'], 'measure:sales': [800000, 450000, 300000] },
      v_sankey: { 'entity:sales.region': ['North', 'South', 'West'], 'entity:sales.category': ['Tech', 'Furniture', 'Office'], 'measure:sales': [800000, 450000, 300000] },
      v_words: { 'entity:sales.category': ['Tech', 'Furniture', 'Office'], 'measure:sales': [800000, 450000, 300000] },
      v_sunburst: { 'entity:sales.region': ['North', 'South', 'West'], 'entity:sales.category': ['Tech', 'Furniture', 'Office'], 'measure:sales': [800000, 450000, 300000] },
      v_polygon: { 'measure:x': [0, 4, 2], 'measure:y': [0, 0, 3], 'measure:order': [1, 2, 3], 'entity:sales.region': ['North', 'North', 'North'] },
      v_shape: {},
      v_map: {
        'entity:stores': [
          { city: 'New York', lat: 40.71, lng: -74.00, sales: 500000 },
        ],
      },
      v_text: {},
      v_slicer: { 'entity:sales.region': ['North', 'South', 'West'] },
      v_custom: {
        'entity:sales.region': ['North', 'South'],
        'measure:sales': [700000, 550000],
        'measure:profit': [200000, 90000],
      },
      v_tree: {},
      v_influencers: {},
      v_questions: {},
      v_unsupported: {},
    },
  };

  it('1. Renders every supported visual family and graceful unsupported state without crashes', () => {
    const payload: RuntimePayload = { plan: fullVisualPlan, results: fullRuntimeResults };
    const html = renderToString(<App initialPayload={payload} />);

    expect(html).toContain('Overview');
    expect(html).toContain('dv-visual');

    SUPPORTED_VISUAL_KINDS.forEach((kind) => {
      expect(html).toContain(`data-visual-kind="${kind}"`);
    });

    expect(html).toContain('dv-visual-data-unavailable');
    expect(html).toContain('visual no disponible.');
    expect(html).toContain('role="note"');
  });

  it('2. Enforces strict runtime result isolation per visual', () => {
    const isolatedPlan: RenderPlan = {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        { name: 'card_a', kind: 'card', data_roles: { value: 'measure:sales' } },
        { name: 'card_b', kind: 'card', data_roles: { value: 'measure:sales' } },
      ],
    };
    const isolatedResults: RuntimeResults = {
      schema_version: '2.0.0',
      visuals: {
        card_a: { 'measure:sales': 100 },
        card_b: { 'measure:sales': 999 },
      },
    };

    const elements = renderPlan(isolatedPlan, isolatedResults);
    const htmlA = renderToString(elements[0]);
    const htmlB = renderToString(elements[1]);

    expect(htmlA).toContain('>100<');
    expect(htmlA).not.toContain('>999<');
    expect(htmlB).toContain('>999<');
    expect(htmlB).not.toContain('>100<');
  });

  it('3. Handles loading, empty, and error states accurately with WCAG accessibility attributes', () => {
    const loadingHtml = renderToString(<App endpoint="/api/versions/v1/runtime" />);
    expect(loadingHtml).toContain('aria-busy="true"');
    expect(loadingHtml).toContain('Cargando DataVIZ…');

    const emptyPayload: RuntimePayload = {
      plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] },
      results: { schema_version: '2.0.0', visuals: {} },
    };
    const emptyHtml = renderToString(<App initialPayload={emptyPayload} />);
    expect(emptyHtml).toContain('Sin visuales.');

    const emptyCardPlan: RenderPlan = {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ name: 'v_empty', kind: 'bar', data_roles: { category: 'cat', value: 'val' } }],
    };
    const emptyCardResults: RuntimeResults = { schema_version: '2.0.0', visuals: {} };
    const emptyVisualElements = renderPlan(emptyCardPlan, emptyCardResults);
    const emptyVisualHtml = renderToString(emptyVisualElements[0]);
    expect(emptyVisualHtml).toContain('la consulta no devolvió valores');
  });

  it('4. Executes interaction engine, filters, parameters, tooltips, and drill navigation', () => {
    const interactionIR: InteractionIR = {
      schema_version: INTERACTION_IR_SCHEMA_VERSION,
      doc_id: 'doc_e2e',
      global_filters: [
        { filter_id: 'f1', target_field: 'Region', operator: 'equals', values: ['North'] },
      ],
      pages: [
        {
          page_id: 'page_summary',
          drills: [
            {
              drill_id: 'd1',
              target_visual_id: 'v_matrix',
              hierarchy_levels: ['Country', 'State', 'City'],
              current_level_index: 0,
            },
          ],
          tooltips: [
            { tooltip_id: 't1', source_visual_id: 'v_bar', kind: 'default', fields: ['Sales'] },
          ],
        },
      ],
    };

    const engine = new InteractionEngine(interactionIR);
    expect(engine.getState().currentPageId).toBe('page_summary');
    expect(engine.getState().activeFilters.f1.values).toEqual(['North']);

    engine.drillDown('v_matrix');
    expect(engine.getState().activeDrills.v_matrix.current_level_index).toBe(1);

    const tooltipState = {
      isVisible: true,
      position: { x: 100, y: 150 },
      targetPageId: 'page_detail',
      sourceVisualId: 'v_bar',
      dataContext: { Region: 'North', Sales: '$700,000' },
    };
    const tooltipHtml = renderToString(
      <PageTooltipOverlay state={tooltipState} />,
    );
    expect(tooltipHtml).toContain('Vista previa: page_detail');
    expect(tooltipHtml).toContain('North');
  });

  it('5. Preserves authored geometry in a responsive page coordinate system', () => {
    const payload: RuntimePayload = {
      plan: {
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        visuals: [
          {
            name: 'v_pos',
            kind: 'card',
            geometry: { x: 45, y: 90, width: 350, height: 220 },
          },
        ],
      },
      results: { schema_version: '2.0.0', visuals: { v_pos: {} } },
    };

    const html = renderToString(<App initialPayload={payload} />);
    expect(html).toContain('class="dv-visual dv-visual--support"');
    expect(html).toContain('dv-canvas--geometry');
    expect(html).toContain('position:absolute');
    expect(html).toContain('left:0%');
    expect(html).toContain('width:100%');
    expect(html).not.toContain('left:45px');
  });

  it('6. Preserves authored display text after the trusted payload boundary', () => {
    const authoredPlan: RenderPlan = {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        {
          name: 'v_authored_title',
          kind: 'card',
          title: 'SELECT Products FROM Catalog',
          data_roles: { value: 'measure:products' },
        },
      ],
    };
    const payload: RuntimePayload = {
      plan: authoredPlan,
      results: { schema_version: '2.0.0', visuals: {} },
    };

    const html = renderToString(<App initialPayload={payload} />);
    expect(html).toContain('SELECT Products FROM Catalog');
  });
});
