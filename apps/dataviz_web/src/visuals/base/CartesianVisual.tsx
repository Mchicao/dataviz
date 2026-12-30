import React from 'react';
import type { AxisRangeLook, InterpretedRole, InterpretedVisual, Scalar, VisualLook } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, formatScalar, roleFormat } from './data';
import { planAxisDensity, truncateLabel } from './axisDensity';
import type { AxisDensityPlan } from './axisDensity';
import { ForecastLayer, ForecastLegend, forecastExtent, isEstimate, isForecastRole } from './ForecastLayer';
import type { ForecastBounds } from './ForecastLayer';
import { MeasureColorLegend, measureColor, measureColorText, pointColorRole, pointFill } from './measureColor';
import type { MeasureColor } from './measureColor';
import { MEASURE_NAMES_REF, clusterMeasures, fieldPanels, highlightedMeasures, measurePanels, measuresOn, scatterMeasures } from './measurePanels';
import type { HighlightedMeasure } from './measurePanels';
import { PERIOD_REF, axisLevels } from './axisLevels';
import { NotAddable, RowTotalsChart, addition, rowTotals, sumNote } from './RowTotals';
import type { Grouping } from './RowTotals';
import { dateRanks, lineRoles } from './lineRoles';
import { SmallMultiples } from './SmallMultiples';
import { activeSelectedFields, inkOn, isBlank, textOf } from './markPrimitives';
import { planLegend, renderSeriesLegend } from './seriesLegend';
import type { LegendPlan } from './seriesLegend';
import { ReferenceLines, linesOn, ownLines, settledLines } from './referenceLines';
import type { DrawnLine } from './referenceLines';
import { axisRangeFor, axisTitle, hasFixedRange, mirrored, paintOf, stepped, withinAxis } from './visualLook';
import type { Paint } from './visualLook';
import { breakdownSteps } from './waterfallSteps';
import type { Step } from './waterfallSteps';
import { displayTitle, labelOf } from './title';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  FALLBACK_PLOT,
  GRID_COLOR,
  axisScale,
  compactCategoryLabel,
  compactCategoryLabels,
  dateOrder,
  dateValue,
  roleLabel,
  formatAxis,
  formatDetail,
  isRatioRef,
  maxOf,
  minOf,
  niceMax,
  numericOf,
  roleByNames,
  roleColumn,
  selectAttrs,
  seriesColor,
  tr,
  uiLang,
  useVisualMeta,
  withoutMidnight,
} from './chartPrimitives';

const variantName = (variant: CartesianVariant): string => ({
  area: tr('área', 'area'), bar: tr('barras', 'bars'), column: tr('columnas', 'columns'), line: tr('líneas', 'line'), scatter: tr('dispersión', 'scatter'),
  lollipop: tr('puntos con línea', 'lollipop'), percent_stacked_bar: tr('barras al 100 %', '100% bars'), percent_stacked_column: tr('columnas al 100 %', '100% columns'), ribbon: tr('cintas', 'ribbon'),
  percent_stacked_area: tr('área al 100 %', '100% area'), stacked_area: tr('área apilada', 'stacked area'), stacked_bar: tr('barras apiladas', 'stacked bars'), stacked_column: tr('columnas apiladas', 'stacked columns'), waterfall: tr('cascada', 'waterfall'),
})[variant];

export type CartesianVariant =
  | 'bar'
  | 'stacked_bar'
  | 'percent_stacked_bar'
  | 'column'
  | 'stacked_column'
  | 'percent_stacked_column'
  | 'line'
  | 'area'
  | 'stacked_area'
  | 'percent_stacked_area'
  | 'scatter'
  | 'lollipop'
  | 'waterfall'
  | 'ribbon';

export interface CartesianVisualProps extends VisualProps {
  variant: CartesianVariant;
}

interface Point {
  x: Scalar;
  y: Scalar;
  series: Scalar;
  label: Scalar;
  i: number;
  filled?: boolean;
  gapBefore?: boolean;
  format?: string | null;
  keepsOrder?: boolean;
  muted?: boolean;
  selected?: boolean;
  step?: Step;
}

interface DensityResult {
  points: Point[];
  mode: 'none' | 'sampled' | 'sampled_top_series';
  sourceCount: number;
  visibleSeries: number;
}

const TEMPORAL_DENSITY_LIMIT = 5000;
const SERIES_REDUCTION_THRESHOLD = 8;
const RETAINED_SERIES_COUNT = 5;
const MUTED_OPACITY = 0.3;
const inkOnSeries = (index: number): string => (index % 6 === 3 || index % 6 === 5 || index % 6 === 1 ? '#172536' : '#ffffff');
const inkOver = (paint: Paint, index: number, series: Scalar, category: Scalar): string => {
  const fill = paint(index, series, category);
  return fill === seriesColor(index) ? inkOnSeries(index) : inkOn(fill);
};

const numericY = (p: Point): number => numericOf(p.y);
const valueText = (point: Point, text: string): string => (point.filled ? tr('sin valor', 'missing') : text);
const formatOf = (point: Point, shared: string | null | undefined) => (point.format === undefined ? shared : point.format);

const NULL_CATEGORY_KEY = '\u0000';
const categoryKey = (x: Scalar): string => (x === null ? NULL_CATEGORY_KEY : String(x));
const categoryText = (x: Scalar): string => (x === null || x === NULL_CATEGORY_KEY ? tr('(En blanco)', '(Blank)') : withoutMidnight(String(x)));
const barCategoryText = (x: Scalar): string => (x === '' ? 'Total' : categoryText(x));

const stepName = (p: Point): string => [p.series === null ? '' : String(p.series), p.x === '' ? '' : categoryText(p.x)].filter(Boolean).join(' · ');

const unbroken = (points: readonly Point[]): Point[][] => {
  const runs: Point[][] = [[]];
  for (const point of points) {
    if (point.y === null || point.gapBefore) {runs.push([]);}
    if (point.y !== null) {runs[runs.length - 1].push(point);}
  }
  return runs.filter((run) => run.length > 0);
};

const seriesKey = (p: Point): string => String(p.series ?? '');

function groupPoints(pts: Point[]): Map<string, Map<string, Point[]>> {
  const groups = new Map<string, Map<string, Point[]>>();
  for (const point of pts) {
    const category = categoryKey(point.x);
    let bySeries = groups.get(category);
    if (!bySeries) {
      bySeries = new Map();
      groups.set(category, bySeries);
    }
    const bucket = bySeries.get(seriesKey(point));
    if (bucket) {bucket.push(point);}
    else {bySeries.set(seriesKey(point), [point]);}
  }
  return groups;
}

function categoryTotals(pts: Point[]): Map<string, number> {
  const totals = new Map<string, number>();
  for (const point of pts) {
    const category = categoryKey(point.x);
    totals.set(category, (totals.get(category) ?? 0) + numericY(point));
  }
  return totals;
}

function categoryCenters(pts: Point[], xAt: (index: number) => number): Map<string, number> {
  const sums = new Map<string, { count: number; total: number }>();
  pts.forEach((point, index) => {
    const category = categoryKey(point.x);
    const entry = sums.get(category);
    if (entry) {
      entry.total += xAt(index);
      entry.count += 1;
    } else {
      sums.set(category, { count: 1, total: xAt(index) });
    }
  });
  return new Map([...sums].map(([category, { count, total }]) => [category, total / count]));
}

function seriesIndexer(seriesNames: string[]): (name: string) => number {
  const indexes = new Map(seriesNames.map((name, index) => [name, index]));
  return (name) => indexes.get(name) ?? 0;
}

const orderedNames = (pts: Point[]): string[] => {
  const names = [...new Set(pts.map((p) => String(p.series ?? '')).filter((n) => n.trim().length > 0))];
  return pts[0]?.keepsOrder ? names : names.sort();
};

const seriesAndCategories = (pts: Point[]) => ({
  categories: [...new Set(pts.map((p) => categoryKey(p.x)).filter(Boolean))],
  seriesNames: orderedNames(pts),
});

const renderYTicks = (
  ticks: number[],
  left: number,
  rightEdge: number,
  yAt: (v: number) => number,
  labelOf: (t: number) => string,
  fontSize: number,
  solidAt?: (t: number) => boolean,
) => ticks.map((tick, index) => {
  const y = yAt(tick);
  const every = ticks.length > 1 ? Math.max(1, Math.ceil((fontSize + 1) / Math.max(1, Math.abs(yAt(ticks[1]) - yAt(ticks[0]))))) : 1;
  return (
    <g key={tick}>
      <line x1={left} y1={y} x2={rightEdge} y2={y} stroke={GRID_COLOR} strokeDasharray={solidAt?.(tick) ? undefined : '3 3'} />
      {index % every === 0 && <text x={left - 6} y={y + 3.5} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSize}>
        {labelOf(tick)}
      </text>}
    </g>
  );
});

const WITHOUT_LINES = new Set<CartesianVariant>(['percent_stacked_area', 'percent_stacked_bar', 'percent_stacked_column', 'ribbon', 'waterfall']);
type LinedAxes = NonNullable<VisualLook['axes']> & { readonly lines?: readonly DrawnLine[]; readonly fillAt?: ReturnType<typeof pointFill> };

const GROUPS_TWO_NAMES = new Set<CartesianVariant>(['bar', 'column']);

export const CartesianVisual: React.FC<CartesianVisualProps> = (received) => {
  const { variant, onDataSelect } = received;
  const visual = React.useMemo(() => settledLines(received.visual, !received.visual.roles.row), [received.visual]);
  const props = { ...received, visual };
  const levels = axisLevels(visual, GROUPS_TWO_NAMES.has(variant), variant === 'line' || variant === 'area');
  if (levels) {
    const selectPeriod: CartesianVisualProps['onDataSelect'] = onDataSelect && levels.select && ((_periods, ref, value, row = 0) => {
      const selection = levels.select?.(ref, value, row);
      if (selection) {onDataSelect(visual, ...selection);}
    });
    return <CartesianVisual {...props} onDataSelect={selectPeriod} visual={levels.visual} />;
  }
  const toOriginal: CartesianVisualProps['onDataSelect'] = onDataSelect && ((_, ...selection) => onDataSelect(visual, ...selection));
  const byField = fieldPanels(visual, variant, (role) => dateRanks(role.ref, roleColumn(role)) !== null);
  if (byField) {return <SmallMultiples {...props} chart={variant === 'area' ? AreaPanel : LinePanel} onDataSelect={toOriginal} visual={byField} />;}
  if (variant === 'scatter' && visual.roles.row?.ref.startsWith('field:')) {return <SmallMultiples {...props} chart={ScatterPanel} />;}
  const scatter = scatterMeasures(visual, variant);
  if (scatter?.panels.length === 1) {
    const rows = roleColumn(measuresOn(visual, 'x_axis')[0][1]).length;
    return <CartesianChart {...props} onDataSelect={toOriginal && ((_, ref, value, row = 0) => toOriginal(visual, ref, value, row % rows))} visual={ownLines(scatter.panels[0])} />;
  }
  if (scatter) {
    return (
      <section aria-label={displayTitle(visual.title, visual.name)} style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
        <h3 style={{ fontSize: 14, margin: 0, padding: '8px 8px 0' }}>{displayTitle(visual.title, visual.name)}</h3>
        <div data-measure-panels={scatter.panels.length} style={{ display: 'grid', flex: 1, gridAutoRows: 'minmax(0, 1fr)', gridTemplateColumns: `repeat(${scatter.across}, minmax(0, 1fr))`, minHeight: 0 }}>
          {scatter.panels.map((panel) => <div key={panel.name} style={{ minHeight: 0, minWidth: 0 }}><CartesianChart {...props} onDataSelect={toOriginal} visual={ownLines(panel)} /></div>)}
        </div>
      </section>
    );
  }
  const lines = lineRoles(visual, variant);
  if (lines) {
    const selectPoint: CartesianVisualProps['onDataSelect'] = onDataSelect && ((_lined, ref, value, row = 0) => {
      const selection = lines.select(ref, value, row);
      if (selection) {onDataSelect(visual, ...selection);}
    });
    return <CartesianChart {...props} namesLines={Boolean(lines.visual.roles.series)} onDataSelect={selectPoint} visual={lines.visual} />;
  }
  const cluster = clusterMeasures(visual, variant);
  if (cluster) {
    const selectRow: CartesianVisualProps['onDataSelect'] = onDataSelect && ((_folded, ref, value, row) => onDataSelect(visual, ref, value, row === undefined ? row : row % cluster.rows));
    return <CartesianChart {...props} formats={cluster.formats} onDataSelect={selectRow} visual={cluster.visual} />;
  }
  const split = measurePanels(visual, variant);
  if (!split) {return <CartesianChart {...props} />;}
  return (
    <section aria-label={displayTitle(visual.title, visual.name)} style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
      <h3 style={{ fontSize: 14, margin: 0, padding: '8px 8px 0' }}>{displayTitle(visual.title, visual.name)}</h3>
      <div data-measure-panels={split.panels.length} style={{ display: 'flex', flex: 1, flexDirection: split.horizontal ? 'row' : 'column', minHeight: 0 }}>
        {split.panels.map((panel) => {
          const own = ownLines(panel);
          const grouped = clusterMeasures(own, variant);
          const selectRow: CartesianVisualProps['onDataSelect'] = grouped && toOriginal
            ? (_, ref, value, row) => toOriginal(visual, ref, value, row === undefined ? row : row % grouped.rows)
            : toOriginal;
          return (
            <div key={panel.name} style={{ flex: 1, minHeight: 0, minWidth: 0 }}>
              <CartesianChart {...props} formats={grouped?.formats} onDataSelect={selectRow} visual={grouped?.visual ?? own} />
            </div>
          );
        })}
      </div>
    </section>
  );
};

