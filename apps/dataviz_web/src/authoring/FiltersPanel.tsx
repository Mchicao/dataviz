import React, { useEffect, useRef, useState } from 'react';
import { CANONICAL_CONTRACT } from './types';
import { modelLabel } from './modelLabel';
import type { DataType, Filter, SemanticFilterOperator, SemanticModel } from './types';
import { jsonEqual } from './jsonEqual';
import './filters.css';
import { tr } from '../uiText';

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

const operatorLabels = (): Record<SemanticFilterOperator, string> => ({
  between: tr('entre', 'between'),
  contains: tr('contiene', 'contains'),
  ends_with: tr('termina con', 'ends with'),
  eq: tr('es igual a', 'equals'),
  gt: tr('mayor que', 'greater than'),
  gte: tr('mayor o igual que', 'greater than or equal to'),
  in: tr('está en la lista', 'is in the list'),
  is_not_null: tr('no está en blanco', 'is not blank'),
  is_null: tr('está en blanco', 'is blank'),
  lt: tr('menor que', 'less than'),
  lte: tr('menor o igual que', 'less than or equal to'),
  ne: tr('no es igual a', 'does not equal'),
  not_contains: tr('no contiene', 'does not contain'),
  not_in: tr('no está en la lista', 'is not in the list'),
  starts_with: tr('empieza con', 'starts with'),
});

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
  if (trimmed === '') {return { ok: false, error: tr('Falta un valor.', 'A value is missing.') };}
  if (dataType === 'boolean') {
    return trimmed === 'true' || trimmed === 'false'
      ? { ok: true, value: trimmed === 'true' }
      : { ok: false, error: tr('Elige verdadero o falso.', 'Choose true or false.') };
  }
  if (dataType === 'integer') {
    const value = Number(trimmed);
    if (!INTEGER.test(trimmed)) {return { ok: false, error: tr(`"${trimmed}" no es un número entero.`, `"${trimmed}" is not a whole number.`) };}
    return Number.isSafeInteger(value)
      ? { ok: true, value }
      : { ok: false, error: tr(`${trimmed} está fuera del rango entero exacto (±${Number.MAX_SAFE_INTEGER}).`, `${trimmed} is outside the exact integer range (±${Number.MAX_SAFE_INTEGER}).`) };
  }
  if (dataType === 'decimal') {
    if (!DECIMAL.test(trimmed)) {return { ok: false, error: tr(`"${trimmed}" no es un número decimal.`, `"${trimmed}" is not a decimal number.`) };}
    const value = Number(trimmed);
    const shortest = String(value);
    return !shortest.includes('e') && canonicalDecimal(shortest) === canonicalDecimal(trimmed)
      ? { ok: true, value: value === 0 ? 0 : value }
      : { ok: false, error: tr(`${trimmed} tiene más precisión de la que el filtro puede transportar exactamente.`, `${trimmed} has more precision than the filter can carry exactly.`) };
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
    return { ok: false, error: tr(`"${trimmed}" no es una fecha válida (AAAA-MM-DD).`, `"${trimmed}" is not a valid date (YYYY-MM-DD).`) };
  }
  return { ok: false, error: tr('Este tipo de dato solo admite filtros de nulos.', 'This data type only accepts null filters.') };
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
    return { error: tr('El inicio del rango no puede ser mayor que el final.', 'The start of the range cannot be after the end.') };
  }
  return { values };
}

function formatOperand(value: unknown): string {
  return typeof value === 'string' ? JSON.stringify(value) : String(value);
}

function filterSummary(filter: Filter): string {
  const target = filter.target.name ?? '';
  const values = (filter.values ?? []).map(formatOperand).join(', ');
  return `${target} ${operatorLabels()[filter.operator] ?? filter.operator}${values ? ` ${values}` : ''}`;
}

const sectionHeadings = () => ({
  page: tr('Filtros de esta página', 'Filters on this page'),
  report: tr('Filtros de todas las páginas', 'Filters on all pages'),
  visual: tr('Filtros de este visual', 'Filters on this visual'),
});

