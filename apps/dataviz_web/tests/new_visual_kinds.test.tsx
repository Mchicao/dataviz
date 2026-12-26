import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, waitFor } from '@testing-library/react';

import { isAnalysisKind, rolesForKindChange } from '../src/authoring/analysisRoles';
import { visualFromIR, visualToIR } from '../src/authoring/presentationBridge';
import { createVisual } from '../src/authoring/seed';
import { validateCanonicalPresentationIR } from '../src/authoring/types';
import { SUPPORTED_VISUAL_KINDS } from '../src/runtime/types';
import type { InterpretedVisual, RenderPlan, RuntimeResults } from '../src/runtime/types';
import type { VisualProps } from '../src/visuals/base/types';
import { renderPlan, renderVisual } from '../src/visuals/base/registry';
import { packCircles } from '../src/visuals/base/PackedBubblesVisual';

type Roles = Record<string, [string, (string | number | null)[]]>;

const make = (kind: string, roles: Roles, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: {}, kind, name: kind, supported: true, title: kind,
  roles: Object.fromEntries(Object.entries(roles).map(([role, [ref, data]]) => [role, { data, ref }])),
  ...extra,
});

async function draw(visual: InterpretedVisual, selector: string, onDataSelect?: VisualProps['onDataSelect']): Promise<HTMLElement> {
  const { container } = render(<React.Suspense fallback="…">{renderVisual(visual, undefined, undefined, onDataSelect)}</React.Suspense>);
  await waitFor(() => expect(container.querySelector(selector)).not.toBeNull());
  return container;
}

const count = (container: HTMLElement, selector: string): number => container.querySelectorAll(selector).length;
const titles = (container: HTMLElement, selector: string): string[] => [...container.querySelectorAll(`${selector} title`)].map((node) => node.textContent);

describe('new visual kinds', () => {
  const region: Roles[string] = ['field:Region', ['West', 'East', 'South']];
  const sales: Roles[string] = ['measure:Sales', [30, 20, 10]];

  it.each<[string, Roles, string, number]>([
    ['circle_view', { x_axis: region, value: sales }, '.dv-circle-mark', 3],
    ['density', { x_axis: ['measure:X', [1, 2, 3]], y_axis: ['measure:Y', [1, 4, 2]] }, '.dv-density-point', 3],
    ['polygon', { x_axis: ['field:X', [0, 1, 1, 5, 6, 6]], y_axis: ['field:Y', [0, 0, 1, 5, 5, 6]], series: ['field:Id', ['a', 'a', 'a', 'b', 'b', 'b']], path: ['field:P', [1, 2, 3, 1, 2, 3]] }, '.dv-polygon-shape', 2],
  ])('draws one mark per item in %s', async (kind, roles, selector, marks) => {
    const container = await draw(make(kind, roles), selector);
    expect(count(container, selector)).toBe(marks);
  });

  it.each<[string, Roles, string]>([
    ['radar', { x_axis: region, value: sales, value_1: ['measure:Cost', [3, 2, 1]] }, 'measure'],
    ['sankey', { row: region, column: ['field:Segment', ['A', 'B', 'A']], value: sales }, 'West'],
    ['sunburst', { row: region, row_1: ['field:Segment', ['A', 'B', 'A']], value: sales }, 'West'],
    ['word_cloud', { x_axis: region, value: sales }, 'West'],
    ['multi_row_card', { x_axis: region, value: sales, value_1: ['measure:Cost', [3, 2, 1]] }, 'Cost'],
  ])('shows its data and an empty state in %s', async (kind, roles, text) => {
    const container = await draw(make(kind, roles), 'section');
    await waitFor(() => expect(container.textContent).toContain(text === 'measure' ? 'Cost' : text));
    const empty = await draw(make(kind, {}), 'section');
    await waitFor(() => expect(empty.textContent).toMatch(/no devolvió valores/i));
  });

  it('selects marks with the mouse and the keyboard', async () => {
    const select = vi.fn();
    const visual = make('circle_view', { x_axis: region, value: sales });
    const container = await draw(visual, '.dv-circle-mark', select);
    const mark = container.querySelector('.dv-circle-mark')!;
    fireEvent.click(mark);
    fireEvent.keyDown(mark, { key: 'Enter' });
    expect(select).toHaveBeenCalledTimes(2);
    expect(select).toHaveBeenCalledWith(visual, 'field:Region', 'West', 0);
  });

  it('shows the empty state of numeric plots', async () => {
    for (const kind of ['circle_view', 'density', 'polygon']) {
      const container = await draw(make(kind, {}), 'section');
      expect(container.textContent).toMatch(/no devolvió valores/i);
    }
  });

  it('draws a shape with its text and no data', async () => {
    const container = await draw(make('shape', {}, { figure: { fill: '#123b63', form: 'star', text: 'Ventas' } }), '.dv-shape');
    expect(container.querySelector<HTMLElement>('.dv-shape')?.dataset.shape).toBe('star');
    expect(container.textContent).toContain('Ventas');
  });
});

