import type React from 'react';
import { cleanup, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { InterpretedVisual, Scalar, VisualLook } from '../../runtime/types';
import { FALLBACK_PLOT, formatAxis } from './chartPrimitives';
import { CartesianVisual } from './CartesianVisual';
import type { CartesianVariant } from './CartesianVisual';
import { ComboVisual } from './ComboVisual';
import { HistogramVisual } from './HistogramVisual';
import { SmallMultiples } from './SmallMultiples';
import type { VisualProps } from './types';
import { CustomVisual } from '../custom/CustomVisual';
import { CircleViewVisual } from '../extended/PlotVisuals';
import { stepped } from './visualLook';

type Roles = Record<string, readonly [string, Scalar[]]>;

beforeEach(() => { document.documentElement.lang = 'en'; });
afterEach(() => {
  cleanup();
  document.documentElement.lang = '';
});

const noop = () => {};
const visualOf = (kind: string, roles: Roles, look?: VisualLook, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: {}, kind, look, name: 'v', roles: Object.fromEntries(Object.entries(roles).map(([role, [ref, data]]) => [role, { data, ref }])), supported: true, title: 'Shown', ...extra,
});
const chart = (kind: CartesianVariant, roles: Roles, look?: VisualLook, extra?: Partial<InterpretedVisual>) => (
  render(<CartesianVisual onDataSelect={noop} variant={kind} visual={visualOf(kind, roles, look, extra)} />).container
);
const LineChart: React.FC<VisualProps> = (props) => <CartesianVisual {...props} variant="line" />;
const numbers = (container: Element, selector: string, name: string) => [...container.querySelectorAll(selector)].map((mark) => Number(mark.getAttribute(name)));
const inkBounds = (mark: Element): [number, number] => {
  const ys = [...(mark.getAttribute('d') ?? '').matchAll(/[ML ]?(-?[\d.]+),(-?[\d.]+)/g)].map((match) => Number(match[2]));
  const [low, high] = [Math.min(...ys), Math.max(...ys)];
  const sum = Number(/matrix\(1 0 0 -1 0 (-?[\d.]+)\)/.exec(mark.getAttribute('transform') ?? '')?.[1]);
  return Number.isFinite(sum) ? [sum - high, sum - low] : [low, high];
};
const pointsOf = (mark: Element | null) => (mark?.getAttribute('points') ?? mark?.getAttribute('d')?.replaceAll(/[ML]/g, ' ').trim() ?? '')
  .split(/\s+/).map((pair) => pair.split(',').map(Number));
const tickAt = (container: Element, text: string, name: 'x' | 'y') => Number([...container.querySelectorAll('svg text')].find((item) => item.textContent === text)?.getAttribute(name));

const VALUE: VisualLook = { axes: { value: { reversed: true } } };
const CATEGORY: VisualLook = { axes: { category: { reversed: true } } };
const months = ['field:Month', ['Jan', 'Feb', 'Mar']] as const;
const kinds = ['field:Kind', ['A', 'B', 'A', 'B']] as const;
const pairs = ['field:Month', ['Jan', 'Jan', 'Feb', 'Feb']] as const;
const across: Roles = { x_axis: [months[0], [...months[1]]], y_axis: ['measure:Won', [10, -5, 20]] };
const down: Roles = { x_axis: ['measure:Won', [10, -5, 20]], y_axis: [months[0], [...months[1]]] };
const stackedAcross: Roles = { series: [kinds[0], [...kinds[1]]], x_axis: [pairs[0], [...pairs[1]]], y_axis: ['measure:Won', [10, 20, 30, 40]] };
const stackedDown: Roles = { series: [kinds[0], [...kinds[1]]], x_axis: ['measure:Won', [10, 20, 30, 40]], y_axis: [pairs[0], [...pairs[1]]] };

