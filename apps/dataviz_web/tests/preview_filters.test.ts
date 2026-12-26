import { expect, test } from 'vitest';
import { previewWorkload } from '../scripts/performance/workloads';
import { previewResultsFor } from '../src/authoring/preview';
import { parseLocalCsv, semanticModelForDataset } from '../src/authoring/csv';
import { createVisual } from '../src/authoring/seed';

test('groups by all distinct fields and keeps their values aligned with measures', () => {
  const dataset = parseLocalCsv('Region,Year,Team,Amount\nN,2024,A,2\nN,2024,A,3\nN,2024,B,7\nS,2024,B,8', 'sales.csv');
  const visual = createVisual('bar', 0, { data_roles: {
    category: 'field:Region', series: 'field:Year', label: 'field:Team', value: 'measure:Sum_Amount',
  } });
  expect(previewResultsFor([visual], dataset, semanticModelForDataset(dataset)).visuals[visual.name]).toEqual({
    'field:Region': ['N', 'N', 'S'], 'field:Year': [2024, 2024, 2024], 'field:Team': ['A', 'B', 'B'], 'measure:Sum_Amount': [5, 7, 8],
  });
});

test('reads a shared filter column once per preview and refreshes it on the next call', () => {
  const { dataset, model, visuals, expected } = previewWorkload(120);
  let reads = 0;
  dataset.rows.forEach((row) => {
    const region = row.Region;
    Object.defineProperty(row, 'Region', { get() { reads += 1; return region; } });
  });
  const results = previewResultsFor(visuals, dataset, model).visuals;
  expect(results[visuals[0].name]['measure:Compound']).toBe(expected.card);
  expect(results[visuals[1].name]['measure:Compound']).toEqual(expected.values);
  expect(reads).toBe(dataset.rows.length);
  model.filters[0].values = ['South'];
  const next = previewResultsFor(visuals, dataset, model).visuals;
  expect(next[visuals[0].name]['measure:Compound']).not.toBe(expected.card);
  expect(reads).toBe(2 * dataset.rows.length);
});

test('keeps equal-length visual filter scopes and unsupported filters separate', () => {
  const { dataset, model, visuals } = previewWorkload(120, 4);
  const [north, south, invalid, all] = visuals;
  model.filters = [
    { ...model.filters[0], applies_to: [`visual:${north.id}`] },
    { ...model.filters[0], values: ['South'], applies_to: [`visual:${south.id}`] },
    { ...model.filters[0], values: [], applies_to: [`visual:${invalid.id}`] },
  ];
  const combined = previewResultsFor(visuals, dataset, model).visuals;
  for (const visual of [north, south, invalid, all]) {
    expect(combined[visual.name]).toEqual(previewResultsFor([visual], dataset, model).visuals[visual.name]);
  }
  expect(combined[invalid.name]['measure:Compound']).toEqual([]);
});
