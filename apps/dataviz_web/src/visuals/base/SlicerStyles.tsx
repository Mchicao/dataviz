import React, { useEffect, useId, useState } from 'react';
import { tr } from '../../uiText';
import './slicer.css';

export interface SlicerItem {
  readonly id: string;
  readonly label: string;
  readonly detail?: string;
}

interface ChoiceProps {
  readonly navigation?: React.ReactNode;
  readonly remote?: boolean;
  readonly children?: React.ReactNode;
  readonly enabled: boolean;
  readonly items: readonly SlicerItem[];
  readonly multi: boolean;
  readonly onChoose: (ids: string[]) => void;
  readonly selected: ReadonlySet<string>;
  readonly title: string;
}

const SEARCH_FROM = 80;
const MOST_SHOWN = 200;
const POPOVER_WIDTH = 240;
const EDGE = 8;

function toggledIds({ items, multi, selected }: ChoiceProps, id: string): string[] {
  if (!multi) {return selected.has(id) && selected.size === 1 ? [] : [id];}
  return items.map((item) => item.id).filter((own) => (own === id) !== selected.has(own));
}

function OptionList(props: ChoiceProps) {
  const { children, enabled, items, multi, onChoose, selected, title } = props;
  const group = useId();
  const [needle, setNeedle] = useState('');
  const [shown, setShown] = useState(MOST_SHOWN);
  const wanted = needle.trim().toLocaleLowerCase();
  const found = items.filter(({ id, label }) => selected.has(id) || !wanted || label.toLocaleLowerCase().includes(wanted));
  const visible = found.length > shown || props.navigation
    ? [...found.filter(({ id }) => selected.has(id)), ...found.filter(({ id }) => !selected.has(id)).slice(0, shown)] : found;
  const type = multi ? 'checkbox' : 'radio';
  const search = props.navigation ? tr('Buscar en esta página', 'Search this page') : `${tr('Buscar entre', 'Search')} ${items.length} ${tr('valores', 'values')}`;
  return (
    <>
      {props.navigation}
      {!props.remote && (needle || items.length > SEARCH_FROM) && (
        <input aria-label={`${title}. ${search}`} className="dv-slicer-search" disabled={!enabled} onChange={(event) => setNeedle(event.currentTarget.value)}
          placeholder={search} type="search" value={needle} />
      )}
      <label className="dv-slicer-option">
        <input checked={selected.size === 0 && !children} disabled={!enabled} name={group} onChange={() => onChoose([])} type={type} />
        <span>{tr('Todos', 'All')}</span>
      </label>
      {visible.map(({ id, label }) => (
        <label className="dv-slicer-option" key={id} title={label}>
          <input checked={selected.has(id)} disabled={!enabled} name={group} onChange={() => onChoose(multi ? toggledIds(props, id) : [id])} type={type} />
          <span>{label}</span>
        </label>
      ))}
      {found.length > visible.length && (
        <button type="button" onClick={() => setShown(shown + MOST_SHOWN)}>{tr('Mostrar más', 'Show more')}</button>
      )}
    </>
  );
}

export function SlicerList(props: ChoiceProps) {
  return (
    <fieldset className="dv-slicer-choices">
      <legend>{props.title}</legend>
      {props.children}
      <OptionList {...props} />
    </fieldset>
  );
}

export function SlicerButtons(props: ChoiceProps) {
  const { children, enabled, items, onChoose, selected, title } = props;
  return (
    <div aria-label={title} className="dv-slicer-choices" role="group">
      <span>{title}</span>
      {props.navigation}
      {children}
      <div className="dv-slicer-buttons">
        <button aria-pressed={selected.size === 0 && !children} disabled={!enabled} onClick={() => onChoose([])} type="button">{tr('Todos', 'All')}</button>
        {items.map(({ detail, id, label }) => (
          <button aria-pressed={selected.has(id)} disabled={!enabled} key={id} onClick={() => onChoose(toggledIds(props, id))} title={label} type="button">{label}{detail && <><br /><strong>{detail}</strong></>}</button>
        ))}
      </div>
    </div>
  );
}

