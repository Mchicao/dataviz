import React from 'react';
import type { VisualProps } from '../base/types';
import { roleFormat } from '../base/data';
import { axisRangeFor, hasFixedRange, mirrored } from '../base/visualLook';
import { MeasureColorLegend, measureColorText } from '../base/measureColor';
import { ReferenceLines, computedLine, drawnLine, linesOn, measuredColumn, settledLines } from '../base/referenceLines';
import { renderSeriesLegend } from '../base/seriesLegend';
import {
  ChartFrame, EmptyVisual, axisScale, chartSummary, dateOrder, formatAxis, formatDetail, interpolateColor,
  maxOf, minOf, roleColumn, roleLabel, seriesColor, tr, useVisualMeta,
} from '../base/chartPrimitives';
import {
  CategoryTicks, MUTED_OPACITY, PlotAxes, RowTicks, familyRole, familyRoles, isBlank, isField, isMeasure, isNumber, labelGutter, markColors, markSelection, planCategories, rangeScale, textOf,
} from '../base/markPrimitives';

const RIGHT = 16;
const TOP = 14;

function useNumericPlot(props: VisualProps, xs: number[], ys: number[], colorFamilies: readonly string[]) {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const fontSize = Math.max(7, 10 * frame.typeScale);
  const legendFont = Math.max(7, 9.5 * frame.typeScale);
  const xRole = familyRole(visual, ['x_axis']);
  const yRole = familyRole(visual, ['y_axis', 'value']);
  const colors = markColors(visual, familyRole(visual, colorFamilies), frame.width, frame.height, legendFont);
  const bottom = frame.height - fontSize - 10 - colors.legendHeight;
  const xRef = xRole?.ref ?? '';
  const yRef = yRole?.ref ?? '';
  const xFormat = visual.role_formats?.[xRef];
  const yFormat = roleFormat(visual, yRef);
  const yScale = rangeScale(minOf(ys), maxOf(ys), Math.max(2, Math.min(6, Math.floor((bottom - TOP) / 30))));
  const left = Math.min(labelGutter(yScale.ticks.map((tick) => formatAxis(tick, yRef, yFormat)), fontSize), frame.width * 0.35);
  const xScale = rangeScale(minOf(xs), maxOf(xs), Math.max(2, Math.min(7, Math.floor((frame.width - left - RIGHT) / 70))));
  const xAt = (value: number) => left + ((value - xScale.min) / (xScale.max - xScale.min)) * (frame.width - left - RIGHT);
  const yAt = (value: number) => bottom - ((value - yScale.min) / (yScale.max - yScale.min)) * (bottom - TOP);
  return {
    axes: (
      <PlotAxes bottom={bottom} fontSize={fontSize} left={left} right={frame.width - RIGHT} top={TOP}
        x={{ at: xAt, format: (tick) => formatAxis(tick, xRef, xFormat), ticks: xScale.ticks }}
        y={{ at: yAt, format: (tick) => formatAxis(tick, yRef, yFormat), ticks: yScale.ticks }} />
    ),
    bottom,
    colors,
    describe: (x: number, y: number) => `${roleLabel(visual, xRef)}: ${formatDetail(x, xRef, xFormat)}; ${roleLabel(visual, yRef)}: ${formatDetail(y, yRef, yFormat)}`,
    frame,
    left,
    legend: colors.tint
      ? <MeasureColorLegend color={colors.tint} fontSize={legendFont} left={left} y={frame.height - 3} />
      : renderSeriesLegend(colors.legend, frame.height, legendFont, colors.paint),
    legendFont,
    summary: `${roleLabel(visual, yRef)} × ${roleLabel(visual, xRef)}`,
    xAt,
    yAt,
  };
}

const numericRows = (xs: readonly unknown[], ys: readonly unknown[]): number[] => (
  Array.from({ length: Math.min(xs.length, ys.length) }, (_, row) => row)
    .filter((row) => Number.isFinite(xs[row]) && Number.isFinite(ys[row]))
);

