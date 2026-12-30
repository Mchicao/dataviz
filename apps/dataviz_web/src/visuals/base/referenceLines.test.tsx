import { cleanup, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { InterpretedVisual, ReferenceLineLook, Scalar } from '../../runtime/types';
import { ArrangedVisual } from './ArrangedVisual';
import { CartesianVisual } from './CartesianVisual';
import type { CartesianVariant } from './CartesianVisual';
import { ComboVisual } from './ComboVisual';
import { computedLine } from './referenceLines';
import type { VisualProps } from './types';
import { CircleViewVisual } from '../extended/PlotVisuals';

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(() => {
  cleanup();
  document.documentElement.lang = '';
});

type Roles = Record<string, readonly [string, Scalar[]]>;

const visualOf = (kind: string, roles: Roles, reference_lines: readonly ReferenceLineLook[], extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: {}, kind, look: { reference_lines }, name: 'v', roles: Object.fromEntries(Object.entries(roles).map(([role, [ref, data]]) => [role, { data, ref }])), supported: true, title: 'Shown', ...extra,
});
const chart = (kind: CartesianVariant, roles: Roles, lines: readonly ReferenceLineLook[], extra?: Partial<InterpretedVisual>) => (
  render(<CartesianVisual variant={kind} visual={visualOf(kind, roles, lines, extra)} />).container
);
const drawnIn = (container: Element) => [...container.querySelectorAll<SVGGElement>('[data-reference-line]')];
const valuesIn = (container: Element) => drawnIn(container).map((line) => Number(line.dataset.referenceLine));

const average: ReferenceLineLook = { axis: 'value', axis_measure: 'measure:Orders', compute: 'average', label: 'Avg: <Value>', measure: 'measure:Orders', scope: 'table', show_label: true };
const states: Roles = { x_axis: ['field:State', ['Kansas', 'Oklahoma', 'Texas']], y_axis: ['measure:Orders', [6, 11, 4]] };
const across: Roles = { x_axis: ['measure:Orders', [6, 11, 4]], y_axis: ['field:State', ['Kansas', 'Oklahoma', 'Texas']] };

