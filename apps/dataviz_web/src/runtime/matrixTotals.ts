import type { InterpretedVisual } from './types';

export function matrixTotals(totals: InterpretedVisual['totals'], rowDepth: number, columnDepth: number): InterpretedVisual['totals'] {
  if (!totals || totals.unavailable) {return totals;}
  const rows = totals.rows.filter((level) => level < rowDepth);
  const columns = totals.columns.filter((level) => level < columnDepth);
  if (!rows.length && !columns.length) {return undefined;}
  return { columns, rows, ...(rows.some(Boolean) && totals.row_position && { row_position: totals.row_position }) };
}