describe('reversed value axes', () => {
  it('hangs columns from a zero line at the top and keeps their tooltips', () => {
    const container = chart('column', across, VALUE);
    const bars = [...container.querySelectorAll('.dv-bar')];
    const [first, below, last] = bars.map(inkBounds);
    expect(first[0]).toBeCloseTo(last[0]);
    expect(last[1]).toBeGreaterThan(first[1]);
    expect(below[1]).toBeCloseTo(first[0]);
    expect(tickAt(container, '20', 'y')).toBeGreaterThan(tickAt(container, '0', 'y'));
    expect(bars.map((bar) => bar.querySelector('title')?.textContent)).toEqual(['Jan: 10', 'Feb: -5', 'Mar: 20']);
  });

  it('grows bars to the left and writes their values beside the end', () => {
    const container = chart('bar', down, VALUE);
    const [x, width] = ['x', 'width'].map((name) => numbers(container, 'rect.dv-bar', name));
    expect(x[0] + width[0]).toBeCloseTo(x[2] + width[2]);
    expect(x[1]).toBeCloseTo(x[0] + width[0]);
    expect(x[2]).toBeLessThan(x[0]);
    const labels = [...container.querySelectorAll('text[font-weight="500"]')];
    expect(Number(labels[2].getAttribute('x'))).toBeLessThan(x[2]);
    expect(labels[2].getAttribute('text-anchor')).toBe('end');
    expect(labels[1].getAttribute('text-anchor')).toBeNull();
  });

  it.each(['stacked_column', 'percent_stacked_column'] as const)('stacks a %s from the top', (kind) => {
    const [first, second] = [...chart(kind, stackedAcross, VALUE).querySelectorAll<SVGElement>('.dv-bar')]
      .filter((bar) => bar.dataset.stackCategory === 'Jan')
      .map((bar) => [...(bar.getAttribute('d') ?? '').matchAll(/(?:,| V)(-?[\d.]+)/g)].map((match) => Number(match[1])));
    const [base, edge] = [Math.min(...first), Math.max(...first)];
    expect(edge).toBeGreaterThan(base);
    expect(Math.min(...second)).toBeCloseTo(edge);
  });

  it.each(['stacked_bar', 'percent_stacked_bar'] as const)('stacks a %s from the right', (kind) => {
    const container = chart(kind, stackedDown, VALUE);
    const [x, width] = ['x', 'width'].map((name) => numbers(container, 'rect.dv-bar', name));
    expect(x[1] + width[1]).toBeCloseTo(x[0]);
    expect(x[0] + width[0]).toBeCloseTo(FALLBACK_PLOT.width - 16);
  });

  it('writes the rank of an amount without a currency', () => {
    expect(formatAxis(2, 'measure:Sales (sum competition rank desc along Shop)')).toBe('2');
    expect(formatAxis(2, 'measure:Sales')).toBe('$2');
  });

  it('puts the first rank of a line at the top', () => {
    const roles: Roles = { x_axis: [months[0], [...months[1]]], y_axis: ['measure:Rank', [1, 3, 2]] };
    const [one, three, two] = numbers(chart('line', roles, VALUE), 'circle', 'cy');
    expect(one).toBeLessThan(two);
    expect(two).toBeLessThan(three);
  });

  it('turns both axes of a scatter chart', () => {
    const roles: Roles = { detail: ['field:Name', ['a', 'b']], x_axis: ['measure:Across', [1, 9]], y_axis: ['measure:Down', [2, 8]] };
    const container = chart('scatter', roles, { axes: { category: { reversed: true }, value: { reversed: true } } });
    const [x, y] = ['cx', 'cy'].map((name) => numbers(container, 'circle', name));
    expect(x[0]).toBeGreaterThan(x[1]);
    expect(y[0]).toBeLessThan(y[1]);
  });

  it('keeps the steps and the total of a waterfall connected', () => {
    const container = chart('waterfall', across, { axes: { category: { reversed: true }, value: { reversed: true } } });
    const [x, y, width, height] = ['x', 'y', 'width', 'height'].map((name) => numbers(container, 'rect.dv-bar', name));
    expect(y[1] + height[1]).toBeCloseTo(y[0] + height[0]);
    expect(y[3]).toBeCloseTo(y[0]);
    expect(x[3]).toBeLessThan(x[0]);
    const [link] = container.querySelectorAll('line[stroke-dasharray="2 2"]');
    expect(Number(link.getAttribute('x1'))).toBeCloseTo(x[0]);
    expect(Number(link.getAttribute('x2'))).toBeCloseTo(x[1] + width[1]);
  });

  it('hangs the bins of a histogram and lists them from right to left', () => {
    const roles: Roles = { x_axis: ['field:Bin', [0, 10, 20]], y_axis: ['measure:Count', [1, 4, 2]] };
    const bins = (look?: VisualLook) => {
      const { container } = render(<HistogramVisual visual={visualOf('histogram', roles, look)} />);
      const [x, y, width, height] = ['x', 'y', 'width', 'height'].map((name) => numbers(container, '.dv-histogram-bin', name));
      return { container, height, width, x, y };
    };
    const [usual, turned, both] = [bins(), bins(VALUE), bins({ axes: { ...VALUE.axes, ...CATEGORY.axes } })];
    expect(new Set(turned.y).size).toBe(1);
    expect(turned.height).toEqual(usual.height.map((height) => expect.closeTo(height) as number));
    expect(tickAt(turned.container, '4', 'y')).toBeGreaterThan(tickAt(turned.container, '0', 'y'));
    expect(turned.x).toEqual(usual.x);
    expect(both.x[0]).toBeGreaterThan(both.x[2]);
    expect(both.width).toEqual(usual.width.map((width) => expect.closeTo(width) as number));
    expect(tickAt(both.container, '10', 'x')).toBeGreaterThan(tickAt(both.container, '20', 'x'));
  });

  it('gives each measure panel the direction of its own axis', () => {
    const roles: Roles = { x_axis: [months[0], [...months[1]]], y_axis: ['measure:Sales', [1, 2, 3]], y_axis_2: ['measure:Rank', [1, 2, 3]] };
    const panels = [...chart('line', roles, { axes: { second: { reversed: true } } }).querySelectorAll('[data-measure-panels] svg')].map((panel) => numbers(panel, 'circle', 'cy'));
    expect(panels).toHaveLength(2);
    expect(panels[0][0]).toBeGreaterThan(panels[0][2]);
    expect(panels[1][0]).toBeLessThan(panels[1][2]);
  });

  it('turns every panel of small multiples', () => {
    const roles: Roles = { row: [kinds[0], ['A', 'A', 'B', 'B']], x_axis: [pairs[0], ['Jan', 'Feb', 'Jan', 'Feb']], y_axis: ['measure:Rank', [1, 2, 2, 1]] };
    const { container } = render(<SmallMultiples chart={LineChart} onDataSelect={noop} visual={visualOf('line', roles, VALUE)} />);
    const panels = [...container.querySelectorAll('[data-small-multiples] svg')].map((panel) => numbers(panel, 'circle', 'cy'));
    expect(panels).toHaveLength(2);
    expect(panels[0][0]).toBeLessThan(panels[0][1]);
    expect(panels[1][0]).toBeGreaterThan(panels[1][1]);
  });
});