describe('existing kinds with migrated data', () => {
  it('draws bins that come counted without binning them again', async () => {
    const select = vi.fn();
    const visual = make('histogram', { x_axis: ['field:Price (bin)', [20, 0, 10, 50]], y_axis: ['measure:Count', [44, 5, 20, 9]] });
    const container = await draw(visual, '.dv-histogram-bin', select);
    const bins = [...container.querySelectorAll<SVGElement>('.dv-histogram-bin')];
    expect(bins.map((bin) => Number(bin.dataset.histogramCount))).toEqual([5, 20, 44, 9]);
    expect(titles(container, '.dv-histogram-bin')[0]).toBe('0 – 10: 5 Count');
    const lefts = bins.map((bin) => Number(bin.getAttribute('x')));
    expect((lefts[3] - lefts[2]) / (lefts[1] - lefts[0])).toBeCloseTo(3);
    fireEvent.click(bins[2]);
    expect(select).toHaveBeenCalledWith(visual, 'field:Price (bin)', 20, 0);
  });

  it('uses the minimum, maximum and target of a gauge', async () => {
    const container = await draw(make('gauge', {
      max: ['measure:High', [1000]], min: ['measure:Low', [200]], target_metric: ['measure:Goal', [800]], value: ['measure:Sales', [600]],
    }), '.dv-gauge');
    const gauge = container.querySelector<HTMLElement>('.dv-gauge')!;
    expect([gauge.dataset.gaugeFloor, gauge.dataset.gaugeCeiling, gauge.dataset.gaugeTarget]).toEqual(['200', '1000', '800']);
    const plain = await draw(make('gauge', { value: ['measure:Sales', [600]] }), '.dv-gauge');
    expect(plain.querySelector('.dv-gauge-target')).toBeNull();
  });

  it('writes the label role in each cell and leaves missing pairs blank', async () => {
    const container = await draw(make('heatmap', {
      color: ['measure:Sales', [1, 2, 3]], label: ['measure:Orders', [111, 222, 333]],
      x_axis: ['field:Segment', ['A', 'B', 'A']], y_axis: ['field:Region', ['West', 'West', 'East']],
    }), '.dv-heatmap-cell');
    expect(count(container, '.dv-heatmap-cell')).toBe(3);
    const texts = [...container.querySelectorAll('text')].map((node) => node.textContent);
    expect(texts).toEqual(expect.arrayContaining(['111', '222', '333']));
    expect(titles(container, '.dv-heatmap-cell')[0]).toBe('West / A: 111; Sales: $1');
  });

  it('counts gantt durations in days', async () => {
    const container = await draw(make('gantt', {
      size: ['measure:Days', [10, 20]], x_axis: ['field:Start', ['2024-01-01', '2024-01-11']], y_axis: ['field:Task', ['A', 'B']],
    }), '.dv-gantt-bar');
    const [first, second] = [...container.querySelectorAll('.dv-gantt-bar')].map((bar) => ({ width: Number(bar.getAttribute('width')), x: Number(bar.getAttribute('x')) }));
    expect(second.width / first.width).toBeCloseTo(2);
    expect(second.x).toBeCloseTo(first.x + first.width);
    expect(titles(container, '.dv-gantt-bar')[0]).toContain('2024-01-01 – 2024-01-11');
  });

  it('draws gantt tasks up to their end date with their progress', async () => {
    const container = await draw(make('gantt', {
      comparison_metric: ['measure:End', ['2024-01-11', '2024-01-31']], row: ['field:Task', ['A', 'B']],
      value: ['measure:Progress', [0.5, 0]], x_axis: ['measure:Start', ['2024-01-01', '2024-01-11']],
    }), '.dv-gantt-bar');
    const widths = (selector: string) => [...container.querySelectorAll(selector)].map((bar) => Number(bar.getAttribute('width')));
    const [first, second] = widths('.dv-gantt-bar');
    expect(second / first).toBeCloseTo(2);
    expect(widths('.dv-gantt-done')[0] / first).toBeCloseTo(0.5);
    expect(titles(container, '.dv-gantt-bar')[0]).toContain('50%');
  });

  it('packs bubbles without overlap', () => {
    const circles = packCircles([9, 8, 7, 6, 5, 4, 3, 3, 2, 2, 1, 1, 1]);
    for (const [index, one] of circles.entries()) {
      for (const other of circles.slice(index + 1)) {
        expect(Math.hypot(one.x - other.x, one.y - other.y)).toBeGreaterThan(one.radius + other.radius - 0.01);
      }
    }
  });

  it('keeps the field order of several Power BI measures in one clustered chart', async () => {
    const container = await draw(make('column', {
      x_axis: ['field:Region', ['West', 'East']], y_axis: ['measure:Sales', [3, 2]], y_axis_2: ['measure:Cost', [2, 1]],
    }, { clustered_measures: true }), '.dv-bar');
    expect(count(container, '.dv-bar')).toBe(4);
    const legend = [...container.querySelectorAll('[data-legend-rows] title')].map((node) => node.textContent);
    expect(legend).toEqual(['Sales', 'Cost']);
  });
});

