import type { LocalDataset } from '../../src/authoring/dataset';
import { semanticModelForDataset } from '../../src/authoring/csv';
import { createVisual } from '../../src/authoring/seed';
import type { Expression } from '../../src/authoring/types';

export function previewWorkload(rowCount: number, visualCount = 12) {
  const names = ['Category', 'Region', ...Array.from({ length: 96 }, (_, i) => `Unused${i}`), 'Sales', 'Profit'];
  const dataset: LocalDataset = {
    columns: names.map((name) => ({ data_type: name === 'Category' || name === 'Region' ? 'string' : 'integer', name, nullable: false, source_name: name })),
    imported_at: '2026-11-11T00:00:00.000Z',
    name: 'synthetic_performance',
    rows: Array.from({ length: rowCount }, (_, i) => ({
      Category: `Category ${i % 40}`, Region: i % 3 === 0 ? 'North' : 'South', Sales: 100 + i % 97, Profit: 1 + i % 13,
    })),
    schema_version: '1.0.0',
    source_filename: 'synthetic_performance.csv',
  };
  const model = semanticModelForDataset(dataset);
  const sum = (name: string): Expression => ({ kind: 'agg', name: 'sum', children: [{ kind: 'field_ref', name }] });
  model.metrics.push(
    { name: 'Margin', expression: { kind: 'binary', op: 'div', children: [sum('Profit'), sum('Sales')] } },
    { name: 'Compound', expression: { kind: 'binary', op: 'add', children: [
      { kind: 'measure_ref', name: 'Margin' }, { kind: 'measure_ref', name: 'Margin' },
    ] } },
  );
  model.filters = [
    { name: 'North', operator: 'eq', target: { kind: 'field_ref', name: 'Region' }, values: ['North'] },
    { name: 'Positive', operator: 'gt', target: { kind: 'field_ref', name: 'Sales' }, values: [0] },
  ];
  const visuals = Array.from({ length: visualCount }, (_, i) => createVisual(i % 3 === 0 ? 'card' : 'bar', i, {
    name: `visual-${i}`, data_roles: i % 3 === 0
      ? { value: 'measure:Compound' }
      : { category: 'field:Category', value: 'measure:Compound' },
  }));
  let sales = 0;
  let profit = 0;
  const groups = new Map<string, { sales: number; profit: number }>();
  for (let i = 0; i < rowCount; i += 3) {
    sales += 100 + i % 97;
    profit += 1 + i % 13;
    const key = `Category ${i % 40}`;
    const total = groups.get(key) ?? { sales: 0, profit: 0 };
    total.sales += 100 + i % 97;
    total.profit += 1 + i % 13;
    groups.set(key, total);
  }
  return { dataset, model, visuals, expected: {
    card: 2 * profit / sales,
    categories: [...groups.keys()],
    values: [...groups.values()].map((group) => 2 * group.profit / group.sales),
  } };
}
