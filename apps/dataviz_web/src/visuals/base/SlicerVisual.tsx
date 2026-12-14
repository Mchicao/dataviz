import React, { useEffect, useId, useMemo, useState } from 'react';
import type { Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, getRole, scalarForRef } from './data';
import { displayTitle } from './title';

const COMPACT_SELECT_LIMIT = 80;
const SEARCH_SUGGESTION_LIMIT = 50;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const ENCODED_OPTION_PREFIX = 'dv:';

export type SlicerMode = 'select' | 'date' | 'search';

export function slicerOptionId(value: Exclude<Scalar, null>): string {
  if (typeof value === 'string' && value && !value.startsWith(ENCODED_OPTION_PREFIX)) {return value;}
  return `${ENCODED_OPTION_PREFIX}${JSON.stringify(value)}`;
}

export function slicerMode(values: string[]): SlicerMode {
  if (values.length <= COMPACT_SELECT_LIMIT) {return 'select';}
  if (values.every((value) => ISO_DATE.test(value))) {return 'date';}
  return 'search';
}

export const SlicerVisual: React.FC<VisualProps> = ({ visual, filterValue = '', onFilterChange }) => {
  const title = displayTitle(visual.title, visual.name);
  const role = getRole(visual, ['filter_target', 'value']);
  const values = role ? columnForRef(role.ref, role.data) : [];
  const parameterValue = role?.ref.startsWith('parameter:')
    ? scalarForRef(role.ref, role.data)
    : null;
  const effectiveValue = filterValue || (parameterValue === null ? '' : slicerOptionId(parameterValue));
  const operands = useMemo(
    () => new Map(values.flatMap((value) => value === null ? [] : [[slicerOptionId(value), value] as const])),
    [values],
  );
  const options = useMemo(() => {
    const byLabel = new Map<string, string>();
    for (const [id, value] of operands) {
      const label = String(value) || '""';
      let uniqueLabel = label;
      while (byLabel.has(uniqueLabel)) {uniqueLabel = `${uniqueLabel} (${typeof value})`;}
      byLabel.set(uniqueLabel, id);
    }
    return byLabel;
  }, [operands]);
  const labels = useMemo(() => [...options.keys()], [options]);
  const mode = slicerMode(labels);
  const enabled = Boolean(onFilterChange && role?.ref.startsWith('field:'));
  const selectedLabel = labels.find((label) => options.get(label) === effectiveValue) ?? '';
  const [draft, setDraft] = useState(selectedLabel);
  const listId = useId();

  useEffect(() => setDraft(selectedLabel), [selectedLabel]);

  const suggestions = useMemo(() => {
    if (mode !== 'search') {return [];}
    const needle = draft.trim().toLocaleLowerCase();
    return labels
      .filter((value) => !needle || value.toLocaleLowerCase().includes(needle))
      .slice(0, SEARCH_SUGGESTION_LIMIT);
  }, [draft, mode, labels]);
  const dateBounds = useMemo(
    () => mode === 'date' ? [...labels].sort((left, right) => left.localeCompare(right)) : [],
    [mode, labels],
  );

  const commitSearch = () => {
    const value = draft.trim();
    const id = options.get(value);
    if (!value || id !== undefined) {onFilterChange?.(visual, id ?? '', operands.get(id ?? '') ?? null);}
  };

  const unavailableReason = role?.ref.startsWith('field:')
    ? undefined
    : 'Los parámetros requieren un binding de autoría.';

  if (role?.ref.startsWith('field:') && visual.roles.value?.ref.startsWith('parameter:')) {
    const selected = new Set(columnForRef(visual.roles.value.ref, visual.roles.value.data));
    return (
      <fieldset disabled={!enabled} style={{ boxSizing: 'border-box', height: '100%', margin: 0, minWidth: 0, overflow: 'auto' }}>
        <legend>{title}</legend>
        {[...options].map(([label, id]) => (
          <label key={id} style={{ display: 'block' }}>
            <input checked={selected.has(operands.get(id) ?? null)} type="checkbox"
              onChange={() => onFilterChange?.(visual, id, operands.get(id) ?? null)} /> {label}
          </label>
        ))}
      </fieldset>
    );
  }

  if (mode === 'date') {
    return (
      <label className="dv-slicer dv-slicer--date" aria-label={title}>
        <span>{title}</span>
        <input
          aria-label={title}
          disabled={!enabled}
          max={dateBounds.at(-1)}
          min={dateBounds[0]}
          onChange={(event) => onFilterChange?.(visual, event.currentTarget.value, event.currentTarget.value || null)}
          title={unavailableReason}
          type="date"
          value={effectiveValue}
        />
      </label>
    );
  }

  if (mode === 'search') {
    return (
      <label className="dv-slicer dv-slicer--search" aria-label={title}>
        <span>{title}</span>
        <input
          aria-label={`${title}. Buscar entre ${options.size} valores`}
          disabled={!enabled}
          list={listId}
          onBlur={commitSearch}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {commitSearch();}
            if (event.key === 'Escape') {setDraft(selectedLabel);}
          }}
          placeholder={`Buscar entre ${options.size} valores`}
          title={unavailableReason}
          type="search"
          value={draft}
        />
        <datalist id={listId}>
          {suggestions.map((value) => <option key={value} value={value} />)}
        </datalist>
      </label>
    );
  }

  return (
    <label className="dv-slicer" aria-label={title}>
      <span>{title}</span>
      <select
        value={effectiveValue}
        disabled={!enabled}
        onChange={(event) => {
          const id = event.currentTarget.value;
          onFilterChange?.(visual, id, operands.get(id) ?? null);
        }}
        title={unavailableReason}
      >
        <option value="">Todos</option>
        {[...options].map(([label, id]) => (
          <option key={id} value={id}>
            {label}
          </option>
        ))}
      </select>
    </label>
  );
};
