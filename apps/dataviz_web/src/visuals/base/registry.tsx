import React from 'react';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { RenderPlan, RuntimeResults, InterpretedVisual } from '../../runtime/types';
import { RenderPlanInterpreter } from '../../runtime/interpreter';

import type { LoadTotals, LoadWindow, SelectedFieldValue, VisualProps, VisualWindow } from './types';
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

interface SelectedMark extends SelectedFieldValue {
  extra?: readonly SelectedFieldValue[];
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
  return [{ ...visual, roles }, onDataSelect && ((_, ref, value, ...rest) => onDataSelect(
    visual,
    ref,
    refs.get(ref)?.get(String(value)) ?? value,
    ...rest,
  ))];
}

function namedMark(visual: InterpretedVisual, named: InterpretedVisual, mark: SelectedMark | undefined): SelectedMark | undefined {
  if (!mark || named === visual) {return mark;}
  const map = (item: SelectedFieldValue): SelectedFieldValue => {
    const entry = Object.entries(visual.roles).find(([, role]) => role.ref === item.fieldRef);
    if (!entry) {return item;}
    const index = columnForRef(entry[1].ref, entry[1].data).findIndex((value) => String(value) === String(item.value));
    const shown = columnForRef(entry[1].ref, named.roles[entry[0]].data)[index];
    return typeof shown === 'string' || typeof shown === 'number' ? { ...item, value: shown } : item;
  };
  return { ...map(mark), ...(mark.extra && { extra: mark.extra.map(map) }) };
}

export function renderVisual(
  visual: InterpretedVisual,
  onFilterChange?: VisualProps['onFilterChange'],
  filterValue?: string,
  onDataSelect?: VisualProps['onDataSelect'],
  selectedMark?: SelectedMark,
  paging?: VisualWindow,
  onParameterChange?: VisualProps['onParameterChange'],
  totalsSource?: VisualProps['totalsSource'],
): React.ReactElement {
  const Chart = REGISTRY[visual.kind] ?? ExtendedVisual;
  const props = {
    visual,
    paging,
    totalsSource,
    filterValue,
    onFilterChange,
    onParameterChange,
    onDataSelect,
    selectedFieldRef: selectedMark?.fieldRef,
    selectedValue: selectedMark?.value,
    selectedFields: selectedMark?.extra,
  };
  const { play, row, value, x_axis } = visual.roles;
  return play || (visual.clustered_measures && (row || (value && x_axis))) ? <ArrangedVisual {...props} chart={Chart} /> : <Chart {...props} />;
}

const ZoneBorder: React.FC<VisualProps> = ({ visual }) => {
  const { color: stroke, width: stroke_width } = visual.look?.border ?? {};
  return (
    <div aria-hidden="true" data-zone-border="true" style={{ inset: 0, pointerEvents: 'none', position: 'absolute' }}>
      <ExtendedVisual visual={{ ...visual, figure: { form: 'rectangle', stroke, stroke_width }, kind: 'shape', title: '' }} />
    </div>
  );
};

export function renderPlan(
  plan: RenderPlan,
  results: RuntimeResults = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  onFilterChange?: VisualProps['onFilterChange'],
  filterValues: Record<string, string> = {},
  onDataSelect?: VisualProps['onDataSelect'],
  dataSelectEnabledFor?: (visual: InterpretedVisual) => boolean,
  selectedMarkFor?: (visual: InterpretedVisual) => SelectedMark | undefined,
  load?: LoadWindow,
  windows?: WeakMap<object, boolean>,
  onParameterChange?: VisualProps['onParameterChange'],
  loadTotals?: LoadTotals,
): React.ReactElement[] {
  const interpreter = new RenderPlanInterpreter(results);
  const draw = (interpreted: InterpretedVisual, spec: RenderPlan['visuals'][number]) => {
    const title = importedVisualTitle(spec, plan.metadata?.origin);
    const v = title && title !== interpreted.title ? { ...interpreted, title } : interpreted;
    const limit = spec.query?.limit;
    const first = results.visuals[v.name];
    if (v.kind !== 'text_box' && v.kind !== 'image' && v.kind !== 'shape' && hasUnavailableVisualData(results, v.name)) {
      return <UnavailableVisualData visual={v} data={first} diagnostics={[plan.metadata?.diagnostics, plan.metadata?.query_issues].flat()} />;
    }
    if (v.kind === 'custom_visual' && !spec.custom_spec) {
      if (plan.metadata?.origin === 'power_bi' && undrawnDecoration(spec)) {return <TextVisual visual={v} />;}
      return <ExtendedVisual visual={v} onDataSelect={!dataSelectEnabledFor || dataSelectEnabledFor(v) ? onDataSelect : undefined} />;
    }
    const paging = load && first && v.kind === 'slicer' && spec.query
      ? { first, hasMore: windows?.get(first) ?? (results.row_limited?.includes(v.name) || undefined), limit: typeof limit === 'number' ? limit : 200, load, spec }
      : load && first && (v.kind === 'table' || v.kind === 'matrix') && spec.query?.offset === 0
      && typeof limit === 'number' && Number.isSafeInteger(limit) && limit > 0
      ? { first, hasMore: windows?.get(first), limit, load, spec } : undefined;
    const source = plan.metadata?.source;
    const isPowerBi = plan.metadata?.origin === 'power_bi'
      || (source !== null && typeof source === 'object' && 'origin' in source && source.origin === 'power_bi');
    if (isPowerBi) {v.clustered_measures = true;}
    const [named, select] = withMonthNames(v, onDataSelect && (!dataSelectEnabledFor || dataSelectEnabledFor(v)) ? onDataSelect : undefined);
    const element = renderVisual(
      first?.slicer_mode === 'range' ? { ...named, selection_mode: 'range' } : named,
      onFilterChange,
      filterValues[v.name],
      select,
      namedMark(v, named, selectedMarkFor?.(v)),
      paging,
      onParameterChange,
      loadTotals && first && v.totals ? { first, load: loadTotals, spec } : undefined,
    );
    const rows = results.row_limited?.includes(v.name) && !paging?.hasMore ? shownRows(first) : 0;
    return rows ? <RowLimitHint rows={rows}>{element}</RowLimitHint> : element;
  };
  const uses = new Map<string, number>();
  return interpreter.interpret(plan).map((interpreted, index) => {
    const { name } = interpreted;
    const use = uses.get(name) ?? 0;
    uses.set(name, use + 1);
    const drawn = draw(interpreted, plan.visuals[index]);
    return (
      <VisualBoundary key={use ? `${name}#${use}` : name}>
        {interpreted.look?.border ? <>{drawn}<ZoneBorder visual={interpreted} /></> : drawn}
      </VisualBoundary>
    );
  });
}
