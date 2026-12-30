import React, { useEffect, useId, useMemo, useState } from 'react';
import type { ParameterDomain, ParameterValue, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, datePartText, formatAxisValue, formatScalar, getRole, roleFormat, scalarForRef } from './data';
import { ENCODED_OPTION_PREFIX, encodedOperands, readableSelection, savedSelection, slicerOptionId, slicerValuesId } from './slicerIds';
import { NumberRange, SlicerButtons, SlicerDropdown, SlicerList } from './SlicerStyles';
import { tr } from '../../uiText';
import { displayTitle } from './title';

const COMPACT_SELECT_LIMIT = 80;
const SEARCH_SUGGESTION_LIMIT = 50;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}(?<time>T00:00:00(?:\.0+)?Z?)?$/;
const RANGE_SEPARATOR = '..';
const MIDNIGHT = /(?<=^\d{4}-\d{2}-\d{2})T00:00:00(?:\.0+)?Z?$/;

type SlicerMode = 'select' | 'date' | 'search';

function ClearSaved({ text, note, enabled, onClear }: { text: string; note: string; enabled: boolean; onClear: () => void }) {
  const label = `${tr('Quitar filtro', 'Clear filter')}: ${note}`;
  return (
    <button aria-label={label} disabled={!enabled} onClick={onClear} title={label}
      style={{ flex: '0 1 auto', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} type="button">{text}</button>
  );
}

function slicerRangeId(from: string, to: string): string {
  return `${from}${RANGE_SEPARATOR}${to}`;
}

function slicerMode(values: string[], ranged: boolean): SlicerMode {
  if (ranged && values.length && values.every((value) => ISO_DATE.test(value))) {return 'date';}
  if (values.length <= COMPACT_SELECT_LIMIT) {return 'select';}
  if (values.every((value) => ISO_DATE.test(value))) {return 'date';}
  return 'search';
}

function DateSlicer({ title, labels, ranged, value, note, enabled, onChange }: {
  title: string;
  labels: readonly string[];
  ranged: boolean;
  value: string;
  note: string;
  enabled: boolean;
  onChange: (from: string, to: string) => void;
}) {
  const days = useMemo(() => labels.map((label) => label.slice(0, 10)).sort(), [labels]);
  const min = days[0] ?? '';
  const max = days.at(-1) ?? '';
  const [savedFrom = '', savedTo = savedFrom] = value.split(RANGE_SEPARATOR).map((part) => part.slice(0, 10));
  const [draft, setDraft] = useState({ from: savedFrom, to: savedTo });
  useEffect(() => setDraft({ from: savedFrom, to: savedTo }), [savedFrom, savedTo]);
  const suffix = ISO_DATE.exec(labels[0] ?? '')?.groups?.time ?? '';
  const update = (next: { from: string; to: string }) => {
    setDraft(next);
    if (!next.from && !next.to) {onChange('', ''); return;}
    const from = next.from || min;
    const to = ranged ? next.to || max : from;
    if ((from >= min || from === savedFrom) && (to <= max || to === savedTo) && from <= to) {onChange(`${from}${suffix}`, `${to}${suffix}`);}
  };
  const outside = (day: string) => Boolean(day) && day !== savedFrom && day !== savedTo && (day < min || day > max);
  const reversed = ranged && Boolean(draft.from && draft.to && draft.from > draft.to);
  return (
    <div className="dv-slicer dv-slicer--date" role="group" aria-label={title}>
      <span title={title}>{title}</span>
      <input aria-invalid={reversed || outside(draft.from)} aria-label={ranged ? `${title}: ${tr('desde', 'from')}` : title} disabled={!enabled} max={max} min={min}
        onChange={(event) => update({ ...draft, from: event.currentTarget.value })} type="date" value={draft.from} />
      {ranged && <input aria-invalid={reversed || outside(draft.to)} aria-label={`${title}: ${tr('hasta', 'to')}`} disabled={!enabled} max={max} min={min}
        onChange={(event) => update({ ...draft, to: event.currentTarget.value })} type="date" value={draft.to} />}
      {note && <ClearSaved enabled={enabled} note={note} onClear={() => onChange('', '')} text={`${note} ✕`} />}
    </div>
  );
}

function ParameterControl({ title, current, domain, onChange }: {
  title: string;
  current: Scalar;
  domain: ParameterDomain | undefined;
  onChange?: (value: ParameterValue) => void;
}) {
  const { options, range } = domain ?? {};
  const sample = current ?? range?.min ?? range?.max ?? '';
  const suffix = typeof sample === 'string' ? ISO_DATE.exec(sample)?.groups?.time ?? '' : '';
  const type = typeof sample === 'number' ? 'number' : typeof sample === 'string' && ISO_DATE.test(sample) ? 'date' : 'text';
  const inputValue = (value: Scalar | undefined) => value === null || value === undefined ? undefined
    : type === 'date' ? String(value).slice(0, 10) : String(value);
  const saved = inputValue(current) ?? '';
  const [draft, setDraft] = useState(saved);
  useEffect(() => setDraft(saved), [saved]);
  const hint = onChange ? undefined : tr('Este parámetro es de solo lectura.', 'This parameter is read-only.');
  const commit = (input: HTMLInputElement) => {
    const text = input.value;
    if (!input.validity.valid || (!text && type !== 'text')) {setDraft(saved); return;}
    if (text !== saved) {onChange?.(type === 'number' ? Number(text) : `${text}${suffix}`);}
  };
  let control: React.ReactElement;
  if (options) {
    const choices = new Map(options.map((option) => [slicerOptionId(option.value), option]));
    const selected = current === null ? '' : slicerOptionId(current);
    control = <select disabled={!onChange} onChange={(event) => {
      const choice = choices.get(event.currentTarget.value);
      if (choice) {onChange?.(choice.value);}
    }} title={hint} value={selected}>
      {!choices.has(selected) && <option disabled value={selected}>{current === null ? '' : String(current)}</option>}
      {[...choices].map(([id, { label }]) => <option key={id} value={id}>{label}</option>)}
    </select>;
  } else if (typeof sample === 'boolean') {
    control = <input checked={current === true} disabled={!onChange} onChange={(event) => onChange?.(event.currentTarget.checked)} title={hint} type="checkbox" />;
  } else {
    control = <input disabled={!onChange} max={inputValue(range?.max)} min={inputValue(range?.min)}
      onBlur={(event) => commit(event.currentTarget)} onChange={(event) => setDraft(event.currentTarget.value)}
      onKeyDown={(event) => {
        if (event.key === 'Enter' && event.currentTarget.reportValidity()) {commit(event.currentTarget);}
        if (event.key === 'Escape') {setDraft(saved);}
      }} step={type === 'number' ? inputValue(range?.step) ?? 'any' : undefined} title={hint} type={type} value={draft} />;
  }
  return <label className="dv-slicer" aria-label={title}><span title={title}>{title}</span>{control}</label>;
}

function useSlicerWindow(paging: VisualProps['paging'], ref: string, initial: Scalar[], range: boolean, title: string) {
  const [page, setPage] = useState<{ first: object; values: Scalar[]; offset: number; more: boolean; term: string }>();
  const [search, setSearch] = useState('');
  const [status, setStatus] = useState<'loading' | 'error'>();
  const active = React.useRef<AbortController | null>(null);
  const partial = paging?.hasMore ?? (paging && paging.first.slicer_mode !== 'range' && initial.length === paging.spec.query?.limit);
  const select = paging?.spec.query?.select;
  const expression: { kind?: string; data_type?: string } | undefined = Array.isArray(select) ? select[0]?.expression : undefined;
  const sample = initial.find((value) => value !== null);
  const remote = Boolean(partial && !range && expression?.kind === 'field_ref' && typeof sample === 'string'
    && !/^\d{4}-\d{2}-\d{2}(?:T|$)/.test(sample) && !['decimal', 'number', 'integer'].includes(expression.data_type ?? ''));
  const term = remote ? search.trim() : '';
  const current = page?.first === paging?.first && page?.term === term ? page : undefined;
  const values = current?.values ?? (term ? [] : initial);
  const offset = current?.offset ?? 0;
  const more = current?.more ?? (!term && partial);
  const size = Math.min(paging?.limit ?? 200, initial.length, 200);
  const load = (start: number) => {
    if (!paging) {return;}
    const { first, spec } = paging;
    const controller = new AbortController();
    active.current?.abort();
    active.current = controller;
    setStatus('loading');
    const filters = Array.isArray(spec.query?.filters) ? spec.query.filters : [];
    const request = range ? { ...spec, selection_mode: 'range' as const }
      : { ...spec, query: { ...spec.query, limit: size,
        ...(term && { filters: [...filters, { expression, op: 'contains', values: [term] }] }) } };
    void paging.load(request, start, controller.signal).then(({ data, hasMore }) => {
      if (controller.signal.aborted) {return;}
      const next = columnForRef(ref, data[ref]);
      if (range && data.slicer_mode !== 'range') {setStatus('error'); return;}
      setPage({ first, values: next, offset: start, more: hasMore, term });
      setStatus(undefined);
    }).catch(() => {if (!controller.signal.aborted) {setStatus('error');}});
  };
  const legacy = range && paging && paging.first.slicer_mode !== 'range' && more;
  useEffect(() => {
    setStatus(term ? 'loading' : undefined);
    if (legacy) {load(0);}
    const timer = term ? window.setTimeout(() => load(0), 300) : undefined;
    return () => {window.clearTimeout(timer); active.current?.abort();};
  }, [paging?.first, legacy, term]);
  const busy = status === 'loading';
  const label = tr('Buscar en todos los valores', 'Search all values');
  const navigation = paging && (remote || more || offset > 0) && (
    <div>
      {remote && <input className="dv-slicer-search" aria-label={`${title}. ${label}`} placeholder={label} type="search"
        value={search} onChange={(event) => {
          const next = event.currentTarget.value;
          if (next.trim() !== term) {setPage(undefined);}
          setSearch(next);
        }} />}
      {busy && <span role="status">{tr('Cargando…', 'Loading…')}</span>}
      {term && current && !values.length && <span role="status">{tr('Sin resultados', 'No matches')}</span>}
      {status === 'error' && <span role="alert">{tr('Error al cargar valores', 'Failed to load values')}</span>}
      {offset > 0 && <button disabled={busy} type="button" onClick={() => load(Math.max(0, offset - size))}>{tr('Anteriores', 'Previous')}</button>}
      {more && <button disabled={busy} type="button" onClick={() => load(range ? 0 : offset + values.length)}>
        {range ? tr('Cargar límites', 'Load bounds') : tr('Más valores', 'More values')}
      </button>}
    </div>
  );
  return { values, navigation, remote };
}

export const SlicerVisual: React.FC<VisualProps> = ({ visual, paging, filterValue: storedValue = '', onFilterChange, onParameterChange }) => {
  const filterValue = readableSelection(storedValue);
  const title = displayTitle(visual.title, visual.name);
  const role = getRole(visual, ['filter_target', 'value']);
  const initial = role ? columnForRef(role.ref, role.data) : [];
  const style = visual.slicer_style;
  const declaredMode = visual.selection_mode;
  const range = style === 'range' || declaredMode === 'range' || (!style && !declaredMode && initial.length > COMPACT_SELECT_LIMIT
    && initial.every((value) => value === null || ISO_DATE.test(String(value))));
  const { values, navigation, remote } = useSlicerWindow(role?.ref.startsWith('field:') ? paging : undefined, role?.ref ?? '', initial, range, title);
  const parameterValue = role?.ref.startsWith('parameter:')
    ? scalarForRef(role.ref, role.data)
    : null;
  const saved = savedSelection(filterValue);
  const operands = useMemo(
    () => new Map(values.flatMap((value) => value === null ? [] : [[slicerOptionId(value), value] as const])),
    [values],
  );
  const shown = visual.roles.label;
  const details = shown && new Map(initial.map((value, row) => {
    const amount = columnForRef(shown.ref, shown.data)[row] ?? null;
    return [value, typeof amount === 'number' ? formatAxisValue(amount, roleFormat(visual, shown.ref) ?? '#,##0.##') : formatScalar(amount)];
  }));
  const options = useMemo(() => {
    const byLabel = new Map<string, string>();
    for (const [id, value] of operands) {
      const label = visual.labels?.[String(value)] ?? datePartText(role?.ref ?? '', value) ?? (String(value) || '""');
      let uniqueLabel = label;
      while (byLabel.has(uniqueLabel)) {uniqueLabel = `${uniqueLabel} (${typeof value})`;}
      byLabel.set(uniqueLabel, id);
    }
    return byLabel;
  }, [operands, role?.ref, visual.labels]);
  const labels = useMemo(() => [...options.keys()], [options]);
  const ranged = declaredMode === undefined || declaredMode === 'range';
  const mode = slicerMode(labels, range);
  const enabled = Boolean(onFilterChange && role?.ref.startsWith('field:'));
  const savedRange = mode === 'date' && ranged ? saved?.range : undefined;
  const effectiveValue = saved
    ? savedRange ? slicerRangeId(...savedRange) : ''
    : filterValue || (parameterValue === null ? '' : slicerOptionId(parameterValue));
  const listed = labels.find((label) => options.get(label) === effectiveValue);
  const unlisted = listed || savedRange ? '' : encodedOperands(effectiveValue).map(String)
    .map((value) => visual.labels?.[value] ?? datePartText(role?.ref ?? '', Number(value)) ?? value).join(', ');
  const several = effectiveValue.startsWith(`${ENCODED_OPTION_PREFIX}[`);
  const note = saved && !savedRange ? saved.label : mode === 'date' && several ? unlisted : '';
  const selectedLabel = note || (listed ?? unlisted);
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
  const commitSearch = () => {
    const value = draft.trim();
    const id = options.get(value);
    if (!value || id !== undefined) {onFilterChange?.(visual, id ?? '', operands.get(id ?? '') ?? null);}
  };

  const unavailableReason = role?.ref.startsWith('field:')
    ? undefined
    : tr('Este parámetro es de solo lectura.', 'This parameter is read-only.');

  if (range && navigation) {return navigation;}
  if (role?.ref.startsWith('field:') && visual.roles.value?.ref.startsWith('parameter:')) {
    const selected = new Set(columnForRef(visual.roles.value.ref, visual.roles.value.data));
    return (
      <fieldset className="dv-slicer-list" disabled={!enabled} style={{ boxSizing: 'border-box', margin: 0, maxHeight: '100%', minWidth: 0, overflow: 'auto' }}>
        <legend>{title}</legend>
        {navigation}
        {[...options].map(([label, id]) => (
          <label className="dv-slicer-option" key={id} title={label}>
            <input checked={selected.has(operands.get(id) ?? null)} type="checkbox"
              onChange={() => onFilterChange?.(visual, id, operands.get(id) ?? null)} />
            <span>{label}</span>
          </label>
        ))}
      </fieldset>
    );
  }

  if (role?.ref.startsWith('parameter:') && !Array.isArray(role.data)) {
    const labelled = visual.labels && Object.entries(visual.labels).map(([value, label]) => (
      { label, value: typeof parameterValue === 'number' ? Number(value) : value }));
    return <ParameterControl current={parameterValue} domain={visual.parameter_domain ?? (labelled && { options: labelled })}
      onChange={onParameterChange && ((value) => onParameterChange(visual, value))} title={title} />;
  }

  const numbers = range ? [...operands.values()].flatMap((value) =>
    typeof value === 'number' || (typeof value === 'string' && value.trim() && Number.isFinite(Number(value))) ? [Number(value)] : []) : [];
  const kept = note || (several ? unlisted : '');
  const cleared = kept && <ClearSaved enabled={enabled} note={kept} onClear={() => onFilterChange?.(visual, '', null)} text={`${kept} ✕`} />;
  if (numbers.length > 0 && numbers.length === operands.size) {
    const bounds = saved ? saved.range : effectiveValue.includes(RANGE_SEPARATOR) ? effectiveValue.split(RANGE_SEPARATOR) : undefined;
    const [only] = bounds ? [] : encodedOperands(effectiveValue);
    const [from = '', to = ''] = bounds ?? (typeof only === 'number' && !several ? [String(only), String(only)] : []);
    return (
      <NumberRange enabled={enabled} from={from} max={numbers.reduce((most, value) => Math.max(most, value))} min={numbers.reduce((least, value) => Math.min(least, value))}
        onChange={(range) => onFilterChange?.(visual, range ? slicerRangeId(String(range[0]), String(range[1])) : '', range)} title={title} to={to}>
        {!bounds && cleared}
      </NumberRange>
    );
  }
  if (navigation || style === 'list' || style === 'buttons' || (style === 'dropdown' && declaredMode === 'multi')) {
    const chosen = saved ? [] : encodedOperands(effectiveValue);
    const known = new Map([...operands, ...chosen.map((value) => [slicerOptionId(value), value] as const)]);
    const labelOf = new Map([...options].map(([label, id]) => [id, label]));
    const Choices = style === 'list' ? SlicerList : style === 'buttons' ? SlicerButtons : SlicerDropdown;
    return (
      <Choices navigation={navigation} remote={remote} enabled={enabled} multi={declaredMode === 'multi'} selected={new Set(chosen.map(slicerOptionId))} title={title}
        items={[...known].map(([id, value]) => ({ detail: details?.get(value), id, label: (labelOf.get(id) ?? visual.labels?.[String(value)] ?? String(value)).replace(MIDNIGHT, '') }))}
        onChoose={(ids) => {
          const values = ids.flatMap((id) => known.get(id) ?? []);
          if (values.length > 1) {onFilterChange?.(visual, slicerValuesId(values), { in: values });}
          else {onFilterChange?.(visual, ids[0] ?? '', values[0] ?? null);}
        }}>
        {saved && cleared}
      </Choices>
    );
  }

  if (mode === 'date') {
    return (
      <DateSlicer enabled={enabled} labels={labels} note={note} ranged={ranged} title={title} value={several ? '' : effectiveValue}
        onChange={(from, to) => {
          if (ranged) {onFilterChange?.(visual, from ? slicerRangeId(from, to) : '', from ? [from, to] : null);}
          else if (!from || options.has(from)) {onFilterChange?.(visual, from, from || null);}
        }} />
    );
  }

  if (mode === 'search') {
    return (
      <div className="dv-slicer dv-slicer--search" role="group" aria-label={title}>
        <span title={title}>{title}</span>
        <input
          aria-label={`${title}. ${tr('Buscar entre', 'Search')} ${options.size} ${tr('valores', 'values')}`}
          disabled={!enabled}
          list={listId}
          onBlur={commitSearch}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {commitSearch();}
            if (event.key === 'Escape') {setDraft(selectedLabel);}
          }}
          placeholder={`${tr('Buscar entre', 'Search')} ${options.size} ${tr('valores', 'values')}`}
          title={unavailableReason}
          type="search"
          value={draft}
        />
        <datalist id={listId}>
          {suggestions.map((value) => <option key={value} value={value} />)}
        </datalist>
        {note && <ClearSaved enabled={enabled} note={note} onClear={() => onFilterChange?.(visual, '', null)} text="✕" />}
      </div>
    );
  }

  return (
    <label className="dv-slicer" aria-label={title}>
      <span title={title}>{title}</span>
      <select
        value={note ? filterValue : effectiveValue}
        disabled={!enabled}
        onChange={(event) => {
          const id = event.currentTarget.value;
          onFilterChange?.(visual, id, operands.get(id) ?? null);
        }}
        title={unavailableReason}
      >
        <option value="">{tr('Todos', 'All')}</option>
        {selectedLabel && !listed && <option value={note ? filterValue : effectiveValue}>{selectedLabel}</option>}
        {[...options].map(([label, id]) => (
          <option key={id} value={id}>
            {label}
          </option>
        ))}
      </select>
    </label>
  );
};
