import { cleanup, render } from '@testing-library/react';
import { afterEach, expect, test } from 'vitest';
import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { renderVisual } from './registry';

const field = (name: string) => ({ kind: 'field_ref', name });
const measure = { kind: 'measure_ref', name: 'Sales' };
const YEAR = 'Day (year)';

const visualOf = (kind: string, roles: Record<string, [string, Scalar[]]>, sorts?: [unknown, string][]): InterpretedVisual => {
  const aliases = Object.values(roles).map(([ref]) => ref.slice(ref.indexOf(':') + 1));
  const groups = aliases.filter((alias) => alias !== 'Sales').map(field);
  return {
    geometry: {}, kind, name: 'v', supported: true, title: 'Shown',
    query: {
      group_by: groups,
      select: aliases.map((alias) => ({ alias, expression: alias === 'Sales' ? measure : field(alias) })),
      sort_by: (sorts ?? []).map(([expression, direction]) => ({ direction, expression })),
    } as unknown as InterpretedVisual['query'],
    roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])),
  };
};
const sparse = (row: string, column: string): Record<string, [string, Scalar[]]> => ({
  [column]: ['field:Region', ['East', 'East', 'West', 'West']],
  [row]: [`field:${YEAR}`, [2019, 2021, 2018, 2021]],
  value: ['measure:Sales', [1, 2, 3, 4]],
});
const heatRows = (visual: InterpretedVisual) => {
  const { container } = render(renderVisual(visual));
  const cells = [...container.querySelectorAll('[data-heatmap-cell]')].map((cell) => ({
    name: (cell as HTMLElement).dataset.heatmapCell?.split(':')[0] ?? '', y: Number(cell.getAttribute('y')),
  }));
  return [...new Set(cells.sort((left, right) => left.y - right.y).map(({ name }) => name))];
};
const matrixRows = (visual: InterpretedVisual) => (
  [...render(renderVisual(visual)).container.querySelectorAll('tbody th')].map((cell) => cell.textContent?.trim())
);

afterEach(cleanup);
document.documentElement.lang = 'en';

test('puts sparse years in ascending order', () => {
  const planned: [unknown, string][] = [[field('Region'), 'asc'], [field(YEAR), 'asc']];
  for (const sorts of [undefined, planned]) {
    expect(heatRows(visualOf('heatmap', sparse('y_axis', 'x_axis'), sorts))).toEqual(['2018', '2019', '2021']);
    expect(matrixRows(visualOf('matrix', sparse('row', 'column'), sorts)).slice(0, 3)).toEqual(['2018', '2019', '2021']);
    cleanup();
  }
});

test('keeps the order that the author chose', () => {
  const roles = sparse('y_axis', 'x_axis');
  expect(heatRows(visualOf('heatmap', roles, [[field('Region'), 'asc'], [field(YEAR), 'desc']]))).toEqual(['2021', '2019', '2018']);
  cleanup();
  expect(heatRows(visualOf('heatmap', roles, [[measure, 'desc'], [field(YEAR), 'asc'], [field('Region'), 'asc']]))).toEqual(['2019', '2021', '2018']);
  cleanup();
  expect(matrixRows(visualOf('matrix', sparse('row', 'column'), [[measure, 'desc']])).slice(0, 3)).toEqual(['2019', '2021', '2018']);
});

test('orders each level of nested date parts', () => {
  const nested = visualOf('heatmap', {
    value: ['measure:Sales', [1, 2, 3, 4]],
    x_axis: ['field:Region', ['East', 'East', 'West', 'West']],
    y_axis: [`field:${YEAR}`, [2021, 2020, 2020, 2021]],
    y_axis_2: ['field:Day (quarter)', [3, 4, 2, 1]],
  });
  expect(heatRows(nested)).toEqual(['2020 / 2', '2020 / 4', '2021 / 1', '2021 / 3']);
});