describe('reference lines', () => {
  it.each([
    ['average', 4], ['sum', 16], ['min', 1], ['max', 9], ['median', 3],
  ] as const)('computes the %s of the marks and skips blanks', (compute, expected) => {
    expect(computedLine(compute, [1, null, 9, 2, 4])).toBe(expected);
  });

  it.each(['column', 'line', 'area', 'lollipop'] as const)('draws one level line over a %s', (kind) => {
    const [line] = drawnIn(chart(kind, states, [average]));
    expect(line.dataset.referenceLine).toBe('7');
    expect(line.textContent).toBe('Avg: 7');
    const drawn = line.querySelector('line');
    expect(drawn?.getAttribute('y1')).toBe(drawn?.getAttribute('y2'));
  });

  it('draws an upright line between the bars it averages', () => {
    const container = chart('bar', across, [{ ...average, color: '#112233', style: 'dotted' }]);
    const drawn = container.querySelector('[data-reference-line] line');
    const place = Number(drawn?.getAttribute('x1'));
    const ends = [...container.querySelectorAll('.dv-bar')].map((bar) => Number(bar.getAttribute('x')) + Number(bar.getAttribute('width')));
    expect(drawn?.getAttribute('x2')).toBe(String(place));
    expect(place).toBeGreaterThan(ends[0]);
    expect(place).toBeLessThan(ends[1]);
    expect(drawn?.getAttribute('stroke')).toBe('#112233');
    expect(drawn?.getAttribute('stroke-dasharray')).toBe('2 3');
  });

  it('averages every segment of a stack and widens the axis for a constant', () => {
    const stacked: Roles = {
      series: ['field:Kind', ['A', 'B', 'A', 'B']], x_axis: ['field:State', ['Kansas', 'Kansas', 'Texas', 'Texas']], y_axis: ['measure:Orders', [10, 20, 30, 40]],
    };
    const container = chart('stacked_column', stacked, [average, { axis: 'value', compute: 'constant', label: 'Critical', value: 500 }]);
    expect(valuesIn(container)).toEqual([25, 500]);
    expect(Number(drawnIn(container)[1].querySelector('line')?.getAttribute('y1'))).toBeGreaterThan(0);
    expect(drawnIn(container)[1].textContent).toBe('Critical');
    expect(valuesIn(chart('percent_stacked_column', stacked, [average]))).toEqual([]);
  });

  it('keeps constants but not computed lines when rows are missing', () => {
    expect(valuesIn(chart('column', states, [average, { compute: 'constant', value: 5 }], { row_limited: true }))).toEqual([5]);
  });

  it('draws a hidden line as its label alone', () => {
    const [line] = drawnIn(chart('column', states, [{ ...average, label: '<Computation>', style: 'none' }]));
    expect(line.querySelector('line')).toBeNull();
    expect(line.textContent).toBe('Average');
  });

  it('places the lines of both axes of a scatter', () => {
    const container = chart('scatter', { detail: ['field:State', ['a', 'b']], x_axis: ['measure:Size', [10, 30]], y_axis: ['measure:Orders', [1, 3]] }, [
      average, { axis: 'x', axis_measure: 'measure:Size', compute: 'max', measure: 'measure:Size', scope: 'table' },
    ]);
    const [level, upright] = drawnIn(container).map((line) => line.querySelector('line'));
    expect(valuesIn(container)).toEqual([2, 30]);
    expect(level?.getAttribute('y1')).toBe(level?.getAttribute('y2'));
    expect(upright?.getAttribute('x1')).toBe(upright?.getAttribute('x2'));
  });

  it('gives each panel its own line or the same one for the whole table', () => {
    const roles: Roles = {
      row: ['field:Region', ['East', 'East', 'West', 'West']], x_axis: ['field:State', ['a', 'b', 'c', 'd']], y_axis: ['measure:Orders', [2, 4, 10, 20]],
    };
    const ColumnChart = (props: VisualProps) => <CartesianVisual {...props} variant="column" />;
    const shown = (scope: 'pane' | 'table') => valuesIn(render(<ArrangedVisual chart={ColumnChart} visual={visualOf('column', roles, [{ ...average, scope }])} />).container);
    expect(shown('pane')).toEqual([3, 15]);
    cleanup();
    expect(shown('table')).toEqual([9, 9]);
  });

  it('shows the line of a measure only in the panel of that measure', () => {
    const container = chart('column', { ...states, y_axis_2: ['measure:Cost', [1, 2, 3]] }, [average]);
    expect(valuesIn(container)).toEqual([7]);
  });

  it('reads the axis of a line in a combination chart', () => {
    const roles: Roles = { comparison_metric: ['measure:Rate', [0.2, 0.4, 0.6]], x_axis: states.x_axis, y_axis: states.y_axis };
    const container = render(<ComboVisual visual={visualOf('combo', roles, [
      average, { axis: 'second', axis_measure: 'measure:Rate', compute: 'max', measure: 'measure:Rate', scope: 'table' },
    ])} />).container;
    const lines = drawnIn(container).map((line) => line.querySelector('line')?.getAttribute('y1'));
    expect(valuesIn(container)).toEqual([7, 0.6]);
    expect(lines[0]).not.toBe(lines[1]);
  });

  it('draws a short line in each cell of a circle view', () => {
    const roles: Roles = { detail: ['field:City', ['a', 'b', 'c', 'd']], value: ['measure:Orders', [2, 4, 10, 20]], x_axis: ['field:State', ['Kansas', 'Kansas', 'Texas', 'Texas']] };
    const container = render(<CircleViewVisual visual={visualOf('circle_view', roles, [{ ...average, scope: 'cell' }])} />).container;
    const [first, second] = drawnIn(container).map((line) => line.querySelector('line'));
    expect(valuesIn(container)).toEqual([3, 15]);
    expect(Number(first?.getAttribute('x2'))).toBeLessThanOrEqual(Number(second?.getAttribute('x1')));
  });
});
