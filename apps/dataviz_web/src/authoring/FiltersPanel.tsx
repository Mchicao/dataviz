import React, { useEffect, useRef, useState } from 'react';
import { CANONICAL_CONTRACT } from './types';
import type { DataType, Filter, SemanticFilterOperator, SemanticModel } from './types';
import { jsonEqual } from './jsonEqual';
import './filters.css';

export interface FilterDraftState {
  fieldKey: string;
  operator: SemanticFilterOperator;
  values: string[];
}

export interface FiltersPanelProps {
  model: SemanticModel;
  selectedVisualId: string | null;
  activePageId: string | null;
  canAuthor: boolean;
  draft?: FilterDraftState;
  onDraftChange?: (draft: FilterDraftState) => void;
  onAddFilter: (filter: Filter) => boolean | undefined;
  onRemoveFilter: (name: string) => void;
  onUpdateFilter: (filter: Filter) => void;
}

export const DEFAULT_FILTER_DRAFT: FilterDraftState = { fieldKey: 'sales.Region', operator: 'eq', values: [''] };

const OPERATOR_LABELS: Record<SemanticFilterOperator, string> = {
  between: 'entre',
  contains: 'contiene',
  ends_with: 'termina con',
  eq: 'es igual a',
  gt: 'mayor que',
  gte: 'mayor o igual que',
  in: 'está en la lista',
  is_not_null: 'no está en blanco',
  is_null: 'está en blanco',
  lt: 'menor que',
  lte: 'menor o igual que',
  ne: 'no es igual a',
  not_contains: 'no contiene',
  not_in: 'no está en la lista',
  starts_with: 'empieza con',
};

const NULL_CHECKS: readonly SemanticFilterOperator[] = ['is_null', 'is_not_null'];
const ORDERED: readonly SemanticFilterOperator[] = ['eq', 'ne', 'gt', 'gte', 'lt', 'lte', 'between', 'in', 'not_in'];
const TEXT: readonly SemanticFilterOperator[] = ['eq', 'ne', 'in', 'not_in', 'contains', 'not_contains', 'starts_with', 'ends_with'];

function operatorsFor(dataType: DataType | undefined): SemanticFilterOperator[] {
  const typed: readonly SemanticFilterOperator[] = dataType === 'string' ? TEXT
    : dataType === 'integer' || dataType === 'decimal' || dataType === 'date' ? ORDERED
    : dataType === 'boolean' ? ['eq', 'ne']
    : [];
  const allowed = new Set<string>(CANONICAL_CONTRACT.semantic.filter_operators);
  return [...typed, ...NULL_CHECKS].filter((op) => allowed.has(op));
}

type Arity = 'none' | 'one' | 'two' | 'many';

function arityOf(operator: SemanticFilterOperator): Arity {
  const rules: Readonly<Record<string, readonly string[]>> = CANONICAL_CONTRACT.semantic.filter_value_rules;
  if (rules.none.includes(operator)) {return 'none';}
  if (rules.exactly_two.includes(operator)) {return 'two';}
  if (rules.at_least_one.includes(operator)) {return 'many';}
  return 'one';
}

function sizedValues(values: readonly string[], arity: Arity): string[] {
  if (arity === 'none') {return [];}
  if (arity === 'one') {return [values[0] ?? ''];}
  if (arity === 'two') {return [values[0] ?? '', values[1] ?? ''];}
  return values.length > 0 ? [...values] : [''];
}

type Parsed = { ok: true; value: string | number | boolean } | { ok: false; error: string };

const INTEGER = /^[+-]?\d+$/;
const DECIMAL = /^[+-]?(\d+(\.\d*)?|\.\d+)$/;
const ISO_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;

function canonicalDecimal(text: string): string {
  const negative = text.startsWith('-');
  const [intPart, fracPart = ''] = text.replace(/^[+-]/, '').split('.');
  const integer = intPart.replace(/^0+(?=\d)/, '') || '0';
  const fraction = fracPart.replace(/0+$/, '');
  const body = fraction ? `${integer}.${fraction}` : integer;
  return negative && body !== '0' ? `-${body}` : body;
}