function placeUnder(button: HTMLElement | null, panel: HTMLElement): void {
  if (!button) {return;}
  const { bottom, left, top } = button.getBoundingClientRect();
  const { innerHeight, innerWidth } = window;
  const above = innerHeight - bottom < 160 && top > innerHeight - bottom;
  Object.assign(panel.style, {
    bottom: above ? `${innerHeight - top}px` : 'auto',
    left: `${Math.max(EDGE, Math.min(left, innerWidth - POPOVER_WIDTH - EDGE))}px`,
    maxHeight: `${(above ? top : innerHeight - bottom) - EDGE}px`,
    top: above ? 'auto' : `${bottom}px`,
  });
}

export function SlicerDropdown(props: ChoiceProps) {
  const { children, enabled, items, selected, title } = props;
  const panel = useId();
  const button = React.useRef<HTMLButtonElement>(null);
  const names = items.filter(({ id }) => selected.has(id)).map(({ label }) => label);
  const summary = children ? '…' : names.length === 0 ? tr('Todos', 'All') : names.length < 3 ? names.join(', ') : tr(`${names.length} valores`, `${names.length} values`);
  return (
    <div aria-label={title} className="dv-slicer" role="group">
      <span title={title}>{title}</span>
      {children}
      <button aria-label={`${title}: ${summary}`} className="dv-slicer-open" disabled={!enabled} popoverTarget={panel} ref={button} title={names.length ? names.join(', ') : summary} type="button">
        <span>{summary}</span><span aria-hidden="true">▾</span>
      </button>
      <div className="dv-slicer-popover" id={panel} onBeforeToggle={(event) => {
        if (event.newState === 'open') {placeUnder(button.current, event.currentTarget);}
      }} popover="auto" style={{ width: POPOVER_WIDTH }}>
        <OptionList {...props} />
      </div>
    </div>
  );
}

export function NumberRange({ children, enabled, from, max, min, onChange, title, to }: {
  readonly children?: React.ReactNode;
  readonly enabled: boolean;
  readonly from: string;
  readonly max: number;
  readonly min: number;
  readonly onChange: (range: readonly [number, number] | null) => void;
  readonly title: string;
  readonly to: string;
}) {
  const [draft, setDraft] = useState({ from, to });
  const [unfinished, setUnfinished] = useState(false);
  const group = React.useRef<HTMLDivElement>(null);
  useEffect(() => setDraft({ from, to }), [from, to]);
  const low = draft.from === '' ? min : Number(draft.from);
  const high = draft.to === '' ? max : Number(draft.to);
  const reversed = low > high;
  const hasUnfinished = () => [...group.current?.querySelectorAll('input') ?? []].some((input) => input.validity.badInput);
  const commit = () => {
    const incomplete = hasUnfinished();
    setUnfinished(incomplete);
    if (incomplete || reversed || (draft.from === from && draft.to === to)) {return;}
    onChange(draft.from === '' && draft.to === '' ? null : [low, high]);
  };
  const field = (side: 'from' | 'to', name: string, bound: number) => (
    <input aria-invalid={reversed || unfinished} aria-label={`${title}: ${name}`} disabled={!enabled} onBlur={commit}
      onChange={(event) => {
        setDraft({ ...draft, [side]: event.currentTarget.value });
        setUnfinished(hasUnfinished());
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {commit();}
        if (event.key === 'Escape') {
          setDraft({ from, to });
          setUnfinished(false);
        }
      }} placeholder={String(bound)} step="any" type="number" value={draft[side]} />
  );
  return (
    <div aria-label={title} className="dv-slicer dv-slicer--number" ref={group} role="group">
      <span title={title}>{title}</span>
      {field('from', tr('desde', 'from'), min)}
      {field('to', tr('hasta', 'to'), max)}
      {children}
    </div>
  );
}
