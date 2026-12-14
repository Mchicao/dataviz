import React from 'react';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { RenderPlan, RuntimeResults, InterpretedVisual } from '../../runtime/types';
import { RenderPlanInterpreter } from '../../runtime/interpreter';

import type { LoadWindow, VisualProps, VisualWindow } from './types';
import { CardVisual } from './CardVisual';
import type { CartesianVariant } from './CartesianVisual';
import { UnsupportedVisual } from './UnsupportedVisual';
import { SlicerVisual } from './SlicerVisual';
import { TextVisual } from './TextVisual';
import {
  CartesianVisual,
  CircularVisual,
  TableVisual,
  BoxPlotVisual,
  BulletVisual,
  ComboVisual,
  CustomVisual,
  FunnelVisual,
  GanttVisual,
  GaugeVisual,
  HeatmapVisual,
  HistogramVisual,
  MapVisualAdvanced,
  MatrixVisual,
  PackedBubblesVisual,
  ParetoVisual,
  TreemapVisual,
} from './additionalVisuals';

const powerBiDefaultTitles = new Set([
  'treemap', 'lineStackedColumnComboChart', 'lineClusteredColumnComboChart', 'donutChart',
  'filledMap', 'map', 'azureMap', 'shapeMap', 'waterfallChart', 'pivotTable',
]);

function powerBiTitle(visual: InterpretedVisual): string {
  if (!powerBiDefaultTitles.has(visual.title)) {return visual.title;}
  const refs = [...new Set(Object.values(visual.roles).map((role) => role.ref))];
  const measures = refs.filter((ref) => ref.startsWith('measure:'));
  const dimensions = refs.filter((ref) => ref.startsWith('field:'));
  const fields = [...measures.slice(0, 2), ...dimensions.slice(0, measures.length ? 1 : 2)];
  return fields.map((ref) => ref.slice(ref.indexOf(':') + 1)).join(' · ') || visual.title;
}

function cartesian(variant: CartesianVariant): React.FC<VisualProps> {
  const Variant: React.FC<VisualProps> = (props) => <CartesianVisual {...props} variant={variant} />;
  Variant.displayName = `CartesianVisual(${variant})`;
  return Variant;
}

function circular(variant: 'pie' | 'donut'): React.FC<VisualProps> {
  const Variant: React.FC<VisualProps> = (props) => <CircularVisual {...props} variant={variant} />;
  Variant.displayName = `CircularVisual(${variant})`;
  return Variant;
}

const REGISTRY: Record<string, React.FC<VisualProps>> = {
  area: cartesian('area'),
  bar: cartesian('bar'),
  box_plot: BoxPlotVisual,
  bullet: BulletVisual,
  card: CardVisual,
  column: cartesian('column'),
  combo: ComboVisual,
  custom_visual: CustomVisual,
  donut: circular('donut'),
  funnel: FunnelVisual,
  gantt: GanttVisual,
  gauge: GaugeVisual,
  heatmap: HeatmapVisual,
  histogram: HistogramVisual,
  kpi: CardVisual,
  line: cartesian('line'),
  lollipop: cartesian('lollipop'),
  map: MapVisualAdvanced,
  matrix: MatrixVisual,
  packed_bubbles: PackedBubblesVisual,
  pareto: ParetoVisual,
  percent_stacked_bar: cartesian('percent_stacked_bar'),
  percent_stacked_column: cartesian('percent_stacked_column'),
  pie: circular('pie'),
  ribbon: cartesian('ribbon'),
  scatter: cartesian('scatter'),
  slicer: SlicerVisual,
  stacked_area: cartesian('stacked_area'),
  stacked_bar: cartesian('stacked_bar'),
  stacked_column: cartesian('stacked_column'),
  table: TableVisual,
  text_box: TextVisual,
  treemap: TreemapVisual,
  waterfall: cartesian('waterfall'),
};

export function renderVisual(
  visual: InterpretedVisual,
  onFilterChange?: VisualProps['onFilterChange'],
  filterValue?: string,
  onDataSelect?: VisualProps['onDataSelect'],
  selectedMark?: { fieldRef: string; value: string | number },
  paging?: VisualWindow,
): React.ReactElement {
  const Comp = REGISTRY[visual.kind] ?? UnsupportedVisual;
  return <Comp visual={visual} paging={paging} filterValue={filterValue} onFilterChange={onFilterChange} onDataSelect={onDataSelect} selectedFieldRef={selectedMark?.fieldRef} selectedValue={selectedMark?.value} />;
}

export function renderPlan(
  plan: RenderPlan,
  results: RuntimeResults = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  onFilterChange?: VisualProps['onFilterChange'],
  filterValues: Record<string, string> = {},
  onDataSelect?: VisualProps['onDataSelect'],
  dataSelectEnabledFor?: (visual: InterpretedVisual) => boolean,
  selectedMarkFor?: (visual: InterpretedVisual) => { fieldRef: string; value: string | number } | undefined,
  load?: LoadWindow,
  windows?: WeakMap<object, boolean>,
): React.ReactElement[] {
  const interpreter = new RenderPlanInterpreter(results);
  return interpreter.interpret(plan).map((interpreted, index) => {
    const v = plan.metadata?.origin === 'power_bi'
      ? { ...interpreted, title: powerBiTitle(interpreted) } : interpreted;
    const spec = plan.visuals[index];
    const limit = spec.query?.limit;
    const first = results.visuals[v.name];
    if (plan.metadata?.origin === 'power_bi' && v.kind === 'custom_visual' && !v.custom_spec) {
      if (!spec.query || !Object.values(v.roles).some((role) => Array.isArray(role.data))) {
        return <p key={v.name} role="note">{v.title}: visual no disponible.</p>;
      }
      const columns = new Map(Object.values(v.roles).map((role) => [role.ref, role]));
      const title = v.title.startsWith('PowerApps_') ? 'Power Apps' : v.title;
      return <TableVisual key={v.name} visual={{ ...v, roles: Object.fromEntries(columns), title: `${title} · Datos` }} />;
    }
    const paging = load && first && (v.kind === 'table' || v.kind === 'matrix') && spec.query?.offset === 0
      && typeof limit === 'number' && Number.isSafeInteger(limit) && limit > 0
      ? { first, hasMore: windows?.get(first), limit, load, spec } : undefined;
    return renderVisual(
      v,
      onFilterChange,
      filterValues[v.name],
      onDataSelect && (!dataSelectEnabledFor || dataSelectEnabledFor(v)) ? onDataSelect : undefined,
      selectedMarkFor?.(v),
      paging,
    );
  });
}
