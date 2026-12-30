import { describe, expect, it } from 'vitest';
import { buildMatrixPivot } from '../src/visuals/advanced/MatrixVisual';
import { axisScale, formatAxis, formatDetail, niceMax, niceStep } from '../src/visuals/base/chartPrimitives';
import { formatAxisValue, formatScalar } from '../src/visuals/base/data';

describe('formatScalar with migrated format strings', () => {
  it.each<[string, number, string]>([
    ['$#,##0', 1234567.89, '$1,234,568'],
    ['$#,##0', -1234.5, '-$1,235'],
    ['#,##0.00', 1234.5, '1,234.50'],
    ['#,##0', 1234.5, '1,235'],
    ['#,##0.0', 12.34, '12.3'],
    ['0.0%', 0.1234, '12.3%'],
    ['0.00%', 0.1234, '12.34%'],
    ['0%', 0.1234, '12%'],
    ['0', 2024, '2024'],
    ['0.00', 1234.5, '1234.50'],
    ['€#,##0.00', 1234.5, '€1,234.50'],
    ['"$"#,##0', 1234.5, '$1,235'],
    ['#,##0.00 €', -1234.5, '-1,234.50 €'],
    ['$#,##0.00;($#,##0.00)', 1234.5, '$1,234.50'],
    ['$#,##0.00;($#,##0.00)', -1234.5, '($1,234.50)'],
    ['#,##0;(#,##0);"-"', 8, '8'],
    ['#,##0;(#,##0);"-"', -8, '(8)'],
    ['#,##0;(#,##0);"-"', 0, '-'],
    ['#,##0;[Red](#,##0)', -1234, '(1,234)'],
    ['$#,##0,"K"', 1234567, '$1,235K'],
    ['0.0,,"M"', 1234567, '1.2M'],
    ['_($* #,##0_);_($* (#,##0);_($* "-"_);_(@_)', 1234.5, '$1,235'],
    ['_($* #,##0_);_($* (#,##0);_($* "-"_);_(@_)', -1234.5, '$(1,235)'],
    ['_($* #,##0_);_($* (#,##0);_($* "-"_);_(@_)', 0, '$-'],
  ])('formats %s with %s as %s', (fmt, value, expected) => {
    expect(formatScalar(value, undefined, fmt)).toBe(expected);
  });

  it.each(['General Date', '0.00E+00', 'yyyy-mm-dd', '#?/?'])('falls back to plain numbers for unsupported pattern %s', (fmt) => {
    expect(formatScalar(1234.5, undefined, fmt)).toBe('1,234.5');
  });

  it('never applies a number pattern to text, null or boolean values', () => {
    expect(formatScalar('West', undefined, '$#,##0')).toBe('West');
    expect(formatScalar(true, undefined, '0.0%')).toBe('true');
    expect(formatScalar(null, undefined, '$#,##0')).toBe('\u2014');
  });

  it('keeps the legacy output when no format string is supplied', () => {
    expect(formatScalar(2635.5)).toBe('2,635.5');
    expect(formatScalar(2024)).toBe('2,024');
    expect(formatScalar(0.256, 'measure:Profit Ratio')).toBe('25.6%');
    expect(formatScalar(null)).toBe('\u2014');
  });
});

describe('axis and detail formatting', () => {
  it('abbreviates large values with the literal of the format string', () => {
    expect(formatAxisValue(250000, '$#,##0')).toBe('$250K');
    expect(formatAxisValue(2500, '$#,##0')).toBe('$2,500');
    expect(formatAxisValue(250000, '#,##0.00')).toBe('250K');
    expect(formatAxisValue(-17747, '$#,##0;($#,##0)')).toBe('($17.7K)');
    expect(formatAxisValue(1234567, '$#,##0,"K"')).toBe('$1,235K');
  });

  it('lets an explicit format string win over field-name guesses', () => {
    expect(formatAxis(250000, 'measure:Sales', '$#,##0')).toBe('$250K');
    expect(formatAxis(2500, 'measure:Sales', '$#,##0')).toBe('$2,500');
    expect(formatAxis(0.1234, 'measure:Growth', '0.0%')).toBe('12.3%');
    expect(formatAxis(0.1234, 'measure:Profit Ratio', '0.00%')).toBe('12.34%');
    expect(formatAxis(-20000, 'measure:Profit', '$#,##0;($#,##0)')).toBe('($20K)');
  });

  it('shows the full formatted value in tooltips', () => {
    expect(formatDetail(250000, 'measure:Sales', '$#,##0')).toBe('$250,000');
    expect(formatDetail(-17747, 'measure:Profit', '$#,##0;($#,##0)')).toBe('($17,747)');
    expect(formatDetail(250000, 'measure:Sales')).toBe('$250K');
  });

  it.each<[number, string, string]>([
    [263603, 'measure:Sales', '$263.6K'],
    [1234.5, 'measure:Sales', '$1,235'],
    [-1234.5, 'measure:Sales', '-$1,235'],
    [0, 'measure:Sales', '$0'],
    [0.256, 'measure:Profit Ratio', '26%'],
    [0.25, 'measure:Sales Ratio', '25%'],
    [99999, 'measure:Units', '99,999'],
    [100000, 'measure:Units', '100K'],
    [1234567, 'measure:Units', '1.2M'],
    [-1234567, 'measure:Units', '-1.2M'],
    [12.5, '', '12.5'],
  ])('keeps legacy axis output for %s with %s', (value, ref, expected) => {
    expect(formatAxis(value, ref)).toBe(expected);
    expect(formatAxis(value, ref, null)).toBe(expected);
  });
});

