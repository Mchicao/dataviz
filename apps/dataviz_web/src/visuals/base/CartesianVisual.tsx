import React from 'react';
import type { InterpretedRole, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, formatScalar } from './data';
import { planAxisDensity, truncateLabel } from './axisDensity';
import type { AxisDensityPlan } from './axisDensity';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  FALLBACK_PLOT,
  GRID_COLOR,
  axisScale,
  compactCategoryLabel,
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
  useVisualMeta,
} from './chartPrimitives';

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

const numericY = (p: Point): number => numericOf(p.y);
const numericX = (p: Point): number => numericOf(p.x);

const NULL_CATEGORY_KEY = '\u0000';
const categoryKey = (x: Scalar): string => (x === null ? NULL_CATEGORY_KEY : String(x));
const categoryText = (x: Scalar): string => (x === null || x === NULL_CATEGORY_KEY ? '(Blank)' : String(x));
const barCategoryText = (x: Scalar): string => (x === '' ? 'Total' : categoryText(x));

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

const seriesAndCategories = (pts: Point[]) => ({
  categories: [...new Set(pts.map((p) => categoryKey(p.x)).filter(Boolean))],
  seriesNames: [...new Set(pts.map((p) => String(p.series ?? '')).filter((n) => n.trim().length > 0))].sort(),
});

const renderYTicks = (
  ticks: number[],
  left: number,
  rightEdge: number,
  yAt: (v: number) => number,
  labelOf: (t: number) => string,
  fontSize: number,
  solidAt?: (t: number) => boolean,
) => ticks.map((tick) => {
  const y = yAt(tick);
  return (
    <g key={tick}>
      <line x1={left} y1={y} x2={rightEdge} y2={y} stroke={GRID_COLOR} strokeDasharray={solidAt?.(tick) ? undefined : '3 3'} />
      <text x={left - 6} y={y + 3.5} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSize}>
        {labelOf(tick)}
      </text>
    </g>
  );
});

