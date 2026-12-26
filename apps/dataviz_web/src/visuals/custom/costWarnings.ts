import {
  CUSTOM_QUERY_CELL_BUDGET,
  CUSTOM_RENDER_BUDGET_UNITS,
  estimateStructuralCost,
  isRecord,
  parseCustomVisualSpec,
} from './spec';
import type { CustomCostReport, CustomVisualOpLike, CustomVisualSpec } from './spec';
import { tr } from '../../uiText';

export function costWarnings(cost: CustomCostReport): string[] {
  return [
    !cost.within_render_budget && `${tr('Excede el presupuesto de render', 'Exceeds the render budget')}: ${cost.render_units} / ${CUSTOM_RENDER_BUDGET_UNITS}.`,
    !cost.within_query_budget && `${tr('Excede el presupuesto de celdas de consulta', 'Exceeds the query cell budget')}: ${cost.query_cells} / ${CUSTOM_QUERY_CELL_BUDGET}.`,
    cost.truncated && tr('Los datos se truncaron al límite de puntos declarado.', 'The data was cut to the declared point limit.'),
  ].filter((warning) => warning !== false);
}

export function customVisualOpsCostWarnings(visualOps: readonly CustomVisualOpLike[]): string[] {
  const warnings: string[] = [];
  for (const op of visualOps) {
    if (op.kind === 'remove' || op.payload?.kind !== 'custom_visual') {continue;}
    if (op.payload.custom_spec === undefined || op.payload.custom_spec === null) {continue;}
    let spec: CustomVisualSpec;
    try {
      spec = parseCustomVisualSpec(op.payload.custom_spec);
    } catch {
      continue;
    }
    const label = op.payload.title?.trim() || 'custom_visual';
    const cost = estimateStructuralCost(spec);
    warnings.push(tr(
      `«${label}»: costo estructural de hasta ${cost.render_units} unidades de render (presupuesto ${CUSTOM_RENDER_BUDGET_UNITS}) y ${cost.query_cells} celdas de consulta (presupuesto ${CUSTOM_QUERY_CELL_BUDGET}).`,
      `“${label}”: structural cost of up to ${cost.render_units} render units (budget ${CUSTOM_RENDER_BUDGET_UNITS}) and ${cost.query_cells} query cells (budget ${CUSTOM_QUERY_CELL_BUDGET}).`,
    ), ...costWarnings(cost));
  }
  return warnings;
}

export function compareRemoteCostReport(
  costReport: unknown,
  visualOps: readonly CustomVisualOpLike[],
): string | null {
  if (!isRecord(costReport)) {return null;}
  let renderUnits = 0;
  let queryCells = 0;
  for (const op of visualOps) {
    if (op.kind === 'remove' || op.payload?.kind !== 'custom_visual') {continue;}
    if (op.payload.custom_spec === undefined || op.payload.custom_spec === null) {continue;}
    try {
      const report = estimateStructuralCost(parseCustomVisualSpec(op.payload.custom_spec));
      renderUnits += report.render_units;
      queryCells += report.query_cells;
    } catch {
      continue;
    }
  }
  const totals = isRecord(costReport.totals) ? costReport.totals : {};
  const readNumber = (value: unknown): number | null => (
    typeof value === 'number' && Number.isFinite(value) ? value : null
  );
  const reportedRender = readNumber(costReport.render_units)
    ?? readNumber(totals.estimated_render_units);
  const reportedCells = readNumber(costReport.query_cells)
    ?? readNumber(totals.estimated_query_cells);
  if (reportedRender === renderUnits && reportedCells === queryCells) {return null;}
  return tr(
    `El costo reportado por el modelo (${reportedRender ?? '—'} unidades de render, ${reportedCells ?? '—'} celdas) no coincide con el cálculo local (${renderUnits} unidades, ${queryCells} celdas); se usa el cálculo local.`,
    `The cost reported by the model (${reportedRender ?? '—'} render units, ${reportedCells ?? '—'} cells) does not match the local calculation (${renderUnits} units, ${queryCells} cells); the local calculation is used.`,
  );
}
