import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render } from '@testing-library/react';

import { CartesianVisual, reduceTemporalDensity } from '../src/visuals/base/CartesianVisual';
import type { InterpretedVisual } from '../src/runtime/types';

interface FixturePoint {
  x: string | number;
  y: number | null;
  series: string | null;
  label: string | null;
  i: number;
}

function dailyDates(count: number): string[] {
  return Array.from(
    { length: count },
    (_, index) => new Date(Date.UTC(2020, 0, index + 1)).toISOString().slice(0, 10),
  );
}

function makePoints(dates: string[], values: number[], series: string[] = []): FixturePoint[] {
  return dates.map((date, index) => ({
    i: index,
    label: null,
    series: series[index] ? series[index] : null,
    x: date,
    y: values[index] ?? null,
  }));
}

describe('reduceTemporalDensity — semantic safety', () => {
  it.each([[8, 5000, 5000], [1, 6, 3], [3, 10, 7]])('shares the limit across %i series of %i points with budget %i', (count, length, limit) => {
    const dates = dailyDates(length);
    const groups = Array.from({ length: count }, (_, index) => makePoints(dates, dates.map(() => 1), dates.map(() => `S${index}`)));
    const result = reduceTemporalDensity(groups.flat(), limit);
    expect(result.points.length).toBeLessThanOrEqual(limit);
    for (const group of groups) {
      expect(result.points).toContain(group[0]);
      expect(result.points).toContain(group.at(-1));
    }
  });

  it('never combines values of non-additive measures when sampling dense series', () => {
    const dates = dailyDates(180);
    const ratios = dates.map((_, index) => 0.1 + (index % 9) / 10);
    const source = makePoints(dates, ratios);
    const valueByRow = new Map(source.map((point) => [point.i, point.y]));

    const result = reduceTemporalDensity(source, 120);

    expect(result.mode).toBe('sampled');
    expect(result.points.length).toBeGreaterThan(0);
    for (const point of result.points) {
      expect(point.y).toBe(valueByRow.get(point.i));
    }
    expect(Math.max(...result.points.map((point) => point.y as number))).toBeLessThanOrEqual(0.9);
  });

  it('bounds marks per series and keeps first and last source points with row identity', () => {
    const dates = dailyDates(365);
    const source = makePoints(dates, dates.map((_, index) => index + 1));

    const result = reduceTemporalDensity(source, 120);

    expect(result.points.length).toBeLessThanOrEqual(120);
    expect(result.sourceCount).toBe(365);
    const indexes = result.points.map((point) => point.i);
    expect(indexes).toContain(0);
    expect(indexes).toContain(364);
    for (const point of result.points) {
      expect(point.x).toBe(dates[point.i]);
    }
  });

  it('restricts dense multi-series data to top series without synthetic bucket values', () => {
    const dates = dailyDates(730);
    const series = dates.map((_, index) => `Series ${index % 20}`);
    const values = dates.map((_, index) => (index % 20 < 5 ? 100 : 1));
    const source = makePoints(dates, values, series);
    const valueByRow = new Map(source.map((point) => [point.i, point.y]));

    const result = reduceTemporalDensity(source, 120);

    expect(result.mode).toBe('sampled_top_series');
    expect(result.visibleSeries).toBe(5);
    const keptNames = new Set(result.points.map((point) => point.series as string));
    expect(keptNames.size).toBe(5);
    for (const name of keptNames) {
      expect(name).toMatch(/^Series [0-4]$/);
    }
    for (const point of result.points) {
      expect(point.y).toBe(valueByRow.get(point.i));
    }
  });

  it('leaves compact series untouched', () => {
    const dates = dailyDates(120);
    const source = makePoints(dates, dates.map(() => 3));

    const result = reduceTemporalDensity(source);

    expect(result.mode).toBe('none');
    expect(result.points).toBe(source);
  });

  it('does not sample dense non-temporal categories', () => {
    const labels = Array.from({ length: 200 }, (_, index) => `Customer ${index + 1}`);
    const source = makePoints(labels, labels.map(() => 5));

    const result = reduceTemporalDensity(source);

    expect(result.mode).toBe('none');
    expect(result.points).toHaveLength(200);
  });
});

function interpretedLine(dates: string[], values: number[]): InterpretedVisual {
  return {
    geometry: {},
    kind: 'line',
    name: 'margin_trend',
    roles: {
      x_axis: { data: dates, ref: 'field:Order Date' },
      y_axis: { data: values, ref: 'measure:Margin' },
    },
    supported: true,
    title: 'Margin Trend',
  };
}

describe('CartesianVisual — interaction after density reduction', () => {
  it('keeps mark selection available and emits true source values with row identity', () => {
    const dates = dailyDates(5001);
    const values = dates.map((_, index) => 0.1 + (index % 9) / 10);
    const visual = interpretedLine(dates, values);
    const onDataSelect = vi.fn();

    const { container } = render(
      <CartesianVisual visual={visual} variant="line" onDataSelect={onDataSelect} />,
    );

    expect(container.querySelector('[data-density-mode]')?.dataset.densityMode)
      .toBe('sampled');
    const marks = container.querySelectorAll('[role="button"]');
    expect(marks.length).toBeGreaterThan(0);
    expect(marks.length).toBeLessThan(dates.length);

    fireEvent.click(marks[0]);

    expect(onDataSelect).toHaveBeenCalledOnce();
    const [emittedVisual, fieldRef, value, rowIndex] = onDataSelect.mock.calls[0];
    expect(emittedVisual).toBe(visual);
    expect(fieldRef).toBe('field:Order Date');
    expect(dates).toContain(value);
    expect(rowIndex).toBeTypeOf('number');
    expect(dates[rowIndex]).toBe(value);
  });
});
