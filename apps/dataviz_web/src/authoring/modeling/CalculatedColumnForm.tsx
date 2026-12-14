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
  if (!name) {return 'Escribe un nombre de columna.';}
  if (UNADDRESSABLE_NAME.test(name)) {return 'El nombre no puede contener ".", "[", "]", "{" ni "}".';}
  if (entity.fields.some((field) => field.name === name)) {
    return `El campo "${name}" ya existe en "${entity.name}".`;
  }
  const clash = model.entities.find((other) => other.fields.some((field) => field.name === name && field.expression));
  return clash ? `Ya existe una columna calculada "${name}" en "${clash.name}".` : null;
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
      setError('Elige una tabla.');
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
    onApplyOperations(ops, `${editingField ? 'Actualizar' : 'Crear'} columna calculada ${entity.name}.${trimmedName}`);
  };

  const creating = editingField === null;
  return (
    <section className="dv-property-section">
      <div className="dv-section-heading"><h2>Columnas calculadas</h2><span>{columns.length}</span></div>
      {canApply ? (
        <div className="dv-compact-form">
          {model.entities.length > 1 && (
            <label>
              Tabla de la columna
              <select
                aria-label="Tabla de la columna"
                disabled={!creating}
                onChange={(e) => setEntityName(e.target.value)}
                value={entityName}
              >
                {model.entities.map((option) => <option key={option.name} value={option.name}>{option.name}</option>)}
              </select>
            </label>
          )}
          <label>
            Nombre de columna
            <input
              aria-label="Nombre de columna calculada"
              onChange={(e) => setName(e.target.value)}
              placeholder="Margen"
              readOnly={!creating}
              value={name}
            />
          </label>
          <label>
            Fórmula fila a fila
            <input
              aria-label="Fórmula de columna calculada"
              onChange={(e) => setFormula(e.target.value)}
              placeholder="IF([Sales] = 0, NULL, [Profit] / [Sales])"
              value={formula}
            />
          </label>
          <details>
            <summary>Sintaxis de columnas calculadas</summary>
            <ul>
              <li>Se evalúa en cada fila: campos de la misma tabla [campo], parámetros @Nombre, literales y NULL.</li>
              <li>Operadores + − × ÷, ||, comparaciones, AND, OR, NOT e IF(condición, valor, alternativa).</li>
              <li>Sin agregaciones, métricas, NOW() ni TODAY(); para agregar usa una métrica sobre la columna.</li>
              <li>Renombrar o eliminar columnas aún no está disponible.</li>
            </ul>
          </details>
          {error && <p className="dv-proposal-error" role="alert">{error}</p>}
          <button disabled={creating && !name.trim()} onClick={submit} type="button">
            {creating ? 'Crear columna' : 'Guardar columna'}
          </button>
          {!creating && <button onClick={resetForm} type="button">Cancelar</button>}
        </div>
      ) : (
        <p className="dv-list-empty">Esta vista no puede crear ni editar columnas calculadas.</p>
      )}
      <ul className="dv-model-list">
        {columns.length === 0 && <li className="dv-list-empty">No hay columnas calculadas.</li>}
        {columns.map(({ entity: owner, field }) => {
          const editable = isEditableRowFormula(field.expression, owner);
          return (
            <li key={`${owner}.${field.name}`}>
              <span>
                <strong>{owner}.{field.name}</strong>
                <small>{formulaText(field.expression).text}{editable ? '' : ' · solo lectura'}</small>
              </span>
              <div className="dv-proposal-actions">
                <button
                  aria-label={`Editar columna ${owner}.${field.name}`}
                  disabled={!canApply || !editable}
                  onClick={() => startEdit(owner, field)}
                  title={editable ? undefined : 'Expresión importada fuera del subconjunto fila a fila; se conserva sin cambios'}
                  type="button"
                >
                  Editar
                </button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
};