const LinePanel: React.FC<VisualProps> = (props) => <CartesianVisual {...props} variant="line" />;
const ScatterPanel: React.FC<VisualProps> = (props) => <CartesianVisual {...props} variant="scatter" />;
const AreaPanel: React.FC<VisualProps> = (props) => <CartesianVisual {...props} variant="area" />;

const UNSTACKED: Partial<Record<CartesianVariant, CartesianVariant>> = {
  percent_stacked_area: 'area', ribbon: 'column', stacked_area: 'area', stacked_column: 'column',
};

function cartesianRoles(visual: InterpretedVisual, variant: CartesianVariant) {
  const { roles } = visual;
  const exactRole = (names: readonly string[]) => roleByNames(roles, names);
  const measureRole = (names: readonly string[]) => roleByNames(roles, names, 'measure:');
  const fieldRole = (names: readonly string[]) => roleByNames(roles, names, 'field:');

  const measures = Object.entries(roles)
    .filter(([, role]) => role.ref.startsWith('measure:'))
    .map(([name, role]) => ({ family: name.replace(/_\d+$/, ''), role }));
  const familyMeasure = (family: string) => measureRole([family]) ?? measures.find((entry) => entry.family === family)?.role;
  const horizontal = (variant === 'bar' || variant === 'stacked_bar' || variant === 'percent_stacked_bar')
    && !familyMeasure('y_axis');
  const labelRole = exactRole(['label']);
  const otherMeasures = measures.filter(({ family }) => family !== 'label' && family !== 'color').map(({ role }) => role);
  const valRole = measureRole(['value', 'y'])
    ?? familyMeasure(horizontal ? 'x_axis' : 'y_axis')
    ?? otherMeasures.find((role) => roleColumn(role).some((value) => numericOf(value) !== 0))
    ?? otherMeasures[0]
    ?? familyMeasure('label')
    ?? fieldRole(['value', horizontal ? 'x_axis' : 'y_axis'])
    ?? labelRole;
  const crossAxis = horizontal ? 'x_axis' : 'y_axis';
  const seriesRole = fieldRole([
    'series', 'color', 'x_axis_2', 'y_axis_2',
    ...(fieldRole(['category', horizontal ? 'y_axis' : 'x_axis']) && roles[crossAxis] !== valRole ? [crossAxis] : []),
    ...(fieldRole(['category', horizontal ? 'y_axis' : 'x_axis']) ? ['row'] : []),
  ]);
  const categoryCandidates = horizontal
    ? [exactRole(['category']), exactRole(['y_axis']), exactRole(['y_axis_2'])]
    : [exactRole(['category']), exactRole(['x_axis']), exactRole(['x_axis_2'])];
  const fieldRoles = Object.values(roles).filter(
    (role) => role !== valRole && role !== seriesRole && role.ref.startsWith('field:'),
  );
  const allCatCandidates = [...categoryCandidates, ...fieldRoles];
  const catRole = allCatCandidates.find(hasDisplayValues) ?? allCatCandidates.find(Boolean);
  return { catRole, exactRole, familyMeasure, fieldRole, horizontal, labelRole, seriesRole, valRole };
}

const AXIS_FAMILY = /^(?:category|column|row|x_axis|y_axis)(?:_\d+)?$/;
const SPLIT_FAMILY = /^(?:category|color|column|detail|row|series|x_axis|y_axis)(?:_\d+)?$/;
const EACH_ROW = new Set<CartesianVariant>(['bar', 'column', 'lollipop']);
const MAX_JOINED_LINES = 60;

const hiddenFields = (visual: InterpretedVisual, family: RegExp, shown: readonly (InterpretedRole | undefined)[]): InterpretedRole[] => {
  const refs = new Set(shown.map((role) => role?.ref));
  return Object.entries(visual.roles).flatMap(([name, role]) => {
    if (!family.test(name) || !role.ref.startsWith('field:') || refs.has(role.ref)) {return [];}
    refs.add(role.ref);
    return [role];
  });
};

function cartesianGrouping(visual: InterpretedVisual, variant: CartesianVariant): Grouping {
  const { catRole, seriesRole, valRole } = cartesianRoles(visual, variant);
  const keepsRows = variant === 'scatter' || !catRole || !valRole || isForecastRole(seriesRole)
    || (EACH_ROW.has(variant) && (addition(visual, valRole.ref) === 'no' || hiddenFields(visual, AXIS_FAMILY, [catRole, seriesRole]).length > 0));
  return { keys: [catRole, seriesRole], values: keepsRows ? [] : [valRole] };
}

function separateLines(visual: InterpretedVisual, variant: CartesianVariant): InterpretedVisual {
  if (variant !== 'line' && variant !== 'area') {return visual;}
  const { catRole, seriesRole } = cartesianRoles(visual, variant);
  const hidden = hiddenFields(visual, SPLIT_FAMILY, [catRole, seriesRole]);
  if (hidden.length === 0 || !rowTotals(visual, cartesianGrouping(visual, variant))) {return visual;}
  const columns = [...(seriesRole ? [seriesRole] : []), ...hidden].map(roleColumn);
  const data = columns[0].map((_, row) => columns.map((column) => textOf(column[row])).join(' · '));
  if (new Set(data).size > MAX_JOINED_LINES) {return visual;}
  return { ...visual, roles: { ...visual.roles, series: { data, ref: columns.length === 1 ? hidden[0].ref : LINE_REF } } };
}

const LINE_REF = 'field:__line';

const CartesianChart: React.FC<CartesianChartProps> = (props) => {
  const { onDataSelect, variant, visual } = props;
  const [lines, grouping] = React.useMemo(() => {
    const separated = separateLines(visual, variant);
    return [separated, cartesianGrouping(separated, variant)] as const;
  }, [variant, visual]);
  const select: VisualProps['onDataSelect'] = lines === visual ? onDataSelect : onDataSelect && ((_, ref, value, row) => onDataSelect(visual, ref, value, row));
  return <RowTotalsChart chart={CartesianPlot} chartProps={{ ...props, onDataSelect: select, visual: lines }} grouping={grouping} />;
};

type CartesianChartProps = CartesianVisualProps & { readonly formats?: Record<string, string | null>; readonly namesLines?: boolean };