describe('reversed category axes', () => {
  it('starts columns at the right and bars at the bottom', () => {
    const labels = (container: Element, name: 'x' | 'y') => ['Jan', 'Feb', 'Mar'].map((month) => tickAt(container, month, name));
    const [jan, feb, mar] = labels(chart('column', across, CATEGORY), 'x');
    expect(jan).toBeGreaterThan(feb);
    expect(feb).toBeGreaterThan(mar);
    cleanup();
    const barLabels = [...chart('bar', down, CATEGORY).querySelectorAll('rect.dv-bar')].map((bar) => bar.querySelector('title')?.textContent?.split(':')[0]);
    expect(barLabels).toEqual(['Mar', 'Feb', 'Jan']);
  });

  it('joins the bands of a ribbon chart on the facing sides', () => {
    const container = chart('ribbon', stackedAcross, CATEGORY);
    const [x, width] = ['x', 'width'].map((name) => numbers(container, 'rect.dv-ribbon-column', name));
    const [[from], [to]] = pointsOf(container.querySelector('.dv-ribbon-band'));
    expect(from).toBeCloseTo(x[0]);
    expect(to).toBeCloseTo(x[2] + width[2]);
  });
});

describe('charts with two value axes', () => {
  const roles: Roles = { comparison_metric: ['measure:Rank', [1, 2, 3]], x_axis: [months[0], [...months[1]]], y_axis: ['measure:Won', [100, 200, 300]] };
  const combo = (axes: VisualLook['axes'], line_type?: string) => {
    const container = render(<ComboVisual visual={visualOf('combo', roles, { axes, line_type }, { second_axis: { show: true } })} />).container;
    return { container, heights: numbers(container, '.dv-bar', 'height'), line: numbers(container, '[data-combo-line] circle', 'cy'), tops: numbers(container, '.dv-bar', 'y') };
  };

  it('turns only the axis that is reversed', () => {
    const second = combo({ second: { reversed: true } });
    expect(second.line[0]).toBeLessThan(second.line[2]);
    expect(second.tops[0]).toBeGreaterThan(second.tops[2]);
    cleanup();
    const first = combo({ second: { reversed: false }, value: { reversed: true } });
    expect(first.line[0]).toBeGreaterThan(first.line[2]);
    expect(first.tops[0]).toBeCloseTo(first.tops[2]);
    expect(first.heights[2]).toBeGreaterThan(first.heights[0]);
    cleanup();
    const both = combo({ value: { reversed: true } });
    expect(both.line[0]).toBeLessThan(both.line[2]);
    expect(both.tops[0]).toBeCloseTo(both.tops[2]);
  });

  it('writes each tick at the height of its value', () => {
    const { container, heights, tops } = combo({ value: { reversed: true } });
    expect(tickAt(container, '0', 'y') - 3.5).toBeCloseTo(tops[2]);
    expect(tickAt(container, '300', 'y') - 3.5).toBeCloseTo(tops[2] + heights[2]);
  });

  it('draws the line in steps', () => {
    const { container } = combo(undefined, 'step_after');
    expect(pointsOf(container.querySelector('[data-combo-line] path'))).toHaveLength(7);
  });

  it('turns the sides of a custom chart separately', () => {
    const spec = { layers: [{ axis: 'left', mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }, { axis: 'right', mark: 'line', x_role: 'x_axis', y_role: 'target_metric' }], max_data_points: 100, schema_version: '2.0.0' };
    const own: Roles = { target_metric: ['measure:Rank', [1, 2, 3]], x_axis: roles.x_axis, y_axis: roles.y_axis };
    const container = render(<CustomVisual visual={visualOf('custom_visual', own, { axes: { category: { reversed: true }, second: { reversed: true } }, line_type: 'step_after' }, { custom_spec: spec as unknown as InterpretedVisual['custom_spec'] })} />).container;
    const [x, y] = ['x', 'y'].map((name) => numbers(container, 'rect.dv-bar', name));
    expect(x[0]).toBeGreaterThan(x[2]);
    expect(y[0]).toBeGreaterThan(y[2]);
    const line = pointsOf(container.querySelector('[data-layer-mark="line"] polyline'));
    expect(line).toHaveLength(7);
    expect(line[0][1]).toBeLessThan(line[6][1]);
  });
});