export const CartesianVisual: React.FC<CartesianVisualProps> = ({ visual, variant, onDataSelect }) => {
  const { ref, width, height, typeScale: measuredScale, sid, title } = useVisualMeta(visual);
  const typeScale = width >= 260 && height >= 180 ? Math.max(1.1, measuredScale) : measuredScale;
  const { roles } = visual;
  const exactRole = (names: readonly string[]) => roleByNames(roles, names);
  const measureRole = (names: readonly string[]) => roleByNames(roles, names, 'measure:');
  const fieldRole = (names: readonly string[]) => roleByNames(roles, names, 'field:');

  const properties = visual.properties ?? {};
  const showDataLabels = properties.show_data_labels !== false;
  const showCategoryLabels = properties.show_category_labels !== false;

  const horizontal = (variant === 'bar' || variant === 'stacked_bar' || variant === 'percent_stacked_bar')
    && !measureRole(['y_axis']);
  const labelRole = exactRole(['label']);
  const valRole = measureRole(['value', 'y'])
    ?? (horizontal ? measureRole(['x_axis']) : measureRole(['y_axis']))
    ?? Object.entries(roles).find(([name, role]) => name !== 'label' && role.ref.startsWith('measure:'))?.[1]
    ?? fieldRole(['value', horizontal ? 'x_axis' : 'y_axis'])
    ?? labelRole;
  const seriesRole = fieldRole(['series', 'color', 'x_axis_2', 'y_axis_2']);
  const categoryCandidates = horizontal
    ? [exactRole(['category']), exactRole(['y_axis']), exactRole(['y_axis_2'])]
    : [exactRole(['category']), exactRole(['x_axis']), exactRole(['x_axis_2'])];
  const fieldRoles = Object.values(roles).filter(
    (role) => role !== valRole && role !== seriesRole && role.ref.startsWith('field:'),
  );
  const allCatCandidates = [...categoryCandidates, ...fieldRoles];
  const catRole = allCatCandidates.find(hasDisplayValues) ?? allCatCandidates.find(Boolean);

  const rawPoints = buildPoints(roleColumn(catRole), roleColumn(valRole), roleColumn(seriesRole), roleColumn(labelRole));
  const density = reduceTemporalDensity(rawPoints);
  const { points } = density;
  const { yMin, yMax } = extent(points.map((p) => p.y));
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
        const selectedValue = selectionValueForPoint(point);
        if (typeof selectedValue === 'string' || typeof selectedValue === 'number') {
          onDataSelect(visual, selectionRef, selectedValue, point.i);
        }
      }
    : undefined;

  if (points.length === 0) {
    return <EmptyVisual className="dv-cartesian" detail="0 points" reason="no data" ref={ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  return (
    <ChartFrame
      className={`dv-cartesian dv-cartesian--${orientation}`}
      desc={`${variant} chart of ${valRole?.ref ?? 'value'} by ${catRole?.ref ?? 'index'}; ${points.length} points${density.mode === 'sampled' ? `, sampled from ${density.sourceCount} source points` : ''}${density.mode === 'sampled_top_series' ? `, top ${density.visibleSeries} series by magnitude, sampled from ${density.sourceCount} source points` : ''}, range ${formatScalar(yMin, valRole?.ref, visual.format_string)} to ${formatScalar(yMax, valRole?.ref, visual.format_string)}.`}
      height={height}
      note={
        density.mode === 'sampled' ? `Sampled · ${points.length} of ${density.sourceCount} points`
        : density.mode === 'sampled_top_series' ? `Sampled · top ${density.visibleSeries} series · ${points.length} of ${density.sourceCount} points`
        : undefined
      }
      ref={ref}
      sectionProps={{
        'data-density-mode': density.mode,
        'data-rendered-mark-count': points.length,
        'data-source-mark-count': density.sourceCount,
        'data-visible-series-count': density.visibleSeries,
      }}
      sid={sid}
      svgTitle={`${title} (${variant})`}
      title={title === 'waterfallChart' && valRole && catRole
        ? `${valRole.ref.split(/[:.]/).at(-1)} por ${catRole.ref.split(/[:.]/).at(-1)}` : title}
      typeScale={typeScale}
      width={width}
    >
      {horizontal
        ? renderHorizontalBars(points, valRole?.ref ?? '', labelRole?.ref ?? '', variant, selectPoint, width, height, typeScale, showDataLabels, showCategoryLabels, visual.format_string)
        : renderVerticalChart(points, catRole?.ref ?? '', valRole?.ref ?? '', variant, selectPoint, selectionValueForPoint, width, height, typeScale, showDataLabels, showCategoryLabels, visual.format_string)}
    </ChartFrame>
  );
};

export function reduceTemporalDensity(points: Point[], limit = TEMPORAL_DENSITY_LIMIT): DensityResult {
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

  const kept: Point[] = [];
  for (const group of bySeries.values()) {
    const stride = Math.ceil(group.length / densityLimit);
    for (let index = 0; index < group.length; index += stride) {
      kept.push(group[index]);
    }
    if ((group.length - 1) % stride !== 0) {
      kept.push(group[group.length - 1]);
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

function buildPoints(xs: Scalar[], ys: Scalar[], series: Scalar[] = [], labels: Scalar[] = []): Point[] {
  const n = Math.max(xs.length, ys.length, series.length, labels.length);
  return Array.from({ length: n }, (_, i) => ({
    i,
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
  onPointSelect?: (point: Point) => void,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  showDataLabels = true,
  showCategoryLabels = true,
  fmt?: string | null,
) {
  if ((variant === 'stacked_bar' || variant === 'percent_stacked_bar')
    && points.some((p) => p.series !== null && String(p.series).trim() !== '')) {
    return renderStackedHorizontalBars(points, valueRef, width, height, typeScale, onPointSelect, variant === 'percent_stacked_bar', fmt);
  }
  const MAX_VISIBLE_BARS = 30;
  const visiblePoints = points.length > MAX_VISIBLE_BARS
    ? [...points].sort((a, b) => numericY(b) - numericY(a)).slice(0, MAX_VISIBLE_BARS)
    : points;
  const right = 16;
  const top = points.length > visiblePoints.length ? 26 : 12;
  const bottom = 32;
  const values = visiblePoints.map(numericY);
  const max = niceMax(maxOf(values));
  const band = (height - top - bottom) / Math.max(visiblePoints.length, 1);
  const barHeight = Math.max(3, Math.min(42, band * 0.62));
  const labelFontSize = Math.max(9, Math.min(13, band * 0.3));
  const longestLabel = maxOf(visiblePoints.map((p) => {
    const s = String(p.series ?? '').trim();
    return `${barCategoryText(p.x)}${s ? ` / ${s}` : ''}`.length;
  }), 4);
  const left = Math.min(Math.max(64, Math.min(longestLabel, 18) * labelFontSize * 0.52 + 16), width * 0.4);
  const innerWidth = width - left - right;
  const tickCount = Math.max(2, Math.min(6, Math.floor(innerWidth / 70)));
  const scale = axisScale(maxOf(values), minOf(values, 0), tickCount, fmt ? undefined : max);
  const valueLabels = visiblePoints.map((point) => formatAxis(numericY(point), valueRef, fmt));
  const labelRoom = scale.min < 0 && showDataLabels
    ? Math.min(values.reduce((room, value, index) => (value < 0 ? Math.max(room, valueLabels[index]?.length ?? 0) : room), 0) * 5.4 + 8, innerWidth / 3)
    : 0;
  const xAt = (value: number) => left + labelRoom + ((value - scale.min) / (scale.max - scale.min)) * (innerWidth - labelRoom);

  return (
    <g data-rendered-mark-count={visiblePoints.length} data-omitted-mark-count={points.length - visiblePoints.length}>
      {points.length > visiblePoints.length && (
        <text x={left} y="14" fill="var(--dv-axis-text, #5f6b76)" fontSize={Math.max(8, 10 * typeScale)}>
          {`Top ${visiblePoints.length} of ${points.length} by value`}
        </text>
      )}
      {scale.ticks.map((tick) => {
        const x = xAt(tick);
        return (
          <g key={tick}>
            <line x1={x} y1={top} x2={x} y2={height - bottom} stroke="var(--dv-grid, #dde3e9)" strokeDasharray={tick === 0 ? undefined : '3 3'} />
            <text x={x} y={height - 10} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 10 * typeScale)}>
              {formatAxis(tick, valueRef, fmt)}
            </text>
          </g>
        );
      })}
      {visiblePoints.map((point, index) => {
        const y = top + index * band + (band - barHeight) / 2;
        const value = numericY(point);
        const zero = xAt(0);
        const edge = xAt(value);
        const barWidth = Math.abs(edge - zero);
        const dir = value < 0 ? -1 : 1;
        const near = dir > 0 ? 'end' : 'start';
        const far = dir > 0 ? 'start' : 'end';
        const valueLabel = valueLabels[index] ?? '';
        const label = point.label === null ? '' : formatPercent(point.label);
        const categoryLabel = point.series === null || String(point.series).trim() === ''
          ? barCategoryText(point.x)
          : `${barCategoryText(point.x)} / ${String(point.series)}`;
        return (
          <g key={point.i} {...selectAttrs(onPointSelect ? () => onPointSelect(point) : undefined, categoryLabel)}>
            {showCategoryLabels && (
              <text x={left - 8} y={y + barHeight / 2 + labelFontSize * 0.34} textAnchor="end" fill={AXIS_TEXT} fontSize={Math.max(7, labelFontSize)}>
                <title>{categoryLabel}</title>
                {truncateLabel(categoryLabel, 18)}
              </text>
            )}
            <rect className="dv-bar" x={Math.min(zero, edge)} y={y} width={barWidth} height={barHeight} fill={ACCENT_COLOR} rx="2">
              <title>{`${categoryLabel}: ${formatDetail(value, valueRef, fmt)}${label ? ` (${label})` : ''}`}</title>
            </rect>
            {label ? (
              <text x={barWidth > 54 ? edge - dir * 5 : zero + dir * 4} y={y + barHeight / 2 + 3} textAnchor={barWidth > 54 ? near : far} fill="#ffffff" fontSize={Math.max(8, 10 * typeScale)} fontWeight="600">
                {labelRef ? label : ''}
              </text>
            ) : showDataLabels && (
              <text x={edge + dir * 5} y={y + barHeight / 2 + 3.5} textAnchor={dir < 0 ? 'end' : undefined} fill={AXIS_TEXT} fontSize={Math.max(7, 9.5 * typeScale)} fontWeight="500">
                {valueLabel}
              </text>
            )}
          </g>
        );
      })}
      <line x1={left} y1={height - bottom} x2={width - right} y2={height - bottom} stroke="var(--dv-grid, #c9ced3)" />
    </g>
  );
}

function renderStackedHorizontalBars(
  points: Point[],
  valueRef: string,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  onPointSelect?: (point: Point) => void,
  percent = false,
  fmt?: string | null,
) {
  const { seriesNames, categories } = seriesAndCategories(points);
  const groups = groupPoints(points);
  const totals = categoryTotals(points);
  const orderedCategories = categories;
  const rawMax = maxOf(orderedCategories.map((cat) => totals.get(cat) ?? 0), 0);
  const max = percent ? 1 : niceMax(rawMax);
  const scaleOf = (cat: string) => (percent ? 1 / Math.max(totals.get(cat) ?? 0, 1e-9) : 1);
  const legendFont = Math.max(7, 9.5 * typeScale);
  const legend = planLegend(seriesNames, width, height, legendFont);
  const top = 14;
  const bottom = 28 + (legend?.height ?? 16);
  const band = (height - top - bottom) / Math.max(orderedCategories.length, 1);
  const barHeight = Math.max(3, Math.min(42, band * 0.62));
  const labelFontSize = Math.max(9, Math.min(13, band * 0.3));
  const longest = maxOf(orderedCategories.map((cat) => cat.length), 4);
  const left = Math.min(Math.max(64, Math.min(longest, 18) * labelFontSize * 0.52 + 16), width * 0.4);
  const right = 16;
  const innerWidth = width - left - right;
  const tickCount = Math.max(2, Math.min(6, Math.floor(innerWidth / 70)));
  const ticks = Array.from({ length: tickCount }, (_, i) => (max * i) / (tickCount - 1));
  const markCount = points.filter((p) => numericY(p) > 0).length;

  return (
    <g data-rendered-mark-count={markCount}>
      {ticks.map((tick) => {
        const x = left + (tick / max) * innerWidth;
        return (
          <g key={tick}>
            <line x1={x} y1={top} x2={x} y2={height - bottom} stroke="var(--dv-grid, #dde3e9)" strokeDasharray={tick === 0 ? undefined : '3 3'} />
            <text x={x} y={height - bottom + 14} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 10 * typeScale)}>
              {percent ? `${Math.round(tick * 100)}%` : formatAxis(tick, valueRef, fmt)}
            </text>
          </g>
        );
      })}
      {orderedCategories.map((category, categoryIndex) => {
        const y = top + categoryIndex * band + (band - barHeight) / 2;
        let cursor = 0;
        return (
          <g key={category}>
            <text x={left - 8} y={y + barHeight / 2 + labelFontSize * 0.34} textAnchor="end" fill={AXIS_TEXT} fontSize={Math.max(7, labelFontSize)}>
              <title>{categoryText(category)}</title>
              {truncateLabel(categoryText(category), 18)}
            </text>
            {seriesNames.map((seriesName, seriesIndex) => {
              const point = groups.get(category)?.get(seriesName)?.[0];
              const value = point ? numericY(point) : 0;
              const scaledCursor = cursor * scaleOf(category);
              const segmentWidth = (Math.max(0, value) * scaleOf(category) / max) * innerWidth;
              const segmentLeft = left + (scaledCursor / max) * innerWidth;
              cursor += value;
              if (!point || segmentWidth <= 0) {return null;}
              return (
                <rect
                  className={percent ? 'dv-bar dv-bar--percent' : 'dv-bar'}
                  data-percent-share={percent ? `${Math.round(value * scaleOf(category) * 100)}%` : undefined}
                  fill={seriesColor(seriesIndex)}
                  height={barHeight}
                  key={`${category}-${seriesName}`}
                  onClick={onPointSelect ? () => onPointSelect(point) : undefined}
                  rx="1.5"
                  width={segmentWidth}
                  x={segmentLeft}
                  y={y}
                >
                  <title>{`${category} / ${seriesName}: ${formatDetail(value, valueRef, fmt)}`}</title>
                </rect>
              );
            })}
            <text fill={AXIS_TEXT} fontSize={Math.max(7, 9.5 * typeScale)} textAnchor="start" x={Math.min(left + (cursor / max) * innerWidth + 5, width - right - 4)} y={y + barHeight / 2 + 3}>
              {percent ? '100%' : formatAxis(totals.get(category) ?? 0, valueRef, fmt)}
            </text>
          </g>
        );
      })}
      <line x1={left} y1={height - bottom} x2={width - right} y2={height - bottom} stroke="var(--dv-grid, #c9ced3)" />
      {renderSeriesLegend(legend, height, legendFont)}
    </g>
  );
}

function renderVerticalChart(
  points: Point[],
  categoryRef: string,
  valueRef: string,
  variant: CartesianVariant,
  onPointSelect?: (point: Point) => void,
  selectionValueForPoint: (point: Point) => Scalar = (point) => point.x,
  width = FALLBACK_PLOT.width,
  height = FALLBACK_PLOT.height,
  typeScale = 1,
  showDataLabels = true,
  showCategoryLabels = true,
  fmt?: string | null,
) {
  const ordered = variant === 'bar' || variant === 'column' ? orderGroupedPoints(points) : points;
  const ratio = isRatioRef(valueRef);
  const values = ordered.map(numericY);
  const maxValue = maxOf(values);
  const max = ratio ? Math.max(0.01, Math.ceil(maxValue * 100) / 100) : niceMax(maxValue);
  const { seriesNames } = seriesAndCategories(ordered);
  const seriesIndexOf = seriesIndexer(seriesNames);
  const useSeriesTicks = (variant === 'bar' || variant === 'column')
    && ordered.some((p) => p.series !== null && String(p.series).trim() !== '');
  const bottomLabels = ordered.map((p) => compactCategoryLabel(useSeriesTicks ? p.series ?? categoryText(p.x) : p.x === '' ? '' : categoryText(p.x)));

  const legendFont = Math.max(7, 9.5 * typeScale);
  const hasLegend = seriesNames.length > 0 && (
    variant === 'scatter'
    || (showCategoryLabels && useSeriesTicks)
    || variant === 'stacked_column'
    || variant === 'percent_stacked_column'
    || variant === 'ribbon'
    || variant === 'stacked_area'
  );
  const legend = hasLegend ? planLegend(seriesNames, width, height, legendFont) : null;
  const legendHeight = legend?.height ?? 0;

  const right = 16;
  const top = useSeriesTicks ? 26 : 14;
  const bottomEstimate = useSeriesTicks ? Math.max(54, 18 + legendHeight) : 34 + legendHeight;
  const innerHeightEstimate = height - top - bottomEstimate;
  const tickBudget = Math.max(2, Math.min(6, Math.floor(innerHeightEstimate / 26)));
  const tickCount = ratio && max <= 0.3
    ? Math.max(2, Math.min(Math.round(max / 0.02) + 1, tickBudget * 2))
    : tickBudget;
  const scale = axisScale(maxValue, variant === 'waterfall' ? 0 : minOf(values, 0), tickCount, fmt ? undefined : max);
  const ticks = scale.ticks;
  const maxTickChars = maxOf(ticks.map((t) => formatAxis(t, valueRef, fmt).length), 2);
  const left = Math.min(Math.max(38, maxTickChars * 6.2 + 16), width * 0.35);
  const PLOT_FLOOR = 44;
  const rotatedSpace = useSeriesTicks ? 0 : Math.max(0, Math.min(52, height - top - PLOT_FLOOR));
  const axisPlan = planAxisDensity(bottomLabels, width - left - right, rotatedSpace);
  const baseBottom = useSeriesTicks
    ? Math.max(34, 12 + legendHeight)
    : variant === 'stacked_column' || variant === 'percent_stacked_column'
      ? Math.max(34, 12 + legendHeight)
      : variant === 'ribbon' || variant === 'stacked_area'
        ? 22 + legendHeight
        : variant === 'scatter'
          ? 24 + legendHeight
          : axisPlan.mode === 'rotated' ? rotatedSpace + 8 : 34;
  const bottom = Math.min(baseBottom, Math.max(24, height - top - PLOT_FLOOR));
  const innerHeight = height - top - bottom;
  const innerWidth = width - left - right;
  const xAt = (index: number) => left + ((index + 0.5) / Math.max(ordered.length, 1)) * innerWidth;
  const floor = height - bottom;
  const labelRoom = scale.min < 0 && showDataLabels ? Math.min(14, innerHeight / 3) : 0;
  const headroom = showDataLabels ? Math.min(12, innerHeight / 3) : 0;
  const yAt = (value: number) => floor - labelRoom - ((value - scale.min) / (scale.max - scale.min)) * (innerHeight - labelRoom - headroom);
  const baseline = yAt(0);
  const tickFontSize = Math.max(7, 10 * typeScale);

  const axes = (
    <>
      {renderYTicks(ticks, left, width - right, yAt, (t) => formatAxis(t, valueRef, fmt), tickFontSize, (t) => t === 0)}
      <line x1={left} y1={baseline} x2={width - right} y2={baseline} stroke="var(--dv-axis-line, #b9c2cb)" />
    </>
  );

  if (variant === 'scatter') {
    const numericXs = ordered.map(numericX);
    const minX = minOf(numericXs);
    const spanX = Math.max(maxOf(numericXs) - minX, 1);
    const numericYs = ordered.map(numericY);
    const minScatterY = minOf(numericYs, 0);
    const maxScatterY = maxOf(numericYs, 0);
    const spanScatterY = Math.max(maxScatterY - minScatterY, 1);
    const scatterY = (v: number) => top + ((maxScatterY - v) / spanScatterY) * innerHeight;
    const xTicks = Array.from({ length: 6 }, (_, i) => minX + (spanX * i) / 5);
    const yTicks = Array.from({ length: 6 }, (_, i) => minScatterY + (spanScatterY * i) / 5);
    const zeroY = scatterY(Math.max(0, minScatterY));
    return (
      <g>
        {renderYTicks(yTicks, left, width - right, scatterY, (t) => formatAxis(t, valueRef, fmt), tickFontSize)}
        <line x1={left} y1={zeroY} x2={width - right} y2={zeroY} stroke={AXIS_TEXT} />
        {xTicks.map((tick) => (
          <text fill={AXIS_TEXT} fontSize={tickFontSize} key={tick} textAnchor="middle" x={left + ((tick - minX) / spanX) * innerWidth} y={floor + 14}>
            {formatAxis(tick, categoryRef)}
          </text>
        ))}
        {ordered.map((point) => {
          const seriesIndex = seriesIndexOf(seriesKey(point));
          return (
            <circle
              key={point.i}
              cx={left + ((numericX(point) - minX) / spanX) * innerWidth}
              cy={scatterY(numericY(point))}
              r="3.5"
              fill={seriesColor(seriesIndex)}
              {...selectAttrs(onPointSelect ? () => onPointSelect(point) : undefined, selectionValueForPoint(point), false)}
            >
              <title>{`${formatAxis(numericX(point), categoryRef)}, ${formatDetail(numericY(point), valueRef, fmt)}${point.series === null ? '' : ` / ${String(point.series)}`}`}</title>
            </circle>
          );
        })}
        {renderSeriesLegend(legend, height, legendFont)}
      </g>
    );
  }

  const colLayout: ColumnLayout = {
    axes, axisPlan, baseline, bottom, bottomLabels, floor, format: fmt, height, innerHeight, innerWidth, left,
    legend, legendFont, onPointSelect, right, top, typeScale, width, xAt,
  };

  if (variant === 'stacked_column' || variant === 'percent_stacked_column') {
    return renderStackedColumns(ordered, valueRef, colLayout, variant === 'percent_stacked_column');
  }
  if (variant === 'ribbon') {return renderRibbon(ordered, valueRef, colLayout);}
  if (variant === 'waterfall') {return renderWaterfall(ordered, valueRef, colLayout);}
  if (variant === 'stacked_area') {return renderStackedArea(ordered, valueRef, colLayout);}

  if (variant === 'line' || variant === 'area') {
    const path = ordered.map((p, i) => `${xAt(i)},${yAt(numericY(p))}`).join(' ');
    return (
      <g>
        {axes}
        {variant === 'area' && <polygon points={`${left},${baseline} ${path} ${xAt(ordered.length - 1)},${baseline}`} fill={ACCENT_COLOR} fillOpacity="0.22" />}
        <polyline points={path} fill="none" stroke={ACCENT_COLOR} strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" />
        {showCategoryLabels && renderBottomAxisLabels(bottomLabels, xAt, floor, axisPlan, tickFontSize)}
        {showDataLabels && ordered.length <= 30 && ordered.map((point, index) => (
          <text key={`dl-${point.i}`} x={xAt(index)} y={yAt(numericY(point)) - 7} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 8.5 * typeScale)} fontWeight="500">
            {formatAxis(numericY(point), valueRef, fmt)}
          </text>
        ))}
        {onPointSelect && ordered.map((point, index) => (
          <circle
            key={point.i}
            cx={xAt(index)}
            cy={yAt(numericY(point))}
            r="4"
            fill={ACCENT_COLOR}
            {...selectAttrs(() => onPointSelect(point), categoryText(point.x), false)}
          />
        ))}
      </g>
    );
  }

  const barWidth = Math.max(3, Math.min(52, (innerWidth / Math.max(ordered.length, 1)) * 0.62));
  if (variant === 'lollipop') {
    return (
      <g>
        {axes}
        {ordered.map((point, index) => {
          const x = xAt(index);
          const value = numericY(point);
          const y = yAt(value);
          const tip = `${categoryText(point.x)}: ${formatDetail(value, valueRef, fmt)}`;
          return (
            <g key={point.i} {...selectAttrs(onPointSelect ? () => onPointSelect(point) : undefined, categoryText(point.x), false)}>
              <line stroke={ACCENT_COLOR} strokeLinecap="round" strokeWidth={2.5} x1={x} x2={x} y1={y} y2={baseline}>
                <title>{tip}</title>
              </line>
              <circle className="dv-lollipop-head" cx={x} cy={y} fill={seriesColor(0)} r={Math.max(3.5, Math.min(6, barWidth / 4))}>
                <title>{tip}</title>
              </circle>
              {!useSeriesTicks && renderBottomAxisLabel(bottomLabels[index] ?? '', index, x, floor, axisPlan, tickFontSize)}
            </g>
          );
        })}
      </g>
    );
  }

  const categories = ordered.some((p) => p.series !== null)
    ? [...new Set(ordered.map((p) => categoryKey(p.x)))].filter(Boolean)
    : [];
  const categoryStride = Math.max(1, Math.ceil(categories.length / 10));
  const centers = categoryCenters(ordered, xAt);
  return (
    <g>
      {axes}
      {categories.map((category, categoryIndex) => {
        if (categoryIndex % categoryStride !== 0) {return null;}
        const center = centers.get(category) ?? 0;
        return <text key={category} x={center} y="15" textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(8, 10 * typeScale)}>{compactCategoryLabel(categoryText(category))}</text>;
      })}
      {ordered.map((point, index) => {
        const x = xAt(index);
        const value = numericY(point);
        const y = yAt(value);
        const negative = value < 0;
        const barHeight = Math.abs(baseline - y);
        const seriesIndex = seriesIndexOf(seriesKey(point));
        return (
          <g key={point.i} {...selectAttrs(onPointSelect ? () => onPointSelect(point) : undefined, categoryText(point.x))}>
            <path
              className="dv-bar"
              d={topRoundedBar(x - barWidth / 2, negative ? baseline : y, barWidth, barHeight, 3)}
              fill={seriesColor(seriesIndex)}
              transform={negative ? `matrix(1 0 0 -1 0 ${baseline + y})` : undefined}
            >
              <title>{`${categoryText(point.x)}${point.series === null ? '' : ` / ${String(point.series)}`}: ${fmt ? formatScalar(value, undefined, fmt) : `${formatScalar(value)}${isRatioRef(valueRef) ? ` (${formatAxis(value, valueRef)})` : ''}`}`}</title>
            </path>
            {showDataLabels && (barHeight > 12 || negative) && (
              <text x={x} y={negative ? y + 12 : Math.max(top + 8, y - 4)} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(7, 9 * typeScale)} fontWeight="500">
                {formatAxis(value, valueRef, fmt)}
              </text>
            )}
            {showCategoryLabels && !useSeriesTicks && renderBottomAxisLabel(bottomLabels[index] ?? '', index, x, floor, axisPlan, tickFontSize)}
          </g>
        );
      })}
      {showCategoryLabels && useSeriesTicks && renderSeriesLegend(legend, height, legendFont)}
    </g>
  );
}