const CartesianPlot: React.FC<CartesianChartProps> = ({ visual, formats, namesLines, variant: requested, onDataSelect, selectedFieldRef, selectedFields, selectedValue }) => {
  const { ref, width, height, typeScale: measuredScale, sid, title } = useVisualMeta(visual);
  const typeScale = width >= 260 && height >= 180 ? Math.max(1.1, measuredScale) : measuredScale;
  const { catRole, exactRole, familyMeasure, fieldRole, horizontal, labelRole, seriesRole, valRole } = cartesianRoles(visual, requested);
  const { roles } = visual;

  const properties = visual.properties ?? {};
  const showDataLabels = properties.show_data_labels !== false;
  const { look } = visual;
  const paint = paintOf(look);
  const showCategoryLabels = properties.show_category_labels !== false && look?.axes?.category?.show !== false;

  const variant = roleColumn(seriesRole).some((value) => String(value ?? '').trim() !== '') ? requested : UNSTACKED[requested] ?? requested;
  const lines = WITHOUT_LINES.has(variant) ? [] : linesOn(visual, 'value');
  const range = lines.length > 0 ? [...visual.value_range ?? [], ...lines.map(({ value }) => value)] : visual.value_range;
  const inDateOrder = (items: Point[]) => {
    if (variant !== 'line' && variant !== 'area' && variant !== 'stacked_area' && variant !== 'percent_stacked_area') {return items;}
    return visual.clustered_measures && items.every(({ x }) => x === null || typeof x === 'number')
      ? [...items].sort((left, right) => Number(left.x === null) - Number(right.x === null) || Number(left.x) - Number(right.x))
      : dateOrder(items.map((point) => point.x)).map((index) => items[index]);
  };
  const split = roleColumn(seriesRole);
  const namesBlank = seriesRole?.ref.startsWith('field:') && !isForecastRole(seriesRole) && split.some((value) => !isBlank(value));
  const valueRange = axisRangeFor(visual, valRole);
  const isPadding = (point: Point) => namesBlank && isBlank(point.series) && point.y === null;
  const built = buildPoints(roleColumn(catRole), roleColumn(valRole), split, roleColumn(labelRole), seriesRole?.ref === MEASURE_NAMES_REF);
  const missing = valueRange?.missing === 'count' ? built.filter((point) => point.y === null && !isPadding(point)).length : 0;
  const rawPoints = inDateOrder(built.map((point) => {
    const filled = valueRange?.missing === 'zero' && point.y === null && !isPadding(point);
    return {
      ...point,
      filled,
      format: formats?.[String(point.series)],
      series: namesBlank && isBlank(point.series) && !isPadding(point) ? textOf(null) : point.series,
      y: filled ? 0 : point.y,
    };
  }).filter(({ y }) => variant !== 'scatter' || !valueRange?.missing || y !== null));
  const density = reduceTemporalDensity(rawPoints, undefined, valueRange?.missing === 'break' || valueRange?.missing === 'count');
  const shownPoints = density.mode === 'none' ? density.points : inDateOrder(density.points);
  const activeMarks = activeSelectedFields({ selectedFieldRef, selectedFields, selectedValue })
    .map(({ fieldRef, value }) => ({ column: roleColumn(Object.values(roles).find((role) => role.ref === fieldRef)), value }))
    .filter(({ column }) => column.length > 0);
  const marked = activeMarks.length > 0
    ? shownPoints.map((point) => {
        const muted = activeMarks.some(({ column, value }) => String(column[point.i]) !== String(value));
        return { ...point, muted, selected: !muted };
      })
    : shownPoints;
  const steps = variant === 'waterfall' ? breakdownSteps(visual, valRole?.ref ?? '', marked, categoryText) : null;
  const points = steps ?? marked;
  const { yMin, yMax } = extent(points.map((p) => (p.filled && !p.step ? null : p.y)));
  const estimates = isForecastRole(seriesRole) && (variant === 'line' || variant === 'area') ? points.filter(isEstimate).length : 0;
  const forecast: ForecastBounds | undefined = estimates > 0
    ? { confidence: visual.forecast?.confidence_level, lower: roleColumn(exactRole(['lower_bound'])), upper: roleColumn(exactRole(['upper_bound'])) }
    : undefined;
  const valueFormat = roleFormat(visual, valRole?.ref);
  const tint = pointColorRole(visual) ? undefined : measureColor(exactRole(['color']), visual);
  const adds = !valRole || addition(visual, valRole.ref) !== 'no';
  const orientation = horizontal ? 'horizontal' : 'vertical';
  const catFieldRole = catRole?.ref.startsWith('field:') ? catRole : undefined;
  const selectionRole = variant === 'scatter' ? fieldRole(['detail', 'detail_2']) ?? catFieldRole : catFieldRole;
  const selectionRef = selectionRole?.ref ?? '';
  const selectionValues = roleColumn(selectionRole);
  const selectionValueForPoint = (point: Point): Scalar => (
    variant === 'scatter' && point.i < selectionValues.length ? selectionValues[point.i] : point.x
  );
  const selectPoint = selectionRef && onDataSelect
    ? (point: Point) => {
        if (point.step) {
          const role = point.step.role === 'total' ? selectionRole : seriesRole;
          const chosen = roleColumn(role)[point.step.row];
          return role && (typeof chosen === 'string' || typeof chosen === 'number') ? () => onDataSelect(visual, role.ref, chosen) : undefined;
        }
        const value = selectionValueForPoint(point);
        return typeof value === 'string' || typeof value === 'number'
          ? () => onDataSelect(visual, selectionRef, value, point.i)
          : undefined;
      }
    : undefined;

  if (points.every((point) => point.y === null) || (!valRole && familyMeasure('color'))) {
    return <EmptyVisual className="dv-cartesian" ref={ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  if (steps && !adds) {return <NotAddable visual={visual} />;}

  const axisLook: LinedAxes = { ...look?.axes, fillAt: pointFill(visual), lines };
  const [sideTitle, bottomTitle] = (horizontal ? [axisLook.category, axisLook.value] : [axisLook.value, axisLook.category])
    .map(axisTitle);
  const titleFont = Math.max(8, 10 * typeScale);
  const titleRoom = titleFont + 6;
  const plotLeft = sideTitle ? titleRoom : 0;
  const plotWidth = width - plotLeft;
  const plotHeight = height - (bottomTitle ? titleRoom : 0);
  const xAxisRange = variant === 'scatter' ? axisRangeFor(visual, catRole) : undefined;
  const plot = horizontal
    ? renderHorizontalBars(points, valRole?.ref ?? '', labelRole?.ref ?? '', variant, selectPoint, plotWidth, plotHeight, typeScale, showDataLabels, showCategoryLabels, valueFormat, tint, roleFormat(visual, labelRole?.ref), Boolean(seriesRole) && (seriesRole === fieldRole(['series']) || seriesRole === fieldRole(['color'])), range, adds, paint, axisLook, valueRange)
    : renderVerticalChart(points, catRole?.ref ?? '', valRole?.ref ?? '', variant, selectPoint, selectionValueForPoint, plotWidth, plotHeight, typeScale, showDataLabels, showCategoryLabels, valueFormat, forecast, tint, highlightedMeasures(visual, variant), namesLines, range, variant === 'scatter' ? bubblesOf(visual, properties.show_category_labels === true) : undefined, adds, paint, axisLook, look?.line_type, valueRange, xAxisRange);

  return (
    <ChartFrame
      className={`dv-cartesian dv-cartesian--${orientation}`}
      desc={`${[valRole, catRole].map((role) => roleLabel(visual, role?.ref)).filter(Boolean).join(` ${tr('por', 'by')} `)}; ${points.length} ${tr('puntos', 'points')}${estimates > 0 ? `, ${estimates} ${tr('previstos', 'forecast')}` : ''}${density.mode === 'none' ? '' : `,${tr('muestra de', 'sampled from')} ${density.sourceCount}`}; ${formatScalar(yMin, valRole?.ref, valueFormat)} – ${formatScalar(yMax, valRole?.ref, valueFormat)}.`}
      height={height}
      note={[
        density.mode === 'none' ? steps && valRole && addition(visual, valRole.ref) === 'unknown' && sumNote(marked.length)
        : `${tr('Muestra', 'Sampled')} · ${density.mode === 'sampled_top_series' ? `top ${density.visibleSeries} series · ` : ''}${points.length} ${tr('de', 'of')} ${density.sourceCount} ${tr('puntos', 'points')}`,
        missing > 0 && `${missing} ${tr('sin valor', 'missing')}`,
      ].filter(Boolean).join(' · ')}
      ref={ref}
      sectionProps={{
        'data-density-mode': density.mode,
        'data-rendered-mark-count': points.length,
        'data-source-mark-count': density.sourceCount,
        'data-visible-series-count': density.visibleSeries,
      }}
      sid={sid}
      svgTitle={`${title} (${variantName(variant)})`}
      title={title === 'waterfallChart' && valRole && catRole
        ? `${labelOf(visual, valRole.ref)} ${tr('por', 'by')} ${labelOf(visual, catRole.ref)}` : title}
      typeScale={typeScale}
      width={width}
    >
      {sideTitle || bottomTitle ? (
        <>
          <g transform={`translate(${plotLeft} 0)`}>{plot}</g>
          {sideTitle && <text data-axis-title="side" fill={AXIS_TEXT} fontSize={titleFont} textAnchor="middle" transform={`translate(${titleFont} ${plotHeight / 2}) rotate(-90)`}>{sideTitle}</text>}
          {bottomTitle && <text data-axis-title="bottom" fill={AXIS_TEXT} fontSize={titleFont} textAnchor="middle" x={plotLeft + plotWidth / 2} y={height - 4}>{bottomTitle}</text>}
        </>
      ) : plot}
    </ChartFrame>
  );
};

export function reduceTemporalDensity(points: Point[], limit = TEMPORAL_DENSITY_LIMIT, keepsGaps = false): DensityResult {
  const densityLimit = Math.max(1, Math.floor(limit));
  if (points.length <= densityLimit || !points.every((p) => typeof p.x === 'string' && /^\d{4}-\d{2}-\d{2}/.test(p.x))) {
    return { mode: 'none', points, sourceCount: points.length, visibleSeries: 0 };
  }

  const seriesTotals = new Map<string, number>();
  for (const point of points) {
    const series = String(point.series ?? '').trim();
    if (series) {seriesTotals.set(series, (seriesTotals.get(series) ?? 0) + Math.abs(numericY(point)));}
  }
  const rankedSeries = [...seriesTotals.entries()].sort((a, b) => b[1] - a[1]).map(([name]) => name);
  const useSeriesReduction = rankedSeries.length > SERIES_REDUCTION_THRESHOLD;
  const retainedSeries = new Set(rankedSeries.slice(0, RETAINED_SERIES_COUNT));

  const bySeries = new Map<string, Point[]>();
  for (const point of points) {
    const seriesKey = String(point.series ?? '').trim();
    if (useSeriesReduction && seriesKey && !retainedSeries.has(seriesKey)) {continue;}
    const group = bySeries.get(seriesKey);
    if (group) {group.push(point);}
    else {bySeries.set(seriesKey, [point]);}
  }

  const strides = new Map<Point[], number>();
  let remaining = densityLimit;
  for (const group of [...bySeries.values()].sort((left, right) => left.length - right.length)) {
    const budget = Math.floor(remaining / (bySeries.size - strides.size));
    const stride = group.length <= budget ? 1 : Math.ceil((group.length - 1) / Math.max(1, budget - 1));
    strides.set(group, stride);
    remaining -= Math.ceil((group.length - 1) / stride) + 1;
  }
  const kept: Point[] = [];
  for (const group of bySeries.values()) {
    const stride = strides.get(group) ?? 1;
    let gap = false;
    for (const [index, point] of group.entries()) {
      if (index % stride === 0 || index === group.length - 1) {
        kept.push(gap ? { ...point, gapBefore: true } : point);
        gap = false;
      } else if (keepsGaps && point.y === null) {gap = true;}
    }
  }
  return {
    mode: useSeriesReduction ? 'sampled_top_series' : 'sampled',
    points: kept,
    sourceCount: points.length,
    visibleSeries: useSeriesReduction ? Math.min(RETAINED_SERIES_COUNT, rankedSeries.length) : rankedSeries.length,
  };
}

function hasDisplayValues(role: InterpretedRole | undefined): role is InterpretedRole {
  return Boolean(role && columnForRef(role.ref, role.data).some((v) => v !== null && String(v).trim().length > 0));
}

function buildPoints(xs: Scalar[], ys: Scalar[], series: Scalar[] = [], labels: Scalar[] = [], keepsOrder = false): Point[] {
  const n = Math.max(xs.length, ys.length, series.length, labels.length);
  return Array.from({ length: n }, (_, i) => ({
    i,
    keepsOrder,
    label: labels[i] ?? null,
    series: series[i] ?? null,
    x: i < xs.length ? xs[i] : (n === 1 ? '' : i),
    y: ys[i] ?? null,
  }));
}

function extent(vals: Scalar[]): { yMin: number; yMax: number } {
  const nums = vals.filter((v): v is number => typeof v === 'number' && Number.isFinite(v));
  return nums.length === 0 ? { yMax: 0, yMin: 0 } : { yMax: maxOf(nums), yMin: minOf(nums) };
}

function renderHorizontalBars(
  points: Point[],
  valueRef: string,
  labelRef: string,
  variant: CartesianVariant,
  onPointSelect?: (point: Point) => (() => void) | undefined,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  showDataLabels = true,
  showCategoryLabels = true,
  fmt?: string | null,
  tint?: MeasureColor,
  labelFormat?: string | null,
  seriesColored = false,
  range: readonly number[] = [],
  adds = true,
  paint: Paint = seriesColor,
  axisLook: LinedAxes = {},
  axisRange?: AxisRangeLook,
) {
  const showTicks = axisLook.value?.show !== false;
  if ((variant === 'stacked_bar' || variant === 'percent_stacked_bar')
    && points.some((p) => p.series !== null && String(p.series).trim() !== '')) {
    return renderStackedHorizontalBars(points, valueRef, width, height, typeScale, onPointSelect, variant === 'percent_stacked_bar', fmt, showDataLabels, showCategoryLabels, range, adds, paint, axisLook, axisRange);
  }
  const MAX_VISIBLE_BARS = 30;
  const reversed = axisLook.value?.reversed;
  const inOrder = points.length > MAX_VISIBLE_BARS
    ? [...points].sort((a, b) => numericY(b) - numericY(a)).slice(0, MAX_VISIBLE_BARS)
    : seriesColored ? orderGroupedPoints(points) : [...groupPoints(points).values()].flatMap((bySeries) => [...bySeries.values()].flat());
  const visiblePoints = axisLook.category?.reversed ? [...inOrder].reverse() : inOrder;
  const { seriesNames } = seriesAndCategories(points);
  const indexOf = seriesIndexer(seriesNames);
  const colorOf = (point: Point) => (seriesColored ? indexOf(seriesKey(point)) : 0);
  const repeats = seriesColored && visiblePoints.every((point) => String(point.series ?? '') === String(point.x ?? ''));
  const grouped = seriesColored && !repeats && points.length === visiblePoints.length && new Set(points.map((point) => categoryKey(point.x))).size < points.length;
  const right = 16;
  const top = points.length > visiblePoints.length ? 26 : 12;
  const tintFont = Math.max(7, 9.5 * typeScale);
  const tintHeight = tint ? Math.ceil(tintFont * 1.4) + 4 : 0;
  const legend = seriesColored && !repeats && !tint ? planLegend(seriesNames, width, height, tintFont) : null;
  const bottom = (showTicks ? 26 : 8) + tintHeight + (legend?.height ?? 0);
  const values = visiblePoints.map(numericY);
  const max = niceMax(maxOf([...values, ...range]));
  const band = (height - top - bottom) / Math.max(visiblePoints.length, 1);
  const barHeight = Math.max(3, Math.min(42, band * (grouped ? 0.84 : 0.62)));
  const labelFontSize = grouped ? Math.max(9, 10 * typeScale) : Math.max(9, Math.min(13, band * 0.3));
  const labelStride = Math.max(1, Math.ceil((Math.max(labelFontSize, 10 * typeScale) + 2) / Math.max(1, band)));
  const nested = !grouped && !repeats && visiblePoints.some((p) => String(p.series ?? '').trim() !== '');
  const outerLength = maxOf(visiblePoints.map((p) => barCategoryText(p.x).length), 4);
  const charWidth = labelFontSize * 0.52;
  const outerWidth = nested ? Math.min(Math.min(outerLength, 18) * charWidth + 12, width * 0.2) : 0;
  const rowLength = nested ? maxOf(visiblePoints.map((p) => String(p.series ?? '').length), 4) : outerLength;
  const left = outerWidth + Math.min(Math.max(nested ? 0 : 64, Math.min(rowLength, 18) * charWidth + 16), width * (nested ? 0.25 : 0.4));
  const outerRows = new Set<number>();
  if (nested) {
    let last = Number.NEGATIVE_INFINITY;
    visiblePoints.forEach((point, index) => {
      if ((index - last) * band < labelFontSize + 2 || (index > 0 && categoryKey(visiblePoints[index - 1].x) === categoryKey(point.x))) {return;}
      outerRows.add(index);
      last = index;
    });
  }
  const innerWidth = width - left - right;
  const tickCount = Math.max(2, Math.min(6, Math.floor(innerWidth / 70)));
  const scale = axisScale(maxOf([...values, ...range]), minOf([...values, ...range]), tickCount, fmt ? undefined : max, axisRange);
  const valueLabels = visiblePoints.map((point) => (point.filled ? '' : formatAxis(numericY(point), valueRef, formatOf(point, fmt))));
  const labelRoom = scale.min < 0 && !hasFixedRange(axisRange) && showDataLabels
    ? Math.min(values.reduce((room, value, index) => (value < 0 ? Math.max(room, valueLabels[index]?.length ?? 0) : room), 0) * 5.4 + 8, innerWidth / 3)
    : 0;
  const drawnLabels = visiblePoints.map((point, index) => ({
    end: (numericY(point) - scale.min) / (scale.max - scale.min),
    text: showDataLabels ? (point.label === null ? valueLabels[index] ?? '' : formatPointLabel(point.label, labelRef, labelFormat)) : '',
  }));
  const plotWidth = hasFixedRange(axisRange) ? innerWidth : widthBesideLabels(innerWidth - labelRoom, reversed ? 0 : right, drawnLabels, Math.max(8, 10 * typeScale));
  const xAt = mirrored((value) => left + labelRoom + ((value - scale.min) / (scale.max - scale.min)) * plotWidth, left + width - right, reversed);

  return (
    <g data-rendered-mark-count={visiblePoints.length} data-omitted-mark-count={points.length - visiblePoints.length}>
      {points.length > visiblePoints.length && (
        <text x={left} y="14" fill="var(--dv-axis-text, #5f6b76)" fontSize={Math.max(8, 10 * typeScale)}>
          {`Top ${visiblePoints.length} ${tr('de', 'of')} ${points.length} ${tr('por valor', 'by value')}`}
        </text>
      )}
      {scale.ticks.map((tick) => {
        const x = xAt(tick);
        return (
          <g key={tick}>
            <line x1={x} y1={top} x2={x} y2={height - bottom} stroke="var(--dv-grid, #dde3e9)" strokeDasharray={tick === 0 ? undefined : '3 3'} />
            {showTicks && <text x={x} y={height - bottom + 16} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 10 * typeScale)}>
              {formatAxis(tick, valueRef, fmt)}
            </text>}
          </g>
        );
      })}
      {visiblePoints.map((point, index) => {
        const showRowLabels = index % labelStride === 0;
        const groupSize = grouped && categoryKey(visiblePoints[index - 1]?.x ?? '\u0001') !== categoryKey(point.x)
          ? visiblePoints.filter((other) => categoryKey(other.x) === categoryKey(point.x)).length : 0;
        const showName = grouped ? groupSize * band >= labelFontSize : showRowLabels;
        const nameY = grouped ? top + (index + groupSize / 2) * band : top + (index + 0.5) * band;
        const y = top + index * band + (band - barHeight) / 2;
        const value = numericY(point);
        const zero = xAt(Math.max(scale.min, Math.min(scale.max, 0)));
        const edge = xAt(hasFixedRange(axisRange) ? Math.max(scale.min, Math.min(scale.max, value)) : value);
        const barWidth = Math.abs(edge - zero);
        const dir = (value < 0) === Boolean(reversed) ? 1 : -1;
        const near = dir > 0 ? 'end' : 'start';
        const far = dir > 0 ? 'start' : 'end';
        const valueLabel = valueLabels[index] ?? '';
        const label = point.label === null ? '' : formatPointLabel(point.label, labelRef, labelFormat);
        const labelInside = barHeight > Math.max(8, 10 * typeScale) && barWidth > label.length * 6 * typeScale + 12;
        const fill = axisLook.fillAt?.(point.i);
        const categoryLabel = repeats || point.series === null || String(point.series).trim() === ''
          ? barCategoryText(point.x)
          : `${barCategoryText(point.x)} / ${String(point.series)}`;
        return (
          <g key={point.i} {...selectAttrs(onPointSelect?.(point), categoryLabel, { selected: point.selected })}>
            {showCategoryLabels && outerRows.has(index) && (
              <text x={6} y={nameY + labelFontSize * 0.34} fill={AXIS_TEXT} fontSize={Math.max(7, labelFontSize)} fontWeight="600">
                <title>{barCategoryText(point.x)}</title>
                {truncateLabel(barCategoryText(point.x), Math.floor((outerWidth - 8) / charWidth))}
              </text>
            )}
            {showCategoryLabels && showName && (
              <text x={left - 8} y={nameY + labelFontSize * 0.34} textAnchor="end" fill={AXIS_TEXT} fontSize={Math.max(7, labelFontSize)}>
                <title>{categoryLabel}</title>
                {truncateLabel(nested ? String(point.series ?? '') : grouped ? barCategoryText(point.x) : categoryLabel, nested ? Math.max(3, Math.floor((left - outerWidth - 10) / charWidth)) : 18)}
              </text>
            )}
            <rect className="dv-bar" x={Math.min(zero, edge)} y={y} width={barWidth} height={barHeight} fill={fill ?? tint?.fillAt(point.i) ?? paint(colorOf(point), point.series, point.x)} opacity={point.muted ? MUTED_OPACITY : undefined} rx="2">
              <title>{`${categoryLabel}: ${valueText(point, formatDetail(value, valueRef, formatOf(point, fmt)))}${label ? ` (${label})` : ''}${measureColorText(tint, point.i)}`}</title>
            </rect>
            {showDataLabels && showRowLabels && withinAxis(value, axisRange) && (label ? (
              <text x={edge + (labelInside ? -dir : dir) * 5} y={y + barHeight / 2 + 3} textAnchor={labelInside ? near : far} fill={labelInside ? (fill ? inkOn(fill) : tint?.inkAt(point.i) ?? inkOver(paint, colorOf(point), point.series, point.x)) : AXIS_TEXT} fontSize={Math.max(8, 10 * typeScale)} fontWeight="600">
                {labelRef ? label : ''}
              </text>
            ) : (
              <text x={edge + dir * 5} y={y + barHeight / 2 + 3.5} textAnchor={dir < 0 ? 'end' : undefined} fill={AXIS_TEXT} fontSize={Math.max(7, 9.5 * typeScale)} fontWeight="500">
                {valueLabel}
              </text>
            ))}
          </g>
        );
      })}
      <line x1={left} y1={height - bottom} x2={width - right} y2={height - bottom} stroke="var(--dv-grid, #c9ced3)" />
      <ReferenceLines at={xAt} end={height - bottom} fontSize={tintFont} lines={axisLook.lines?.filter(({ value }) => withinAxis(value, axisRange))} start={top} upright width={width} />
      {tint && <MeasureColorLegend color={tint} fontSize={tintFont} left={left} y={height - 3} />}
      {renderSeriesLegend(legend, height, tintFont, paint)}
    </g>
  );
}

