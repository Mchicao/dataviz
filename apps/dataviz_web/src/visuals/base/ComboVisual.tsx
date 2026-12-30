import React from 'react';
import type { AxisRangeLook, InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { axisRangeFor, hasFixedRange, mirrored, paintOf, stepped } from './visualLook';
import { roleFormat } from './data';
import {
  AXIS_TEXT, ChartFrame, axisScale, EmptyVisual, GRID_COLOR, dateOrder, formatAxis, formatDetail, maxOf, minOf, numericOf, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import {
  CategoryTicks, MUTED_OPACITY, familyRole, familyRoles, isField, isMeasure, isNumber, labelGutter, markSelection, planCategories, textOf,
} from './markPrimitives';
import { MeasureColorLegend, measureColor, measureColorText } from './measureColor';
import { axisLevels } from './axisLevels';
import { NotAddable, addition, sumNote, withRowTotals } from './RowTotals';
import { ReferenceLines, linesOn, settledLines } from './referenceLines';
import { planLegend, renderSeriesLegend } from './seriesLegend';

interface Column {
  name: string;
  role: InterpretedRole;
  series?: string;
  values: Scalar[];
}

const ROUND_STEPS = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10];

function roundStep(value: number): number {
  if (value <= 0) {return 0;}
  const power = 10 ** Math.floor(Math.log10(value));
  return (ROUND_STEPS.find((step) => step >= value / power - 1e-9) ?? 10) * power;
}

interface Extent { high: number; low: number }

function sharedGrid(extents: Extent[], intervals: number): { down: number; steps: number[]; up: number } {
  const below = extents.some((extent) => extent.low < 0);
  const above = extents.some((extent) => extent.high > 0) || !below;
  const total = Math.max(intervals, Number(below) + Number(above));
  const options = Array.from({ length: total + 1 }, (_, down) => ({ down, up: total - down }))
    .filter(({ down, up }) => (below ? down > 0 : down === 0) && (above ? up > 0 : up === 0))
    .map(({ down, up }) => {
      const steps = extents.map(({ high, low }) => roundStep(Math.max(up > 0 ? high / up : 0, down > 0 ? -low / down : 0)) || 1 / Math.max(up, 1));
      return { down, steps, up, waste: extents.reduce((sum, { high, low }, index) => sum + (high > low ? (steps[index] * total) / (high - low) : 0), 0) };
    });
  return options.reduce((best, option) => (option.waste < best.waste ? option : best));
}

interface Grid { count: number; first: number; reversed?: boolean; step: number }

function ownGrid({ high, low }: Extent, count: number): Grid {
  let step = roundStep((high - low) / count) || 1 / count;
  while (Math.floor(low / step + 1e-9) + count < high / step - 1e-9) {step = roundStep(step * 1.01);}
  return { count, first: Math.floor(low / step + 1e-9), step };
}

function fixedGrid(ends: number[], count: number, range?: AxisRangeLook): Grid | undefined {
  if (!ends.length || (!hasFixedRange(range) && range?.include_zero !== false)) {return undefined;}
  const { min, max } = axisScale(maxOf(ends), minOf(ends), count + 1, undefined, range);
  const step = (max - min) / count;
  return { count, first: min / step, step };
}

function planGrids(extents: Extent[], intervals: number, sameUnit: boolean): Grid[] {
  if (sameUnit) {
    const grid = ownGrid({ high: Math.max(...extents.map(({ high }) => high)), low: Math.min(...extents.map(({ low }) => low)) }, intervals);
    return extents.map(() => grid);
  }
  if (!extents.every(({ low }) => low < 0)) {return extents.map((extent) => ownGrid(extent, intervals));}
  const { down, steps, up } = sharedGrid(extents, intervals);
  return steps.map((step) => ({ count: up + down, first: -down, step }));
}

const unitOf = (sample: string): string => /[%$€£¥]/.exec(sample)?.[0] ?? '';

const FLAT_LINE_SHARE = 20;
const POWER_BI_LINE_SHARE = 2;

const comboRoles = (visual: InterpretedVisual) => ({
  categoryRole: familyRole(visual, ['category', 'x_axis', 'row'], isField),
  comparisons: familyRoles(visual, ['comparison_metric', 'comparison']),
  measures: familyRoles(visual, ['value', 'y_axis', 'y']),
  seriesRole: familyRole(visual, ['series', 'color'], isField),
});

const ComboChart = withRowTotals((props: VisualProps) => <ComboPlot {...props} />, (visual) => {
  const { categoryRole, comparisons, measures, seriesRole } = comboRoles(visual);
  const nested = !seriesRole && familyRoles(visual, ['category', 'x_axis', 'row'], isField).length > 1;
  return { keys: [categoryRole, seriesRole], values: !categoryRole || nested ? [] : [...measures, ...comparisons] };
});

export const ComboVisual: React.FC<VisualProps> = (received) => {
  const { onDataSelect } = received;
  const visual = React.useMemo(() => settledLines(received.visual, !received.visual.roles.row), [received.visual]);
  const props = { ...received, visual };
  const levels = axisLevels(visual, false);
  const selectPeriod: VisualProps['onDataSelect'] = onDataSelect && levels?.select && ((_periods, ref, value, row = 0) => {
    const selection = levels.select?.(ref, value, row);
    if (selection) {onDataSelect(visual, ...selection);}
  });
  return levels ? <ComboChart {...props} onDataSelect={selectPeriod} visual={levels.visual} /> : <ComboChart {...props} />;
};

const ComboPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const { categoryRole, comparisons, measures, seriesRole } = comboRoles(visual);
  const namesLines = comparisons.length > 0 || Boolean(visual.stacked);
  const bars = namesLines ? measures : measures.slice(0, 1);
  const lines = namesLines ? comparisons : measures.slice(1);
  const totalled = Boolean(seriesRole) && !visual.clustered_measures && bars.length === 1 && lines.length === 1 && bars[0].ref === lines[0].ref;
  const toColumn = (role: InterpretedRole): Column => ({ name: roleLabel(visual, role.ref), role, values: roleColumn(role) });
  const categories = roleColumn(categoryRole);
  const series = roleColumn(seriesRole).map(textOf);
  const totals = new Map<string, Scalar>();
  const differs = totalled || seriesRole && lines.some((role) => roleColumn(role).some((value, row) => {
    const key = `${role.ref}\u0000${String(categories[row])}`;
    if (!isNumber(value)) {return false;}
    if (!totals.has(key)) {totals.set(key, value);}
    return totals.get(key) !== value;
  }));
  const lineColumns = differs
    ? lines.map(toColumn).flatMap((column) => [...new Set(series)].sort().map((name) => ({ ...column, name: totalled ? name : `${column.name} · ${name}`, series: name })))
    : lines.map(toColumn);
  const barColumns = seriesRole && bars.length > 0 && !totalled
    ? [...new Set(series)].sort().map((name) => ({ ...toColumn(bars[0]), name, series: name }))
    : bars.map(toColumn);
  const all = [...barColumns, ...lineColumns];
  const paint = paintOf(visual.look);
  const colorOf = (index: number) => paint(index, all[index]?.series ?? all[index]?.name);
  const count = maxOf([categories.length, ...all.map((column) => column.values.length)], 0);
  if (count === 0 || !all.some((column) => column.values.some(isNumber))) {
    return <EmptyVisual className="dv-combo" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const groups = new Map<string, number[]>();
  for (let row = 0; row < count; row += 1) {
    const key = seriesRole ? textOf(categories[row]) : String(row);
    const group = groups.get(key);
    if (group) {group.push(row);} else {groups.set(key, [row]);}
  }
  const unordered = [...groups.values()];
  const slots = dateOrder(unordered.map(([row]) => categories[row] ?? null)).map((index) => unordered[index]);
  const addsUp = totalled ? addition(visual, bars[0].ref) : 'yes';
  if (addsUp === 'no' && slots.some((slot) => slot.length > 1)) {return <NotAddable visual={visual} />;}
  const stacked = !totalled && (visual.stacked ?? (Boolean(seriesRole) && !visual.clustered_measures));
  const rowOf = (column: Column, slot: number[]) => slot.find((row) => isNumber(column.values[row]) && (column.series === undefined || series[row] === column.series));
  const segments = slots.map((slot) => {
    let ahead = 0;
    let behind = 0;
    return barColumns.map((column) => {
      const row = rowOf(column, slot);
      const value = row === undefined ? null : totalled ? slot.reduce((sum, own) => sum + numericOf(column.values[own]), 0) : column.values[row] as number;
      const from = stacked && value !== null ? value < 0 ? behind : ahead : 0;
      if (stacked && value !== null) {
        if (value < 0) {behind += value;} else {ahead += value;}
      }
      return { from, row, to: from + (value ?? 0), value };
    });
  });
  const points = lineColumns.map((column) => slots.map((slot) => {
    const row = rowOf(column, slot);
    return row === undefined ? null : { row, value: column.values[row] as number };
  }));
  const barEnds = segments.flatMap((slot) => slot.map((segment) => segment.to));
  const lineEnds = points.flatMap((line) => line.flatMap((point) => (point ? [point.value] : [])));

  const barRef = bars[0]?.ref ?? '';
  const lineRef = lines[0]?.ref ?? '';
  const format = roleFormat(visual, barRef);
  const lineFormat = visual.role_formats?.[lineRef];
  const fontSize = Math.max(7, 10 * typeScale);
  const smallSize = Math.max(7, 9.5 * typeScale);
  const roughFloor = height - 40 - fontSize;
  const [barLines, secondLines] = (['value', 'second'] as const).map((axis) => linesOn(visual, axis));
  const ends = [[...barEnds, ...(visual.value_range ?? []), ...barLines.map(({ value }) => value)], [...lineEnds, ...(visual.line_range ?? []), ...secondLines.map(({ value }) => value)]];
  const extents = ends.map((values) => ({ high: maxOf(values, 0), low: minOf(values, 0) }));
  const reaches = extents.map(({ high, low }) => high - low);
  const unit = unitOf(formatAxis(1, barRef, format));
  const intervals = Math.max(1, Math.min(5, Math.floor(roughFloor / 38)));
  const { end, show, start } = visual.second_axis ?? {};
  const barRange = axisRangeFor(visual, bars[0]);
  const lineRange = axisRangeFor(visual, lines[0]);
  const { category: names, second, value: main } = visual.look?.axes ?? {};
  const turns = [main?.reversed ?? false, second?.reversed ?? main?.reversed ?? false];
  const fixedBar = fixedGrid(ends[0], intervals, barRange);
  const fixed = show === false ? fixedBar : lineEnds.length === 0 ? undefined : fixedGrid(ends[1], intervals, { ...lineRange, start: start ?? lineRange?.start, end: end ?? lineRange?.end });
  const similar = unit !== '' && unit === unitOf(formatAxis(1, lineRef, lineFormat))
    && Math.max(...reaches) < (visual.clustered_measures ? POWER_BI_LINE_SHARE : FLAT_LINE_SHARE) * Math.min(...reaches);
  const automatic = !fixed && !fixedBar && (lineEnds.length === 0 || barEnds.length === 0 || (show !== true && (totalled || similar)));
  const sameUnit = turns[0] === turns[1] && (show === false || automatic);
  const [barGrid, lineGrid] = (fixed || fixedBar ? [fixedBar ?? ownGrid(extents[0], intervals), fixed ?? ownGrid(extents[1], intervals)] : planGrids(extents, intervals, sameUnit)).map((grid, index): Grid => ({ ...grid, reversed: turns[index] }));
  const ticks = Array.from({ length: barGrid.count + 1 }, (_, index) => index);
  const tickValue = (grid: Grid, tick: number) => Number(((grid.first + (grid.reversed ? grid.count - tick : tick)) * grid.step).toPrecision(12));
  const barText = (tick: number) => formatAxis(tickValue(barGrid, tick), barRef || lineRef, barRef ? format : lineFormat);
  const lineText = (tick: number) => formatAxis(tickValue(lineGrid, tick), lineRef, lineFormat);
  const ownLineAxis = lineEnds.length > 0 && !sameUnit;
  const left = Math.min(labelGutter(ticks.map(barText), fontSize), width * 0.26);
  const right = ownLineAxis ? Math.min(labelGutter(ticks.map(lineText), smallSize), width * 0.26) : 14;
  const tint = seriesRole ? undefined : measureColor(familyRole(visual, ['color'], isMeasure), visual);
  const tintHeight = tint ? Math.ceil(smallSize * 1.4) + 4 : 0;
  const legend = planLegend(all.map((column) => column.name), width, height, smallSize);
  const top = 16;
  const innerWidth = width - left - right;
  const axis = planCategories(slots.map(([row]) => categories[row] ?? null), innerWidth, height, fontSize);
  const floor = height - (categoryRole ? axis.height : 8) - (legend?.height ?? 0) - tintHeight;
  const innerHeight = Math.max(20, floor - top);
  const plotTop = floor - innerHeight;
  const yAt = (grid: Grid, value: number) => mirrored((share) => floor - (share / grid.count) * innerHeight, plotTop + floor, grid.reversed)(value / grid.step - grid.first);
  const barAt = (value: number) => Math.max(plotTop, Math.min(floor, yAt(barGrid, value)));
  const baseline = barAt(0);
  const band = innerWidth / slots.length;
  const lanes = stacked ? 1 : Math.max(1, barColumns.length);
  const barWidth = Math.max(1, Math.min(52, (band * (lanes > 1 ? 0.8 : 0.62)) / lanes));
  const xAt = mirrored((index) => left + (index + 0.5) * band, left + width - right, names?.reversed);
  const selection = markSelection(props);
  const { onDataSelect } = props;
  const barSelection = totalled ? markSelection({ ...props, onDataSelect: onDataSelect && ((source, ref, value) => onDataSelect(source, ref, value)) }) : selection;
  const inPlot = (value: number) => !fixed || (yAt(lineGrid, value) >= plotTop - 0.01 && yAt(lineGrid, value) <= floor + 0.01);

  return (
    <ChartFrame
      className="dv-combo"
      desc={`${tr('Gráfico combinado', 'Combination chart')}: ${[...bars, ...lines].map((role) => roleLabel(visual, role.ref)).join(', ')}; ${slots.length} ${tr('categorías', 'categories')}.`}
      height={height}
      note={addsUp === 'unknown' ? sumNote(count) : undefined}
      ref={frame.ref}
      sectionProps={{ 'data-combo-categories': slots.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      {ticks.map((tick) => {
        const y = floor - (tick / barGrid.count) * innerHeight;
        return (
          <g key={tick}>
            <line stroke={GRID_COLOR} strokeDasharray={tickValue(barGrid, tick) === 0 ? undefined : '3 3'} x1={left} x2={width - right} y1={y} y2={y} />
            {(bars.length > 0 || !ownLineAxis) && <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor="end" x={left - 6} y={y + 3.5}>{barText(tick)}</text>}
            {ownLineAxis && (
              <text fill={lines.length === 1 ? colorOf(barColumns.length) : AXIS_TEXT} fontSize={smallSize} x={width - right + 6} y={y + 3.5}>{lineText(tick)}</text>
            )}
          </g>
        );
      })}
      {segments.map((slot, index) => slot.map((segment, lane) => {
        if (segment.row === undefined || segment.value === null) {return null;}
        const column = barColumns[lane];
        const from = barAt(segment.from);
        const to = barAt(segment.to);
        if (fixedBar && from === to) {return null;}
        const name = [axis.names[index], column.series].filter(Boolean).join(' / ');
        return (
          <rect
            className="dv-bar"
            fill={tint?.fillAt(segment.row) ?? colorOf(lane)}
            fillOpacity={selection.muted(segment.row) ? MUTED_OPACITY : undefined}
            height={Math.max(1, Math.abs(to - from))}
            key={`${index}-${lane}`}
            rx={stacked ? 0 : 1.5}
            width={barWidth}
            x={xAt(index) - (barWidth * lanes) / 2 + (stacked ? 0 : lane * barWidth)}
            y={Math.min(from, to)}
            {...barSelection.attrs(categoryRole, segment.row, name, true, { x: xAt(index), y: lane })}
          >
            <title>{`${name} · ${roleLabel(visual, column.role.ref)}: ${formatDetail(segment.value, column.role.ref, roleFormat(visual, column.role.ref))}${measureColorText(tint, segment.row)}`}</title>
          </rect>
        );
      }))}
      {fixed && <clipPath id={`${sid}-lines`}><rect height={innerHeight} width={innerWidth} x={left} y={plotTop} /></clipPath>}
      {points.map((line, index) => {
        const column = lineColumns[index];
        const color = colorOf(barColumns.length + index);
        const runs: [number, number][][] = [[]];
        line.forEach((point, slot) => {
          if (point) {runs.at(-1)?.push([xAt(slot), yAt(lineGrid, point.value)]);} else {runs.push([]);}
        });
        const path = runs.map((run) => (run.length > 0 ? `M${stepped(run, visual.look?.line_type).join('L')}` : '')).join('');
        return (
          <g data-combo-line="true" key={`${column.role.ref}${column.name}`}>
            <path clipPath={fixed && `url(#${sid}-lines)`} d={path} fill="none" stroke={color} strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" />
            {line.map((point, slot) => point && inPlot(point.value) && (
              <circle clipPath={fixed && `url(#${sid}-lines)`} cx={xAt(slot)} cy={yAt(lineGrid, point.value)} fill={color} fillOpacity={selection.muted(point.row) ? MUTED_OPACITY : undefined} key={slot}
                r={band < 8 ? 1.5 : 3} stroke="transparent" strokeWidth="8" {...selection.attrs(categoryRole, point.row, axis.names[slot], true, { x: xAt(slot), y: barColumns.length + index })}>
                <title>{`${axis.names[slot]} · ${column.name}: ${formatDetail(point.value, column.role.ref, visual.role_formats?.[column.role.ref])}`}</title>
              </circle>
            ))}
          </g>
        );
      })}
      <line stroke="var(--dv-axis-line, #b9c2cb)" x1={left} x2={width - right} y1={baseline} y2={baseline} />
      {categoryRole && <CategoryTicks categories={axis} fontSize={fontSize} xAt={xAt} y={floor} />}
      <ReferenceLines at={(value) => yAt(barGrid, value)} end={width - right} fontSize={smallSize} lines={barLines.filter(({ value }) => Math.abs(barAt(value) - yAt(barGrid, value)) < 0.01)} start={left} />
      <ReferenceLines at={(value) => yAt(lineGrid, value)} end={width - right} fontSize={smallSize} lines={secondLines.filter(({ value }) => inPlot(value))} start={left} />
      {tint && <MeasureColorLegend color={tint} fontSize={smallSize} left={left} y={height - (legend?.height ?? 0) - 4} />}
      {renderSeriesLegend(legend, height, smallSize, colorOf)}
    </ChartFrame>
  );
};
