import React from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render } from '@testing-library/react';

import { CartesianVisual } from '../src/visuals/base/CartesianVisual';
import type { InterpretedVisual, Scalar } from '../src/runtime/types';

function columnVisual(categories: Scalar[], values: Scalar[]): InterpretedVisual {
  return {
    geometry: {},
    kind: 'column',
    name: 'sales_by_region',
    roles: {
      x_axis: { data: categories, ref: 'field:Region' },
      y_axis: { data: values, ref: 'measure:Sales' },
    },
    supported: true,
    title: 'Sales by region',
  };
}

describe('CartesianVisual — explicit null category', () => {
  it('labels a null group as a blank category, keeps its value and never selects its row index', () => {
    const onDataSelect = vi.fn();
    const { container } = render(
      <CartesianVisual onDataSelect={onDataSelect} variant="column" visual={columnVisual(['West', null, 'East'], [10, 5, 7])} />,
    );

    const bars = [...container.querySelectorAll('.dv-bar')];
    expect(bars).toHaveLength(3);
    const blankGroup = bars[1].closest('g')!;
    expect(blankGroup.getAttribute('role')).toBeNull();
    expect(blankGroup.getAttribute('tabindex')).toBeNull();
    expect(blankGroup.textContent).toContain('(En blanco)');
    expect(blankGroup.textContent).toContain('5');
    expect(container.querySelector('[aria-label="Seleccionar 1"]')).toBeNull();

    fireEvent.click(blankGroup);
    expect(onDataSelect).not.toHaveBeenCalled();

    fireEvent.click(container.querySelector('[aria-label="Seleccionar West"]')!);
    expect(onDataSelect).toHaveBeenCalledWith(expect.objectContaining({ name: 'sales_by_region' }), 'field:Region', 'West', 0);
  });

  it('never sends the numeric x of a scatter mark as the selection of a null detail', () => {
    const onDataSelect = vi.fn();
    const { container } = render(
      <CartesianVisual onDataSelect={onDataSelect} variant="scatter" visual={{
        ...columnVisual([], []),
        kind: 'scatter',
        roles: {
          detail: { data: ['A', null], ref: 'field:Customer' },
          x_axis: { data: [1, 2], ref: 'measure:Sales' },
          y_axis: { data: [3, 4], ref: 'measure:Profit' },
        },
      }} />,
    );
    const marks = container.querySelectorAll('circle');
    expect(marks).toHaveLength(2);
    expect(marks[1].getAttribute('role')).toBeNull();
    expect(marks[1].getAttribute('tabindex')).toBeNull();
    marks.forEach((mark) => fireEvent.click(mark));
    expect(onDataSelect).toHaveBeenCalledExactlyOnceWith(expect.anything(), 'field:Customer', 'A', 0);
  });

  it('still falls back to the row index when no category data is bound', () => {
    const { container } = render(
      <CartesianVisual variant="column" onDataSelect={vi.fn()} visual={{
        ...columnVisual([], [3, 4]),
        roles: { y_axis: { data: [3, 4], ref: 'measure:Sales' } },
      }} />,
    );
    expect(container.textContent).not.toContain('(Blank)');
  });
});

