import { readFileSync } from 'node:fs';

import React from 'react';
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import type { InterpretedVisual } from '../src/runtime/types';
import { CartesianVisual } from '../src/visuals/base/CartesianVisual';

const barVisual = (series?: string[]): InterpretedVisual => ({
  geometry: {},
  kind: 'bar',
  name: 'sales_by_region',
  roles: {
    x_axis: { data: [400, 90, 300, 40, 9, 30].slice(0, series?.length ?? 3), ref: 'measure:Sales' },
    y_axis: { data: ['North', 'South', 'East', 'North', 'South', 'East'].slice(0, series?.length ?? 3), ref: 'field:Region' },
    ...(series ? { series: { data: series, ref: 'field:Segment' } } : {}),
  },
  role_formats: { x_axis: '$#,##0.00' },
  supported: true,
  title: 'Sales by region',
} as InterpretedVisual);

describe('CartesianVisual — labels beside horizontal bars', () => {
  it.each([
    ['bar' as const, undefined],
    ['stacked_bar' as const, ['A', 'A', 'A', 'B', 'B', 'B']],
  ])('keeps every %s value label inside the chart', (variant, series) => {
    const { container } = render(<CartesianVisual variant={variant} visual={barVisual(series)} />);
    const chartWidth = Number(container.querySelector('svg')!.getAttribute('viewBox')!.split(' ')[2]);
    const labels = [...container.querySelectorAll('text')].filter((node) => (
      node.getAttribute('text-anchor') !== 'middle' && node.getAttribute('text-anchor') !== 'end' && /\d/.test(node.textContent ?? '')
    ));
    expect(labels.length).toBeGreaterThanOrEqual(3);
    for (const label of labels) {
      const width = (label.textContent ?? '').length * Number(label.getAttribute('font-size')) * 0.55;
      expect(Number(label.getAttribute('x')) + width).toBeLessThanOrEqual(chartWidth);
    }
  });

  it('hides the labels of a bar that brings its own label field', () => {
    const base = barVisual();
    const labelled = { ...base, roles: { ...base.roles, label: { data: ['high', 'low', 'mid'], ref: 'field:Grade' } } } as InterpretedVisual;
    const shown = (visual: InterpretedVisual) => {
      const { container } = render(<CartesianVisual variant="bar" visual={visual} />);
      return [...container.querySelectorAll('text')].map((node) => node.textContent).filter((text) => ['high', 'low', 'mid'].includes(text ?? ''));
    };
    expect(shown(labelled)).toHaveLength(3);
    expect(shown({ ...labelled, properties: { show_data_labels: false } })).toEqual([]);
  });
});

describe('chart titles the author hides', () => {
  it.each([
    ['dv-visual', 'src/report/report.css'],
    ['dv-editable-visual', 'src/authoring/canvasVisuals.css'],
  ])('disappear inside %s', (className, stylesheet) => {
    const { container } = render(<>
      <style>{readFileSync(stylesheet, 'utf8')}</style>
      {['true', 'false'].map((shown) => (
        <div className={className} data-show-title={shown} key={shown}>
          <CartesianVisual variant="bar" visual={barVisual()} />
        </div>
      ))}
    </>);
    expect([...container.querySelectorAll('h3')].map((title) => getComputedStyle(title).display)).toEqual(['flex', 'none']);
  });
});
