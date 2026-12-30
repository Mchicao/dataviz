import type { InterpretedVisual, ParameterValue, QueryResults, Scalar, VisualSpec } from '../../runtime/types';

export type FilterChoice = Scalar | readonly [number | string, number | string] | { readonly in: readonly Exclude<Scalar, null>[] };

export type LoadWindow = (spec: VisualSpec, offset: number, signal: AbortSignal) => Promise<{ data: QueryResults; hasMore: boolean }>;

export type LoadTotals = (specs: VisualSpec[], signal: AbortSignal) => Promise<QueryResults[]>;

export interface VisualWindow {
  load: LoadWindow;
  spec: VisualSpec;
  limit: number;
  first: QueryResults;
  hasMore?: boolean;
}

export interface TotalsSource {
  readonly first: QueryResults;
  readonly load: LoadTotals;
  readonly spec: VisualSpec;
}

export interface SelectedFieldValue {
  readonly fieldRef: string;
  readonly value: string | number;
}

export interface VisualProps {
  visual: InterpretedVisual;
  paging?: VisualWindow;
  totalsSource?: TotalsSource;
  filterValue?: string;
  onFilterChange?: (visual: InterpretedVisual, optionId: string, value: FilterChoice) => void;
  onParameterChange?: (visual: InterpretedVisual, value: ParameterValue) => void;
  onDataSelect?: (
    visual: InterpretedVisual,
    fieldRef: string,
    value: string | number,
    rowIndex?: number,
    extraFields?: readonly SelectedFieldValue[],
  ) => void;
  selectedFieldRef?: string;
  selectedValue?: string | number;
  selectedFields?: readonly SelectedFieldValue[];
}