function topRoundedBar(x: number, y: number, barWidth: number, barHeight: number, radius: number): string {
  const r = Math.min(radius, barWidth / 2, barHeight);
  const right = x + barWidth;
  const base = y + barHeight;
  return `M${x},${base} L${x},${y + r} Q${x},${y} ${x + r},${y} L${right - r},${y} Q${right},${y} ${right},${y + r} L${right},${base} Z`;
}

interface LegendPlan {
  cols: number;
  height: number;
  hiddenCount: number;
  itemWidth: number;
  maxChars: number;
  rowHeight: number;
  rows: number;
  visible: string[];
}

function planLegend(series: string[], width: number, height: number, fontSize = 9.5): LegendPlan | null {
  const all = series.filter((n) => n.trim().length > 0);
  if (all.length === 0) {return null;}
  const span = Math.max(60, width - 60);
  const rowHeight = Math.max(12, Math.ceil(fontSize * 1.4));
  const cols = Math.max(1, Math.min(6, Math.floor(span / 68)));
  const maxRows = Math.max(1, Math.min(3, Math.floor((height - 110) / rowHeight)));
  const capacity = cols * maxRows;
  const visibleCount = all.length > capacity ? Math.max(1, capacity - 1) : all.length;
  const visible = all.slice(0, visibleCount);
  const hiddenCount = all.length - visible.length;
  const totalSlots = visible.length + (hiddenCount > 0 ? 1 : 0);
  const rows = Math.max(1, Math.ceil(totalSlots / cols));
  const slotCols = rows === 1 ? totalSlots : cols;
  const itemWidth = span / Math.max(1, slotCols);
  const maxChars = Math.max(5, Math.floor((itemWidth - 16) / Math.max(4.2, fontSize * 0.55)));
  return { cols, height: rows * rowHeight + 4, hiddenCount, itemWidth, maxChars, rowHeight, rows, visible };
}

