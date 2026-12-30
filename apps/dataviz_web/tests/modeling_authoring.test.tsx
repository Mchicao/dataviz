import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { InspectorPanel } from '../src/authoring/InspectorPanel';
import { addMetric, materialize } from '../src/authoring/operations';
import { createSeedModel, createVisual } from '../src/authoring/seed';
import { parseLocalCsv } from '../src/authoring/csv';
import { previewResultsFor } from '../src/authoring/preview';
import { validateCanonicalOperation } from '../src/authoring/types';
import type { Metric, Operation, Relationship, SemanticModel } from '../src/authoring/types';

afterEach(() => {
  cleanup();
});

type PanelProps = Parameters<typeof InspectorPanel>[0];

const SAFE_RATIO = 'IF(SUM([sales.Sales]) = 0, 0, SUM([sales.Profit]) / SUM([sales.Sales]))';

async function setup(overrides: Partial<PanelProps> = {}): Promise<PanelProps> {
  const props: PanelProps = {
    canvas: { background_color: '#ffffff', height: 760, width: 1200 },
    model: createSeedModel(),
    onAddFilter: vi.fn(),
    onAddMetric: vi.fn(),
    onAddVisual: vi.fn(),
    onRemoveFilter: vi.fn(),
    onRemoveMetric: vi.fn(),
    onUpdateVisual: vi.fn(),
    selected: null,
    ...overrides,
  };
  render(<InspectorPanel {...props} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));
  await screen.findByLabelText('Nombre de métrica');
  return props;
}

const inputValue = (label: string): string => (
  screen.getByLabelText(label) as HTMLInputElement
).value;