export function parseFilterOperand(text: string, dataType: DataType | undefined): Parsed {
  if (dataType === 'string') {return { ok: true, value: text };}
  const trimmed = text.trim();
  if (trimmed === '') {return { ok: false, error: 'Falta un valor.' };}
  if (dataType === 'boolean') {
    return trimmed === 'true' || trimmed === 'false'
      ? { ok: true, value: trimmed === 'true' }
      : { ok: false, error: 'Elige verdadero o falso.' };
  }
  if (dataType === 'integer') {
    const value = Number(trimmed);
    if (!INTEGER.test(trimmed)) {return { ok: false, error: `"${trimmed}" no es un número entero.` };}
    return Number.isSafeInteger(value)
      ? { ok: true, value }
      : { ok: false, error: `${trimmed} está fuera del rango entero exacto (±${Number.MAX_SAFE_INTEGER}).` };
  }
  if (dataType === 'decimal') {
    if (!DECIMAL.test(trimmed)) {return { ok: false, error: `"${trimmed}" no es un número decimal.` };}
    const value = Number(trimmed);
    const shortest = String(value);
    return !shortest.includes('e') && canonicalDecimal(shortest) === canonicalDecimal(trimmed)
      ? { ok: true, value: value === 0 ? 0 : value }
      : { ok: false, error: `${trimmed} tiene más precisión de la que el filtro puede transportar exactamente.` };
  }
  if (dataType === 'date') {
    const match = ISO_DATE.exec(trimmed);
    if (match) {
      const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])];
      const date = new Date(Date.UTC(2000, month - 1, day));
      date.setUTCFullYear(year);
      if (year >= 1 && date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day) {
        return { ok: true, value: trimmed };
      }
    }
    return { ok: false, error: `"${trimmed}" no es una fecha válida (AAAA-MM-DD).` };
  }
  return { ok: false, error: 'Este tipo de dato solo admite filtros de nulos.' };
}

export function filterValuesFromDraft(
  operator: SemanticFilterOperator,
  texts: readonly string[],
  dataType: DataType | undefined,
): { values: (string | number | boolean)[] } | { error: string } {
  const arity = arityOf(operator);
  const values: (string | number | boolean)[] = [];
  for (const text of sizedValues(texts, arity)) {
    const parsed = parseFilterOperand(text, dataType);
    if (!parsed.ok) {return { error: parsed.error };}
    values.push(parsed.value);
  }
  if (arity === 'two' && values[0] > values[1]) {
    return { error: 'El inicio del rango no puede ser mayor que el final.' };
  }
  return { values };
}

function formatOperand(value: unknown): string {
  return typeof value === 'string' ? JSON.stringify(value) : String(value);
}

function filterSummary(filter: Filter): string {
  const target = filter.target.name ?? '';
  const values = (filter.values ?? []).map(formatOperand).join(', ');
  return `${target} ${OPERATOR_LABELS[filter.operator] ?? filter.operator}${values ? ` ${values}` : ''}`;
}

const SECTION_HEADINGS = {
  page: 'Filtros de esta página',
  report: 'Filtros de todas las páginas',
  visual: 'Filtros de este visual',
} as const;

type Scope = keyof typeof SECTION_HEADINGS;

const scopePrefix: Record<Scope, string | null> = { page: 'page', report: null, visual: 'visual' };

const filtersForScope = (filters: readonly Filter[], scope: Scope, scopeId: string | null): Filter[] =>
  scope === 'report'
    ? filters.filter((f) => !f.applies_to || f.applies_to.length === 0)
    : filters.filter((f) => (f.applies_to ?? []).includes(`${scopePrefix[scope]}:${scopeId}`));