export const CircleViewVisual: React.FC<VisualProps> = (received) => {
  const visual = React.useMemo(() => settledLines(received.visual, true), [received.visual]);
  const props = { ...received, visual };
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;
  const { connect_by: joined, horizontal } = visual;
  const categoryRole = familyRole(visual, ['x_axis', 'category', 'row', ...(horizontal ? ['y_axis'] : [])], isField);
  const valueRole = familyRole(visual, ['value', 'y_axis', ...(horizontal ? ['x_axis'] : [])], isMeasure) ?? familyRole(visual, ['value', 'y_axis']);
  const sizeRole = familyRole(visual, ['size'], isMeasure);
  const detailRole = familyRole(visual, ['detail'], isField);
  const values = roleColumn(valueRole);
  const categories = roleColumn(categoryRole);
  const rows = values.flatMap((value, row) => (isNumber(value) ? [row] : []));
  if (rows.length === 0) {
    return <EmptyVisual className="dv-circle-view" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  const fontSize = Math.max(7, 10 * typeScale);
  const legendFont = Math.max(7, 9.5 * typeScale);
  const colors = markColors(visual, familyRole(visual, ['color', 'series']), width, height, legendFont);
  const selection = markSelection(props);
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const slots = [...new Set(rows.map((row) => categories[row] ?? null))];
  const axes = visual.look?.axes;
  const ordered = dateOrder(slots).map((index) => slots[index]);
  if (axes?.category?.reversed) {ordered.reverse();}
  const slotOf = new Map(ordered.map((slot, index) => [slot, index]));
  const numbers = rows.map((row) => values[row] as number);
  const cellLines = visual.look?.reference_lines?.filter((line) => line.scope === 'cell' && line.compute !== 'constant') ?? [];
  const bySlot = new Map(cellLines.length > 0 ? slots.map((slot) => [slot, [] as number[]]) : []);
  if (cellLines.length > 0) {for (const row of rows) {bySlot.get(categories[row] ?? null)?.push(row);}}
  const cells = cellLines.flatMap((line) => {
    const column = measuredColumn(visual, line);
    return [...bySlot.values()].flatMap((own) => {
      const value = computedLine(line.compute, own.map((row) => column[row] ?? null));
      return value === null ? [] : [{ line: drawnLine(visual, line, value), row: own[0] }];
    });
  });
  const spans = linesOn(visual, 'value');
  const drawn = [...numbers, ...spans.map(({ value }) => value), ...cells.map(({ line }) => line.value)];
  const valueRange = axisRangeFor(visual, valueRole);
  const fixed = hasFixedRange(valueRange);
  const ticks = axisScale(maxOf(drawn), minOf(drawn), Math.max(2, Math.min(6, Math.floor(horizontal ? width / 90 : (height - 70) / 30))), undefined, valueRange);
  const inRange = (value: number) => !fixed || (value >= ticks.min && value <= ticks.max);
  const left = Math.min(labelGutter(horizontal ? ordered.map(textOf) : ticks.ticks.map((tick) => formatAxis(tick, valueRef, format)), fontSize), width * 0.35);
  const axis = planCategories(ordered, width - left - RIGHT, height, fontSize);
  const bottom = Math.max(TOP + 20, height - colors.legendHeight - (horizontal ? fontSize + 10 : categoryRole ? axis.height : 8));
  const band = (horizontal ? bottom - TOP : width - left - RIGHT) / ordered.length;
  const shareOf = mirrored((value) => (value - ticks.min) / (ticks.max - ticks.min || 1), 1, axes?.value?.reversed);
  const valueAt = (value: number) => (horizontal ? left + shareOf(value) * (width - left - RIGHT) : bottom - shareOf(value) * (bottom - TOP));
  const slotAt = (row: number) => (horizontal ? TOP : left) + ((slotOf.get(categories[row] ?? null) ?? 0) + 0.5) * band;
  const valueTicks = { at: valueAt, format: (tick: number) => formatAxis(tick, valueRef, format), ticks: ticks.ticks };
  const joints = new Map<string, number[]>();
  const joinRole = joined ? Object.values(visual.roles).find(({ ref }) => ref === joined) : undefined;
  if (joinRole) {
    const apart = familyRoles(visual, ['detail'], (role) => isField(role) && role.ref !== joined).map(roleColumn);
    for (const row of rows) {
      const key = JSON.stringify([categories[row] ?? null, ...apart.map((column) => column[row] ?? null)]);
      joints.set(key, [...joints.get(key) ?? [], row]);
    }
  }
  const joinColumn = roleColumn(joinRole);
  const joins = [...joints].filter(([, own]) => new Set(own.map((row) => joinColumn[row])).size > 1);
  const sizes = roleColumn(sizeRole);
  const largest = maxOf(sizes.filter(isNumber).map(Math.abs), 0);
  const base = Math.max(3, Math.min(6, band * 0.3)) * Math.min(1.15, typeScale);
  const radius = (row: number) => {
    const size = sizes[row];
    return largest > 0 ? 2 + Math.sqrt(Math.abs(isNumber(size) ? size : 0) / largest) * Math.max(4, Math.min(16, band * 0.4)) : base;
  };
  return (
    <ChartFrame className="dv-circle-view" desc={chartSummary(tr('círculos', 'circles'), valueRef, rows.length, `${formatDetail(minOf(numbers), valueRef, format)} – ${formatDetail(maxOf(numbers), valueRef, format)}`)}
      height={height} ref={frame.ref} sid={sid} title={title} typeScale={typeScale} width={width}>
      <PlotAxes bottom={bottom} fontSize={fontSize} left={left} right={width - RIGHT} top={TOP}
        x={horizontal ? valueTicks : undefined} y={horizontal ? { ...valueTicks, ticks: [] } : valueTicks} />
      {categoryRole && (horizontal
        ? <RowTicks band={band} fontSize={fontSize} names={ordered.map(textOf)} top={TOP} x={left - 6} />
        : <CategoryTicks categories={axis} fontSize={fontSize} xAt={(index) => left + (index + 0.5) * band} y={bottom} />)}
      {joins.map(([key, own]) => {
        const reach = own.map((row) => values[row] as number).filter(inRange);
        if (reach.length < 2) {return null;}
        const [from, to, slot] = [valueAt(minOf(reach)), valueAt(maxOf(reach)), slotAt(own[0])];
        return <line data-circle-join="true" key={key} stroke="var(--dv-axis-line, #b9c2cb)" strokeWidth="2" {...(horizontal ? { x1: from, x2: to, y1: slot, y2: slot } : { x1: slot, x2: slot, y1: from, y2: to })} />;
      })}
      {[...rows].filter((row) => inRange(values[row] as number)).sort((one, other) => radius(other) - radius(one)).map((row) => {
        const names = [categoryRole && textOf(categories[row]), detailRole && textOf(roleColumn(detailRole)[row]), colors.textAt(row)].filter(Boolean);
        const label = [...new Set(names)].join(' / ');
        const size = sizes[row];
        return (
          <circle className="dv-circle-mark" cx={horizontal ? valueAt(values[row] as number) : slotAt(row)} cy={horizontal ? slotAt(row) : valueAt(values[row] as number)}
            fill={colors.fillAt(row)} fillOpacity={selection.muted(row) ? MUTED_OPACITY : 0.75} key={row} r={radius(row)} stroke="#ffffff" strokeWidth="0.75"
            {...selection.attrs(detailRole ?? categoryRole, row, label)}>
            <title>{`${label ? `${label}: ` : ''}${formatDetail(values[row] as number, valueRef, format)}${sizeRole && isNumber(size) ? `; ${roleLabel(visual, sizeRole.ref)}: ${formatDetail(size, sizeRole.ref, visual.role_formats?.[sizeRole.ref])}` : ''}${measureColorText(colors.tint, row)}`}</title>
          </circle>
        );
      })}
      <ReferenceLines at={valueAt} end={horizontal ? bottom : width - RIGHT} fontSize={legendFont} lines={spans.filter(({ value }) => inRange(value))} start={horizontal ? TOP : left} upright={horizontal} width={width} />
      {cells.filter(({ line }) => inRange(line.value)).map(({ line, row }, index) => (
        <ReferenceLines at={valueAt} end={slotAt(row) + band * 0.42} fontSize={legendFont} key={index} lines={[line]} start={slotAt(row) - band * 0.42} upright={horizontal} width={width} />
      ))}
      {colors.tint ? <MeasureColorLegend color={colors.tint} fontSize={legendFont} left={left} y={height - 3} /> : renderSeriesLegend(colors.legend, height, legendFont, colors.paint)}
    </ChartFrame>
  );
};

const DENSITY_LEVELS = 12;
const MAX_POINT_TARGETS = 1500;

function blur(grid: Float64Array, columns: number, rows: number, reach: number): Float64Array {
  const kernel = Array.from({ length: reach * 2 + 1 }, (_, index) => Math.exp(-(((index - reach) / (reach / 2)) ** 2) / 2));
  const pass = (source: Float64Array, stride: number, along: number, across: number, step: number) => {
    const out = new Float64Array(source.length);
    for (let line = 0; line < across; line += 1) {
      for (let cell = 0; cell < along; cell += 1) {
        const weight = source[line * step + cell * stride];
        if (weight === 0) {continue;}
        for (let offset = -reach; offset <= reach; offset += 1) {
          const target = cell + offset;
          if (target >= 0 && target < along) {out[line * step + target * stride] += weight * kernel[offset + reach];}
        }
      }
    }
    return out;
  };
  return pass(pass(grid, 1, columns, rows, columns), columns, rows, columns, 1);
}

function widened(values: number[]): number[] {
  if (values.length === 0) {return values;}
  const [low, high] = [minOf(values), maxOf(values)];
  const margin = (high - low) * 0.1;
  return [low >= 0 ? Math.max(0, low - margin) : low - margin, high + margin];
}

export const DensityVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const xs = roleColumn(familyRole(visual, ['x_axis']));
  const ys = roleColumn(familyRole(visual, ['y_axis', 'value']));
  const weights = roleColumn(familyRole(visual, ['size'], isMeasure));
  const rows = numericRows(xs, ys);
  const plot = useNumericPlot(props, widened(rows.map((row) => xs[row] as number)), widened(rows.map((row) => ys[row] as number)), ['color', 'series']);
  const { frame, colors, xAt, yAt, left, bottom } = plot;
  if (rows.length === 0) {
    return <EmptyVisual className="dv-density" ref={frame.ref} sid={frame.sid} title={frame.title} typeScale={frame.typeScale} />;
  }
  const plotWidth = Math.max(1, frame.width - RIGHT - left);
  const plotHeight = Math.max(1, bottom - TOP);
  const cell = Math.max(4, Math.max(plotWidth, plotHeight) / 90);
  const columns = Math.ceil(plotWidth / cell);
  const lines = Math.ceil(plotHeight / cell);
  const reach = Math.max(2, Math.round(Math.min(columns, lines) / 7));
  const layers = (colors.names.length > 0 ? colors.names : ['']).map((name, index) => {
    const grid = new Float64Array(columns * lines);
    for (const row of rows) {
      if (name && colors.textAt(row) !== name) {continue;}
      const weight = weights.length > 0 ? weights[row] : 1;
      const column = Math.min(columns - 1, Math.floor((xAt(xs[row] as number) - left) / cell));
      const line = Math.min(lines - 1, Math.max(0, Math.floor((yAt(ys[row] as number) - TOP) / cell)));
      grid[line * columns + column] += isNumber(weight) ? Math.max(0, weight) : 0;
    }
    return { grid: blur(grid, columns, lines, reach), index, name };
  });
  const peak = layers.reduce((top, layer) => layer.grid.reduce((most, value) => Math.max(most, value), top), 0) || 1;
  const selection = markSelection(props);
  const detailRole = familyRole(visual, ['detail', 'series', 'color'], isField);
  const detail = roleColumn(detailRole);
  const targets = rows.length <= MAX_POINT_TARGETS ? rows : [];
  const legendWidth = 90;
  return (
    <ChartFrame className="dv-density" desc={chartSummary(tr('densidad', 'density'), plot.summary, rows.length, tr('de menor a mayor concentración', 'from low to high concentration'))}
      height={frame.height} ref={frame.ref} sectionProps={{ 'data-density-points': rows.length }} sid={frame.sid} title={frame.title} typeScale={frame.typeScale} width={frame.width}>
      {plot.axes}
      <defs>
        <clipPath id={`${frame.sid}-clip`}><rect height={plotHeight} width={plotWidth} x={left} y={TOP} /></clipPath>
        <filter id={`${frame.sid}-soft`}><feGaussianBlur stdDeviation={cell * 0.7} /></filter>
      </defs>
      <g clipPath={`url(#${frame.sid}-clip)`}>
        {layers.map(({ grid, index, name }) => {
          const cells: React.ReactElement[] = [];
          for (let line = 0; line < lines; line += 1) {
            for (let column = 0; column < columns;) {
              const level = Math.ceil((grid[line * columns + column] / peak) * DENSITY_LEVELS - 0.25);
              let end = column + 1;
              while (end < columns && Math.ceil((grid[line * columns + end] / peak) * DENSITY_LEVELS - 0.25) === level) {end += 1;}
              if (level > 0) {
                const share = level / DENSITY_LEVELS;
                cells.push(<rect data-density-level={level} fill={name ? seriesColor(index) : interpolateColor(share, '#b9ddf1', '#123b63')}
                  fillOpacity={name ? share * 0.85 : Math.min(1, 0.35 + share)} height={cell + 0.5} key={`${line}-${column}`}
                  width={(end - column) * cell + 0.5} x={left + column * cell} y={TOP + line * cell} />);
              }
              column = end;
            }
          }
          return <g filter={`url(#${frame.sid}-soft)`} key={name}>{cells}</g>;
        })}
      </g>
      {targets.map((row) => {
        const label = detailRole ? textOf(detail[row]) : '';
        return (
          <circle className="dv-density-point" cx={xAt(xs[row] as number)} cy={yAt(ys[row] as number)} fill="#123b63" fillOpacity={selection.muted(row) ? 0.08 : 0.3} key={row} r="1.6"
            stroke="transparent" strokeWidth="8" {...selection.attrs(detailRole, row, label)}>
            <title>{`${label ? `${label}; ` : ''}${plot.describe(xs[row] as number, ys[row] as number)}`}</title>
          </circle>
        );
      })}
      {colors.names.length > 0 ? plot.legend : (
        <g aria-label={tr('Escala de densidad', 'Density scale')} transform={`translate(${frame.width - RIGHT - legendWidth} 3)`}>
          {Array.from({ length: DENSITY_LEVELS }, (_, index) => (
            <rect fill={interpolateColor((index + 1) / DENSITY_LEVELS, '#b9ddf1', '#123b63')} height="6" key={index} width={legendWidth / DENSITY_LEVELS + 0.4} x={(index * legendWidth) / DENSITY_LEVELS} />
          ))}
          <title>{tr('De menor a mayor concentración', 'From low to high concentration')}</title>
        </g>
      )}
    </ChartFrame>
  );
};

