import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { InspectorPanel } from '../src/authoring/InspectorPanel';
import { addMetric, materialize } from '../src/authoring/operations';
import { applyOps, buildRemoteDraftRequest, getHeadVersion, initDocument, rollback } from '../src/authoring/versioning';
import { createVisual } from '../src/authoring/seed';
import { datasetFingerprint } from '../src/authoring/dataset';
import { diff } from '../src/authoring/diff';
import { parseLocalCsv, semanticModelForDataset } from '../src/authoring/csv';
import { previewResultsFor } from '../src/authoring/preview';
import { validateCanonicalOperation } from '../src/authoring/types';
import type { Entity, Expression, Operation, SemanticModel } from '../src/authoring/types';
import { updateEntity, updateMetric } from '../src/authoring/operations';
import { preflightModelOperations } from '../src/authoring/modeling/expression';

afterEach(() => {
  cleanup();
});

type PanelProps = Parameters<typeof InspectorPanel>[0];

const CSV = [
  'Region,Sales,Profit',
  'Norte,20000,3000',
  'Norte,20000,1000',
  'Sur,14000,700',
  'Sur,0,0',
  'Oeste,,100',
  'Centro,5000,-200',
].join('\n');

const NET_FORMULA = '[Profit] * 2 - [Sales] / 10';
const BAND_FORMULA = "IF([Net] > 0, 'Ganancia', IF([Net] = 0, 'Neutro', NULL))";

const FIXTURE = JSON.parse(
  readFileSync(resolve(process.cwd(), 'tests/fixtures/calculated_columns/ops.json'), 'utf8'),
) as { ops: Operation[] };

function baseModel(): { dataset: ReturnType<typeof parseLocalCsv>; model: SemanticModel } {
  const dataset = parseLocalCsv(CSV, 'sales.csv');
  return { dataset, model: semanticModelForDataset(dataset) };
}

function renderPanel(overrides: Partial<PanelProps>) {
  const props: PanelProps = {
    canvas: { background_color: '#ffffff', height: 760, width: 1200 },
    model: baseModel().model,
    onAddFilter: vi.fn(),
    onAddMetric: vi.fn(),
    onAddVisual: vi.fn(),
    onRemoveFilter: vi.fn(),
    onRemoveMetric: vi.fn(),
    onUpdateVisual: vi.fn(),
    selected: null,
    ...overrides,
  };
  const view = render(<InspectorPanel {...props} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));
  return { props, view };
}

const inputValue = (label: string): string => (screen.getByLabelText(label) as HTMLInputElement).value;

function typeColumn(name: string, formula: string): void {
  fireEvent.change(screen.getByLabelText('Nombre de columna calculada'), { target: { value: name } });
  fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: formula } });
}

const entityOf = (op: Operation): Entity => op.payload as Entity;