function renderSeriesLegend(plan: LegendPlan | null, height: number, fontSize = 9.5) {
  if (!plan) {return null;}
  const startY = height - plan.height + 2;
  const moreIndex = plan.visible.length;
  const moreRow = Math.floor(moreIndex / plan.cols);
  const moreCol = moreIndex % plan.cols;
  return (
    <g aria-label="Series legend" data-legend-rows={plan.rows}>
      {plan.visible.map((name, index) => {
        const row = Math.floor(index / plan.cols);
        const col = index % plan.cols;
        const x = 44 + col * plan.itemWidth;
        const y = startY + row * plan.rowHeight;
        return (
          <g key={name}>
            <rect x={x} y={y} width="9" height="9" rx="2" fill={seriesColor(index)} />
            <text x={x + 14} y={y + 8} fill={AXIS_TEXT} fontSize={fontSize}>
              <title>{name}</title>
              {truncateLabel(name, plan.maxChars)}
            </text>
          </g>
        );
      })}
      {plan.hiddenCount > 0 && (
        <text x={44 + moreCol * plan.itemWidth} y={startY + moreRow * plan.rowHeight + 8} fill={AXIS_TEXT} fontSize={fontSize}>
          {`+${plan.hiddenCount} more`}
        </text>
      )}
    </g>
  );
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
      transform={rotated ? `rotate(38 ${x} ${y})` : undefined}
      textAnchor={rotated ? 'start' : 'middle'}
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

function formatPercent(value: Scalar): string {
  return typeof value === 'number' && Number.isFinite(value)
    ? `${(value * 100).toFixed(1).replace('.', ',')} %`
    : formatScalar(value);
}

interface ColumnLayout {
  axisPlan: AxisDensityPlan;
  axes?: React.ReactNode;
  baseline: number;
  bottom: number;
  bottomLabels: Scalar[];
  floor: number;
  format?: string | null;
  height: number;
  innerHeight: number;
  innerWidth: number;
  left: number;
  legend: LegendPlan | null;
  legendFont: number;
  onPointSelect?: (point: Point) => void;
  right: number;
  top: number;
  typeScale: number;
  width: number;
  xAt: (index: number) => number;
}

function signedAxis(maxPos: number, minNeg: number, layout: ColumnLayout, valueRef: string) {
  const tickCount = Math.max(2, Math.min(6, Math.floor(layout.innerHeight / 26)));
  const sc = axisScale(maxPos, Math.min(0, minNeg), tickCount, minNeg < 0 || layout.format ? undefined : niceMax(maxPos));
  const span = Math.max(sc.max - sc.min, 1e-9);
  const yAt = (v: number) => layout.floor - ((v - sc.min) / span) * layout.innerHeight;
  const zeroY = yAt(0);
  const axes = (
    <>
      {renderYTicks(sc.ticks, layout.left, layout.width - layout.right, yAt, (t) => formatAxis(t, valueRef, layout.format), Math.max(7, 10 * layout.typeScale), (t) => Math.abs(t) < 1e-9)}
      <line x1={layout.left} y1={zeroY} x2={layout.width - layout.right} y2={zeroY} stroke="var(--dv-axis-line, #b9c2cb)" />
    </>
  );
  return { axes, yAt, zeroY };
}

function renderStackedColumns(ordered: Point[], valueRef: string, layout: ColumnLayout, percent = false) {
  const { seriesNames, categories } = seriesAndCategories(ordered);
  const seriesIndexOf = seriesIndexer(seriesNames);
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
  const yAt = axis ? axis.yAt : (v: number) => layout.floor - ((v - pctMin) / pctSpan) * layout.innerHeight;
  const zeroY = yAt(0);
  const barWidth = Math.max(3, Math.min(52, (layout.innerWidth / Math.max(ordered.length, 1)) * 0.62));
  const categoryStride = Math.max(1, Math.ceil(categories.length / 10));
  const markCount = ordered.filter((p) => numericY(p) !== 0).length;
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
  const centers = categoryCenters(ordered, layout.xAt);
  const percentSteps = Math.max(2, Math.min(5, Math.floor(layout.innerHeight / 30)));
  const percentTicks = percent ? Array.from({ length: percentSteps }, (_, i) => pctMin + (pctSpan * i) / (percentSteps - 1)) : [];

  return (
    <g data-rendered-mark-count={markCount}>
      {percent ? (
        <>
          {renderYTicks(percentTicks, layout.left, layout.width - layout.right, yAt, (t) => `${Math.round(t * 100)}%`, Math.max(7, 10 * layout.typeScale), (t) => Math.abs(t) < 1e-9)}
          <line x1={layout.left} y1={zeroY} x2={layout.width - layout.right} y2={zeroY} stroke="var(--dv-axis-line, #b9c2cb)" />
        </>
      ) : axis?.axes}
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
        const yTop = negative ? zeroY : yEnd;
        const barHeight = Math.max(0.5, Math.abs(zeroY - yEnd));
        const share = Math.round(Math.abs(value) * categoryScale * 100);
        return (
          <g key={point.i}>
            <path
              className={percent ? 'dv-bar dv-bar--percent' : 'dv-bar'}
              data-percent-share={percent ? `${share}%` : undefined}
              data-stack-sign={negative ? 'negative' : 'positive'}
              d={topRoundedBar(layout.xAt(index) - barWidth / 2, yTop, barWidth, barHeight, 2)}
              fill={seriesColor(seriesIndex)}
              onClick={select ? () => select(point) : undefined}
              transform={negative ? `matrix(1 0 0 -1 0 ${zeroY + yEnd})` : undefined}
            >
              <title>{`${category}${point.series === null ? '' : ` / ${String(point.series)}`}: ${formatDetail(value, valueRef, layout.format)}${percent ? ` (${share}%)` : ''}`}</title>
            </path>
          </g>
        );
      })}
      {categories.map((category, categoryIndex) => {
        if (categoryIndex % categoryStride !== 0) {return null;}
        const center = centers.get(category) ?? 0;
        return (
          <text key={category} x={center} y={layout.top - 4} textAnchor="middle" fill={AXIS_TEXT} fontSize={Math.max(8, 10 * layout.typeScale)}>
            <title>{`${categoryText(category)}: ${formatDetail(totals.get(category) ?? 0, valueRef, layout.format)}`}</title>
            {compactCategoryLabel(categoryText(category))}
          </text>
        );
      })}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont)}
    </g>
  );
}