export const PolygonVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const xs = roleColumn(familyRole(visual, ['x_axis']));
  const ys = roleColumn(familyRole(visual, ['y_axis', 'value']));
  const shapeRoles = familyRoles(visual, ['series', 'detail'], isField);
  const shapeRole = shapeRoles[0];
  const shapeColumns = shapeRoles.map(roleColumn);
  const order = roleColumn(familyRole(visual, ['path']));
  const rows = numericRows(xs, ys);
  const plot = useNumericPlot(props, rows.map((row) => xs[row] as number), rows.map((row) => ys[row] as number), ['color']);
  const { frame, colors, xAt, yAt } = plot;
  if (rows.length === 0) {
    return <EmptyVisual className="dv-polygon" ref={frame.ref} sid={frame.sid} title={frame.title} typeScale={frame.typeScale} />;
  }
  const shapes = new Map<string, number[]>();
  for (const row of rows) {
    const key = JSON.stringify(shapeColumns.map((column) => column[row] ?? null));
    const shape = shapes.get(key);
    if (shape) {shape.push(row);} else {shapes.set(key, [row]);}
  }
  const before = (one: number, other: number) => {
    const [left, right] = [order[one], order[other]];
    if (isBlank(left) || isBlank(right)) {return one - other;}
    const gap = Number(left) - Number(right);
    return Number.isFinite(gap) ? gap || one - other : String(left).localeCompare(String(right));
  };
  const selection = markSelection(props);
  return (
    <ChartFrame className="dv-polygon" desc={chartSummary(tr('polígonos', 'polygons'), plot.summary, shapes.size, `${rows.length} ${tr('vértices', 'vertices')}`)}
      height={frame.height} ref={frame.ref} sid={frame.sid} title={frame.title} typeScale={frame.typeScale} width={frame.width}>
      {plot.axes}
      {[...shapes].map(([key, members]) => {
        const [row] = members;
        const label = [...shapeColumns.map((column) => textOf(column[row])), colors.textAt(row)].filter(Boolean).join(' / ');
        const title = `${label || frame.title}${measureColorText(colors.tint, row)}`;
        if (members.length < 3) {
          return members.map((member) => (
            <circle className="dv-polygon-point" cx={xAt(xs[member] as number)} cy={yAt(ys[member] as number)} fill={colors.fillAt(row)} key={member} r="3.5" {...selection.attrs(shapeRole, member, label)}><title>{title}</title></circle>
          ));
        }
        return (
          <polygon className="dv-polygon-shape" data-polygon={shapeRole ? textOf(shapeColumns[0][row]) : ''} fill={colors.fillAt(row)} fillOpacity={selection.muted(row) ? MUTED_OPACITY : 0.8}
            key={key} points={[...members].sort(before).map((member) => `${xAt(xs[member] as number)},${yAt(ys[member] as number)}`).join(' ')}
            stroke="#ffffff" strokeLinejoin="round" strokeWidth="1" {...selection.attrs(shapeRole, row, label)}>
            <title>{title}</title>
          </polygon>
        );
      })}
      {plot.legend}
    </ChartFrame>
  );
};