describe('axisScale', () => {
  it('returns the legacy ticks when no value is negative', () => {
    expect(axisScale(2635, 0, 5, 3000)).toEqual({ max: 3000, min: 0, ticks: [0, 750, 1500, 2250, 3000] });
    const ratio = axisScale(0.47, 0, 6, 0.47);
    expect(ratio.ticks).toHaveLength(6);
    expect(ratio.ticks.at(-1)).toBeCloseTo(0.47, 10);
    expect(ratio.min).toBe(0);
  });

  it('extends a nice axis below zero when values are negative', () => {
    expect(axisScale(5000, -17747, 5)).toEqual({ max: 10000, min: -20000, ticks: [-20000, -10000, 0, 10000] });
    expect(axisScale(-5, -5, 5)).toEqual({ max: 0, min: -6, ticks: [-6, -4, -2, 0] });
  });

  it('honors fixed start, end and include_zero axis range overrides', () => {
    expect(axisScale(890, 0, 6, undefined, { end: 1200, start: 700 })).toEqual({
      max: 1200, min: 700, ticks: [700, 800, 900, 1000, 1100, 1200],
    });
    expect(axisScale(920, 880, 5, undefined, { include_zero: false })).toEqual({
      max: 920, min: 880, ticks: [880, 890, 900, 910, 920],
    });
    const startOnly = axisScale(950, 0, 5, undefined, { start: 700 });
    expect(startOnly.min).toBe(700);
    expect(startOnly.max).toBeGreaterThanOrEqual(950);
    const endOnly = axisScale(950, 0, 5, undefined, { end: 1200 });
    expect(endOnly.max).toBe(1200);
    expect(endOnly.min).toBeLessThanOrEqual(0);
  });

  it.each([
    [5000, -17747, 5],
    [55500, -17747, 6],
    [-5, -5, 2],
    [0.47, -0.05, 5],
    [0.1427, -0.0031, 12],
    [3, -2500000, 3],
  ])('covers [%s, %s] with uniform ticks for a budget of %s', (top, bottom, tickCount) => {
    const scale = axisScale(top, bottom, tickCount);
    expect(scale.min).toBeLessThanOrEqual(bottom);
    expect(scale.max).toBeGreaterThanOrEqual(Math.max(top, 0));
    expect(scale.ticks[0]).toBe(scale.min);
    expect(scale.ticks.at(-1)).toBeCloseTo(scale.max, 10);
    expect(scale.ticks).toContain(0);
    const steps = scale.ticks.slice(1).map((tick, index) => tick - scale.ticks[index]);
    steps.forEach((step) => expect(step).toBeCloseTo(steps[0], 10));
    expect(scale.ticks.length).toBeLessThanOrEqual(tickCount + 2);
  });

  it('derives nice steps and maxima', () => {
    expect([0.3, 1, 1.1, 2.1, 5.1, 10].map(niceStep)).toEqual([0.5, 1, 2, 5, 10, 10]);
    expect([0, -3, Number.NaN].map(niceStep)).toEqual([1, 1, 1]);
    expect([2635, 719208, 1, 0, -5, Number.POSITIVE_INFINITY].map(niceMax)).toEqual([3000, 800000, 1, 1, 1, 1]);
  });
});

describe('buildMatrixPivot number rendering', () => {
  const rows = [
    { region: 'West', year: '2023', sales: 1234.5 },
    { region: 'West', year: '2024', sales: '2500' },
    { region: 'East', year: '2023', sales: '' },
    { region: 'East', year: '2024', sales: null },
    { region: 'North', year: '2023', sales: 'n/a' },
  ];

  it('formats numbers and numeric strings, leaving blanks and text untouched', () => {
    const pivot = buildMatrixPivot(rows, 'region', 'year', 'sales', (value) => `$${value.toFixed(2)}`);
    const cell = (row: string, col: string) => pivot.cells[pivot.rowHeaders.indexOf(row)]?.[pivot.colHeaders.indexOf(col)];
    expect(cell('West', '2023')).toMatchObject({ formattedValue: '$1234.50', numeric: true, value: 1234.5 });
    expect(cell('West', '2024')).toMatchObject({ formattedValue: '$2500.00', numeric: true, value: '2500' });
    expect(cell('East', '2023')).toMatchObject({ formattedValue: '', value: '' });
    expect(cell('East', '2024')).toMatchObject({ formattedValue: '-', value: null });
    expect(cell('North', '2023')).toMatchObject({ formattedValue: 'n/a', value: 'n/a' });
    expect(pivot.rowTotals).toEqual({ East: 0, North: 0, West: 3734.5 });
    expect(pivot.colTotals).toEqual({ '2023': 1234.5, '2024': 2500 });
    expect(pivot.grandTotal).toBe(3734.5);
  });

  it('groups numbers in en-US when no formatter is supplied', () => {
    const pivot = buildMatrixPivot(rows, 'region', 'year', 'sales');
    expect(pivot.cells[0].map((cell) => cell.formattedValue)).toEqual(['1,234.5', '2,500']);
  });
});