describe('Columnas calculadas: autoría en la pestaña Modelo', () => {
  it('crea columnas encadenadas con una operación update de entidad que conserva campos físicos y metadatos', async () => {
    const { model } = baseModel();
    const onApplyModelOperations = vi.fn();
    const { props, view } = renderPanel({ model, onApplyModelOperations });
    await screen.findByLabelText('Nombre de columna calculada');

    typeColumn('Net', NET_FORMULA);
    fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [firstOps, firstMessage] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(firstMessage).toBe('Crear columna calculada sales.Net');
    expect(firstOps).toHaveLength(1);
    expect(firstOps[0]).toMatchObject({ kind: 'update', name: 'sales', target: 'entity' });
    expect(() => validateCanonicalOperation(firstOps[0])).not.toThrow();
    const entity = entityOf(firstOps[0]);
    expect(entity.fields.slice(0, -1)).toEqual(model.entities[0].fields);
    expect(entity.description).toBe(model.entities[0].description);
    expect(entity.fields.at(-1)).toMatchObject({ data_type: 'decimal', name: 'Net' });
    expect(inputValue('Fórmula de columna calculada')).toBe(NET_FORMULA);

    const withNet = materialize(model, firstOps);
    view.rerender(<InspectorPanel {...props} model={withNet} />);
    expect(inputValue('Fórmula de columna calculada')).toBe('');
    typeColumn('Band', BAND_FORMULA);
    fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
    const [secondOps] = onApplyModelOperations.mock.calls[1] as [Operation[], string];
    expect(entityOf(secondOps[0]).fields.at(-1)).toMatchObject({ data_type: 'string', name: 'Band' });

    expect(JSON.parse(JSON.stringify([...firstOps, ...secondOps]))).toEqual(FIXTURE.ops);
  });

  it('rechaza fórmulas inválidas, ajenas, no fila a fila, de tipo incompatible o cíclicas sin emitir y conservando el borrador', async () => {
    const { model } = baseModel();
    const withColumns = materialize(model, FIXTURE.ops);
    const twoTables: SemanticModel = {
      ...withColumns,
      entities: [...withColumns.entities, { fields: [{ data_type: 'string', name: 'Owner' }], name: 'accounts' }],
    };
    const onApplyModelOperations = vi.fn();
    renderPanel({ model: twoTables, onApplyModelOperations });
    await screen.findByLabelText('Nombre de columna calculada');

    const attempts: [string, RegExp][] = [
      ['[Sales] +', /termina de forma inesperada/],
      ['SUM([Sales])', /fila a fila y no admite la agregación SUM/],
      ['{Sales}', /no admite la métrica \{Sales\}/],
      ['NOW()', /no es determinista/],
      ['[accounts.Owner]', /solo usa campos de su tabla "sales"/],
      ['[Nope] + 1', /Campo desconocido "\[Nope\]"/],
      ['[Region] - 1', /Tipos incompatibles en "-": string y integer/],
      ["[Sales] > 'x'", /Tipos incompatibles en ">"/],
    ];
    for (const [formula, message] of attempts) {
      typeColumn('Intento', formula);
      fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
      expect(screen.getByRole('alert').textContent).toMatch(message);
      expect(inputValue('Fórmula de columna calculada')).toBe(formula);
      expect(inputValue('Nombre de columna calculada')).toBe('Intento');
    }

    typeColumn('Sales', '[Profit] + 1');
    fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
    expect(screen.getByRole('alert').textContent).toMatch(/"Sales" ya existe en "sales"/);
    typeColumn('a.b', '[Profit] + 1');
    fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
    expect(screen.getByRole('alert').textContent).toMatch(/no puede contener/);

    fireEvent.click(screen.getByRole('button', { name: 'Editar columna sales.Net' }));
    expect(inputValue('Fórmula de columna calculada')).toBe('(([sales.Profit] * 2) - ([sales.Sales] / 10))');
    fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: '[Net] + 1' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar columna' }));
    expect(screen.getByRole('alert').textContent).toMatch(/no puede referirse a sí misma/);
    fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: "IF([Band] = 'Neutro', 0, 1)" } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar columna' }));
    expect(screen.getByRole('alert').textContent).toMatch(/ciclo de columnas calculadas: sales\.Net → sales\.Band → sales\.Net/);
    expect(inputValue('Fórmula de columna calculada')).toBe("IF([Band] = 'Neutro', 0, 1)");

    expect(onApplyModelOperations).not.toHaveBeenCalled();
  });

  it('edita la fórmula preservando metadatos del campo, la entidad y columnas importadas no editables', async () => {
    const { model } = baseModel();
    const opaqueImport: Expression = { kind: 'lookup_map', name: 'Region', value: { Norte: 'N' } };
    const decorated = materialize(model, FIXTURE.ops);
    const entity = decorated.entities[0];
    const seeded: SemanticModel = {
      ...decorated,
      entities: [{
        ...entity,
        grain: { fields: ['Region'] },
        fields: [
          ...entity.fields.map((field) => (field.name === 'Net'
            ? { ...field, description: 'Utilidad neta', hidden: true, is_key: false, nullable: true }
            : field)),
          { data_type: 'string', expression: opaqueImport, name: 'RegionCode' },
        ],
      }],
    };
    const onApplyModelOperations = vi.fn();
    renderPanel({ model: seeded, onApplyModelOperations });
    await screen.findByLabelText('Nombre de columna calculada');

    const importedEdit = screen.getByRole('button', { name: 'Editar columna sales.RegionCode' }) as HTMLButtonElement;
    expect(importedEdit.disabled).toBe(true);
    expect(screen.getByText(/solo lectura/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Editar columna sales.Net' }));
    expect((screen.getByLabelText('Nombre de columna calculada') as HTMLInputElement).readOnly).toBe(true);
    fireEvent.change(screen.getByLabelText('Fórmula de columna calculada'), { target: { value: '[Profit] - [Sales]' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar columna' }));

    expect(onApplyModelOperations).toHaveBeenCalledOnce();
    const [ops, message] = onApplyModelOperations.mock.calls[0] as [Operation[], string];
    expect(message).toBe('Actualizar columna calculada sales.Net');
    const next = entityOf(ops[0]);
    const before = seeded.entities[0];
    expect(next.grain).toEqual(before.grain);
    expect(next.description).toBe(before.description);
    expect(next.fields.map((field) => field.name)).toEqual(before.fields.map((field) => field.name));
    for (const field of next.fields) {
      if (field.name !== 'Net') {expect(field).toEqual(before.fields.find((item) => item.name === field.name));}
    }
    expect(next.fields.find((field) => field.name === 'Net')).toEqual({
      data_type: 'integer',
      description: 'Utilidad neta',
      expression: {
        children: [
          { entity: 'sales', kind: 'field_ref', name: 'Profit' },
          { entity: 'sales', kind: 'field_ref', name: 'Sales' },
        ],
        kind: 'binary',
        op: 'sub',
      },
      hidden: true,
      is_key: false,
      name: 'Net',
      nullable: true,
    });
    expect(preflightModelOperations(seeded, ops)).toBeNull();
  });

  it('sin onApplyModelOperations la sección es de solo lectura', async () => {
    const { model } = baseModel();
    renderPanel({ model: materialize(model, FIXTURE.ops) });
    await screen.findByText('Esta vista no puede crear ni editar columnas calculadas.');
    expect(screen.queryByLabelText('Nombre de columna calculada')).toBeNull();
    expect((screen.getByRole('button', { name: 'Editar columna sales.Net' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('conserva el borrador de columna al alternar entre las pestañas Visual y Modelo', async () => {
    renderPanel({ onApplyModelOperations: vi.fn() });
    await screen.findByLabelText('Nombre de columna calculada');
    typeColumn('Borrador', '[Profit] +');
    fireEvent.click(screen.getByRole('button', { name: 'Crear columna' }));
    expect(screen.getByRole('alert')).toBeTruthy();

    fireEvent.click(screen.getByRole('tab', { name: 'Visual' }));
    fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));
    await screen.findByLabelText('Nombre de columna calculada');

    expect(inputValue('Nombre de columna calculada')).toBe('Borrador');
    expect(inputValue('Fórmula de columna calculada')).toBe('[Profit] +');
    expect(screen.getByRole('alert').textContent).toMatch(/termina de forma inesperada/);
  });
});

describe('Columnas calculadas: vista previa con dataset local', () => {
  function computedModel() {
    const { dataset, model } = baseModel();
    const applied = materialize(model, [
      ...FIXTURE.ops,
      addMetric({ expression: { children: [{ entity: 'sales', kind: 'field_ref', name: 'Net' }], kind: 'agg', name: 'sum' }, name: 'TotalNet' }),
    ]);
    return { applied, dataset };
  }

  it('agrega la columna calculada por categorías físicas y calculadas (con nulos) igual que el oráculo de Python', () => {
    const { applied, dataset } = computedModel();
    const rowsBefore = structuredClone(dataset.rows);
    const byRegion = createVisual('bar', 0, { data_roles: { category: 'field:Region', value: 'measure:TotalNet' }, name: 'PorRegion' });
    const byBand = createVisual('bar', 1, { data_roles: { category: 'field:Band', value: 'measure:TotalNet' }, name: 'PorBanda' });
    const card = createVisual('card', 2, { data_roles: { value: 'measure:TotalNet' }, name: 'Total' });
    const bandCard = createVisual('card', 3, { data_roles: { value: 'field:Band' }, name: 'BandaTarjeta' });
    const results = previewResultsFor([byRegion, byBand, card, bandCard], dataset, applied).visuals;

    expect(results.PorRegion?.['field:Region']).toEqual(['Norte', 'Sur', 'Oeste', 'Centro']);
    expect(results.PorRegion?.['measure:TotalNet']).toEqual([4000, 0, null, -900]);
    expect(results.PorBanda?.['field:Band']).toEqual(['Ganancia', 'Neutro', null]);
    expect(results.PorBanda?.['measure:TotalNet']).toEqual([4000, 0, -900]);
    expect(results.Total?.['measure:TotalNet']).toBe(3100);
    expect(results.BandaTarjeta?.['field:Band']).toBe('Ganancia');
    expect(dataset.rows).toEqual(rowsBefore);
  });

  it('falla cerrado ante columnas de otra tabla, ciclos persistidos o fuentes no locales, y la columna física gana', () => {
    const { applied, dataset } = computedModel();
    const visual = (role: string) => createVisual('bar', 0, { data_roles: { category: role, value: 'measure:TotalNet' }, name: 'V' });

    const cyclic = structuredClone(applied);
    const net = cyclic.entities[0].fields.find((field) => field.name === 'Net')!;
    net.expression = { children: [{ kind: 'field_ref', name: 'Band' }, { kind: 'literal', value: 1 }], kind: 'binary', op: 'add' };
    const cyclicResults = previewResultsFor([visual('field:Band')], dataset, cyclic).visuals.V;
    expect(cyclicResults?.['field:Band']).toEqual([]);
    expect(cyclicResults?.['measure:TotalNet']).toEqual([]);

    const foreign = structuredClone(applied);
    foreign.entities.push({ fields: [{ expression: { kind: 'literal', value: 'x' }, name: 'Other' }], name: 'accounts' });
    expect(previewResultsFor([visual('field:Other')], dataset, foreign).visuals.V?.['field:Other']).toEqual([]);
    const foreignRef = structuredClone(applied);
    foreignRef.entities[0].fields.find((field) => field.name === 'Band')!.expression = { entity: 'accounts', kind: 'field_ref', name: 'Owner' };
    expect(previewResultsFor([visual('field:Band')], dataset, foreignRef).visuals.V?.['field:Band']).toEqual([]);

    const shadow = structuredClone(applied);
    shadow.entities[0].fields.find((field) => field.name === 'Region')!.expression = { kind: 'literal', value: 'Z' };
    expect(previewResultsFor([visual('field:Region')], dataset, shadow).visuals.V?.['field:Region'])
      .toEqual(['Norte', 'Sur', 'Oeste', 'Centro']);

    const card = createVisual('card', 1, { data_roles: { value: 'field:Band' }, name: 'C' });
    expect(previewResultsFor([card], null, applied).visuals.C?.['field:Band']).toBeNull();
  });
});

describe('Columnas calculadas: versión gobernada', () => {
  it('versiona la operación como cambio de entidad, conserva el dataset vinculado y el rollback restaura la entidad', () => {
    const { dataset, model } = baseModel();
    const fingerprint = datasetFingerprint(dataset);
    const initial = initDocument(model, { doc_id: 'calc-doc', message: 'inicio' });
    initial.versions[0].dataset_fingerprint = fingerprint;

    const [createNet] = FIXTURE.ops;
    const edited = applyOps(initial, [createNet!], { base_version: 1, message: 'Crear columna calculada sales.Net' });
    const head = getHeadVersion(edited);
    expect(head.number).toBe(2);
    expect(head.dataset_fingerprint).toBe(fingerprint);
    const change = diff(initial.versions[0].model, head.model);
    expect(change.changes).toHaveLength(1);
    expect(change.changed[0]).toMatchObject({ kind: 'changed', name: 'sales', target: 'entity' });

    const request = buildRemoteDraftRequest({
      checksum: 'a'.repeat(64),
      interaction_ops: [],
      message: 'Crear columna calculada sales.Net',
      presentation_ops: [],
      semantic_ops: [createNet!],
      version_number: 1,
    });
    expect(request.semantic_ops).toEqual([createNet]);

    const restored = getHeadVersion(rollback(edited, 1, { base_version: 2 }));
    expect(restored.model.entities).toEqual(model.entities);
  });
});

describe('Columnas calculadas: preflight compartido', () => {
  it('rechaza ciclos nuevos que pasan por métricas y no bloquea ediciones ajenas a un ciclo previo', () => {
    const { model } = baseModel();
    const applied = materialize(model, [
      ...FIXTURE.ops,
      addMetric({ expression: { children: [{ entity: 'sales', kind: 'field_ref', name: 'Net' }], kind: 'agg', name: 'sum' }, name: 'TotalNet' }),
    ]);
    const entity = applied.entities[0];
    const viaMetric = updateEntity({
      ...entity,
      fields: entity.fields.map((field) => (field.name === 'Net' ? { ...field, expression: { kind: 'measure_ref', name: 'TotalNet' } } : field)),
    });
    expect(preflightModelOperations(applied, [viaMetric])).toMatch(/ciclo de columnas calculadas: sales\.Net → TotalNet → sales\.Net/);

    const legacy = materialize(applied, [viaMetric]);
    expect(preflightModelOperations(legacy, [updateMetric({ ...legacy.metrics[0]!, format_string: '#,##0' })])).toBeNull();
  });
});
