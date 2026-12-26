import React, { useEffect, useRef, useState } from 'react';
import type { Entity, Field, Operation, SemanticModel } from '../types';
import { updateEntity } from '../operations';
import { jsonEqual } from '../jsonEqual';
import { validateCanonicalOperation } from '../types';
import {
  formulaText,
  isEditableRowFormula,
  parseRowFormula,
  preflightModelOperations,
  retypeCalculatedColumns,
} from './expression';
import { tr } from '../../uiText';

export interface CalculatedColumnDraft {
  editing: { entity: string; name: string } | null;
  entity: string;
  name: string;
  formula: string;
  error: string;
}

export interface CalculatedColumnFormProps {
  model: SemanticModel;
  onApplyOperations?: (ops: Operation[], message: string) => void;
  draftRef?: React.MutableRefObject<CalculatedColumnDraft | undefined>;
}

const UNADDRESSABLE_NAME = /[.[\]{}]/;

function newColumnNameProblem(model: SemanticModel, entity: Entity, name: string): string | null {
  if (!name) {return tr('Escribe un nombre de columna.', 'Enter a column name.');}
  if (UNADDRESSABLE_NAME.test(name)) {return tr('El nombre no puede contener ".", "[", "]", "{" ni "}".', 'The name cannot contain ".", "[", "]", "{" or "}".');}
  if (entity.fields.some((field) => field.name === name)) {
    return tr(`El campo "${name}" ya existe en "${entity.name}".`, `The field "${name}" already exists in "${entity.name}".`);
  }
  const clash = model.entities.find((other) => other.fields.some((field) => field.name === name && field.expression));
  return clash ? tr(`Ya existe una columna calculada "${name}" en "${clash.name}".`, `A calculated column "${name}" already exists in "${clash.name}".`) : null;
}