describe('CartesianVisual — negative baselines and migrated number formats', () => {
  afterEach(() => vi.unstubAllGlobals());

  const profit = (variant: string, values: Scalar[], extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
    ...extra,
    ...columnVisual(['Tables', 'Phones', 'Lamps'].slice(0, values.length), values),
    kind: variant,
    name: 'profit_by_sub_category',
    roles: {
      category: { data: ['Tables', 'Phones', 'Lamps'].slice(0, values.length), ref: 'field:Sub-Category' },
      [variant === 'bar' ? 'x_axis' : 'y_axis']: { data: values, ref: 'measure:Profit' },
    },
    title: 'Profit by Sub-Category',
  });
  const zeroLine = (container: HTMLElement, axis: 'x' | 'y'): number => Number(
    container.querySelector(axis === 'y'
      ? 'line[stroke="var(--dv-axis-line, #b9c2cb)"]'
      : 'line[stroke="var(--dv-grid, #dde3e9)"]:not([stroke-dasharray])')?.getAttribute(axis === 'y' ? 'y1' : 'x1'),
  );
  const textNodes = (container: HTMLElement): SVGTextElement[] => [...container.querySelectorAll('svg text')];
  const labels = (container: HTMLElement): string[] => textNodes(container).map((node) => node.textContent ?? '');
  const columnSpan = (path: Element): { bottom: number; top: number } => {
    const numbers = (path.getAttribute('d') ?? '').match(/-?\d+(?:\.\d+)?/g)?.map(Number) ?? [];
    const flip = Number(path.getAttribute('transform')?.match(/-?\d+(?:\.\d+)?/g)?.at(5));
    const ys = numbers.filter((_value, index) => index % 2 === 1).map((y) => (flip ? flip - y : y));
    return { bottom: Math.max(...ys), top: Math.min(...ys) };
  };

  it('draws negative columns below the zero line on a scale shared with positive ones', () => {
    const { container } = render(<CartesianVisual variant="column" visual={profit('column', [-5000, 55500, 26360])} />);
    const zero = zeroLine(container, 'y');
    const spans = [...container.querySelectorAll('path.dv-bar')].map(columnSpan);

    expect(spans[0]?.top).toBeCloseTo(zero, 1);
    expect(spans[0]?.bottom).toBeGreaterThan(zero);
    expect(spans[1]?.bottom).toBeCloseTo(zero, 1);
    expect(spans[2]?.bottom).toBeCloseTo(zero, 1);
    expect(spans[1]?.top).toBeLessThan(zero);
    const heights = spans.map((span) => span.bottom - span.top);
    expect(heights[0] / heights[1]).toBeCloseTo(5000 / 55500, 2);
    expect(heights[2] / heights[1]).toBeCloseTo(26360 / 55500, 2);

    expect(labels(container)).toEqual(expect.arrayContaining(['-20,000', '0', '20,000', '40,000', '60,000', '-5,000']));
    const negativeLabel = textNodes(container).find((node) => node.textContent === '-5,000');
    expect(Number(negativeLabel?.getAttribute('y'))).toBeGreaterThan(zero);
    const category = [...container.querySelectorAll('[data-axis-label]')].find((node) => node.textContent === 'Tables');
    expect(Number(category?.getAttribute('y'))).toBeGreaterThan(spans[0]?.bottom ?? 0);
  });

  it('extends horizontal bars to the left of the zero line for negative values', () => {
    const { container } = render(<CartesianVisual variant="bar" visual={profit('bar', [-17747, 55500])} />);
    const zero = zeroLine(container, 'x');
    const [negative, positive] = [...container.querySelectorAll('rect.dv-bar')].map((rect) => ({
      end: Number(rect.getAttribute('x')) + Number(rect.getAttribute('width')),
      start: Number(rect.getAttribute('x')),
    }));

    expect(negative?.end).toBeCloseTo(zero, 1);
    expect(negative?.start).toBeLessThan(zero);
    expect(positive?.start).toBeCloseTo(zero, 1);
    expect(positive?.end).toBeGreaterThan(zero);
    expect(labels(container)).toEqual(expect.arrayContaining(['-20,000', '0', '20,000', '40,000', '60,000', '-17,747']));
    const negativeLabel = textNodes(container).find((node) => node.textContent === '-17,747');
    expect(negativeLabel?.getAttribute('text-anchor')).toBe('end');
    expect(Number(negativeLabel?.getAttribute('x'))).toBeLessThanOrEqual(negative?.start ?? 0);
  });

  it('spaces dense horizontal bar labels while retaining the bars and their tooltips', () => {
    const categories = Array.from({ length: 30 }, (_, index) => `Department ${index + 1}`);
    const { container } = render(<CartesianVisual variant="bar" visual={{
      ...columnVisual([], []),
      kind: 'bar',
      roles: {
        y_axis: { data: categories, ref: 'field:Department' },
        x_axis: { data: categories.map((_, index) => index + 1), ref: 'measure:Sales' },
      },
    }} />);
    expect(container.querySelectorAll('rect.dv-bar title')).toHaveLength(categories.length);
    const categoryLabels = textNodes(container).filter((node) => node.querySelector('title'));
    expect(categoryLabels.length).toBeGreaterThan(1);
    categoryLabels.slice(1).forEach((label, index) => {
      const gap = Number(label.getAttribute('y')) - Number(categoryLabels[index].getAttribute('y'));
      expect(gap).toBeGreaterThan(Number(label.getAttribute('font-size')));
    });
  });

  it('lets a line cross below the zero line instead of clamping to it', () => {
    const { container } = render(<CartesianVisual variant="line" visual={profit('line', [10, -30, 20])} />);
    const zero = zeroLine(container, 'y');
    const points = (container.querySelector('polyline')?.getAttribute('points') ?? '')
      .split(' ').map((point) => point.split(',').map(Number));

    expect(points[0]?.[1]).toBeLessThan(zero);
    expect(points[1]?.[1]).toBeGreaterThan(zero);
    expect(points[2]?.[1]).toBeLessThan(zero);
    expect(labels(container)).toContain('-30');
  });

  it('separates positive and negative stacks from zero in stacked column, ribbon and stacked area while keeping waterfall on floor', () => {
    const { container } = render(<CartesianVisual variant="waterfall" visual={profit('waterfall', [100, -30, 50])} />);
    const category = [...container.querySelectorAll('[data-axis-label]')].find((node) => node.textContent === 'Tables');
    expect(Number(category?.getAttribute('y'))).toBeGreaterThan(240);

    const roles = {
      category: { data: ['Q1', 'Q1', 'Q2', 'Q2'], ref: 'field:Quarter' },
      series: { data: ['Tech', 'Home', 'Tech', 'Home'], ref: 'field:Segment' },
      y_axis: { data: [100, -30, 50, 60], ref: 'measure:Profit' },
    };

    const stackedCol = render(<CartesianVisual variant="stacked_column" visual={{ ...profit('stacked_column', []), roles }} />).container;
    const colZero = zeroLine(stackedCol, 'y');
    const colBars = [...stackedCol.querySelectorAll<SVGElement>('path.dv-bar')];
    expect(colBars).toHaveLength(4);
    const posCol = columnSpan(colBars.find((b) => b.dataset.stackSign === 'positive')!);
    const negCol = columnSpan(colBars.find((b) => b.dataset.stackSign === 'negative')!);
    expect(posCol.bottom).toBeCloseTo(colZero, 1);
    expect(posCol.top).toBeLessThan(colZero);
    expect(negCol.top).toBeCloseTo(colZero, 1);
    expect(negCol.bottom).toBeGreaterThan(colZero);

    const ribbon = render(<CartesianVisual variant="ribbon" visual={{ ...profit('ribbon', []), roles }} />).container;
    const ribZero = zeroLine(ribbon, 'y');
    const ribPos = ribbon.querySelector<SVGElement>('rect.dv-ribbon-column[data-stack-sign="positive"]')!;
    const ribNeg = ribbon.querySelector<SVGElement>('rect.dv-ribbon-column[data-stack-sign="negative"]')!;
    expect(Number(ribPos.getAttribute('y')) + Number(ribPos.getAttribute('height'))).toBeCloseTo(ribZero, 1);
    expect(Number(ribPos.getAttribute('y'))).toBeLessThan(ribZero);
    expect(Number(ribNeg.getAttribute('y'))).toBeCloseTo(ribZero, 1);
    expect(Number(ribNeg.getAttribute('y')) + Number(ribNeg.getAttribute('height'))).toBeGreaterThan(ribZero);
    const ribCategory = [...ribbon.querySelectorAll('svg text')].find((node) => node.querySelector('title')?.textContent === 'Q1');
    expect(Number(ribCategory?.getAttribute('y'))).toBeGreaterThan(Number(ribNeg.getAttribute('y')) + Number(ribNeg.getAttribute('height')));

    const area = render(<CartesianVisual variant="stacked_area" visual={{ ...profit('stacked_area', []), roles }} />).container;
    const areaZero = zeroLine(area, 'y');
    const homePoly = area.querySelector('polygon[data-stacked-area-series="Home"]')?.getAttribute('points') ?? '';
    const techPoly = area.querySelector('polygon[data-stacked-area-series="Tech"]')?.getAttribute('points') ?? '';
    const ysOf = (pts: string) => pts.split(' ').map((pair) => Number(pair.split(',')[1]));
    expect(Math.max(...ysOf(homePoly))).toBeGreaterThan(areaZero);
    expect(Math.min(...ysOf(techPoly))).toBeLessThan(areaZero);
    const areaCategory = [...area.querySelectorAll('[data-axis-label]')].find((node) => node.textContent === 'Q1');
    expect(Number(areaCategory?.getAttribute('y'))).toBeGreaterThan(Math.max(...ysOf(homePoly)));
  });

  it('keeps the legend clear of axis tick labels in stacked horizontal bars and scatter', () => {
    const stacked = render(<CartesianVisual variant="stacked_bar" visual={{
      ...profit('bar', []),
      roles: {
        category: { data: ['Q1', 'Q1', 'Q1'], ref: 'field:Quarter' },
        series: { data: ['Consumer', 'Corporate', 'Home Office'], ref: 'field:Segment' },
        x_axis: { data: [120, 80, 60], ref: 'measure:Profit' },
      },
    }} />).container;
    const scatter = render(<CartesianVisual variant="scatter" visual={{
      ...profit('line', []),
      roles: {
        series: { data: ['Consumer', 'Consumer', 'Corporate'], ref: 'field:Segment' },
        x_axis: { data: [10, 20, 30], ref: 'measure:Sales' },
        y_axis: { data: [3, 4, 2], ref: 'measure:Profit' },
      },
    }} />).container;
    for (const container of [stacked, scatter]) {
      const tickYs = [...container.querySelectorAll('svg text[text-anchor="middle"]')].map((node) => Number(node.getAttribute('y')));
      const legendYs = [...container.querySelectorAll('g[aria-label="Leyenda de series"] rect')].map((node) => Number(node.getAttribute('y')));
      expect(tickYs.length).toBeGreaterThan(0);
      expect(Math.max(...tickYs)).toBeLessThan(Math.min(...legendYs));
    }
  });

  it('keeps data labels clear of the bars they annotate', () => {
    const tallest = render(<CartesianVisual variant="column" visual={profit('column', [100, 50])} />).container;
    const full = columnSpan(tallest.querySelector('path.dv-bar')!);
    const fullLabel = textNodes(tallest).find((node) => node.textContent === '100' && node.getAttribute('text-anchor') === 'middle');
    expect(Number(fullLabel?.getAttribute('y'))).toBeLessThan(full.top);

    const shallow = render(<CartesianVisual variant="column" visual={profit('column', [30000, -500])} />).container;
    const shallowLabel = textNodes(shallow).find((node) => node.textContent === '-500' && node.getAttribute('text-anchor') === 'middle');
    expect(shallowLabel).toBeDefined();
    expect(Number(shallowLabel?.getAttribute('y'))).toBeGreaterThan(zeroLine(shallow, 'y'));
  });

  it('formats ticks, data labels and tooltips from the migrated format string', () => {
    const { container } = render(
      <CartesianVisual variant="column" visual={profit('column', [1234.5, 2500, -1234.6], { format_string: '$#,##0.00;($#,##0.00)' })} />,
    );

    expect(labels(container)).toEqual(expect.arrayContaining([
      '($2,000.00)', '($1,000.00)', '$0.00', '$1,000.00', '$2,000.00', '$3,000.00', '$1,234.50', '$2,500.00', '($1,234.60)',
    ]));
    expect([...container.querySelectorAll('path.dv-bar title')].map((node) => node.textContent)).toEqual([
      'Tables: $1,234.50', 'Phones: $2,500.00', 'Lamps: ($1,234.60)',
    ]);

    const large = render(<CartesianVisual variant="line" visual={profit('line', [1234567, 250000], { format_string: '$#,##0' })} />);
    expect(labels(large.container)).toEqual(expect.arrayContaining(['$0', '$500K', '$1M', '$1.5M', '$1.2M', '$250K']));
  });

  it('wraps the series legend into multiple rows on narrow tiles without overlapping axis labels', () => {
    let resize = (_width: number, _height: number): void => {};
    vi.stubGlobal('ResizeObserver', class implements ResizeObserver {
      active = true;
      callback: ResizeObserverCallback;
      constructor(callback: ResizeObserverCallback) { this.callback = callback; }
      observe() {
        resize = (width, height) => {
          if (this.active) {this.callback([{ contentRect: { height, width } } as ResizeObserverEntry], this);}
        };
      }
      unobserve() { this.active = false; }
      disconnect() { this.active = false; }
    });
    const series = ['Consumer', 'Corporate', 'Home Office', 'Small Business', 'Government', 'Enterprise', 'Startup', 'Retailer'];
    const { container } = render(<CartesianVisual variant="stacked_area" visual={{
      geometry: {}, kind: 'stacked_area', name: 'sales_by_segment', supported: true, title: 'Sales by Segment',
      roles: {
        category: { data: series.map(() => 'Q1'), ref: 'field:Quarter' },
        series: { data: series, ref: 'field:Segment' },
        y_axis: { data: series.map((_name, index) => index + 1), ref: 'measure:Sales' },
      },
    }} />);
    const legendGroup = () => container.querySelector<SVGElement>('g[aria-label="Leyenda de series"]');
    const legendItems = (): (SVGElement | HTMLElement)[] => [...container.querySelectorAll('g[aria-label="Leyenda de series"] text, g[aria-label="Leyenda de series"] rect')];
    const legendTexts = (): (string | null)[] => [...container.querySelectorAll('g[aria-label="Leyenda de series"] text')].map((node) => node.textContent);
    const legendSwatches = (): Element[] => [...container.querySelectorAll('g[aria-label="Leyenda de series"] rect')];

    act(() => resize(280, 220));
    const narrowRows = new Set(legendSwatches().map((node) => node.getAttribute('y')));
    expect(Number(legendGroup()?.dataset.legendRows)).toBeGreaterThan(1);
    expect(narrowRows.size).toBeGreaterThan(1);
    expect(Math.max(...legendItems().map((node) => Number(node.getAttribute('x'))))).toBeLessThan(280);
    const catLabel = [...container.querySelectorAll('[data-axis-label]')].find((node) => node.textContent === 'Q1');
    const minLegendY = Math.min(...legendSwatches().map((node) => Number(node.getAttribute('y'))));
    expect(Number(catLabel?.getAttribute('y'))).toBeLessThan(minLegendY);

    act(() => resize(220, 140));
    expect(legendTexts().at(-1)).toMatch(/^\+\d+ más$/);
    expect(Math.max(...legendItems().map((node) => Number(node.getAttribute('x'))))).toBeLessThan(220);

    act(() => resize(900, 300));
    const wideRows = new Set(legendSwatches().map((node) => node.getAttribute('y')));
    expect(wideRows.size).toBeLessThan(narrowRows.size);
  });
});

describe('CartesianVisual — keyboard selection', () => {
  it.each(['line', 'area', 'lollipop', 'scatter'] as const)('selects a %s mark with Enter and Space', (variant) => {
    const onDataSelect = vi.fn();
    const { container } = render(
      <CartesianVisual onDataSelect={onDataSelect} variant={variant} visual={columnVisual(['West', 'East'], [10, 5])} />,
    );
    const mark = container.querySelector('[aria-label="Seleccionar West"]')!;
    fireEvent.keyDown(mark, { key: 'Enter' });
    fireEvent.keyDown(mark, { key: ' ' });
    expect(onDataSelect).toHaveBeenCalledTimes(2);
    expect(onDataSelect).toHaveBeenLastCalledWith(expect.objectContaining({ name: 'sales_by_region' }), 'field:Region', 'West', 0);
  });
});