function widthBesideLabels(available: number, margin: number, labels: { end: number; text: string }[], fontSize: number): number {
  const fitting = labels.reduce((width, { end, text }) => (
    end > 0 && text ? Math.min(width, (available + margin - 9 - text.length * fontSize * 0.58) / end) : width
  ), available);
  return Math.max(available / 2, fitting);
}

function renderStackedHorizontalBars(
  points: Point[],
  valueRef: string,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  onPointSelect?: (point: Point) => (() => void) | undefined,
  percent = false,
  fmt?: string | null,
  showDataLabels = true,
  showCategoryLabels = true,
  range: readonly number[] = [],
  adds = true,
  paint: Paint = seriesColor,
  axisLook: LinedAxes = {},
  axisRange?: AxisRangeLook,
) {
  const showTicks = axisLook.value?.show !== false;
  const reversed = axisLook.value?.reversed;
  const { seriesNames, categories } = seriesAndCategories(points);
  const groups = groupPoints(points);
  const totals = categoryTotals(points);
  const orderedCategories = axisLook.category?.reversed ? [...categories].reverse() : categories;
  const sums = new Map(orderedCategories.map((cat) => {
    const values = seriesNames.map((name) => numericOf(groups.get(cat)?.get(name)?.[0]?.y ?? null));
    const positive = values.reduce((sum, value) => sum + Math.max(0, value), 0);
    const negative = values.reduce((sum, value) => sum + Math.min(0, value), 0);
    return [cat, { negative, positive, scale: percent ? 1 / Math.max(positive - negative, 1e-9) : 1 }];
  }));
  const shared = percent ? [] : range;
  const rawMax = maxOf([...shared, ...[...sums.values()].map((sum) => sum.positive * sum.scale)], 0);
  const rawMin = minOf([...shared, ...[...sums.values()].map((sum) => sum.negative * sum.scale)], 0);
  const scaleOf = (cat: string) => sums.get(cat)?.scale ?? 1;
  const legendFont = Math.max(7, 9.5 * typeScale);
  const legend = planLegend(seriesNames, width, height, legendFont);
  const top = 14;
  const bottom = (showTicks ? 28 : 10) + (legend?.height ?? 16);
  const band = (height - top - bottom) / Math.max(orderedCategories.length, 1);
  const barHeight = Math.max(3, Math.min(42, band * 0.62));
  const labelFontSize = Math.max(9, Math.min(13, band * 0.3));
  const longest = maxOf(orderedCategories.map((cat) => cat.length), 4);
  const left = Math.min(Math.max(64, Math.min(longest, 18) * labelFontSize * 0.52 + 16), width * 0.4);
  const right = 16;
  const totalLabel = (category: string) => (percent ? '100%' : formatAxis(totals.get(category) ?? 0, valueRef, fmt));
  const innerWidth = widthBesideLabels(width - left - right, reversed ? 0 : right, orderedCategories.map((category) => ({
    end: percent || rawMin < 0 ? 1 : (sums.get(category)?.positive ?? 0) / niceMax(rawMax),
    text: showDataLabels ? totalLabel(category) : '',
  })), Math.max(7, 9.5 * typeScale));
  const tickCount = Math.max(2, Math.min(6, Math.floor(innerWidth / 70)));
  const axis = axisScale(percent && rawMax > 0 ? 1 : rawMax, rawMin, tickCount, percent ? 1 : niceMax(rawMax), percent ? undefined : axisRange);
  const { max, min, ticks } = axis;
  const xAt = mirrored((value) => left + ((value - min) / (max - min)) * innerWidth, left + width - right, reversed);
  const labelStride = Math.max(1, Math.ceil((labelFontSize + 2) / band));
  const segmentFont = Math.max(7, 9 * typeScale);
  const markCount = points.filter((p) => numericY(p) !== 0).length;

  return (
    <g data-rendered-mark-count={markCount}>
      {ticks.map((tick) => {
        const x = xAt(tick);
        return (
          <g key={tick}>
            <line x1={x} y1={top} x2={x} y2={height - bottom} stroke="var(--dv-grid, #dde3e9)" strokeDasharray={tick === 0 ? undefined : '3 3'} />
            {showTicks && <text x={x} y={height - bottom + 14} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 10 * typeScale)}>
              {percent ? `${Math.round(tick * 100)}%` : formatAxis(tick, valueRef, fmt)}
            </text>}
          </g>
        );
      })}
      {orderedCategories.map((category, categoryIndex) => {
        const y = top + categoryIndex * band + (band - barHeight) / 2;
        let ahead = 0;
        let behind = 0;
        let named = 0;
        const drawn = seriesNames.filter((name) => numericOf(groups.get(category)?.get(name)?.[0]?.y ?? null) !== 0).length;
        return (
          <g key={category}>
            {showCategoryLabels && categoryIndex % labelStride === 0 && <text x={left - 8} y={y + barHeight / 2 + labelFontSize * 0.34} textAnchor="end" fill={AXIS_TEXT} fontSize={Math.max(7, labelFontSize)}>
              <title>{categoryText(category)}</title>
              {truncateLabel(categoryText(category), 18)}
            </text>}
            {seriesNames.map((seriesName, seriesIndex) => {
              const point = groups.get(category)?.get(seriesName)?.[0];
              const value = point ? numericY(point) : 0;
              const start = value < 0 ? behind : ahead;
              if (value < 0) {behind += value;} else {ahead += value;}
              const edge = (v: number) => xAt(Math.max(min, Math.min(max, v * scaleOf(category))));
              const from = edge(start);
              const to = edge(start + value);
              const segmentWidth = Math.abs(to - from);
              if (!point || segmentWidth <= 0) {return null;}
              const share = `${Math.round(Math.abs(value) * scaleOf(category) * 100)}%`;
              const text = percent ? share : formatAxis(value, valueRef, formatOf(point, fmt));
              const fits = showDataLabels && barHeight >= segmentFont + 2 && text.length * segmentFont * 0.58 + 4 <= segmentWidth;
              named += Number(fits);
              return (
                <g key={`${category}-${seriesName}`} {...selectAttrs(onPointSelect?.(point), `${categoryText(category)} / ${seriesName}`, { selected: point.selected, x: reversed ? -seriesIndex : seriesIndex, y: categoryIndex })}>
                <rect
                  className={percent ? 'dv-bar dv-bar--percent' : 'dv-bar'}
                  data-percent-share={percent ? share : undefined}
                  fill={paint(seriesIndex, seriesName, category)}
                  height={barHeight}
                  opacity={point.muted ? MUTED_OPACITY : undefined}
                  rx="1.5"
                  width={segmentWidth}
                  x={Math.min(from, to)}
                  y={y}
                >
                  <title>{`${categoryText(category)} / ${seriesName}: ${formatDetail(value, valueRef, formatOf(point, fmt))}${percent ? ` (${share})` : ''}`}</title>
                </rect>
                {fits && (
                  <text fill={inkOver(paint, seriesIndex, seriesName, category)} fontSize={segmentFont} pointerEvents="none" textAnchor="middle" x={(from + to) / 2} y={y + barHeight / 2 + segmentFont * 0.35}>{text}</text>
                )}
                </g>
              );
            })}
            {showDataLabels && !percent && adds && (drawn > 1 || named === 0) && behind === 0 && band >= 9 && <text fill={AXIS_TEXT} fontSize={Math.max(7, 9.5 * typeScale)} fontWeight="600" textAnchor={reversed ? 'end' : 'start'} x={xAt(ahead) + (reversed ? -5 : 5)} y={y + barHeight / 2 + 3}>
              {totalLabel(category)}
            </text>}
          </g>
        );
      })}
      <line x1={left} y1={height - bottom} x2={width - right} y2={height - bottom} stroke="var(--dv-grid, #c9ced3)" />
      <ReferenceLines at={xAt} end={height - bottom} fontSize={legendFont} lines={axisLook.lines?.filter(({ value }) => withinAxis(value, axisRange))} start={top} upright width={width} />
      {renderSeriesLegend(legend, height, legendFont, paint)}
    </g>
  );
}

interface Bubbles {
  across?: readonly number[];
  labelled?: boolean;
  lines?: readonly DrawnLine[];
  names?: Scalar[];
  sizes?: Scalar[];
  sizeText?: (value: number) => string;
}

function bubblesOf(visual: CartesianVisualProps['visual'], labelled: boolean): Bubbles {
  const { detail, size } = visual.roles;
  const lines = linesOn(visual, 'x');
  return {
    across: [...visual.x_range ?? [], ...lines.map(({ value }) => value)],
    labelled,
    lines,
    names: detail?.ref.startsWith('field:') ? roleColumn(detail) : undefined,
    sizeText: (value) => `${roleLabel(visual, size?.ref)}: ${formatDetail(value, size?.ref ?? '', visual.role_formats?.[size?.ref ?? ''])}`,
    sizes: size ? roleColumn(size) : undefined,
  };
}

