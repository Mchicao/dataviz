import React from 'react';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { RenderPlan, RuntimeResults, InterpretedVisual } from '../../runtime/types';
import { RenderPlanInterpreter } from '../../runtime/interpreter';

import type { LoadWindow, VisualProps, VisualWindow } from './types';
import { CardVisual } from './CardVisual';
import { columnForRef, datePartText, shownRows } from './data';
import { tr } from '../../uiText';
import type { CartesianVariant } from './CartesianVisual';
import { importedVisualTitle, undrawnDecoration } from './title';
import {
  CartesianVisual,
  CircularVisual,
  TableVisual,
  BoxPlotVisual,
  BulletVisual,
  ComboVisual,
  CustomVisual,
  ArrangedVisual,
  ExtendedVisual,
  FunnelVisual,
  GanttVisual,
  GaugeVisual,
  HeatmapVisual,
  HistogramVisual,
  ImageVisual,
  MapVisualAdvanced,
  MatrixVisual,
  PackedBubblesVisual,
  ParetoVisual,
  RowLimitHint,
  SlicerVisual,
  TextVisual,
  TreemapVisual,
  UnavailableVisualData,
} from './additionalVisuals';

export function hasUnavailableVisualData(results: RuntimeResults, name: string): boolean {
  return results.visuals[name]?.status === 'data_unavailable';
}

interface BoundaryProps { readonly children: React.ReactElement }

class VisualBoundary extends React.Component<BoundaryProps, { readonly failed: boolean; readonly shown?: React.ReactElement }> {
  state = { failed: false };

  static getDerivedStateFromError() {return { failed: true };}

  static getDerivedStateFromProps({ children }: BoundaryProps, state: { readonly shown?: React.ReactElement }) {
    return state.shown === children ? null : { failed: false, shown: children };
  }

  render() {
    return this.state.failed
      ? <section className="dv-visual-data-unavailable" role="alert">{tr('No se pudo dibujar este visual.', 'This visual could not be drawn.')}</section>
      : this.props.children;
  }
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
  image: ImageVisual,
  kpi: CardVisual,
  line: cartesian('line'),
  lollipop: cartesian('lollipop'),
  map: MapVisualAdvanced,
  matrix: MatrixVisual,
  packed_bubbles: PackedBubblesVisual,
  pareto: ParetoVisual,
  percent_stacked_area: cartesian('percent_stacked_area'),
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

interface SelectedMark {
  fieldRef: string;
  value: string | number;
}

const NAMES_OWN_DATE_PARTS = new Set(['matrix', 'slicer', 'table']);

function withMonthNames(visual: InterpretedVisual, onDataSelect: VisualProps['onDataSelect']): [InterpretedVisual, VisualProps['onDataSelect']] {
  const months = Object.entries(visual.roles).filter(([, role]) => /^field:.*\(month\)$/i.test(role.ref) && Array.isArray(role.data));
  if (NAMES_OWN_DATE_PARTS.has(visual.kind) || months.length === 0) {return [visual, onDataSelect];}
  const refs = new Map<string, Map<string, number>>();
  const roles = { ...visual.roles };
  for (const [name, role] of months) {
    const numbers = new Map<string, number>();
    const data = columnForRef(role.ref, role.data).map((value) => {
      const text = datePartText(role.ref, value, 'short');
      if (text === undefined || typeof value !== 'number') {return value;}
      numbers.set(text, value);
      return text;
    });
    roles[name] = { ...role, data };
    refs.set(role.ref, numbers);
  }
  return [{ ...visual, roles }, onDataSelect && ((_, ref, value, index) => onDataSelect(visual, ref, refs.get(ref)?.get(String(value)) ?? value, index))];
}

function namedMark(visual: InterpretedVisual, named: InterpretedVisual, mark: SelectedMark | undefined): SelectedMark | undefined {
  const entry = mark && named !== visual && Object.entries(visual.roles).find(([, role]) => role.ref === mark.fieldRef);
  if (!entry) {return mark;}
  const [name, role] = entry;
  const index = columnForRef(role.ref, role.data).findIndex((value) => String(value) === String(mark.value));
  const shown = columnForRef(role.ref, named.roles[name].data)[index];
  return typeof shown === 'string' || typeof shown === 'number' ? { ...mark, value: shown } : mark;
}

export function renderVisual(
  visual: InterpretedVisual,
  onFilterChange?: VisualProps['onFilterChange'],
  filterValue?: string,
  onDataSelect?: VisualProps['onDataSelect'],
  selectedMark?: { fieldRef: string; value: string | number },
  paging?: VisualWindow,
  onParameterChange?: VisualProps['onParameterChange'],
): React.ReactElement {
  const Chart = REGISTRY[visual.kind] ?? ExtendedVisual;
  const props = { visual, paging, filterValue, onFilterChange, onParameterChange, onDataSelect, selectedFieldRef: selectedMark?.fieldRef, selectedValue: selectedMark?.value };
  const { play, row, value, x_axis } = visual.roles;
  return play || (visual.clustered_measures && (row || (value && x_axis))) ? <ArrangedVisual {...props} chart={Chart} /> : <Chart {...props} />;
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
  onParameterChange?: VisualProps['onParameterChange'],
): React.ReactElement[] {
  const interpreter = new RenderPlanInterpreter(results);
  const draw = (interpreted: InterpretedVisual, spec: RenderPlan['visuals'][number]) => {
    const title = importedVisualTitle(spec, plan.metadata?.origin);
    const v = title && title !== interpreted.title ? { ...interpreted, title } : interpreted;
    const limit = spec.query?.limit;
    const first = results.visuals[v.name];
    if (v.kind !== 'text_box' && v.kind !== 'image' && v.kind !== 'shape' && hasUnavailableVisualData(results, v.name)) {
      return <UnavailableVisualData visual={v} data={first} diagnostics={plan.metadata?.diagnostics} />;
    }
    if (v.kind === 'custom_visual' && !spec.custom_spec) {
      if (plan.metadata?.origin === 'power_bi' && undrawnDecoration(spec)) {return <TextVisual visual={v} />;}
      return <ExtendedVisual visual={v} onDataSelect={!dataSelectEnabledFor || dataSelectEnabledFor(v) ? onDataSelect : undefined} />;
    }
    const paging = load && first && (v.kind === 'table' || v.kind === 'matrix') && spec.query?.offset === 0
      && typeof limit === 'number' && Number.isSafeInteger(limit) && limit > 0
      ? { first, hasMore: windows?.get(first), limit, load, spec } : undefined;
    if (plan.metadata?.origin === 'power_bi') {v.clustered_measures = true;}
    const [named, select] = withMonthNames(v, onDataSelect && (!dataSelectEnabledFor || dataSelectEnabledFor(v)) ? onDataSelect : undefined);
    const element = renderVisual(
      named,
      onFilterChange,
      filterValues[v.name],
      select,
      namedMark(v, named, selectedMarkFor?.(v)),
      paging,
      onParameterChange,
    );
    const rows = results.row_limited?.includes(v.name) && !paging?.hasMore ? shownRows(first) : 0;
    return rows ? <RowLimitHint rows={rows}>{element}</RowLimitHint> : element;
  };
  const uses = new Map<string, number>();
  return interpreter.interpret(plan).map((interpreted, index) => {
    const { name } = interpreted;
    const use = uses.get(name) ?? 0;
    uses.set(name, use + 1);
    return <VisualBoundary key={use ? `${name}#${use}` : name}>{draw(interpreted, plan.visuals[index])}</VisualBoundary>;
  });
}