describe('Editor de métricas por fórmula', () => {
  it('crea una métrica compuesta y emite la operación add canónica', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ onApplyModelOperations });

    fireEvent.change(screen.getByLabelText('Nombre de métrica'), { target: { value: 'MargenUtilidad' } });
    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: SAFE_RATIO } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear métrica' }));

    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [ops, message] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(message).toBe('Crear métrica MargenUtilidad');
    expect(ops).toHaveLength(1);
    expect(ops[0]).toMatchObject({ kind: 'add', name: 'MargenUtilidad', target: 'metric' });
    expect((ops[0].payload as Metric).expression.kind).toBe('conditional');
    expect(() => validateCanonicalOperation(ops[0])).not.toThrow();
    expect(inputValue('Nombre de métrica')).toBe('MargenUtilidad');
    expect(inputValue('Fórmula')).toBe(SAFE_RATIO);
  });

  it('conserva el texto ingresado ante errores y no emite operaciones', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ onApplyModelOperations });

    fireEvent.change(screen.getByLabelText('Nombre de métrica'), { target: { value: 'Intento' } });
    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: 'MEDIANX([sales.Sales])' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear métrica' }));

    expect(screen.getByRole('alert').textContent).toMatch(/no admitida "MEDIANX"/);
    expect(onApplyModelOperations).not.toHaveBeenCalled();
    expect(inputValue('Fórmula')).toBe('MEDIANX([sales.Sales])');
    expect(inputValue('Nombre de métrica')).toBe('Intento');

    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: '{NoExiste}' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear métrica' }));
    expect(screen.getByRole('alert').textContent).toMatch(/Métrica desconocida "\{NoExiste\}"/);
    expect(onApplyModelOperations).not.toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText('Nombre de métrica'), { target: { value: 'Sales' } });
    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: 'SUM([sales.Sales])' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear métrica' }));
    expect(screen.getByRole('alert').textContent).toMatch(/already exists/);
    expect(onApplyModelOperations).not.toHaveBeenCalled();
    expect(inputValue('Nombre de métrica')).toBe('Sales');
  });

  it('edita una métrica existente y emite la operación update', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ onApplyModelOperations });

    fireEvent.click(screen.getByRole('button', { name: 'Editar métrica Sales' }));
    expect(inputValue('Nombre de métrica')).toBe('Sales');
    expect(inputValue('Fórmula')).toBe('SUM([sales.Sales])');
    expect((screen.getByLabelText('Nombre de métrica') as HTMLInputElement).readOnly).toBe(true);

    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: '{Sales}' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar métrica' }));
    expect(screen.getByRole('alert').textContent).toMatch(/no puede referirse a sí misma/);
    expect(onApplyModelOperations).not.toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: 'SUM([sales.Sales]) / 2' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar métrica' }));

    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [ops, message] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(message).toBe('Actualizar métrica Sales');
    expect(ops[0]).toMatchObject({ kind: 'update', name: 'Sales', target: 'metric' });
    expect((ops[0].payload as Metric).expression).toMatchObject({ kind: 'binary', op: 'div' });
    expect(() => validateCanonicalOperation(ops[0])).not.toThrow();
  });

  it('sin onApplyModelOperations crea por la ruta heredada y deshabilita la edición', async () => {
    const props = await setup({ model: modelWithRelationship() });

    fireEvent.change(screen.getByLabelText('Nombre de métrica'), { target: { value: 'TotalProfit' } });
    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: 'SUM([sales.Profit])' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear métrica' }));

    expect(props.onAddMetric).toHaveBeenCalledOnce();
    const metric = props.onAddMetric.mock.calls[0][0] as Metric;
    expect(metric.name).toBe('TotalProfit');
    expect(metric.expression).toEqual({
      kind: 'agg',
      name: 'sum',
      children: [{ kind: 'field_ref', entity: 'sales', name: 'Profit' }],
    });

    expect((screen.getByRole('button', { name: 'Editar métrica Sales' }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('button', { name: 'Crear relación' }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('button', { name: 'Editar relación ventas' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('conserva los borradores de métrica y relación al cambiar de pestaña en el inspector', async () => {
    await setup({ onApplyModelOperations: vi.fn() });

    fireEvent.change(screen.getByLabelText('Nombre de métrica'), { target: { value: 'BorradorMetrica' } });
    fireEvent.change(screen.getByLabelText('Fórmula'), { target: { value: 'SUM([sales.Profit])' } });
    fireEvent.change(screen.getByLabelText('Nombre de relación'), { target: { value: 'borrador_rel' } });

    fireEvent.click(screen.getByRole('tab', { name: 'Visual' }));
    fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));
    await screen.findByLabelText('Nombre de métrica');

    expect(inputValue('Nombre de métrica')).toBe('BorradorMetrica');
    expect(inputValue('Fórmula')).toBe('SUM([sales.Profit])');
    expect(inputValue('Nombre de relación')).toBe('borrador_rel');
  });
});

const SEED_RELATIONSHIP: Relationship = {
  active: true,
  cardinality: 'many_to_one',
  cross_filter: 'single',
  from_entity: 'sales',
  from_fields: ['OrderId'],
  name: 'ventas',
  to_entity: 'sales',
  to_fields: ['OrderId'],
};

function modelWithRelationship(): SemanticModel {
  const model = createSeedModel();
  model.relationships.push(SEED_RELATIONSHIP);
  return model;
}

describe('Editor de relaciones', () => {
  it('crea una relación con cardinalidad, dirección y estado activo', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ onApplyModelOperations });

    fireEvent.change(screen.getByLabelText('Nombre de relación'), { target: { value: 'pedidos_link' } });
    fireEvent.change(screen.getByLabelText('Tabla (De)'), { target: { value: 'sales' } });
    fireEvent.change(screen.getByLabelText('Campo De 1'), { target: { value: 'OrderId' } });
    fireEvent.change(screen.getByLabelText('Tabla (A)'), { target: { value: 'sales' } });
    fireEvent.change(screen.getByLabelText('Campo A 1'), { target: { value: 'OrderId' } });
    fireEvent.change(screen.getByLabelText('Cardinalidad'), { target: { value: 'one_to_one' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear relación' }));

    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [ops, message] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(message).toBe('Crear relación pedidos_link');
    expect(ops[0]).toMatchObject({ kind: 'add', name: 'pedidos_link', target: 'relationship' });
    expect(ops[0].payload).toMatchObject({
      active: true,
      cardinality: 'one_to_one',
      cross_filter: 'single',
      from_entity: 'sales',
      from_fields: ['OrderId'],
      to_entity: 'sales',
      to_fields: ['OrderId'],
    });
    expect(() => validateCanonicalOperation(ops[0])).not.toThrow();
  });

  it('edita metadatos y elimina la relación con operaciones update/remove', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ model: modelWithRelationship(), onApplyModelOperations });

    fireEvent.click(screen.getByRole('button', { name: 'Editar relación ventas' }));
    expect(inputValue('Nombre de relación')).toBe('ventas');
    fireEvent.change(screen.getByLabelText('Cardinalidad'), { target: { value: 'many_to_many' } });
    fireEvent.change(screen.getByLabelText('Dirección de filtro'), { target: { value: 'both' } });
    fireEvent.click(screen.getByLabelText('Relación activa'));
    fireEvent.click(screen.getByRole('button', { name: 'Guardar relación' }));

    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [updateOps, updateMessage] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(updateMessage).toBe('Actualizar relación ventas');
    expect(updateOps[0]).toMatchObject({ kind: 'update', name: 'ventas', target: 'relationship' });
    expect(updateOps[0].payload).toMatchObject({
      active: false,
      cardinality: 'many_to_many',
      cross_filter: 'both',
      from_fields: ['OrderId'],
      to_fields: ['OrderId'],
    });

    fireEvent.click(screen.getByRole('button', { name: 'Eliminar relación ventas' }));
    expect(onApplyModelOperations).toHaveBeenCalledTimes(2);
    const [removeOps, removeMessage] = onApplyModelOperations.mock.calls[1] as [Operation[], string];
    expect(removeMessage).toBe('Eliminar relación ventas');
    expect(removeOps[0]).toEqual({ kind: 'remove', name: 'ventas', target: 'relationship' });
  });

  it('rechaza un nombre duplicado conservando el formulario', async () => {
    const onApplyModelOperations = vi.fn();
    await setup({ model: modelWithRelationship(), onApplyModelOperations });

    fireEvent.change(screen.getByLabelText('Nombre de relación'), { target: { value: 'ventas' } });
    fireEvent.change(screen.getByLabelText('Campo De 1'), { target: { value: 'OrderId' } });
    fireEvent.change(screen.getByLabelText('Campo A 1'), { target: { value: 'OrderId' } });
    fireEvent.click(screen.getByRole('button', { name: 'Crear relación' }));

    expect(screen.getByRole('alert').textContent).toMatch(/already exists/);
    expect(onApplyModelOperations).not.toHaveBeenCalled();
    expect(inputValue('Nombre de relación')).toBe('ventas');
  });
});

describe('Métrica compuesta en la materialización y el preview', () => {
  it('materializa en el modelo compartido y el preview local la evalúa con datos del dataset', () => {
    const model = createSeedModel();
    const applied = materialize(model, [
      addMetric({
        expression: {
          children: [
            { kind: 'agg', name: 'sum', children: [{ kind: 'field_ref', entity: 'sales', name: 'Profit' }] },
            { kind: 'agg', name: 'sum', children: [{ kind: 'field_ref', entity: 'sales', name: 'Sales' }] },
          ],
          kind: 'binary',
          op: 'div',
        },
        name: 'MargenUtilidad',
      }),
    ]);
    expect(applied.metrics.map((metric) => metric.name)).toContain('MargenUtilidad');

    const dataset = parseLocalCsv(
      'Región,Profit,Sales\nNorte,3000,20000\nNorte,1000,20000\nSur,700,14000',
      'sales.csv',
    );
    expect(dataset.name).toBe(model.entities[0].name);
    const compound = createVisual('bar', 0, {
      data_roles: { category: 'field:Region', value: 'measure:MargenUtilidad' },
      name: 'Margen',
    });
    const card = createVisual('card', 1, { data_roles: { value: 'measure:MargenUtilidad' } });
    const results = previewResultsFor([compound, card], dataset, applied);

    expect(results.visuals.Margen?.['field:Region']).toEqual(['Norte', 'Sur']);
    expect(results.visuals.Margen?.['measure:MargenUtilidad']).toEqual([0.1, 0.05]);
    expect(results.visuals['Visual 2']?.['measure:MargenUtilidad']).toBe(4700 / 54000);

    const sampleless = previewResultsFor([card], null, applied);
    expect(sampleless.visuals['Visual 2']?.['measure:MargenUtilidad']).toBeNull();
  });
});