const BUBBLE_RADIUS = 14;

function GradientLine({ points, path, fill, color, x }: { points: Point[]; path: string; fill: (row: number) => string | undefined; color: string; x: (point: Point) => number }) {
  const id = React.useId();
  const start = x(points[0]);
  const end = x(points[points.length - 1]);
  return <>
    <linearGradient gradientUnits="userSpaceOnUse" id={id} x1={start} x2={end} y1={0} y2={0}>
      {points.map((point) => <stop key={point.i} offset={(x(point) - start) / (end - start || 1)} stopColor={fill(point.i) ?? color} />)}
    </linearGradient>
    <polyline points={path} fill="none" stroke={`url(#${id})`} strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" />
  </>;
}

function renderVerticalChart(
  points: Point[],
  categoryRef: string,
  valueRef: string,
  variant: CartesianVariant,
  onPointSelect?: (point: Point) => (() => void) | undefined,
  selectionValueForPoint: (point: Point) => Scalar = (point) => point.x,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  showDataLabels = true,
  showCategoryLabels = true,
  fmt?: string | null,
  forecast?: ForecastBounds,
  measureTint?: MeasureColor,
  highlights: HighlightedMeasure[] = [],
  namesLines = false,
  range: readonly number[] = [],
  bubbles: Bubbles = {},
  adds = true,
  paint: Paint = seriesColor,
  axisLook: LinedAxes = {},
  shape?: string,
  axisRange?: AxisRangeLook,
  xAxisRange?: AxisRangeLook,
) {
  const showTicks = axisLook.value?.show !== false;
  const tickText = (tick: number) => (showTicks ? formatAxis(tick, valueRef, fmt) : '');
  const ordered = variant === 'bar' || variant === 'column' ? orderGroupedPoints(points) : points;
  const ratio = isRatioRef(valueRef);
  const bounds = forecast ? forecastExtent(forecast, ordered.map((point) => point.i)) : [];
  const values = [...ordered.filter((point) => point.y !== null).map(numericY), ...bounds, ...range];
  const maxValue = maxOf(values);
  const max = ratio ? Math.max(0.01, Math.ceil(maxValue * 100) / 100) : niceMax(maxValue);
  const { seriesNames } = seriesAndCategories(ordered);
  const seriesIndexOf = seriesIndexer(seriesNames);
  const useSeriesTicks = (variant === 'bar' || variant === 'column')
    && ordered.some((p) => p.series !== null && String(p.series).trim() !== '');
  const slots = [...new Set(ordered.map((p) => categoryKey(p.x)))];
  const stacked = variant === 'stacked_column' || variant === 'percent_stacked_column' || variant === 'stacked_area' || variant === 'percent_stacked_area' || variant === 'ribbon';
  const overlaid = stacked || !forecast && (variant === 'line' || variant === 'area') && (namesLines ? seriesNames.length > 0 : seriesNames.length > 1 && slots.length < ordered.length);
  const waterfallTotal = variant === 'waterfall' && !ordered.some((point) => point.step) && !/^(?:grand )?total$|^total general$/i.test(String(ordered.at(-1)?.x ?? ''));
  const bottomLabels = compactCategoryLabels(overlaid
    ? slots.map(categoryText)
    : ordered.map((p) => (variant === 'waterfall' ? (seriesNames.length === ordered.length || (p.step && p.step.role !== 'total') ? String(p.series) : stepName(p)) : useSeriesTicks ? p.series ?? categoryText(p.x) : p.x === '' ? '' : categoryText(p.x))));

  const legendFont = Math.max(7, 9.5 * typeScale);
  const hasLegend = seriesNames.length > 0 && (
    variant === 'scatter'
    || (showCategoryLabels && useSeriesTicks)
    || variant === 'stacked_column'
    || variant === 'percent_stacked_column'
    || variant === 'ribbon'
    || variant === 'stacked_area'
    || variant === 'percent_stacked_area'
    || overlaid
  );
  const legend = hasLegend ? planLegend(seriesNames, width, height, legendFont) : null;
  const tint = seriesNames.length === 0 && ['bar', 'column', 'scatter'].includes(variant) ? measureTint : undefined;
  const legendHeight = legend?.height ?? (forecast || tint ? Math.ceil(legendFont * 1.4) + 4 : 0);

  const right = 16;
  const top = 14;
  const bottomEstimate = 34 + legendHeight;
  const innerHeightEstimate = height - top - bottomEstimate;
  const tickBudget = Math.max(2, Math.min(6, Math.floor(innerHeightEstimate / 26)));
  const tickCount = ratio && max <= 0.3
    ? Math.max(2, Math.min(Math.round(max / 0.02) + 1, tickBudget * 2))
    : tickBudget;
  const scale = axisScale(maxValue, variant === 'waterfall' ? 0 : minOf(values), tickCount, fmt ? undefined : max, axisRange);
  const ticks = scale.ticks;
  const maxTickChars = maxOf(ticks.map((tick) => tickText(tick).length), 2);
  const left = showTicks ? Math.min(Math.max(38, maxTickChars * 6.2 + 16), width * 0.35) : 8;
  const PLOT_FLOOR = 44;
  const rotatedSpace = useSeriesTicks ? 0 : Math.max(0, Math.min(52, height - top - PLOT_FLOOR));
  const axisPlan = planAxisDensity(bottomLabels, width - left - right, rotatedSpace);
  const baseBottom = useSeriesTicks
    ? 24 + legendHeight
    : variant === 'scatter' ? 24 + legendHeight
        : stacked && axisPlan.mode !== 'rotated' ? 22 + legendHeight
          : (axisPlan.mode === 'rotated' ? rotatedSpace + 8 : 34) + legendHeight;
  const bottom = Math.min(baseBottom, Math.max(24, height - top - PLOT_FLOOR));
  const innerHeight = height - top - bottom;
  const innerWidth = width - left - right;
  const slotCount = overlaid ? slots.length : ordered.length + (waterfallTotal ? 1 : 0);
  const flipped = axisLook.category?.reversed;
  const reversed = axisLook.value?.reversed;
  const xAt = mirrored((index) => left + ((index + 0.5) / Math.max(slotCount, 1)) * innerWidth, left + width - right, flipped);
  const floor = height - bottom;
  const labelRoom = scale.min < 0 && !hasFixedRange(axisRange) && showDataLabels ? Math.min(14, innerHeight / 3) : 0;
  const headroom = !hasFixedRange(axisRange) && showDataLabels ? Math.min(12, innerHeight / 3) : 0;
  const yAt = mirrored((value) => floor - labelRoom - ((value - scale.min) / (scale.max - scale.min)) * (innerHeight - labelRoom - headroom), top + floor, reversed);
  const baseline = yAt(Math.max(scale.min, Math.min(scale.max, 0)));
  const tickFontSize = Math.max(7, 10 * typeScale);

  const axes = (
    <>
      {renderYTicks(ticks, left, width - right, yAt, tickText, tickFontSize, (t) => t === 0)}
      <line x1={left} y1={baseline} x2={width - right} y2={baseline} stroke="var(--dv-axis-line, #b9c2cb)" />
    </>
  );

  const clip = hasFixedRange(axisRange) || hasFixedRange(xAxisRange) ? `xywh(${left}px ${top}px ${innerWidth}px ${innerHeight}px) view-box` : undefined;
  const reference = (at: (value: number) => number) => <ReferenceLines at={at} end={width - right} fontSize={legendFont} lines={axisLook.lines?.filter(({ value }) => withinAxis(value, axisRange))} start={left} />;

  if (variant === 'scatter') {
    const times = ordered.map((point) => dateValue(point.x));
    const temporal = times.some((time) => time !== null) && ordered.every((point, index) => point.x === null || times[index] !== null);
    const plotted = temporal ? ordered.filter((_, index) => times[index] !== null) : ordered;
    const named = !temporal && ordered.some((point) => point.x !== null && point.x !== '' && !Number.isFinite(Number(point.x)));
    const numericX = (point: Point): number => (temporal ? dateValue(point.x) ?? 0 : named ? slots.indexOf(categoryKey(point.x)) : numericOf(point.x));
    const slotLabels = named ? compactCategoryLabels(slots.map(categoryText)) : [];
    const slotPlan = planAxisDensity(slotLabels, innerWidth, 0);
    const formatX = (value: number): string => (named ? truncateLabel(slotLabels[value], slotPlan.maxChars || Math.max(3, Math.floor(innerWidth / slots.length / (tickFontSize * 0.55)) - 1)) : temporal
      ? String(compactCategoryLabels([minX, minX + spanX, value].map((time) => new Date(time).toISOString().slice(0, 10)))[2])
      : formatAxis(value, categoryRef));
    const numericXs = [...plotted.map(numericX), ...(temporal || named ? [] : bubbles.across ?? [])];
    const single = !temporal && !named && minOf(numericXs) === maxOf(numericXs);
    const lone = !temporal && !named && (single || hasFixedRange(xAxisRange) || xAxisRange?.include_zero !== undefined) ? axisScale(maxOf(numericXs), minOf(numericXs), 6, undefined, xAxisRange) : undefined;
    const minX = lone?.min ?? minOf(numericXs);
    const spanX = (lone?.max ?? maxOf(numericXs)) - minX || 1;
    const numericYs = [...ordered.map(numericY), ...range];
    const scatterScale = axisScale(maxOf(numericYs), minOf(numericYs), 6, undefined, axisRange);
    const minScatterY = scatterScale.min;
    const maxScatterY = scatterScale.max;
    const spanScatterY = maxScatterY - minScatterY;
    const largest = maxOf((bubbles.sizes ?? []).filter((size): size is number => typeof size === 'number'), 0);
    const sizeOf = (point: Point): number | undefined => {
      const size = bubbles.sizes?.[point.i];
      return typeof size === 'number' ? size : undefined;
    };
    const radiusOf = (point: Point): number => (largest > 0 ? Math.max(3, Math.sqrt(Math.max(0, sizeOf(point) ?? 0) / largest) * BUBBLE_RADIUS) : 3.5);
    const inset = hasFixedRange(xAxisRange) ? 0 : largest > 0 ? BUBBLE_RADIUS + 2 : 12;
    const drawn = largest > 0 ? [...plotted].sort((a, b) => (sizeOf(b) ?? 0) - (sizeOf(a) ?? 0)) : plotted;
    const nameOf = (point: Point): string => (bubbles.names ? categoryText(bubbles.names[point.i] ?? null) : '');
    const scatterX = mirrored((value) => left + inset + ((value - minX) / spanX) * (innerWidth - inset * 2), left + width - right, flipped);
    const scatterY = mirrored((v) => top + ((maxScatterY - v) / spanScatterY) * innerHeight, top + floor, reversed);
    const xSteps = temporal ? Math.max(1, Math.min(5, Math.floor(innerWidth / 80), Math.floor(spanX / 86_400_000))) : lone && innerWidth >= lone.ticks.length * 40 ? lone.ticks.length - 1 : Math.max(1, Math.min(5, Math.floor(innerWidth / 45)));
    const xTicks = named ? slots.map((_, slot) => slot).filter((slot) => slot % slotPlan.stride === 0) : Array.from({ length: xSteps + 1 }, (_, i) => minX + (spanX * i) / xSteps)
      .filter((tick, index, all) => index === 0 || formatX(tick) !== formatX(all[index - 1]));
    const zeroY = scatterY(Math.min(maxScatterY, Math.max(0, minScatterY)));
    return (
      <g>
        {renderYTicks(scatterScale.ticks, left, width - right, scatterY, tickText, tickFontSize)}
        <line x1={left} y1={zeroY} x2={width - right} y2={zeroY} stroke={AXIS_TEXT} />
        {axisLook.category?.show !== false && xTicks.map((tick) => (
          <text fill={AXIS_TEXT} fontSize={tickFontSize} key={tick} textAnchor="middle" x={scatterX(tick)} y={floor + 14}>
            {formatX(tick)}
          </text>
        ))}
        <g clipPath={clip}>
          {drawn.map((point) => {
            const size = sizeOf(point);
            const seriesIndex = seriesIndexOf(seriesKey(point));
            return (
              <circle
                key={point.i}
                cx={scatterX(numericX(point))}
                cy={scatterY(numericY(point))}
                r={radiusOf(point)}
                fill={axisLook.fillAt?.(point.i) ?? tint?.fillAt(point.i) ?? paint(seriesIndex, point.series, point.x)}
                fillOpacity={point.muted ? MUTED_OPACITY : largest > 0 ? 0.75 : undefined}
                {...selectAttrs(onPointSelect?.(point), selectionValueForPoint(point), { selected: point.selected })}
              >
                <title>{`${bubbles.names ? `${nameOf(point)}: ` : ''}${named ? categoryText(point.x) : formatX(numericX(point))}, ${valueText(point, formatDetail(numericY(point), valueRef, fmt))}${point.series === null ? '' : ` / ${String(point.series)}`}${size === undefined ? '' : ` · ${bubbles.sizeText?.(size)}`}${measureColorText(tint, point.i)}`}</title>
              </circle>
            );
          })}
          {bubbles.labelled && bubbles.names && drawn.map((point) => (
            <text data-point-label="true" fill={AXIS_TEXT} fontSize={Math.max(8, 9 * typeScale)} key={point.i} pointerEvents="none" textAnchor="middle" x={scatterX(numericX(point))} y={scatterY(numericY(point)) - radiusOf(point) - 3}>
              {truncateLabel(nameOf(point), 18)}
            </text>
          ))}
        </g>
        {reference(scatterY)}
        {!temporal && !named && <ReferenceLines at={scatterX} end={floor} fontSize={legendFont} lines={bubbles.lines?.filter(({ value }) => withinAxis(value, xAxisRange))} start={top} upright width={width} />}
        {renderSeriesLegend(legend, height, legendFont, paint)}
        {tint && <MeasureColorLegend color={tint} fontSize={legendFont} left={left} y={height - 3} />}
      </g>
    );
  }

  const colLayout: ColumnLayout = {
    adds, axes, axisPlan, axisRange, baseline, bottom, bottomLabels, clip, floor, format: fmt, height, innerHeight, innerWidth, left,
    legend, legendFont, onPointSelect, paint, range, reference, reversed, right, shape, showCategoryLabels, showDataLabels, showTicks, slotCount, top, typeScale, width, xAt,
  };

  if (variant === 'stacked_column' || variant === 'percent_stacked_column') {
    return renderStackedColumns(ordered, valueRef, colLayout, variant === 'percent_stacked_column');
  }
  if (variant === 'ribbon') {return renderRibbon(ordered, valueRef, colLayout);}
  if (variant === 'waterfall') {return renderWaterfall(ordered, valueRef, colLayout);}
  if (variant === 'stacked_area' || variant === 'percent_stacked_area') {return renderStackedArea(ordered, valueRef, colLayout, variant === 'percent_stacked_area');}

  if (variant === 'line' || variant === 'area') {
    const slotIndex = new Map(slots.map((slot, index) => [slot, index]));
    const positions = new Map(ordered.map((point, index) => [point, index]));
    const pointX = (point: Point) => xAt((overlaid ? slotIndex.get(categoryKey(point.x)) : positions.get(point)) ?? 0);
    const drawn = ordered.filter((point) => point.y !== null);
    const lineColor = forecast ? ACCENT_COLOR : paint(0, seriesNames[0]);
    const showDots = Boolean(onPointSelect || categoryRef === PERIOD_REF);
    const lines = overlaid
      ? seriesNames.map((name) => ({ all: ordered.filter((point) => seriesKey(point) === name), color: paint(seriesIndexOf(name), name), name, points: drawn.filter((point) => seriesKey(point) === name) }))
      : [{ all: forecast ? ordered.filter((point) => !isEstimate(point)) : ordered, color: lineColor, name: '', points: forecast ? drawn.filter((point) => !isEstimate(point)) : drawn }];
    const lastActual = forecast ? lines[0].points.at(-1) : undefined;
    const labelSize = Math.max(7, 8.5 * typeScale);
    const labels = showDataLabels && !overlaid && ordered.length <= 30 ? ordered.map((point) => point.y === null || point.filled ? '' : formatAxis(numericY(point), valueRef, fmt)) : [];
    const labelWidth = Math.max(0, ...labels.map((text) => text.length)) * labelSize * 0.62 + 6;
    const labelStep = Math.max(1, Math.ceil(labelWidth * labels.length / Math.max(innerWidth, 1)));
    return (
      <g>
        {axes}
        <g clipPath={clip}>
          {lines.map((line) => {
            const isolated = showDots ? [] : line.all.filter((point, index) => (
              point.y !== null
              && (index === 0 || point.gapBefore || line.all[index - 1].y === null)
              && (index === line.all.length - 1 || line.all[index + 1].gapBefore || line.all[index + 1].y === null)
            ));
            const runs = axisRange?.missing === 'break' || axisRange?.missing === 'count' ? unbroken(line.all) : [line.points];
            return (
              <React.Fragment key={line.name}>
                {runs.map((run) => {
                  const path = stepped(run.map((point) => [pointX(point), yAt(numericY(point))] as const), shape).join(' ');
                  return (
                    <React.Fragment key={run[0]?.i}>
                      {variant === 'area' && run.length > 0 && <polygon points={`${pointX(run[0])},${baseline} ${path} ${pointX(run[run.length - 1])},${baseline}`} fill={line.color} fillOpacity="0.22" />}
                      {axisLook.fillAt && run.length > 1
                        ? <GradientLine color={line.color} fill={axisLook.fillAt} path={path} points={run} x={pointX} />
                        : <polyline points={path} fill="none" stroke={line.color} strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" />}
                    </React.Fragment>
                  );
                })}
                {isolated.map((point) => (
                  <circle key={`dot-${point.i}`} cx={pointX(point)} cy={yAt(numericY(point))} r="3.5" fill={axisLook.fillAt?.(point.i) ?? line.color} opacity={point.muted ? MUTED_OPACITY : undefined}>
                    <title>{`${categoryText(point.x)}${overlaid ? ` / ${seriesKey(point)}` : ''}: ${valueText(point, formatDetail(numericY(point), valueRef, formatOf(point, fmt)))}`}</title>
                  </circle>
                ))}
              </React.Fragment>
            );
          })}
          {forecast && (
            <ForecastLayer
              forecast={forecast}
              formatValue={(value) => formatDetail(value, valueRef, fmt)}
              joint={lastActual && { x: pointX(lastActual), y: yAt(numericY(lastActual)) }}
              marks={drawn.flatMap((point) => (isEstimate(point) ? [{
                key: point.i,
                lower: forecast.lower[point.i],
                text: `${categoryText(point.x)}: ${formatDetail(numericY(point), valueRef, fmt)}`,
                upper: forecast.upper[point.i],
                x: pointX(point),
                y: yAt(numericY(point)),
              }] : []))}
              shape={shape}
              yAt={yAt}
            />
          )}
          {ordered.map((point, index) => labels[index] && index % labelStep === 0 && (
            <text key={`dl-${point.i}`} x={Math.max(left + labelWidth / 2, xAt(index))} y={yAt(numericY(point)) - 7} textAnchor="middle" fill={AXIS_TEXT} fontSize={labelSize} fontWeight="500">
              {labels[index]}
            </text>
          ))}
          {(onPointSelect || categoryRef === PERIOD_REF) && drawn.map((point) => !(forecast && isEstimate(point)) && (
            <circle
              key={point.i}
              cx={pointX(point)}
              cy={yAt(numericY(point))}
              r="4"
              fill={axisLook.fillAt?.(point.i) ?? (overlaid ? paint(seriesIndexOf(seriesKey(point)), point.series) : lineColor)}
              opacity={point.muted ? MUTED_OPACITY : undefined}
              {...selectAttrs(onPointSelect?.(point), `${categoryText(point.x)}${overlaid && seriesKey(point) ? ` / ${seriesKey(point)}` : ''}`, {
                selected: point.selected,
                ...(overlaid && { x: pointX(point), y: seriesIndexOf(seriesKey(point)) }),
              })}
            >
              <title>{`${categoryText(point.x)}${overlaid ? ` / ${seriesKey(point)}` : ''}: ${valueText(point, formatDetail(numericY(point), valueRef, formatOf(point, fmt)))}`}</title>
            </circle>
          ))}
          {highlights.map(({ label, values: marked }, series) => ordered.map((point) => {
            const value = marked[point.i];
            if (typeof value !== 'number') {return null;}
            const [x, y] = [pointX(point), yAt(value)];
            return (
              <g data-highlight={label} key={`${series}-${point.i}`} pointerEvents="none">
                <circle cx={x} cy={y} fill={seriesColor(series + 1)} r="4.5" stroke="#ffffff" strokeWidth="1.5" />
                <text fill={AXIS_TEXT} fontSize={Math.max(8, 9.5 * typeScale)} fontWeight="600" paintOrder="stroke" stroke="#ffffff" strokeWidth="3" textAnchor={x > width * 0.8 ? 'end' : x < width * 0.2 ? 'start' : 'middle'} x={x} y={Math.max(10, y - 8)}>
                  {label && <title>{label}</title>}
                  {formatAxis(value, valueRef, fmt)}
                </text>
              </g>
            );
          }))}
        </g>
        {showCategoryLabels && renderBottomAxisLabels(bottomLabels, xAt, floor, axisPlan, tickFontSize)}
        {reference(yAt)}
        {overlaid && renderSeriesLegend(legend, height, legendFont, paint)}
        {forecast && <ForecastLegend banded={bounds.length > 0} fontSize={legendFont} forecast={forecast} left={left} y={height - legendFont * 0.7 - 2} />}
      </g>
    );
  }

  const barWidth = Math.max(3, Math.min(52, (innerWidth / Math.max(ordered.length, 1)) * 0.62));
  const valueTexts = variant === 'lollipop' || !showDataLabels ? [] : ordered.map((point) => (point.filled ? '' : formatAxis(numericY(point), valueRef, formatOf(point, fmt))));
  const valueFont = Math.max(7, 9 * typeScale);
  const valueStride = Math.ceil((maxOf(valueTexts.map((text) => text.length), 1) * valueFont * 0.58 + 2) * ordered.length / Math.max(innerWidth, 1));
  if (variant === 'lollipop') {
    return (
      <g>
        {axes}
        {ordered.map((point, index) => {
          const x = xAt(index);
          const value = numericY(point);
          const y = yAt(value);
          const tip = `${categoryText(point.x)}: ${valueText(point, formatDetail(value, valueRef, fmt))}`;
          return (
            <g key={point.i} opacity={point.muted ? MUTED_OPACITY : undefined} {...selectAttrs(onPointSelect?.(point), categoryText(point.x), { selected: point.selected })}>
              <line stroke={paint(0, point.series, point.x)} strokeLinecap="round" strokeWidth={2.5} x1={x} x2={x} y1={y} y2={baseline}>
                <title>{tip}</title>
              </line>
              <circle className="dv-lollipop-head" cx={x} cy={y} fill={paint(0, point.series, point.x)} r={Math.max(3.5, Math.min(6, barWidth / 4))}>
                <title>{tip}</title>
              </circle>
              {!useSeriesTicks && renderBottomAxisLabel(bottomLabels[index] ?? '', index, x, floor, axisPlan, tickFontSize)}
            </g>
          );
        })}
        {reference(yAt)}
      </g>
    );
  }

  const categories = ordered.some((p) => p.series !== null)
    ? [...new Set(ordered.map((p) => categoryKey(p.x)))].filter(Boolean)
    : [];
  const groupNames = compactCategoryLabels(categories.map(categoryText));
  const groupPlan = planAxisDensity(groupNames, innerWidth, 0);
  const groupWidth = innerWidth / Math.max(categories.length, 1);
  const centers = categoryCenters(ordered, xAt);
  return (
    <g>
      {axes}
      {categories.map((category, categoryIndex) => {
        if (!showCategoryLabels || !useSeriesTicks || categoryIndex % groupPlan.stride !== 0) {return null;}
        const center = centers.get(category) ?? 0;
        return (
          <text fill={AXIS_TEXT} fontSize={tickFontSize} key={category} textAnchor="middle" x={center} y={floor + 14}>
            <title>{categoryText(category)}</title>
            {truncateLabel(groupNames[categoryIndex], Math.max(3, Math.floor((groupWidth * groupPlan.stride) / (tickFontSize * 0.55))))}
          </text>
        );
      })}
      {ordered.map((point, index) => {
        const x = xAt(index);
        const value = numericY(point);
        const y = yAt(hasFixedRange(axisRange) ? Math.max(scale.min, Math.min(scale.max, value)) : value);
        const below = y > baseline;
        const barHeight = Math.abs(baseline - y);
        const seriesIndex = seriesIndexOf(seriesKey(point));
        const fill = axisLook.fillAt?.(point.i);
        return (
          <g key={point.i} {...selectAttrs(onPointSelect?.(point), categoryText(point.x), { selected: point.selected })}>
            <path
              className="dv-bar"
              d={topRoundedBar(x - barWidth / 2, below ? baseline : y, barWidth, barHeight, 3)}
              fill={fill ?? tint?.fillAt(point.i) ?? paint(seriesIndex, point.series, point.x)}
              opacity={point.muted ? MUTED_OPACITY : undefined}
              transform={below ? `matrix(1 0 0 -1 0 ${baseline + y})` : undefined}
            >
              <title>{`${categoryText(point.x)}${point.series === null ? '' : ` / ${String(point.series)}`}: ${valueText(point, formatOf(point, fmt) ? formatScalar(value, undefined, formatOf(point, fmt)) : `${formatScalar(value)}${isRatioRef(valueRef) ? ` (${formatAxis(value, valueRef)})` : ''}`)}${measureColorText(tint, point.i)}`}</title>
            </path>
            {withinAxis(value, axisRange) && valueTexts[index] && valueStride <= 6 && index % valueStride === 0 && (barHeight > 12 || value < 0) && (
              <text x={x} y={below ? y + 12 : Math.max(top + 8, y - 4)} textAnchor="middle" fill={fill && !below && y < top + 8 ? inkOn(fill) : AXIS_TEXT} fontSize={valueFont} fontWeight="500">
                {valueTexts[index]}
              </text>
            )}
            {showCategoryLabels && !useSeriesTicks && renderBottomAxisLabel(bottomLabels[index] ?? '', index, x, floor, axisPlan, tickFontSize)}
          </g>
        );
      })}
      {reference(yAt)}
      {showCategoryLabels && useSeriesTicks && renderSeriesLegend(legend, height, legendFont, paint)}
      {tint && <MeasureColorLegend color={tint} fontSize={legendFont} left={left} y={height - 3} />}
    </g>
  );
}

function topRoundedBar(x: number, y: number, barWidth: number, barHeight: number, radius: number): string {
  const r = Math.min(radius, barWidth / 2, barHeight);
  const right = x + barWidth;
  const base = y + barHeight;
  return `M${x},${base} L${x},${y + r} Q${x},${y} ${x + r},${y} L${right - r},${y} Q${right},${y} ${right},${y + r} L${right},${base} Z`;
}

function renderBottomAxisLabels(labels: Scalar[], xAt: (index: number) => number, baseline: number, plan: AxisDensityPlan, fontSize = 10) {
  return labels.map((label, index) => (
    <React.Fragment key={`axis-label-${index}`}>
      {renderBottomAxisLabel(label, index, xAt(index), baseline, plan, fontSize)}
    </React.Fragment>
  ));
}

function renderBottomAxisLabel(label: Scalar, index: number, x: number, baseline: number, plan: AxisDensityPlan, fontSize = 10) {
  if (index % plan.stride !== 0) {return null;}
  const rendered = truncateLabel(label, plan.maxChars);
  const rotated = plan.mode === 'rotated';
  const y = baseline + (rotated ? 12 : 16);
  return (
    <text
      data-axis-label="true"
      data-axis-label-mode={plan.mode}
      x={x}
      y={y}
      transform={rotated ? `rotate(-38 ${x} ${y})` : undefined}
      textAnchor={rotated ? 'end' : 'middle'}
      fill={AXIS_TEXT}
      fontSize={fontSize}
    >
      {rendered !== String(label ?? '') && <title>{label}</title>}
      {rendered}
    </text>
  );
}

function orderGroupedPoints(points: Point[]): Point[] {
  if (!points.some((p) => p.series !== null)) {return points;}
  const { categories, seriesNames } = seriesAndCategories(points);
  const groups = groupPoints(points);
  return categories.flatMap((cat) => seriesNames.flatMap((s) => groups.get(cat)?.get(s) ?? []));
}

function formatPointLabel(value: Scalar, ref: string, fmt?: string | null): string {
  return fmt || !isRatioRef(ref) ? formatScalar(value, undefined, fmt) : formatPercent(value);
}

function formatPercent(value: Scalar): string {
  return typeof value === 'number' && Number.isFinite(value)
    ? uiLang() === 'en' ? `${(value * 100).toFixed(1)}%` : `${(value * 100).toFixed(1).replace('.', ',')} %`
    : formatScalar(value);
}

interface ColumnLayout {
  adds: boolean;
  axisPlan: AxisDensityPlan;
  axisRange?: AxisRangeLook;
  axes?: React.ReactNode;
  baseline: number;
  bottom: number;
  bottomLabels: Scalar[];
  clip?: string;
  floor: number;
  format?: string | null;
  height: number;
  innerHeight: number;
  innerWidth: number;
  left: number;
  legend: LegendPlan | null;
  legendFont: number;
  onPointSelect?: (point: Point) => (() => void) | undefined;
  paint: Paint;
  range: readonly number[];
  reference: (at: (value: number) => number) => React.ReactNode;
  reversed?: boolean;
  right: number;
  shape?: string;
  showCategoryLabels: boolean;
  showDataLabels: boolean;
  showTicks: boolean;
  slotCount: number;
  top: number;
  typeScale: number;
  width: number;
  xAt: (index: number) => number;
}

function signedAxis(ownMax: number, ownMin: number, layout: ColumnLayout, valueRef: string, percent = false) {
  const maxPos = percent ? ownMax : maxOf([ownMax, ...layout.range]);
  const minNeg = percent ? ownMin : minOf([ownMin, ...layout.range]);
  const tickCount = Math.max(2, Math.min(6, Math.floor(layout.innerHeight / 26)));
  const sc = axisScale(maxPos, Math.min(0, minNeg), tickCount, percent ? minNeg < 0 ? undefined : 1 : minNeg < 0 || layout.format ? undefined : niceMax(maxPos), percent ? undefined : layout.axisRange);
  const headroom = !percent && !hasFixedRange(layout.axisRange) && layout.showDataLabels ? Math.min(14, layout.innerHeight / 4) : 0;
  const span = Math.max(sc.max - sc.min, 1e-9);
  const yAt = mirrored((v) => layout.floor - ((v - sc.min) / span) * (layout.innerHeight - headroom), layout.top + layout.floor, layout.reversed);
  const zeroY = yAt(Math.max(sc.min, Math.min(sc.max, 0)));
  const axes = (
    <>
      {renderYTicks(sc.ticks, layout.left, layout.width - layout.right, yAt, (t) => (layout.showTicks ? percent ? `${Math.round(t * 100)}%` : formatAxis(t, valueRef, layout.format) : ''), Math.max(7, 10 * layout.typeScale), (t) => Math.abs(t) < 1e-9)}
      <line x1={layout.left} y1={zeroY} x2={layout.width - layout.right} y2={zeroY} stroke="var(--dv-axis-line, #b9c2cb)" />
    </>
  );
  return { axes, yAt, zeroY };
}

function renderStackedColumns(rows: Point[], valueRef: string, layout: ColumnLayout, percent = false) {
  const { seriesNames, categories } = seriesAndCategories(rows);
  const seriesIndexOf = seriesIndexer(seriesNames);
  const ordered = [...rows].sort((left, right) => seriesIndexOf(seriesKey(left)) - seriesIndexOf(seriesKey(right)));
  const totals = categoryTotals(ordered);
  const posTotals = new Map<string, number>();
  const negTotals = new Map<string, number>();
  const absTotals = new Map<string, number>();
  for (const p of ordered) {
    const cat = categoryKey(p.x);
    const v = numericY(p);
    if (v > 0) {posTotals.set(cat, (posTotals.get(cat) ?? 0) + v);}
    else if (v < 0) {negTotals.set(cat, (negTotals.get(cat) ?? 0) + v);}
    absTotals.set(cat, (absTotals.get(cat) ?? 0) + Math.abs(v));
  }
  const scaleOf = (cat: string) => (percent ? 1 / Math.max(absTotals.get(cat) ?? 0, 1e-9) : 1);
  const maxPos = maxOf(categories.map((cat) => (posTotals.get(cat) ?? 0) * scaleOf(cat)), 0);
  const minNeg = minOf(categories.map((cat) => (negTotals.get(cat) ?? 0) * scaleOf(cat)), 0);
  const hasNeg = minNeg < 0;
  const axis = percent ? null : signedAxis(maxPos, minNeg, layout, valueRef);
  const pctMin = hasNeg ? -1 : 0;
  const pctMax = maxPos > 0 || !hasNeg ? 1 : 0;
  const pctSpan = Math.max(pctMax - pctMin, 1);
  const yAt = axis ? axis.yAt : mirrored((v) => layout.floor - ((v - pctMin) / pctSpan) * layout.innerHeight, layout.top + layout.floor, layout.reversed);
  const zeroY = axis?.zeroY ?? yAt(0);
  const barWidth = Math.max(3, Math.min(64, (layout.innerWidth / Math.max(categories.length, 1)) * 0.68));
  const slotOf = new Map(categories.map((category, index) => [category, index]));
  const labelSize = Math.max(7, 9 * layout.typeScale);
  const markCount = ordered.filter((p) => numericY(p) !== 0).length;
  const textFor = (point: Point) => formatAxis(numericY(point), valueRef, formatOf(point, layout.format));
  const fits = (point: Point, barHeight: number, text = textFor(point)) => barHeight >= labelSize + 3 && text.length * labelSize * 0.58 <= barWidth;
  const posRun = new Map<string, number>();
  const negRun = new Map<string, number>();
  const stackBases = ordered.map((point) => {
    const value = numericY(point);
    if (value === 0) {return 0;}
    const category = categoryKey(point.x);
    const run = value > 0 ? posRun : negRun;
    const before = run.get(category) ?? 0;
    run.set(category, before + value);
    return before;
  });
  const segments = groupPoints(ordered.filter((point) => numericY(point) !== 0));
  const alone = (category: string): boolean => {
    const [only, ...others] = [...segments.get(category)?.values() ?? []].flat();
    return others.length === 0 && Boolean(only) && fits(only, Math.abs(yAt(numericY(only)) - zeroY));
  };
  const percentSteps = Math.max(2, Math.min(5, Math.floor(layout.innerHeight / 30)));
  const percentTicks = percent ? Array.from({ length: percentSteps }, (_, i) => pctMin + (pctSpan * i) / (percentSteps - 1)) : [];

  return (
    <g data-rendered-mark-count={markCount}>
      {percent ? (
        <>
          {renderYTicks(percentTicks, layout.left, layout.width - layout.right, yAt, (t) => (layout.showTicks ? `${Math.round(t * 100)}%` : ''), Math.max(7, 10 * layout.typeScale), (t) => Math.abs(t) < 1e-9)}
          <line x1={layout.left} y1={zeroY} x2={layout.width - layout.right} y2={zeroY} stroke="var(--dv-axis-line, #b9c2cb)" />
        </>
      ) : axis?.axes}
      <g clipPath={layout.clip}>
        {ordered.map((point, index) => {
          const select = layout.onPointSelect;
          const category = categoryKey(point.x);
          const seriesIndex = seriesIndexOf(seriesKey(point));
          const before = stackBases[index] ?? 0;
          const value = numericY(point);
          if (value === 0) {return null;}
          const negative = value < 0;
          const categoryScale = scaleOf(category);
          const yEnd = yAt((before + value) * categoryScale);
          const yStart = yAt(before * categoryScale);
          const barHeight = Math.max(0.5, Math.abs(yStart - yEnd));
          const share = Math.round(Math.abs(value) * categoryScale * 100);
          const x = layout.xAt(slotOf.get(category) ?? 0);
          const text = percent ? `${share}%` : textFor(point);
          const label = `${categoryText(category)}${point.series === null ? '' : ` / ${String(point.series)}`}`;
          return (
            <g key={point.i} {...selectAttrs(select?.(point), label, { selected: point.selected, x, y: layout.reversed ? seriesIndex : -seriesIndex })}>
              <path
                className={percent ? 'dv-bar dv-bar--percent' : 'dv-bar'}
                data-percent-share={percent ? `${share}%` : undefined}
                data-stack-sign={negative ? 'negative' : 'positive'}
                d={`M${x - barWidth / 2},${yEnd} h${barWidth} V${yStart} h${-barWidth} Z`}
                data-stack-category={categoryText(category)}
                fill={layout.paint(seriesIndex, point.series, point.x)}
                opacity={point.muted ? MUTED_OPACITY : undefined}
                stroke="#ffffff"
                strokeWidth={barHeight > 4 ? 0.6 : 0}
              >
                <title>{`${label}: ${formatDetail(value, valueRef, formatOf(point, layout.format))}${percent ? ` (${share}%)` : ''}`}</title>
              </path>
              {layout.showDataLabels && fits(point, barHeight, text) && (
                <text fill={inkOver(layout.paint, seriesIndex, point.series, point.x)} fontSize={labelSize} pointerEvents="none" textAnchor="middle" x={x} y={(yStart + yEnd) / 2 + labelSize * 0.35}>{text}</text>
              )}
            </g>
          );
        })}
        {!percent && layout.showDataLabels && layout.adds && seriesNames.length > 1 && categories.map((category, index) => {
          if (alone(category)) {return null;}
          const total = formatAxis(totals.get(category) ?? 0, valueRef, layout.format);
          return !negTotals.has(category) && total.length * labelSize * 0.58 <= layout.innerWidth / categories.length && (
            <text fill={AXIS_TEXT} fontSize={labelSize} fontWeight="600" key={category} textAnchor="middle" x={layout.xAt(index)} y={yAt(posTotals.get(category) ?? 0) + (layout.reversed ? labelSize + 1 : -4)}>{total}</text>
          );
        })}
      </g>
      {layout.showCategoryLabels && renderBottomAxisLabels(layout.bottomLabels, layout.xAt, layout.floor, layout.axisPlan, Math.max(7, 10 * layout.typeScale))}
      {layout.reference(yAt)}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont, layout.paint)}
    </g>
  );
}

