import React from 'react';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { EmptyVisual, isRatioRef, roleColumn, roleLabel, tr, useVisualMeta } from './chartPrimitives';
import { roleFormat } from './data';
import { isMeasure, isNumber } from './markPrimitives';

export type Addition = 'no' | 'unknown' | 'yes';

interface SelectItem { alias?: string; expression?: { distinct?: boolean; kind?: string; name?: string } }

const NOT_ADDITIVE = /\b(?:average|avg|mean|median|distinct|promedio|media|mediana|distintos|distintas)\b/i;

export function addition(visual: InterpretedVisual, ref: string): Addition {
  const known = visual.role_aggregations?.[ref];
  if (known) {return known === 'sum' || known === 'count' ? 'yes' : 'no';}
  const items = visual.query?.select;
  const expression = Array.isArray(items) ? (items as SelectItem[]).find(({ alias }) => ref.endsWith(`:${alias}`))?.expression : undefined;
  if (expression?.kind === 'agg') {return /^(?:sum|count)$/i.test(expression.name ?? '') && !expression.distinct ? 'yes' : 'no';}
  const label = `${ref} ${roleLabel(visual, ref)}`;
  if (roleFormat(visual, ref)?.includes('%') || isRatioRef(label) || NOT_ADDITIVE.test(label)) {return 'no';}
  return Array.isArray(items) ? 'unknown' : 'yes';
}

export interface Grouping {
  readonly area?: boolean;
  readonly keys: readonly (InterpretedRole | undefined)[];
  readonly nested?: boolean;
  readonly values: readonly (InterpretedRole | undefined)[];
}

export interface RowTotals {
  readonly merged: number;
  readonly refused: boolean;
  readonly rows: readonly (readonly number[])[];
  readonly visual: InterpretedVisual;
}

const measuresOf = (values: Grouping['values']): InterpretedRole[] => values.filter((role) => role !== undefined).filter((role) => isMeasure(role) && roleColumn(role).some(isNumber));

export function rowTotals(visual: InterpretedVisual, { keys, values }: Grouping): RowTotals | null {
  const measures = measuresOf(values);
  if (measures.length === 0) {return null;}
  const columns = keys.map((role) => role?.tupleKeys ?? roleColumn(role));
  const count = roleColumn(measures[0]).length;
  const groups = new Map<string, number[]>();
  for (let row = 0; row < count; row += 1) {
    const key = JSON.stringify(columns.map((column) => column[row] ?? null));
    const group = groups.get(key);
    if (group) {group.push(row);} else {groups.set(key, [row]);}
  }
  if (groups.size === count) {return null;}
  const rows = [...groups.values()];
  const combine = (role: InterpretedRole): Scalar[] => {
    const column = roleColumn(role);
    const adds = isMeasure(role) && addition(visual, role.ref) !== 'no';
    return rows.map((group) => {
      const first = column[group[0]] ?? null;
      if (group.length === 1 || group.every((row) => (column[row] ?? null) === first && !adds)) {return first;}
      const numbers = adds ? group.map((row) => column[row]).filter(isNumber) : [];
      return numbers.length > 0 ? numbers.reduce((sum, number) => sum + number, 0) : null;
    });
  };
  return {
    merged: count,
    refused: measures.some(({ ref }) => addition(visual, ref) === 'no'),
    rows,
    visual: { ...visual, roles: Object.fromEntries(Object.entries(visual.roles).map(([name, role]) => {
      const tuples = role.tupleKeys;
      return [name, { ...role, data: combine(role), ...(tuples && { tupleKeys: rows.map(([row]) => tuples[row]) }) }];
    })) },
  };
}

export const NotAddable: React.FC<Pick<VisualProps, 'visual'>> = ({ visual }) => {
  const { ref, sid, title, typeScale } = useVisualMeta(visual);
  return (
    <EmptyVisual className="dv-not-addable" ref={ref} sid={sid} title={title} typeScale={typeScale}
      reason={tr('este valor no se puede sumar y el gráfico une varias filas en cada marca', 'this value cannot be added up, and the chart joins several rows in each mark')} />
  );
};

export const sumNote = (rows: number): string => tr(`Suma de ${rows.toLocaleString('en-US')} filas`, `Sum of ${rows.toLocaleString('en-US')} rows`);

export function RowTotalsChart<P extends VisualProps>({ chart: Chart, chartProps, grouping }: { chart: React.FC<P>; chartProps: P; grouping: Grouping }) {
  const { onDataSelect, visual } = chartProps;
  const totals = rowTotals(visual, grouping);
  const measures = measuresOf(grouping.values);
  if (totals?.refused || (grouping.nested && measures.some((role) => roleColumn(role).length > 1 && addition(visual, role.ref) === 'no' && !roleFormat(visual, role.ref)?.includes('%')))) {return <NotAddable visual={visual} />;}
  const notes: string[] = totals && measures.some(({ ref }) => addition(visual, ref) === 'unknown') ? [sumNote(totals.merged)] : [];
  const [value] = measures;
  if (grouping.area && value) {
    const negative = totals ? roleColumn(value).filter((number) => isNumber(number) && number < 0).length : 0;
    if (negative > 0) {notes.push(tr(`filas negativas restadas en su grupo: ${negative}`, `negative rows subtracted in their group: ${negative}`));}
    const drawn = roleColumn(totals ? Object.values(totals.visual.roles).find(({ ref }) => ref === value.ref) : value);
    const hidden = drawn.filter((number) => isNumber(number) && number < 0).length;
    if (hidden > 0) {notes.push(tr(`sin dibujar por tener total negativo: ${hidden}`, `not drawn, negative total: ${hidden}`));}
  }
  const selectRow: VisualProps['onDataSelect'] = onDataSelect && ((_, ref, chosen, row, ...extra) => {
    const group = row === undefined ? undefined : totals?.rows[row];
    onDataSelect(visual, ref, chosen, group?.length === 1 ? group[0] : undefined, ...extra);
  });
  const chart = <Chart {...chartProps} {...(totals && { onDataSelect: selectRow, visual: totals.visual })} />;
  if (notes.length === 0) {return chart;}
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, minWidth: 0 }}>
      <div style={{ flex: '1 1 0', minHeight: 0, minWidth: 0 }}>{chart}</div>
      <div data-row-note="true" style={{ color: 'var(--dv-axis-text, #56687a)', flex: '0 0 auto', fontSize: 11, lineHeight: '16px', overflow: 'hidden', padding: '0 8px', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={notes.join(' · ')}>{notes.join(' · ')}</div>
    </div>
  );
}

export function withRowTotals<P extends VisualProps>(chart: React.FC<P>, groupingOf: (visual: InterpretedVisual) => Grouping): React.FC<P> {
  return function RowTotalsVisual(props) {
    const grouping = React.useMemo(() => groupingOf(props.visual), [props.visual]);
    return <RowTotalsChart chart={chart} chartProps={props} grouping={grouping} />;
  };
}
