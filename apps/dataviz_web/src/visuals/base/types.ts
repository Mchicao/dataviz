import type { InterpretedVisual, QueryResults, Scalar, VisualSpec } from '../../runtime/types';

export type LoadWindow = (spec: VisualSpec, offset: number, signal: AbortSignal) => Promise<{ data: QueryResults; hasMore: boolean }>;

export interface VisualWindow {
  load: LoadWindow;
  spec: VisualSpec;
  limit: number;
  first: QueryResults;
  hasMore?: boolean;
}

export interface VisualProps {
  visual: InterpretedVisual;
  paging?: VisualWindow;
  filterValue?: string;
  onFilterChange?: (visual: InterpretedVisual, optionId: string, value: Scalar) => void;
  onDataSelect?: (visual: InterpretedVisual, fieldRef: string, value: string | number, rowIndex?: number) => void;
  selectedFieldRef?: string;
  selectedValue?: string | number;
}