function renderWaterfall(ordered: Point[], valueRef: string, layout: ColumnLayout) {
  let cumulative = 0;
  const steps = ordered.map((point) => {
    const value = numericY(point);
    const start = point.step?.role === 'total' ? 0 : cumulative;
    cumulative = start + value;
    return { end: cumulative, point, start, value };
  });
  const { axes, yAt, zeroY } = signedAxis(maxOf(steps.map((s) => Math.max(s.start, s.end)), 0), minOf(steps.map((s) => Math.min(s.start, s.end)), 0), layout, valueRef);
  const yMin = minOf(steps.map((s) => Math.min(s.start, s.end)), 0);
  const totaled = layout.slotCount > ordered.length;
  const totalX = layout.xAt(ordered.length);
  const barWidth = Math.max(4, Math.min(52, (layout.innerWidth / Math.max(ordered.length + (totaled ? 1 : 0), 1)) * 0.62));
  const labelSize = Math.max(7, 9 * layout.typeScale);
  const tickFontSize = Math.max(7, 10 * layout.typeScale);
  const totalEdges = [yAt(cumulative), zeroY];
  const side = Math.sign(totalX - layout.xAt(0)) * barWidth / 2;

  return (
    <g data-rendered-mark-count={steps.length} data-waterfall-min={Math.round(yMin)}>
      {axes}
      {steps.map((step, index) => {
        const select = layout.onPointSelect;
        const x = layout.xAt(index);
        const yTop = Math.min(yAt(step.start), yAt(step.end));
        const barHeight = Math.max(1, Math.abs(yAt(step.start) - yAt(step.end)));
        const positive = step.value >= 0;
        const label = stepName(step.point);
        const role = step.point.step?.role;
        const value = formatAxis(step.value, valueRef, layout.format);
        return (
          <g key={step.point.i} {...selectAttrs(select?.(step.point), label, { selected: step.point.selected })}>
            <rect
              className="dv-bar"
              data-waterfall-sign={role === 'total' ? undefined : positive ? 'up' : 'down'}
              data-waterfall-step={role}
              fill={role === 'total' ? ACCENT_COLOR : role === 'other' ? '#edc948' : positive ? '#59a14f' : '#e15759'}
              opacity={step.point.muted ? MUTED_OPACITY : undefined}
              height={barHeight}
              rx="1.5"
              width={barWidth}
              x={x - barWidth / 2}
              y={yTop}
            >
              <title>{`${label}: ${formatDetail(step.value, valueRef, layout.format)}${role === 'total' ? '' : ` (${tr('acumulado', 'running total')} ${formatDetail(step.end, valueRef, layout.format)})`}`}</title>
            </rect>
            {index < layout.slotCount - 1 && (
              <line stroke="var(--dv-grid, #9aa6b2)" strokeDasharray="2 2" x1={x + side} x2={layout.xAt(index + 1) - side} y1={yAt(step.end)} y2={yAt(step.end)} />
            )}
            {layout.showDataLabels && value.length * labelSize * 0.58 <= layout.innerWidth / layout.slotCount && (
              <text fill={AXIS_TEXT} fontSize={labelSize} fontWeight="500" textAnchor="middle" x={x} y={positive === Boolean(layout.reversed) ? yTop + barHeight + labelSize + 1 : yTop - 4}>{value}</text>
            )}
            {layout.showCategoryLabels && renderBottomAxisLabel(layout.bottomLabels[index] ?? label, index, x, layout.floor, layout.axisPlan, tickFontSize)}
          </g>
        );
      })}
      {totaled && (
        <g data-waterfall-total={cumulative}>
          <rect className="dv-bar" fill={ACCENT_COLOR} height={Math.max(1, Math.abs(yAt(cumulative) - zeroY))} rx="1.5" width={barWidth} x={totalX - barWidth / 2} y={Math.min(...totalEdges)}>
            <title>{`Total: ${formatDetail(cumulative, valueRef, layout.format)}`}</title>
          </rect>
          {layout.showDataLabels && (
            <text fill={AXIS_TEXT} fontSize={labelSize} fontWeight="600" textAnchor="middle" x={totalX} y={layout.reversed ? Math.max(...totalEdges) + labelSize + 1 : Math.min(...totalEdges) - 4}>{formatAxis(cumulative, valueRef, layout.format)}</text>
          )}
          {layout.showCategoryLabels && renderBottomAxisLabel('Total', 0, totalX, layout.floor, layout.axisPlan, tickFontSize)}
        </g>
      )}
    </g>
  );
}