describe('circles on a reversed axis', () => {
  it('follows the direction of both axes', () => {
    const container = render(<CircleViewVisual visual={visualOf('circle_view', { value: across.y_axis, x_axis: across.x_axis }, { axes: { category: { reversed: true }, value: { reversed: true } } })} />).container;
    const at = (month: string) => [...container.querySelectorAll('.dv-circle-mark')].find((mark) => mark.querySelector('title')?.textContent?.startsWith(month));
    expect(Number(at('Jan')?.getAttribute('cx'))).toBeGreaterThan(Number(at('Mar')?.getAttribute('cx')));
    expect(Number(at('Jan')?.getAttribute('cy'))).toBeLessThan(Number(at('Mar')?.getAttribute('cy')));
  });
});

describe('step lines', () => {
  const points = [[0, 1], [10, 5]] as const;

  it.each([
    [undefined, ['0,1', '10,5']],
    ['step_after', ['0,1', '10,1', '10,5', '10,5']],
    ['step_before', ['0,1', '0,1', '0,5', '10,5']],
    ['step_center', ['0,1', '5,1', '5,5', '10,5']],
  ])('places the step of %s', (shape, expected) => {
    expect(stepped(points, shape)).toEqual(expected);
  });

  it.each(['line', 'area'] as const)('draws a %s in steps', (kind) => {
    const container = chart(kind, across, { line_type: 'step_after' });
    const path = pointsOf(container.querySelector('polyline'));
    expect(path).toHaveLength(7);
    expect(path[1]).toEqual([path[2][0], path[0][1]]);
    expect(container.querySelectorAll('polygon')).toHaveLength(kind === 'area' ? 1 : 0);
  });

  it('closes a stacked area along the steps of the band below it', () => {
    const container = chart('stacked_area', stackedAcross, { line_type: 'step_after' });
    const [lower, upper] = [...container.querySelectorAll('.dv-stacked-area-band')].map(pointsOf);
    expect(upper.slice(4)).toEqual(lower.slice(0, 4).reverse());
  });
});