type Scope = 'page' | 'report' | 'visual';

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
  const [notice, setNotice] = useState('');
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
    setNotice(tr(`Filtro aplicado: ${saved.name}`, `Filter applied: ${saved.name}`));
    if (jsonEqual(latestDraft.current, pending.draft)) {
      setLocalDraft(pending.cleared);
      onDraftChange?.(pending.cleared);
    }
  }, [model, onDraftChange]);
  const updateDraft = (patch: Partial<FilterDraftState>) => {
    setNotice('');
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
  const result = operator ? filterValuesFromDraft(operator, texts, currentField?.dataType) : { error: tr('Elige un campo.', 'Choose a field.') };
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
          <option value="">{tr('Elegir…', 'Choose…')}</option>
          <option value="true">{tr('verdadero', 'true')}</option>
          <option value="false">{tr('falso', 'false')}</option>
        </select>
      );
    }
    const type = currentField?.dataType === 'date' ? 'date' : 'text';
    const inputMode = currentField?.dataType === 'integer' ? 'numeric' : currentField?.dataType === 'decimal' ? 'decimal' : undefined;
    return <input {...common} inputMode={inputMode} onChange={(event) => setText(index, event.target.value)} placeholder={tr('Valor', 'Value')} type={type} />;
  };

  return (
    <div className="dv-filters-panel">
      <span aria-live="polite" className="dv-sr-only">{notice}</span>
      <div className="dv-filter-form">
        <select aria-label={tr('Campo del filtro', 'Filter field')} disabled={!canAuthor} onChange={(event) => updateDraft({ fieldKey: event.target.value })} value={currentField?.key ?? ''}>
          {model.entities.map((entity) => (
            <optgroup key={entity.name} label={modelLabel(entity)}>
              {entity.fields.map((field) => (
                <option key={`${entity.name}.${field.name}`} value={`${entity.name}.${field.name}`}>{modelLabel(field)}</option>
              ))}
            </optgroup>
          ))}
        </select>
        <div className="dv-filter-form-row">
          <select
            aria-label={tr('Operador del filtro', 'Filter operator')}
            disabled={!canAuthor || operators.length === 0}
            onChange={(event) => updateDraft({ operator: event.target.value as SemanticFilterOperator })}
            value={operator ?? ''}
          >
            {operators.map((op) => <option key={op} value={op}>{operatorLabels()[op]}</option>)}
          </select>
          {arity === 'one' && operandInput(0, tr('Valor del filtro', 'Filter value'))}
          {arity === 'two' && (
            <>
              {operandInput(0, tr('Inicio del rango', 'Range start'))}
              {operandInput(1, tr('Fin del rango', 'Range end'))}
            </>
          )}
        </div>
        {arity === 'many' && (
          <ul className="dv-filter-list">
            {texts.map((_, index) => (
              <li className="dv-filter-row" key={index}>
                {operandInput(index, tr(`Valor ${index + 1} de la lista`, `List value ${index + 1}`))}
                <button
                  aria-label={tr(`Quitar valor ${index + 1}`, `Remove value ${index + 1}`)}
                  className="dv-filter-remove"
                  disabled={!canAuthor || texts.length === 1}
                  onClick={() => updateDraft({ values: texts.filter((__, i) => i !== index) })}
                  type="button"
                >×</button>
              </li>
            ))}
            <li>
              <button className="dv-filter-add" disabled={!canAuthor} onClick={() => updateDraft({ values: [...texts, ''] })} type="button">{tr('Agregar valor', 'Add value')}</button>
            </li>
          </ul>
        )}
        {error && canAuthor && <p className="dv-filter-empty" id="dv-filter-error">{error}</p>}
      </div>
      {(Object.keys(sectionHeadings()) as Scope[]).map((scope) => {
        const scopeId = scopeIds[scope];
        const unavailable = scope !== 'report' && !scopeId;
        const scopedFilters = unavailable ? [] : filtersForScope(model.filters, scope, scopeId);
        return (
          <details className="dv-filter-scope" key={scope} open>
            <summary>{sectionHeadings()[scope]} <span>{scopedFilters.length}</span></summary>
            {unavailable ? (
              <p className="dv-filter-empty">{scope === 'visual' ? tr('Sin visual activo.', 'No active visual.') : tr('Sin página activa.', 'No active page.')}</p>
            ) : (
              <ul className="dv-filter-list">
                {scopedFilters.length === 0 && <li className="dv-filter-empty">{tr('Sin filtros.', 'No filters.')}</li>}
                {scopedFilters.map((filter) => (
                  <li className="dv-filter-row" key={filter.name}>
                    <span className="dv-filter-name" title={filterSummary(filter)}>{filter.name}</span>
                    <button
                      aria-label={tr(`Visibilidad del filtro ${filter.name}`, `Visibility of filter ${filter.name}`)}
                      aria-pressed={!filter.viewer_hidden}
                      className={`dv-filter-toggle${filter.viewer_hidden ? ' is-off' : ''}`}
                      disabled={!canAuthor}
                      onClick={() => toggle(filter, 'viewer_hidden')}
                      title={filter.viewer_hidden ? tr('Oculto para visualizadores', 'Hidden from viewers') : tr('Visible para visualizadores', 'Visible to viewers')}
                      type="button"
                    >{filter.viewer_hidden ? '◌' : '👁'}</button>
                    <button
                      aria-label={tr(`Bloqueo del filtro ${filter.name}`, `Lock of filter ${filter.name}`)}
                      aria-pressed={!!filter.viewer_locked}
                      className={`dv-filter-toggle${filter.viewer_locked ? ' is-locked' : ''}`}
                      disabled={!canAuthor}
                      onClick={() => toggle(filter, 'viewer_locked')}
                      title={filter.viewer_locked ? tr('Bloqueado para visualizadores', 'Locked for viewers') : tr('Editable por visualizadores', 'Editable by viewers')}
                      type="button"
                    >{filter.viewer_locked ? '🔒' : '🔓'}</button>
                    <button
                      aria-label={tr(`Eliminar filtro ${filter.name}`, `Delete filter ${filter.name}`)}
                      className="dv-filter-remove"
                      disabled={!canAuthor}
                      onClick={() => onRemoveFilter(filter.name)}
                      title={tr('Eliminar filtro', 'Delete filter')}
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
            >{tr('Agregar campos de datos…', 'Add data fields…')}</button>
          </details>
        );
      })}
    </div>
  );
};