export const FiltersPanel: React.FC<FiltersPanelProps> = ({
  model,
  selectedVisualId,
  activePageId,
  canAuthor,
  draft,
  onDraftChange,
  onAddFilter,
  onRemoveFilter,
  onUpdateFilter,
}) => {
  const [localDraft, setLocalDraft] = useState<FilterDraftState>(DEFAULT_FILTER_DRAFT);
  const currentDraft = draft ?? localDraft;
  const submitted = useRef<{ base: SemanticModel; filter: Filter; draft: FilterDraftState; cleared: FilterDraftState } | null>(null);
  const latestDraft = useRef(currentDraft);
  latestDraft.current = currentDraft;
  useEffect(() => {
    const pending = submitted.current;
    if (!pending || pending.base === model) {return;}
    const saved = model.filters.find((filter) => filter.name === pending.filter.name);
    if (!saved || saved.operator !== pending.filter.operator
      || !jsonEqual(saved.target, pending.filter.target)
      || !jsonEqual(saved.values, pending.filter.values)
      || !jsonEqual(saved.applies_to ?? [], pending.filter.applies_to ?? [])) {return;}
    submitted.current = null;
    if (jsonEqual(latestDraft.current, pending.draft)) {
      setLocalDraft(pending.cleared);
      onDraftChange?.(pending.cleared);
    }
  }, [model, onDraftChange]);
  const updateDraft = (patch: Partial<FilterDraftState>) => {
    const next = { ...currentDraft, ...patch };
    setLocalDraft(next);
    onDraftChange?.(next);
  };

  const fields = model.entities.flatMap((entity) => entity.fields.map((field) => ({
    dataType: field.data_type,
    entity: entity.name,
    key: `${entity.name}.${field.name}`,
    name: field.name,
  })));
  const currentField = fields.find((field) => field.key === currentDraft.fieldKey) ?? fields[0];
  const operators = operatorsFor(currentField?.dataType);
  const operator = operators.includes(currentDraft.operator) ? currentDraft.operator : operators[0];
  const arity = operator ? arityOf(operator) : 'none';
  const texts = sizedValues(currentDraft.values, arity);
  const result = operator ? filterValuesFromDraft(operator, texts, currentField?.dataType) : { error: 'Elige un campo.' };
  const error = 'error' in result ? result.error : null;

  const setText = (index: number, text: string) => {
    const next = [...texts];
    next[index] = text;
    updateDraft({ values: next });
  };
  const scopeIds: Record<Scope, string | null> = { page: activePageId, report: null, visual: selectedVisualId };
  const takenNames = new Set(model.filters.map((filter) => filter.name));
  const addFilter = (scope: Scope) => {
    if (!currentField || !canAuthor || !operator || !('values' in result)) {return;}
    const prefix = scopePrefix[scope];
    const scopeId = scopeIds[scope];
    const base = `${currentField.name}_${operator}_${scope}`;
    let name = base;
    let counter = 2;
    while (takenNames.has(name)) {name = `${base}_${counter++}`;}
    const filter: Filter = {
      applies_to: prefix && scopeId ? [`${prefix}:${scopeId}`] : [],
      name,
      operator,
      target: { entity: currentField.entity, kind: 'field_ref', name: currentField.name },
      values: result.values,
    };
    submitted.current = {
      base: model,
      cleared: { ...currentDraft, operator, values: sizedValues([], arity) },
      draft: currentDraft,
      filter,
    };
    if (onAddFilter(filter) === false) {submitted.current = null;}
  };
  const toggle = (filter: Filter, flag: 'viewer_hidden' | 'viewer_locked') => {
    onUpdateFilter({ ...filter, [flag]: !filter[flag] });
  };

  const operandInput = (index: number, label: string) => {
    const common = {
      'aria-describedby': error ? 'dv-filter-error' : undefined,
      'aria-invalid': error ? true : undefined,
      'aria-label': label,
      disabled: !canAuthor,
      value: texts[index] ?? '',
    };
    if (currentField?.dataType === 'boolean') {
      return (
        <select {...common} onChange={(event) => setText(index, event.target.value)}>
          <option value="">Elegir…</option>
          <option value="true">verdadero</option>
          <option value="false">falso</option>
        </select>
      );
    }
    const type = currentField?.dataType === 'date' ? 'date' : 'text';
    const inputMode = currentField?.dataType === 'integer' ? 'numeric' : currentField?.dataType === 'decimal' ? 'decimal' : undefined;
    return <input {...common} inputMode={inputMode} onChange={(event) => setText(index, event.target.value)} placeholder="Valor" type={type} />;
  };

  return (
    <div className="dv-filters-panel">
      <div className="dv-filter-form">
        <select aria-label="Campo del filtro" disabled={!canAuthor} onChange={(event) => updateDraft({ fieldKey: event.target.value })} value={currentField?.key ?? ''}>
          {model.entities.map((entity) => (
            <optgroup key={entity.name} label={entity.name}>
              {entity.fields.map((field) => (
                <option key={`${entity.name}.${field.name}`} value={`${entity.name}.${field.name}`}>{field.name}</option>
              ))}
            </optgroup>
          ))}
        </select>
        <div className="dv-filter-form-row">
          <select
            aria-label="Operador del filtro"
            disabled={!canAuthor || operators.length === 0}
            onChange={(event) => updateDraft({ operator: event.target.value as SemanticFilterOperator })}
            value={operator ?? ''}
          >
            {operators.map((op) => <option key={op} value={op}>{OPERATOR_LABELS[op]}</option>)}
          </select>
          {arity === 'one' && operandInput(0, 'Valor del filtro')}
          {arity === 'two' && (
            <>
              {operandInput(0, 'Inicio del rango')}
              {operandInput(1, 'Fin del rango')}
            </>
          )}
        </div>
        {arity === 'many' && (
          <ul className="dv-filter-list">
            {texts.map((_, index) => (
              <li className="dv-filter-row" key={index}>
                {operandInput(index, `Valor ${index + 1} de la lista`)}
                <button
                  aria-label={`Quitar valor ${index + 1}`}
                  className="dv-filter-remove"
                  disabled={!canAuthor || texts.length === 1}
                  onClick={() => updateDraft({ values: texts.filter((__, i) => i !== index) })}
                  type="button"
                >×</button>
              </li>
            ))}
            <li>
              <button className="dv-filter-add" disabled={!canAuthor} onClick={() => updateDraft({ values: [...texts, ''] })} type="button">Agregar valor</button>
            </li>
          </ul>
        )}
        {error && canAuthor && <p className="dv-filter-empty" id="dv-filter-error">{error}</p>}
      </div>
      {(Object.keys(SECTION_HEADINGS) as Scope[]).map((scope) => {
        const scopeId = scopeIds[scope];
        const unavailable = scope !== 'report' && !scopeId;
        const scopedFilters = unavailable ? [] : filtersForScope(model.filters, scope, scopeId);
        return (
          <details className="dv-filter-scope" key={scope} open>
            <summary>{SECTION_HEADINGS[scope]} <span>{scopedFilters.length}</span></summary>
            {unavailable ? (
              <p className="dv-filter-empty">Sin {scope === 'visual' ? 'visual' : 'página'} activo.</p>
            ) : (
              <ul className="dv-filter-list">
                {scopedFilters.length === 0 && <li className="dv-filter-empty">Sin filtros.</li>}
                {scopedFilters.map((filter) => (
                  <li className="dv-filter-row" key={filter.name}>
                    <span className="dv-filter-name" title={filterSummary(filter)}>{filter.name}</span>
                    <button
                      aria-label={`Visibilidad del filtro ${filter.name}`}
                      aria-pressed={!filter.viewer_hidden}
                      className={`dv-filter-toggle${filter.viewer_hidden ? ' is-off' : ''}`}
                      disabled={!canAuthor}
                      onClick={() => toggle(filter, 'viewer_hidden')}
                      title={filter.viewer_hidden ? 'Oculto para visualizadores' : 'Visible para visualizadores'}
                      type="button"
                    >{filter.viewer_hidden ? '◌' : '👁'}</button>
                    <button
                      aria-label={`Bloqueo del filtro ${filter.name}`}
                      aria-pressed={!!filter.viewer_locked}
                      className={`dv-filter-toggle${filter.viewer_locked ? ' is-locked' : ''}`}
                      disabled={!canAuthor}
                      onClick={() => toggle(filter, 'viewer_locked')}
                      title={filter.viewer_locked ? 'Bloqueado para visualizadores' : 'Editable por visualizadores'}
                      type="button"
                    >{filter.viewer_locked ? '🔒' : '🔓'}</button>
                    <button
                      aria-label={`Eliminar filtro ${filter.name}`}
                      className="dv-filter-remove"
                      disabled={!canAuthor}
                      onClick={() => onRemoveFilter(filter.name)}
                      title="Eliminar filtro"
                      type="button"
                    >×</button>
                  </li>
                ))}
              </ul>
            )}
            <button
              aria-describedby={error ? 'dv-filter-error' : undefined}
              className="dv-filter-add"
              disabled={!canAuthor || !currentField || unavailable || Boolean(error)}
              onClick={() => addFilter(scope)}
              type="button"
            >Agregar campos de datos…</button>
          </details>
        );
      })}
    </div>
  );
};
