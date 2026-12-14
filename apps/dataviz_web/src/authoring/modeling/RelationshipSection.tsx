import React, { useEffect, useRef, useState } from 'react';
import type { Cardinality, CrossFilterDirection, Operation, Relationship, SemanticModel } from '../types';
import {
  CARDINALITY_LABELS,
  CROSS_FILTER_LABELS,
  removeRelationship,
  upsertRelationshipOperation,
} from './relationships';
import { preflightModelOperations } from './expression';

export interface FieldPair {
  from: string;
  to: string;
}

export interface RelationshipDraft {
  editingName: string | null;
  name: string;
  fromEntity: string;
  toEntity: string;
  pairs: FieldPair[];
  cardinality: Cardinality;
  crossFilter: CrossFilterDirection;
  active: boolean;
  error: string;
}

export interface RelationshipSectionProps {
  model: SemanticModel;
  onApplyOperations?: (ops: Operation[], message: string) => void;
  draftRef?: React.MutableRefObject<RelationshipDraft | undefined>;
}

export const RelationshipSection: React.FC<RelationshipSectionProps> = ({
  model,
  onApplyOperations,
  draftRef,
}) => {
  const init = draftRef?.current;
  const defaultEntity = model.entities[0]?.name ?? '';
  const [editingName, setEditingName] = useState<string | null>(init?.editingName ?? null);
  const [name, setName] = useState(init?.name ?? '');
  const [fromEntity, setFromEntity] = useState(init?.fromEntity || defaultEntity);
  const [toEntity, setToEntity] = useState(init?.toEntity || defaultEntity);
  const [pairs, setPairs] = useState<FieldPair[]>(init?.pairs ?? [{ from: '', to: '' }]);
  const [cardinality, setCardinality] = useState<Cardinality>(init?.cardinality ?? 'many_to_one');
  const [crossFilter, setCrossFilter] = useState<CrossFilterDirection>(init?.crossFilter ?? 'single');
  const [active, setActive] = useState(init?.active ?? true);
  const [error, setError] = useState(init?.error ?? '');

  const latestDraft = useRef<RelationshipDraft>({
    active,
    cardinality,
    crossFilter,
    editingName,
    error,
    fromEntity,
    name,
    pairs,
    toEntity,
  });
  latestDraft.current = { active, cardinality, crossFilter, editingName, error, fromEntity, name, pairs, toEntity };

  useEffect(() => {
    if (draftRef) {draftRef.current = latestDraft.current;}
    return () => {
      if (draftRef) {draftRef.current = latestDraft.current;}
    };
  }, [active, cardinality, crossFilter, draftRef, editingName, error, fromEntity, name, pairs, toEntity]);

  const editing = editingName === null ? null : model.relationships.find((r) => r.name === editingName) ?? null;

  useEffect(() => {
    if (editingName !== null && !editing) {setEditingName(null);}
  }, [editing, editingName]);

  const firstFieldOf = (entity: string): string => (
    model.entities.find((c) => c.name === entity)?.fields[0]?.name ?? ''
  );

  const startEdit = (rel: Relationship) => {
    const zipped = rel.from_fields.map((from, i) => ({
      from,
      to: rel.to_fields[i] ?? rel.to_fields[0] ?? '',
    }));
    setEditingName(rel.name);
    setName(rel.name);
    setFromEntity(rel.from_entity);
    setToEntity(rel.to_entity);
    setPairs(zipped.length > 0 ? zipped : [{ from: '', to: '' }]);
    setCardinality(rel.cardinality ?? 'many_to_one');
    setCrossFilter(rel.cross_filter ?? 'single');
    setActive(rel.active ?? true);
    setError('');
  };

  const resetForm = () => {
    setEditingName(null);
    setName('');
    setPairs([{ from: '', to: '' }]);
    setCardinality('many_to_one');
    setCrossFilter('single');
    setActive(true);
    setError('');
  };

  const changeFromEntity = (entity: string) => {
    setFromEntity(entity);
    const fb = firstFieldOf(entity);
    setPairs((cur) => cur.map((p) => ({ ...p, from: fb })));
  };

  const changeToEntity = (entity: string) => {
    setToEntity(entity);
    const fb = firstFieldOf(entity);
    setPairs((cur) => cur.map((p) => ({ ...p, to: fb })));
  };

  const apply = (ops: Operation[], message: string): boolean => {
    const problem = preflightModelOperations(model, ops);
    if (problem) {
      setError(problem);
      return false;
    }
    onApplyOperations?.(ops, message);
    return true;
  };

  const submit = () => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError('Escribe un nombre de relación.');
      return;
    }
    if (!fromEntity || !toEntity) {
      setError('Selecciona las tablas De y A.');
      return;
    }
    if (pairs.some((p) => !p.from || !p.to)) {
      setError('Completa el campo De y el campo A de cada par de la relación.');
      return;
    }
    const relationship: Relationship = {
      active,
      cardinality,
      cross_filter: crossFilter,
      from_entity: fromEntity,
      from_fields: pairs.map((p) => p.from),
      name: trimmedName,
      to_entity: toEntity,
      to_fields: pairs.map((p) => p.to),
    };
    let ops: Operation[];
    try {
      ops = [upsertRelationshipOperation(editing ? 'update' : 'add', relationship)];
    } catch (error_) {
      setError(error_ instanceof Error ? error_.message : String(error_));
      return;
    }
    if (apply(ops, `${editing ? 'Actualizar' : 'Crear'} relación ${relationship.name}`)) {
      resetForm();
    }
  };

  const creating = editing === null;
  const fromFields = model.entities.find((e) => e.name === fromEntity)?.fields ?? [];
  const toFields = model.entities.find((e) => e.name === toEntity)?.fields ?? [];
  const noEntities = model.entities.length === 0;

  return (
    <section className="dv-property-section">
      <div className="dv-section-heading"><h2>Relaciones</h2><span>{model.relationships.length}</span></div>
      <div className="dv-compact-form">
        <label>
          Nombre de relación
          <input
            aria-label="Nombre de relación"
            disabled={noEntities}
            onChange={(e) => setName(e.target.value)}
            placeholder="ventas_pedidos"
            readOnly={!creating}
            value={name}
          />
        </label>
        <div className="dv-property-grid">
          <label>
            Tabla (De)
            <select aria-label="Tabla (De)" disabled={noEntities} onChange={(e) => changeFromEntity(e.target.value)} value={fromEntity}>
              {model.entities.map((e) => <option key={e.name} value={e.name}>{e.name}</option>)}
            </select>
          </label>
          <label>
            Tabla (A)
            <select aria-label="Tabla (A)" disabled={noEntities} onChange={(e) => changeToEntity(e.target.value)} value={toEntity}>
              {model.entities.map((e) => <option key={e.name} value={e.name}>{e.name}</option>)}
            </select>
          </label>
        </div>
        {pairs.map((pair, idx) => (
          <div className="dv-property-grid" key={idx}>
            <label>
              {`Campo De ${idx + 1}`}
              <select
                aria-label={`Campo De ${idx + 1}`}
                disabled={noEntities}
                onChange={(e) => setPairs((cur) => cur.map((ex, pos) => (pos === idx ? { ...ex, from: e.target.value } : ex)))}
                value={pair.from}
              >
                <option value="" />
                {fromFields.map((f) => <option key={f.name} value={f.name}>{f.name}</option>)}
              </select>
            </label>
            <label>
              {`Campo A ${idx + 1}`}
              <select
                aria-label={`Campo A ${idx + 1}`}
                disabled={noEntities}
                onChange={(e) => setPairs((cur) => cur.map((ex, pos) => (pos === idx ? { ...ex, to: e.target.value } : ex)))}
                value={pair.to}
              >
                <option value="" />
                {toFields.map((f) => <option key={f.name} value={f.name}>{f.name}</option>)}
              </select>
            </label>
            {pairs.length > 1 && (
              <button
                aria-label={`Quitar par ${idx + 1}`}
                onClick={() => setPairs((cur) => cur.filter((_, pos) => pos !== idx))}
                type="button"
              >
                {`Quitar par ${idx + 1}`}
              </button>
            )}
          </div>
        ))}
        <button disabled={noEntities} onClick={() => setPairs((cur) => [...cur, { from: firstFieldOf(fromEntity), to: firstFieldOf(toEntity) }])} type="button">Agregar par de campos</button>
        <label>
          Cardinalidad
          <select aria-label="Cardinalidad" onChange={(e) => setCardinality(e.target.value as Cardinality)} value={cardinality}>
            {(Object.keys(CARDINALITY_LABELS) as Cardinality[]).map((v) => (
              <option key={v} value={v}>{CARDINALITY_LABELS[v]}</option>
            ))}
          </select>
        </label>
        <label>
          Dirección de filtro
          <select aria-label="Dirección de filtro" onChange={(e) => setCrossFilter(e.target.value as CrossFilterDirection)} value={crossFilter}>
            {(Object.keys(CROSS_FILTER_LABELS) as CrossFilterDirection[]).map((v) => (
              <option key={v} value={v}>{CROSS_FILTER_LABELS[v]}</option>
            ))}
          </select>
        </label>
        <label className="dv-check-row">
          <input checked={active} onChange={(e) => setActive(e.target.checked)} type="checkbox" />
          Relación activa
        </label>
        {error && <p className="dv-proposal-error" role="alert">{error}</p>}
        <button
          disabled={!onApplyOperations || noEntities || (creating && !name.trim())}
          onClick={submit}
          title={onApplyOperations ? undefined : 'Requiere la vista de edición con operaciones del modelo'}
          type="button"
        >
          {creating ? 'Crear relación' : 'Guardar relación'}
        </button>
        {!creating && <button onClick={resetForm} type="button">Cancelar</button>}
      </div>
      <ul className="dv-model-list">
        {model.relationships.length === 0 && <li className="dv-list-empty">No hay relaciones definidas.</li>}
        {model.relationships.map((rel) => {
          const summary = [
            `${rel.from_entity} → ${rel.to_entity}`,
            rel.cardinality ? CARDINALITY_LABELS[rel.cardinality] : '',
            rel.cross_filter ? CROSS_FILTER_LABELS[rel.cross_filter] : '',
            rel.active === false ? 'Inactiva' : '',
          ].filter(Boolean).join(' · ');
          return (
            <li key={rel.name}>
              <span>
                <strong>{rel.name}</strong>
                <small>{summary}</small>
              </span>
              <div className="dv-proposal-actions">
                <button aria-label={`Editar relación ${rel.name}`} disabled={!onApplyOperations} onClick={() => startEdit(rel)} type="button">Editar</button>
                <button
                  aria-label={`Eliminar relación ${rel.name}`}
                  disabled={!onApplyOperations}
                  onClick={() => apply([removeRelationship(rel.name)], `Eliminar relación ${rel.name}`)}
                  type="button"
                >
                  Eliminar
                </button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
};