describe('visuals that cannot be drawn', () => {
  const plan = (title: string, data_roles: Record<string, string> = {}): RenderPlan => ({
    interactions: [], metadata: { origin: 'power_bi' }, schema_version: '2.1.0',
    visuals: [{ data_roles, geometry: {}, kind: 'custom_visual', name: 'v', title }],
  } as unknown as RenderPlan);

  it('names a custom visual without data in one line', () => {
    const { container } = render(<>{renderPlan(plan('deneb7E15AEF80B9E4D4F8E12924291ECE89A'))}</>);
    expect(container.textContent).toBe('Deneb: visual no disponible. Es un visual personalizado sin equivalente.');
  });

  it('shows the rows of a custom visual as a table', async () => {
    const results = { schema_version: '2.0.0', visuals: { v: { 'field:Region': ['West', 'East'], 'measure:Sales': [30, 20] } } } as unknown as RuntimeResults;
    const { container } = render(<React.Suspense fallback="…">{renderPlan(plan('deneb7E15AEF80B9E4D4F8E12924291ECE89A', { category: 'field:Region', y_axis: 'measure:Sales' }), results)}</React.Suspense>);
    await waitFor(() => expect(container.querySelectorAll('tbody tr').length).toBeGreaterThanOrEqual(2));
    expect(container.textContent).toContain('Deneb');
    expect(container.textContent).toContain('West');
  });
});

describe('authoring of new kinds', () => {
  it('round-trips every supported kind through the presentation IR', () => {
    for (const kind of SUPPORTED_VISUAL_KINDS.filter((name) => name !== 'image' && name !== 'custom_visual' && !isAnalysisKind(name))) {
      const visual = createVisual(kind, 0);
      const ir = visualToIR(visual);
      expect(ir.intent).not.toBe('custom_visual');
      expect(visualFromIR(ir)).toEqual(visual);
    }
  });

  it('saves the shape and the map style that the service accepts', () => {
    const shape = visualToIR({ ...createVisual('shape', 0), figure: { fill: '#112233', form: 'heart' } });
    expect(shape.bindings).toEqual([]);
    expect(shape.properties?.shape).toEqual({ fill: '#112233', form: 'heart' });
    const map = visualToIR({ ...createVisual('map', 1), map_style: 'density' });
    expect(map.properties?.map_style).toBe('density');
    expect(visualToIR({ ...visualFromIR(map), kind: 'bar' }, map).properties?.map_style).toBeUndefined();
    expect(() => validateCanonicalPresentationIR({
      doc_id: 'd', pages: [{ name: 'p', page_id: 'p', visuals: [shape, map] }], schema_version: '1.0.0', title: '',
    })).not.toThrow();
  });

  it('assigns usable fields when the kind changes', () => {
    const [text, numbers] = [['field:Region', 'field:Segment'], ['measure:Sales', 'field:X', 'field:Y']];
    const bar = { category: 'field:Region', value: 'measure:Sales' };
    expect(rolesForKindChange('bar', 'sankey', bar, text, numbers)).toEqual({ column: 'field:Segment', row: 'field:Region', value: 'measure:Sales' });
    expect(rolesForKindChange('bar', 'density', bar, text, numbers)).toEqual({ x_axis: 'field:X', y_axis: 'field:Y' });
    expect(rolesForKindChange('bar', 'shape', bar, text, numbers)).toEqual({});
    expect(rolesForKindChange('shape', 'bar', {}, text, numbers)).toEqual(bar);
  });
});