interface RibbonSegment {
  after: number;
  before: number;
  point?: Point;
  series: string;
  value: number;
}

function renderRibbon(ordered: Point[], valueRef: string, layout: ColumnLayout) {
  const { seriesNames, categories } = seriesAndCategories(ordered);
  const seriesIndexOf = seriesIndexer(seriesNames);
  const groups = groupPoints(ordered);
  const pointOf = (cat: string, s: string) => groups.get(cat)?.get(s)?.[0];
  const segmentsByCategory = categories.map((category) => {
    const entries = seriesNames.map((series) => {
      const point = pointOf(category, series);
      return { point, series, value: point ? numericY(point) : 0 };
    });
    const pos = entries.filter((e) => e.value >= 0).sort((a, b) => b.value - a.value);
    const neg = entries.filter((e) => e.value < 0).sort((a, b) => a.value - b.value);
    let posCur = 0;
    let negCur = 0;
    const segments: RibbonSegment[] = [
      ...pos.map((e) => {
        const seg = { after: posCur + e.value, before: posCur, point: e.point, series: e.series, value: e.value };
        posCur += e.value;
        return seg;
      }),
      ...neg.map((e) => {
        const seg = { after: negCur + e.value, before: negCur, point: e.point, series: e.series, value: e.value };
        negCur += e.value;
        return seg;
      }),
    ];
    return { bySeries: new Map(segments.map((seg) => [seg.series, seg])), category, maxPos: posCur, minNeg: negCur, segments };
  });
  const maxPos = maxOf(segmentsByCategory.map((e) => e.maxPos), 0);
  const minNeg = minOf(segmentsByCategory.map((e) => e.minNeg), 0);
  const { axes, yAt } = signedAxis(maxPos, minNeg, layout, valueRef);
  const columnWidth = Math.max(10, Math.min(56, (layout.innerWidth / Math.max(categories.length, 1)) * 0.42));
  const side = Math.sign(layout.xAt(1) - layout.xAt(0)) * columnWidth / 2;
  const segmentOf = (ci: number, s: string) => segmentsByCategory[ci]?.bySeries.get(s);
  const select = layout.onPointSelect;
  let bandCount = 0;

  return (
    <g data-ribbon-categories={categories.length} data-rendered-mark-count={ordered.filter((p) => numericY(p) !== 0).length}>
      {axes}
      {categories.slice(0, -1).map((category, ci) => {
        const leftX = layout.xAt(ci) + side;
        const rightX = layout.xAt(ci + 1) - side;
        return seriesNames.map((series, si) => {
          const leftSeg = segmentOf(ci, series);
          const rightSeg = segmentOf(ci + 1, series);
          if (!leftSeg && !rightSeg) {return null;}
          bandCount += 1;
          const muted = Boolean(leftSeg?.point?.muted && rightSeg?.point?.muted);
          return (
            <polygon
              className="dv-ribbon-band"
              data-ribbon-series={series}
              fill={layout.paint(si, series)}
              fillOpacity={muted ? '0.1' : '0.3'}
              key={`${category}-${series}`}
              points={`${leftX},${yAt(leftSeg?.before ?? 0)} ${rightX},${yAt(rightSeg?.before ?? 0)} ${rightX},${yAt(rightSeg?.after ?? 0)} ${leftX},${yAt(leftSeg?.after ?? 0)}`}
            >
              <title>{`${categoryText(category)} → ${categoryText(categories[ci + 1] ?? '')} · ${series}: ${formatDetail(leftSeg?.value ?? 0, valueRef, layout.format)} → ${formatDetail(rightSeg?.value ?? 0, valueRef, layout.format)}`}</title>
            </polygon>
          );
        });
      })}
      {segmentsByCategory.map((entry, ci) => {
        const x = layout.xAt(ci);
        const categoryName = categoryText(entry.category);
        return (
          <g key={entry.category}>
            {entry.segments.map((seg) => {
              if (seg.value === 0) {return null;}
              const y0 = yAt(seg.before);
              const y1 = yAt(seg.after);
              const label = `${categoryName} / ${seg.series}`;
              const point = seg.point;
              return (
                <rect
                  className="dv-bar dv-ribbon-column"
                  data-stack-sign={seg.value < 0 ? 'negative' : 'positive'}
                  fill={layout.paint(seriesIndexOf(seg.series), seg.series)}
                  height={Math.max(1, Math.abs(y0 - y1))}
                  key={seg.series}
                  opacity={point?.muted ? MUTED_OPACITY : undefined}
                  width={columnWidth}
                  x={x - columnWidth / 2}
                  y={Math.min(y0, y1)}
                  {...selectAttrs(point ? select?.(point) : undefined, label, { selected: point?.selected, x, y: layout.reversed ? seriesIndexOf(seg.series) : -seriesIndexOf(seg.series) })}
                >
                  <title>{`${label}: ${formatDetail(seg.value, valueRef, layout.format)}`}</title>
                </rect>
              );
            })}
            <text textAnchor="middle" x={x} y={layout.floor + 14} fill={AXIS_TEXT} fontSize={Math.max(7, 10 * layout.typeScale)}>
              <title>{categoryName}</title>
              {truncateLabel(compactCategoryLabel(categoryName), 12)}
            </text>
          </g>
        );
      })}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont, layout.paint)}
      <g data-ribbon-bands={bandCount} />
    </g>
  );
}