function renderWaterfall(ordered: Point[], valueRef: string, layout: ColumnLayout) {
  let cumulative = 0;
  const steps = ordered.map((point) => {
    const value = numericY(point);
    const start = cumulative;
    cumulative += value;
    return { end: cumulative, point, start, value };
  });
  const yMax = niceMax(maxOf(steps.map((s) => Math.max(s.start, s.end)), 0));
  const yMin = minOf(steps.map((s) => Math.min(s.start, s.end)), 0);
  const span = Math.max(yMax - yMin, 1);
  const yAt = (v: number) => layout.floor - ((v - yMin) / span) * layout.innerHeight;
  const zeroLine = yAt(0);
  const tickCount = Math.max(2, Math.min(6, Math.floor(layout.innerHeight / 26)));
  const ticks = Array.from({ length: tickCount }, (_, i) => yMin + (span * i) / (tickCount - 1));
  const barWidth = Math.max(4, Math.min(52, (layout.innerWidth / Math.max(ordered.length, 1)) * 0.62));
  const tickFontSize = Math.max(7, 10 * layout.typeScale);

  return (
    <g data-rendered-mark-count={steps.length} data-waterfall-min={Math.round(yMin)}>
      {renderYTicks(ticks, layout.left, layout.width - layout.right, yAt, (t) => formatAxis(t, valueRef, layout.format), tickFontSize, (t) => Math.abs(t) < 1e-9)}
      <line x1={layout.left} y1={zeroLine} x2={layout.width - layout.right} y2={zeroLine} stroke="var(--dv-axis-line, #b9c2cb)" />
      {steps.map((step, index) => {
        const select = layout.onPointSelect;
        const x = layout.xAt(index);
        const yTop = yAt(Math.max(step.start, step.end));
        const barHeight = Math.max(1, Math.abs(yAt(step.start) - yAt(step.end)));
        const positive = step.value >= 0;
        const label = categoryText(step.point.x);
        return (
          <g key={step.point.i} {...selectAttrs(select ? () => select(step.point) : undefined, label)}>
            <rect
              className="dv-bar"
              data-waterfall-sign={positive ? 'up' : 'down'}
              fill={positive ? ACCENT_COLOR : '#e15759'}
              height={barHeight}
              rx="1.5"
              width={barWidth}
              x={x - barWidth / 2}
              y={yTop}
            >
              <title>{`${label}: ${formatDetail(step.value, valueRef, layout.format)} (acumulado ${formatDetail(step.end, valueRef, layout.format)})`}</title>
            </rect>
            {index < steps.length - 1 && (
              <line stroke="var(--dv-grid, #9aa6b2)" strokeDasharray="2 2" x1={x + barWidth / 2} x2={layout.xAt(index + 1) - barWidth / 2} y1={yAt(step.end)} y2={yAt(step.end)} />
            )}
            {renderBottomAxisLabel(layout.bottomLabels[index] ?? label, index, x, layout.floor, layout.axisPlan, tickFontSize)}
          </g>
        );
      })}
    </g>
  );
}

