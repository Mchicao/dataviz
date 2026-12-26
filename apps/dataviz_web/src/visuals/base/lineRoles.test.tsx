import { cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { CartesianVisual } from './CartesianVisual';
import { lineRoles } from './lineRoles';

afterEach(cleanup);

const line = (roles: Record<string, [string, Scalar[]]>, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: {}, kind: 'line', name: 'trend', supported: true, title: 'Trend',
  roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])), ...extra,
});
const legend = (container: HTMLElement) => [...container.querySelectorAll('[data-legend-rows] title')].map((node) => node.textContent);
const marks = (container: HTMLElement) => [...container.querySelectorAll('circle[role="button"]')];

describe('lines split by a field beside the date', () => {
  const departments: [string, Scalar[]] = ['field:Department', ['Furniture', 'Furniture', 'Technology', 'Technology']];
  const sales: [string, Scalar[]] = ['measure:Sales', [2, 1, 4, null]];

  it('puts the date on the axis with one line per department', () => {
    const select = vi.fn();
    const visual = line({ x_axis: departments, x_axis_2: ['field:Order Date (quarter start)', ['2016-04-01', '2016-01-01', '2016-01-01', '2016-04-01']], y_axis: sales });
    const { container } = render(<CartesianVisual onDataSelect={select} variant="line" visual={visual} />);
    expect(container.querySelectorAll('polyline')).toHaveLength(2);
    expect(legend(container)).toEqual(['Furniture', 'Technology']);
    expect(marks(container)).toHaveLength(3);
    fireEvent.keyDown(marks(container)[0], { key: 'Enter' });
    fireEvent.click(marks(container)[0]);
    expect(select).toHaveBeenCalledWith(visual, 'field:Order Date (quarter start)', '2016-01-01', 1);
  });

  it('names a single department and orders numeric date parts', () => {
    const visual = line({ x_axis: ['field:Department', ['Furniture', 'Furniture']], x_axis_2: ['field:Order Date (year)', [2016, 2015]], y_axis: ['measure:Sales', [2, 1]] });
    const { container } = render(<CartesianVisual variant="line" visual={visual} />);
    expect(legend(container)).toEqual(['Furniture']);
    expect(lineRoles(visual, 'line')?.visual.roles.x_axis.data).toEqual([2015, 2016]);
  });

  it('leaves two plain categories and lines with their own colour alone', () => {
    expect(lineRoles(line({ x_axis: departments, x_axis_2: ['field:City', ['A', 'B', 'A', 'B']], y_axis: sales }), 'line')).toBeNull();
    expect(lineRoles(line({ color: ['field:Region', ['A', 'B', 'A', 'B']], x_axis: departments, x_axis_2: ['field:Day', ['2016-04-01', '2016-01-01', '2016-01-01', '2016-04-01']], y_axis: sales }), 'line')).toBeNull();
  });
});

describe('lines over the names of their measures', () => {
  const wide = (extra: Partial<InterpretedVisual> = {}) => line({
    color: ['field:Country', ['Chile', 'Peru']], y_axis: ['measure:1960', [1, 5]], y_axis_10: ['measure:1962', [3, null]], y_axis_2: ['measure:1961', [2, 6]],
  }, extra);

  it('puts the measures on the axis in their order and selects the country', () => {
    const select = vi.fn();
    const visual = wide();
    const { container } = render(<CartesianVisual onDataSelect={select} variant="line" visual={visual} />);
    expect(container.querySelectorAll('polyline')).toHaveLength(2);
    expect(container.querySelector('[data-measure-panels]')).toBeNull();
    expect(legend(container)).toEqual(['Chile', 'Peru']);
    expect(marks(container).map((mark) => mark.querySelector('title')?.textContent)).toEqual([
      '1960 / Chile: 1', '1960 / Peru: 5', '1961 / Chile: 2', '1961 / Peru: 6', '1962 / Chile: 3',
    ]);
    fireEvent.click(marks(container)[3]);
    expect(select).toHaveBeenCalledWith(visual, 'field:Country', 'Peru', 1);
  });

  it('keeps separate panels for measures with different formats or a category', () => {
    expect(lineRoles(wide({ role_formats: { 'measure:1961': '0%' } }), 'line')).toBeNull();
    const dated = wide();
    dated.roles.x_axis = { data: ['A', 'B'], ref: 'field:City' };
    expect(lineRoles(dated, 'line')).toBeNull();
    expect(lineRoles(wide(), 'column')).toBeNull();
  });
});