function renderStackedArea(ordered: Point[], valueRef: string, layout: ColumnLayout, percent = false) {
  const { seriesNames, categories } = seriesAndCategories(ordered);
  const groups = groupPoints(ordered);
  const valueOf = (cat: string, s: string) => {
    const pt = groups.get(cat)?.get(s)?.[0];
    return pt ? numericY(pt) : 0;
  };
  const bands = categories.map((cat) => {
    const scale = percent ? 1 / Math.max(seriesNames.reduce((sum, s) => sum + Math.abs(valueOf(cat, s)), 0), 1e-9) : 1;
    let pos = 0;
    let neg = 0;
    return seriesNames.map((s) => {
      const val = valueOf(cat, s) * scale;
      if (val < 0) {
        const before = neg;
        neg += val;
        return { after: neg, before };
      }
      const before = pos;
      pos += val;
      return { after: pos, before };
    });
  });
  const maxPos = maxOf(bands.flatMap((row) => row.map((b) => Math.max(b.before, b.after))), 0);
  const minNeg = minOf(bands.flatMap((row) => row.map((b) => Math.min(b.before, b.after))), 0);
  const { axes, yAt } = signedAxis(percent && maxPos > 0 ? 1 : maxPos, minNeg, layout, valueRef, percent);
  const xAt2 = layout.xAt;
  const select = layout.onPointSelect;

  return (
    <g data-stacked-area-series={seriesNames.length} data-rendered-mark-count={ordered.length}>
      {axes}
      <g clipPath={layout.clip}>
        {seriesNames.map((series, si) => {
          const [topPoints, bottomPoints] = (['after', 'before'] as const).map((edge) => stepped(categories.map((_, ci) => [xAt2(ci), yAt(bands[ci]?.[si]?.[edge] ?? 0)] as const), layout.shape));
          const peak = maxOf(categories.map((_, ci) => bands[ci]?.[si]?.after ?? 0));
          return (
            <g key={series}>
              <polygon className="dv-stacked-area-band" data-stacked-area-series={series} fill={layout.paint(si, series)} fillOpacity="0.55" points={`${topPoints.join(' ')} ${[...bottomPoints].reverse().join(' ')}`}>
                <title>{tr(`${series}: máx ${percent ? `${Math.round(peak * 100)}%` : formatDetail(peak, valueRef, layout.format)} acumulado`, `${series}: max ${percent ? `${Math.round(peak * 100)}%` : formatDetail(peak, valueRef, layout.format)} cumulative`)}</title>
              </polygon>
              <polyline fill="none" points={topPoints.join(' ')} stroke={layout.paint(si, series)} strokeWidth="1.5" />
            </g>
          );
        })}
        {ordered.map((point) => {
          const slot = categories.indexOf(categoryKey(point.x));
          const series = seriesNames.indexOf(seriesKey(point));
          const band = bands[slot]?.[series];
          if (!band) {return null;}
          const label = `${categoryText(point.x)} / ${seriesKey(point)}`;
          return (
            <circle cx={xAt2(slot)} cy={yAt(band.after)} fill={layout.paint(series, point.series)} fillOpacity={point.muted ? MUTED_OPACITY : 1} key={point.i} r={categories.length > 40 ? 1.5 : 3}
              {...selectAttrs(select?.(point), label, { selected: point.selected, x: xAt2(slot), y: layout.reversed ? series : -series })}>
              <title>{`${label}: ${valueText(point, formatDetail(numericY(point), valueRef, formatOf(point, layout.format)))}${percent && !point.filled ? ` (${Math.round(Math.abs(band.after - band.before) * 100)}%)` : ''}`}</title>
            </circle>
          );
        })}
      </g>
      {layout.showCategoryLabels && renderBottomAxisLabels(layout.bottomLabels, xAt2, layout.floor, layout.axisPlan, Math.max(7, 10 * layout.typeScale))}
      {layout.reference(yAt)}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont, layout.paint)}
    </g>
  );
}