interface RibbonSegment {
  after: number;
  before: number;
  series: string;
  value: number;
}

function renderRibbon(ordered: Point[], valueRef: string, layout: ColumnLayout) {
  const { seriesNames, categories } = seriesAndCategories(ordered);
  const seriesIndexOf = seriesIndexer(seriesNames);
  const groups = groupPoints(ordered);
  const valueOf = (cat: string, s: string) => {
    const pt = groups.get(cat)?.get(s)?.[0];
    return pt ? numericY(pt) : 0;
  };
  const segmentsByCategory = categories.map((category) => {
    const entries = seriesNames.map((series) => ({ series, value: valueOf(category, series) }));
    const pos = entries.filter((e) => e.value >= 0).sort((a, b) => b.value - a.value);
    const neg = entries.filter((e) => e.value < 0).sort((a, b) => a.value - b.value);
    let posCur = 0;
    let negCur = 0;
    const segments: RibbonSegment[] = [
      ...pos.map((e) => {
        const seg = { after: posCur + e.value, before: posCur, series: e.series, value: e.value };
        posCur += e.value;
        return seg;
      }),
      ...neg.map((e) => {
        const seg = { after: negCur + e.value, before: negCur, series: e.series, value: e.value };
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
  const xCenter = (ci: number) => layout.left + ((ci + 0.5) / Math.max(categories.length, 1)) * layout.innerWidth;
  const segmentOf = (ci: number, s: string) => segmentsByCategory[ci]?.bySeries.get(s);
  let bandCount = 0;

  return (
    <g data-ribbon-categories={categories.length} data-rendered-mark-count={ordered.filter((p) => numericY(p) !== 0).length}>
      {axes}
      {categories.slice(0, -1).map((category, ci) => {
        const leftX = xCenter(ci) + columnWidth / 2;
        const rightX = xCenter(ci + 1) - columnWidth / 2;
        return seriesNames.map((series, si) => {
          const leftSeg = segmentOf(ci, series);
          const rightSeg = segmentOf(ci + 1, series);
          if (!leftSeg && !rightSeg) {return null;}
          bandCount += 1;
          return (
            <polygon
              className="dv-ribbon-band"
              data-ribbon-series={series}
              fill={seriesColor(si)}
              fillOpacity="0.3"
              key={`${category}-${series}`}
              points={`${leftX},${yAt(leftSeg?.before ?? 0)} ${rightX},${yAt(rightSeg?.before ?? 0)} ${rightX},${yAt(rightSeg?.after ?? 0)} ${leftX},${yAt(leftSeg?.after ?? 0)}`}
            >
              <title>{`${category} → ${categories[ci + 1] ?? ''} · ${series}: ${formatDetail(leftSeg?.value ?? 0, valueRef, layout.format)} → ${formatDetail(rightSeg?.value ?? 0, valueRef, layout.format)}`}</title>
            </polygon>
          );
        });
      })}
      {segmentsByCategory.map((entry, ci) => {
        const x = xCenter(ci);
        return (
          <g key={entry.category}>
            {entry.segments.map((seg) => {
              if (seg.value === 0) {return null;}
              const y0 = yAt(seg.before);
              const y1 = yAt(seg.after);
              return (
                <rect
                  className="dv-bar dv-ribbon-column"
                  data-stack-sign={seg.value < 0 ? 'negative' : 'positive'}
                  fill={seriesColor(seriesIndexOf(seg.series))}
                  height={Math.max(1, Math.abs(y0 - y1))}
                  key={seg.series}
                  width={columnWidth}
                  x={x - columnWidth / 2}
                  y={Math.min(y0, y1)}
                >
                  <title>{`${entry.category} / ${seg.series}: ${formatDetail(seg.value, valueRef, layout.format)}`}</title>
                </rect>
              );
            })}
            <text textAnchor="middle" x={x} y={layout.floor + 14} fill={AXIS_TEXT} fontSize={Math.max(7, 10 * layout.typeScale)}>
              <title>{entry.category}</title>
              {truncateLabel(compactCategoryLabel(entry.category), 12)}
            </text>
          </g>
        );
      })}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont)}
      <g data-ribbon-bands={bandCount} />
    </g>
  );
}

function renderStackedArea(ordered: Point[], valueRef: string, layout: ColumnLayout) {
  const { seriesNames, categories } = seriesAndCategories(ordered);
  const groups = groupPoints(ordered);
  const valueOf = (cat: string, s: string) => {
    const pt = groups.get(cat)?.get(s)?.[0];
    return pt ? numericY(pt) : 0;
  };
  const bands = categories.map((cat) => {
    let pos = 0;
    let neg = 0;
    return seriesNames.map((s) => {
      const val = valueOf(cat, s);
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
  const { axes, yAt } = signedAxis(maxPos, minNeg, layout, valueRef);
  const xAt2 = (ci: number) => layout.left + ((ci + 0.5) / Math.max(categories.length, 1)) * layout.innerWidth;

  return (
    <g data-stacked-area-series={seriesNames.length} data-rendered-mark-count={ordered.length}>
      {axes}
      {seriesNames.map((series, si) => {
        const topPoints = categories.map((_, ci) => `${xAt2(ci)},${yAt(bands[ci]?.[si]?.after ?? 0)}`);
        const bottomPoints = categories.map((_, ci) => `${xAt2(ci)},${yAt(bands[ci]?.[si]?.before ?? 0)}`);
        const peak = maxOf(categories.map((_, ci) => bands[ci]?.[si]?.after ?? 0));
        return (
          <g key={series}>
            <polygon className="dv-stacked-area-band" data-stacked-area-series={series} fill={seriesColor(si)} fillOpacity="0.55" points={`${topPoints.join(' ')} ${[...bottomPoints].reverse().join(' ')}`}>
              <title>{`${series}: máx ${formatDetail(peak, valueRef, layout.format)} acumulado`}</title>
            </polygon>
            <polyline fill="none" points={topPoints.join(' ')} stroke={seriesColor(si)} strokeWidth="1.5" />
          </g>
        );
      })}
      {categories.map((cat, ci) => (
        <text key={cat} textAnchor="middle" x={xAt2(ci)} y={layout.floor + 14} fill={AXIS_TEXT} fontSize={Math.max(7, 10 * layout.typeScale)}>
          <title>{cat}</title>
          {truncateLabel(String(compactCategoryLabel(cat)), 12)}
        </text>
      ))}
      {renderSeriesLegend(layout.legend, layout.height, layout.legendFont)}
    </g>
  );
}