export const CalculatedColumnForm: React.FC<CalculatedColumnFormProps> = ({
  model,
  onApplyOperations,
  draftRef,
}) => {
  const init = draftRef?.current;
  const fallbackEntity = model.entities[0]?.name ?? '';
  const [editing, setEditing] = useState<CalculatedColumnDraft['editing']>(init?.editing ?? null);
  const [entityName, setEntityName] = useState(init?.entity ?? fallbackEntity);
  const [name, setName] = useState(init?.name ?? '');
  const [formula, setFormula] = useState(init?.formula ?? '');
  const [error, setError] = useState(init?.error ?? '');
  const latestDraft = useRef<CalculatedColumnDraft>({ editing, entity: entityName, error, formula, name });
  latestDraft.current = { editing, entity: entityName, error, formula, name };
  const submitted = useRef<{ base: SemanticModel; entity: string; name: string; printed: string; draft: CalculatedColumnDraft } | null>(null);

  useEffect(() => {
    if (draftRef) {draftRef.current = latestDraft.current;}
    return () => {
      if (draftRef) {draftRef.current = latestDraft.current;}
    };
  }, [draftRef, editing, entityName, error, formula, name]);

  const entity = model.entities.find((candidate) => candidate.name === entityName) ?? null;
  const editingField = editing
    ? model.entities.find((candidate) => candidate.name === editing.entity)
      ?.fields.find((field) => field.name === editing.name && field.expression) ?? null
    : null;

  useEffect(() => {
    if (editing && !editingField) {setEditing(null);}
  }, [editing, editingField]);

  useEffect(() => {
    if (!entity && fallbackEntity) {setEntityName(fallbackEntity);}
  }, [entity, fallbackEntity]);

  const canApply = Boolean(onApplyOperations);
  const columns = model.entities.flatMap((owner) => owner.fields
    .filter((field): field is Field & { expression: NonNullable<Field['expression']> } => Boolean(field.expression))
    .map((field) => ({ entity: owner.name, field })));

  const resetForm = () => {
    submitted.current = null;
    setEditing(null);
    setName('');
    setFormula('');
    setError('');
  };

  useEffect(() => {
    const pending = submitted.current;
    if (!pending || pending.base === model) {return;}
    const saved = model.entities.find((owner) => owner.name === pending.entity)?.fields.find((field) => field.name === pending.name);
    if (!saved?.expression || formulaText(saved.expression).text !== pending.printed) {return;}
    submitted.current = null;
    if (jsonEqual(latestDraft.current, pending.draft)) {
      setEditing(null); setName(''); setFormula(''); setError('');
    }
  }, [model]);

  const startEdit = (owner: string, field: Field) => {
    setEditing({ entity: owner, name: field.name });
    setEntityName(owner);
    setName(field.name);
    setFormula(field.expression ? formulaText(field.expression).text : '');
    setError('');
  };

  const submit = () => {
    if (!onApplyOperations) {return;}
    if (!entity) {
      setError(tr('Elige una tabla.', 'Choose a table.'));
      return;
    }
    const trimmedName = editingField ? editingField.name : name.trim();
    if (!editingField) {
      const problem = newColumnNameProblem(model, entity, trimmedName);
      if (problem) {
        setError(problem);
        return;
      }
    }
    let ops: Operation[];
    let printed: string;
    try {
      const expression = parseRowFormula(formula, model, entity.name, editingField?.name);
      printed = formulaText(expression).text;
      ops = [validateCanonicalOperation(updateEntity(retypeCalculatedColumns(model, entity, trimmedName, expression)))];
    } catch (parseError) {
      setError(parseError instanceof Error ? parseError.message : String(parseError));
      return;
    }
    const problem = preflightModelOperations(model, ops);
    if (problem) {
      setError(problem);
      return;
    }
    submitted.current = { base: model, draft: latestDraft.current, entity: entity.name, name: trimmedName, printed };
    onApplyOperations(ops, tr(`${editingField ? 'Actualizar' : 'Crear'} columna calculada ${entity.name}.${trimmedName}`, `${editingField ? 'Update' : 'Create'} calculated column ${entity.name}.${trimmedName}`));
  };

  const creating = editingField === null;
  return (
    <section className="dv-property-section">
      <div className="dv-section-heading"><h2>{tr('Columnas calculadas', 'Calculated columns')}</h2><span>{columns.length}</span></div>
      {canApply ? (
        <div className="dv-compact-form">
          {model.entities.length > 1 && (
            <label>
              {tr('Tabla de la columna', 'Column table')}
              <select
                aria-label={tr('Tabla de la columna', 'Column table')}
                disabled={!creating}
                onChange={(e) => setEntityName(e.target.value)}
                value={entityName}
              >
                {model.entities.map((option) => <option key={option.name} value={option.name}>{option.name}</option>)}
              </select>
            </label>
          )}
          <label>
            {tr('Nombre de columna', 'Column name')}
            <input
              aria-label={tr('Nombre de columna calculada', 'Calculated column name')}
              onChange={(e) => setName(e.target.value)}
              placeholder={tr('Margen', 'Margin')}
              readOnly={!creating}
              value={name}
            />
          </label>
          <label>
            {tr('Fórmula fila a fila', 'Row-by-row formula')}
            <input
              aria-label={tr('Fórmula de columna calculada', 'Calculated column formula')}
              onChange={(e) => setFormula(e.target.value)}
              placeholder="IF([Sales] = 0, NULL, [Profit] / [Sales])"
              value={formula}
            />
          </label>
          <details>
            <summary>{tr('Sintaxis de columnas calculadas', 'Calculated column syntax')}</summary>
            <ul>
              <li>{tr('Se evalúa en cada fila: campos de la misma tabla [campo], parámetros @Nombre, literales y NULL.', 'Evaluated for each row: fields of the same table [field], parameters @Name, literals and NULL.')}</li>
              <li>{tr('Operadores + − × ÷, ||, comparaciones, AND, OR, NOT e IF(condición, valor, alternativa).', 'Operators + − × ÷, ||, comparisons, AND, OR, NOT and IF(condition, value, alternative).')}</li>
              <li>{tr('Sin agregaciones, métricas, NOW() ni TODAY(); para agregar usa una métrica sobre la columna.', 'No aggregations, metrics, NOW() or TODAY(); to aggregate, use a metric over the column.')}</li>
              <li>{tr('Renombrar o eliminar columnas aún no está disponible.', 'Renaming or deleting columns is not available yet.')}</li>
            </ul>
          </details>
          {error && <p className="dv-proposal-error" role="alert">{error}</p>}
          <button disabled={creating && !name.trim()} onClick={submit} type="button">
            {creating ? tr('Crear columna', 'Create column') : tr('Guardar columna', 'Save column')}
          </button>
          {!creating && <button onClick={resetForm} type="button">{tr('Cancelar', 'Cancel')}</button>}
        </div>
      ) : (
        <p className="dv-list-empty">{tr('Esta vista no puede crear ni editar columnas calculadas.', 'This view cannot create or edit calculated columns.')}</p>
      )}
      <ul className="dv-model-list">
        {columns.length === 0 && <li className="dv-list-empty">{tr('No hay columnas calculadas.', 'No calculated columns.')}</li>}
        {columns.map(({ entity: owner, field }) => {
          const editable = isEditableRowFormula(field.expression, owner);
          return (
            <li key={`${owner}.${field.name}`}>
              <span>
                <strong>{owner}.{field.name}</strong>
                <small>{formulaText(field.expression).text}{editable ? '' : tr(' · solo lectura', ' · read only')}</small>
              </span>
              <div className="dv-proposal-actions">
                <button
                  aria-label={tr(`Editar columna ${owner}.${field.name}`, `Edit column ${owner}.${field.name}`)}
                  disabled={!canApply || !editable}
                  onClick={() => startEdit(owner, field)}
                  title={editable ? undefined : tr('Expresión importada fuera del subconjunto fila a fila; se conserva sin cambios', 'Imported expression outside the row-by-row subset; it is kept unchanged')}
                  type="button"
                >
                  {tr('Editar', 'Edit')}
                </button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
};
