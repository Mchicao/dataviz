import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { CalculatedColumnForm } from '../src/authoring/modeling/CalculatedColumnForm';
import { parseRowFormula, retypeCalculatedColumns } from '../src/authoring/modeling/expression';
import { createVisual } from '../src/authoring/seed';
import { materialize } from '../src/authoring/operations';
import { parseLocalCsv, semanticModelForDataset } from '../src/authoring/csv';
import { previewResultsFor } from '../src/authoring/preview';
import { updateEntity } from '../src/authoring/operations';
import type { Operation } from '../src/authoring/types';

afterEach(cleanup);

function fixture() {
  const dataset = parseLocalCsv('Sales\n10\n20', 'sales.csv');
  let model = semanticModelForDataset(dataset);
  for (const [name, formula] of [['A', '[Sales] + 1'], ['B', '[A] + 2'], ['C', '[A] + [B]'], ['D', '[C] + [B]']]) {
    model = materialize(model, [updateEntity(retypeCalculatedColumns(model, model.entities[0], name!, parseRowFormula(formula!, model, 'sales')))]);
  }
  return { dataset, model };
}

test('propagates a decimal through chains and shared dependencies in one canonical entity update and previews actual values', () => {
  const { dataset, model } = fixture();
  const before = structuredClone(model);
  const rows = structuredClone(dataset.rows);
  const imported = { data_type: 'string' as const, expression: { kind: 'lookup_map' as const, name: 'Sales', value: { '10': 'ten' } }, name: 'Imported' };
  const owner = { ...model.entities[0], grain: { fields: ['Sales'] }, fields: [...model.entities[0].fields, imported] };
  model.entities[0] = owner;
  const next = retypeCalculatedColumns(model, owner, 'A', parseRowFormula('[Sales] / 2', model, 'sales', 'A'));
  const saved = materialize(model, [updateEntity(next)]);
  expect(saved.entities[0].fields.slice(1, 5).map((field) => field.data_type)).toEqual(['decimal', 'decimal', 'decimal', 'decimal']);
  expect(next.grain).toEqual(owner.grain);
  expect(next.fields[0]).toBe(owner.fields[0]);
  expect(next.fields.at(-1)).toBe(imported);
  expect(next.fields.slice(2, 5).map((field) => field.expression)).toEqual(before.entities[0].fields.slice(2, 5).map((field) => field.expression));
  const visual = createVisual('card', 0, { data_roles: { value: 'field:D' }, name: 'D' });
  expect(previewResultsFor([visual], dataset, saved).visuals.D?.['field:D']).toBe(19);
  expect(dataset.rows).toEqual(rows);
});

test('rejects incompatible dependent arithmetic before emitting and retains the complete draft', () => {
  const { model } = fixture();
  const onApplyOperations = vi.fn();
  render(<CalculatedColumnForm model={model} onApplyOperations={onApplyOperations} />);
  fireEvent.click(screen.getByRole('button', { name: 'Editar columna sales.A' }));
  fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: "'text'" } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar columna' }));
  expect(screen.getByRole('alert').textContent).toMatch(/sales.B.*Tipos incompatibles/);
  expect((screen.getByLabelText('Fórmula de columna calculada') as HTMLInputElement).value).toBe("'text'");
  expect((screen.getByLabelText('Nombre de columna calculada') as HTMLInputElement).value).toBe('A');
  expect(onApplyOperations).not.toHaveBeenCalled();
});

test('fails specifically for an affected opaque imported expression and leaves the model intact', () => {
  const { model } = fixture();
  model.entities[0].fields.push({ data_type: 'string', expression: { kind: 'lookup_map', name: 'A', value: { '11': 'eleven' } }, name: 'Imported' });
  const before = JSON.stringify(model);
  expect(() => retypeCalculatedColumns(model, model.entities[0], 'A', parseRowFormula('[Sales] / 2', model, 'sales', 'A')))
    .toThrow(/sales.Imported.*expresión importada/);
  expect(JSON.stringify(model)).toBe(before);
});

test('emits one update including every changed dependent type', () => {
  const { model } = fixture();
  const onApplyOperations = vi.fn();
  render(<CalculatedColumnForm model={model} onApplyOperations={onApplyOperations} />);
  fireEvent.click(screen.getByRole('button', { name: 'Editar columna sales.A' }));
  fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: '[Sales] / 2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar columna' }));
  const ops = onApplyOperations.mock.calls[0]![0] as Operation[];
  expect(ops).toHaveLength(1);
  expect(materialize(model, ops).entities[0].fields.slice(1).every((field) => field.data_type === 'decimal')).toBe(true);
});

test('resolves unqualified references against the owning entity before other entities', () => {
  const { model } = fixture();
  model.entities.push({ fields: [{ data_type: 'integer', name: 'A' }], name: 'other' });
  const expression = { children: [{ kind: 'field_ref', name: 'A' }], kind: 'agg', name: 'sum' } as const;
  const withMetric = (entity?: string) => ({ ...model, metrics: [{ entity, expression, name: 'Total' }] }) as unknown as typeof model;
  expect(() => materialize(withMetric('sales'), [])).not.toThrow();
  expect(() => materialize(withMetric(), [])).toThrow(/ambiguous field_ref "A"/);
});

test('rejects an affected imported dependent in another entity', () => {
  const { model } = fixture();
  model.entities.push({ name: 'other', fields: [{ name: 'Foreign', data_type: 'integer', expression: { kind: 'field_ref', entity: 'sales', name: 'A' } }] });
  expect(() => retypeCalculatedColumns(model, model.entities[0], 'A', parseRowFormula('[Sales] / 2', model, 'sales', 'A')))
    .toThrow(/other.Foreign.*otra tabla/);
});

test('keeps aggregate and measure-reference previews coherent and rejects text supplied to a numeric metric', () => {
  const { dataset, model } = fixture();
  model.metrics = [
    { name: 'Total', entity: 'sales', expression: { kind: 'agg', name: 'sum', children: [{ kind: 'field_ref', entity: 'sales', name: 'D' }] } },
    { name: 'DoubleTotal', expression: { kind: 'binary', op: 'mul', children: [{ kind: 'measure_ref', name: 'Total' }, { kind: 'literal', value: 2 }] } },
  ];
  const saved = materialize(model, [updateEntity(retypeCalculatedColumns(model, model.entities[0], 'A', parseRowFormula('[Sales] / 2', model, 'sales', 'A')))]);
  const visual = createVisual('card', 0, { data_roles: { value: 'measure:DoubleTotal' }, name: 'Total' });
  expect(previewResultsFor([visual], dataset, saved).visuals.Total?.['measure:DoubleTotal']).toBe(106);
  expect(() => retypeCalculatedColumns(model, model.entities[0], 'D', parseRowFormula("'text'", model, 'sales', 'D')))
    .toThrow(/Métrica dependiente "Total".*SUM.*string/);
});
