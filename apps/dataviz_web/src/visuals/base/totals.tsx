import { useEffect, useState } from 'react';
import { decimalNumbers } from '../../runtime/interpreter';
import type { InterpretedVisual, QueryResults, Scalar, VisualSpec } from '../../runtime/types';
import { tr } from '../../uiText';
import { columnForRef } from './data';
import { familyRoles } from './markPrimitives';
import type { TotalsSource } from './types';

const LIMIT = 5000;

interface SelectItem { readonly alias: string; readonly expression: unknown }

type TotalValues = ReadonlyMap<string, Readonly<Record<string, Scalar>>>;

export interface Totals {
  readonly failed?: boolean;
  readonly shown: boolean;
  readonly values?: TotalValues;
}

export const totalKey = (row: readonly Scalar[], column: readonly Scalar[]): string => JSON.stringify(row) + JSON.stringify(column);

function grouped(spec: VisualSpec, refs: readonly string[]) {
  const { group_by, select } = spec.query as { group_by: unknown[]; select: SelectItem[] };
  const groups = new Set(group_by.map((item) => JSON.stringify(item)));
  const isGroup = ({ expression }: SelectItem) => groups.has(JSON.stringify(expression));
  const kept = select.filter((item) => isGroup(item) && refs.some((ref) => ref.slice(ref.indexOf(':') + 1) === item.alias));
  const measures = select.filter((item) => !isGroup(item) && !/^__sort_\d+$/.test(item.alias));
  const names = new Set(measures.map(({ alias }) => alias));
  return {
    measures: Object.values(spec.data_roles ?? {}).filter((ref) => names.has(ref.slice(ref.indexOf(':') + 1))),
    spec: { ...spec, query: { ...spec.query, group_by: kept.map(({ expression }) => expression), limit: LIMIT, offset: undefined, select: [...kept, ...measures], sort_by: [] } },
  };
}

function plannedTotals(visual: InterpretedVisual, spec: VisualSpec) {
  const { columns, rows } = visual.totals ?? { columns: [], rows: [] };
  const [down, across] = [['row', 'rows'], ['column', 'columns']].map((names) => (visual.kind === 'table' ? [] : familyRoles(visual, names).map(({ ref }) => ref)));
  return [...rows, Infinity].flatMap((row) => [...columns, Infinity].map((column) => ({ column, row })))
    .filter(({ column, row }) => row < Infinity || column < Infinity)
    .map(({ column, row }) => {
      const [left, top] = [down.slice(0, row), across.slice(0, column)];
      return { left, top, ...grouped(spec, [...left, ...top]) };
    });
}

function totalValues(planned: ReturnType<typeof plannedTotals>, results: readonly QueryResults[]): TotalValues {
  const values = new Map<string, Record<string, Scalar>>();
  for (const [index, { left, measures, top }] of planned.entries()) {
    const data = results[index];
    const columnOf = (ref: string) => columnForRef(ref, decimalNumbers(data[ref]));
    const [rows, columns] = [left, top].map((refs) => refs.map((ref) => columnForRef(ref, data[ref])));
    const amounts = measures.map((ref) => [ref, columnOf(ref)] as const);
    const count = amounts[0][1].length;
    if (measures.some((ref) => data[ref] === undefined) || data.status) {throw new Error('Incomplete totals');}
    for (let row = 0; row < count; row += 1) {
      values.set(totalKey(rows.map((column) => column[row]), columns.map((column) => column[row])), Object.fromEntries(amounts.map(([ref, column]) => [ref, column[row]])));
    }
  }
  return values;
}

export function useTotals(visual: InterpretedVisual, source?: TotalsSource): Totals {
  const [found, setFound] = useState<{ first: unknown; key: string; values?: TotalValues }>();
  const { totals } = visual;
  const wanted = Boolean(totals && totals.rows.length + totals.columns.length);
  const first = source?.first;
  const key = wanted && source ? JSON.stringify([visual.kind, source.spec.query, source.spec.data_roles, totals]) : '';
  const isKnown = found?.first === first && found?.key === key;
  useEffect(() => {
    if (!wanted || !source) {setFound(undefined); return;}
    if (isKnown) {return;}
    const controller = new AbortController();
    const finish = (values?: TotalValues) => {
      if (!controller.signal.aborted) {setFound({ first, key, values });}
    };
    const calculate = async () => {
      const planned = plannedTotals(visual, source.spec);
      const results = await source.load(planned.map(({ spec }) => spec), controller.signal);
      if (!controller.signal.aborted) {finish(totalValues(planned, results));}
    };
    void calculate().catch(() => finish());
    return () => controller.abort();
  }, [first, key]);
  const failed = totals?.unavailable || (wanted && !source) || Boolean(found && isKnown && !found.values);
  return { failed, shown: wanted && !failed && Boolean(first), values: isKnown ? found?.values : undefined };
}

export const NoTotals = () => (
  <p data-row-note="true" style={{ color: 'var(--dv-axis-text, #56687a)', fontSize: 11, margin: '4px 8px' }}>
    {tr('Sin totales: no se pudieron calcular con exactitud.', 'No totals: they could not be calculated exactly.')}
  </p>
);
