import React from 'react';
import type { Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { formatScalar } from './data';
import {
  ChartFrame, EmptyVisual, chartSummary, compactCategoryLabel, dateValue, formatAxis, formatDetail, maxOf, minOf, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import {
  MUTED_OPACITY, PlotAxes, RowTicks, familyRole, familyRoles, isField, isNumber, labelGutter, markColors, markSelection, measureRole, rangeScale, textOf,
} from './markPrimitives';
import { MeasureColorLegend, measureColorText } from './measureColor';
import { renderSeriesLegend } from './seriesLegend';

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const MONTH = 30.44 * DAY;
const SHORT_STEPS = [HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR, DAY, 2 * DAY, 7 * DAY, 14 * DAY];
const MONTH_STEPS = [1, 2, 3, 6, 12, 24, 60, 120, 240];

interface Bar {
  done: number | null;
  end: number;
  lane: number;
  length: number | null;
  row: number;
  start: number;
}

function timeOf(value: Scalar | undefined): number | null {
  if (typeof value !== 'string' || !/\d{4}|\d[/-]\d/.test(value)) {return null;}
  const exact = dateValue(value);
  if (exact !== null) {return exact;}
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) {return null;}
  return /^\d{4}(?:-\d{2}){0,2}$|Z$|[+-]\d{2}:?\d{2}$/.test(value) ? parsed : parsed - new Date(parsed).getTimezoneOffset() * 60_000;
}

const isoOf = (time: number): string => new Date(time).toISOString();

function dayText(time: number): string {
  const text = isoOf(time);
  return `${text.slice(0, 10)}${text.slice(11, 16) === '00:00' ? '' : ` ${text.slice(11, 16)}`}`;
}

function timeTicks(min: number, max: number, count: number): { label: string; time: number }[] {
  const target = (max - min) / count;
  const step = SHORT_STEPS.find((candidate) => candidate >= target);
  if (step) {
    const first = Math.ceil(min / step) * step;
    return Array.from({ length: Math.max(0, Math.floor((max - first) / step) + 1) }, (_, index) => {
      const time = first + index * step;
      const text = isoOf(time);
      const isDay = text.slice(11, 16) === '00:00';
      return { label: isDay ? String(compactCategoryLabel(text.slice(0, 10))) : text.slice(11, 16), time };
    });
  }
  const months = MONTH_STEPS.find((candidate) => candidate * MONTH >= target) ?? 600;
  const start = new Date(min);
  const from = Math.ceil((start.getUTCFullYear() * 12 + start.getUTCMonth()) / months) * months;
  const ticks: { label: string; time: number }[] = [];
  for (let month = from; ; month += months) {
    const time = Date.UTC(Math.floor(month / 12), month % 12);
    if (time > max) {return ticks;}
    if (time >= min) {ticks.push({ label: months >= 12 ? isoOf(time).slice(0, 4) : String(compactCategoryLabel(isoOf(time).slice(0, 7))), time });}
  }
}

export const GanttVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const startRole = familyRole(visual, ['x_axis', 'start', 'date', 'column']);
  const rowRoles = familyRoles(visual, ['category', 'row', 'y_axis'], (role) => isField(role) && role.ref !== startRole?.ref);
  const ends = roleColumn(familyRole(visual, ['comparison_metric']));
  const ended = ends.some((end) => timeOf(end) !== null);
  const lengthRole = measureRole(visual, ended ? ['size', 'duration'] : ['size', 'value', 'duration']);
  const progress = ended ? roleColumn(familyRole(visual, ['value'])) : [];
  const whole = progress.some((value) => Number(value) > 1) ? 100 : 1;
  const names = rowRoles.map(roleColumn);
  const starts = roleColumn(startRole);
  const lengths = ended ? ends : roleColumn(lengthRole);
  const dated = starts.some((start) => timeOf(start) !== null);
  const rows = new Map<string, Bar[]>();
  for (const [row, cell] of starts.entries()) {
    const start = dated ? timeOf(cell) : isNumber(cell) ? cell : null;
    if (start === null) {continue;}
    const size = lengths[row];
    const until = dated ? timeOf(size) : null;
    const length = isNumber(size) ? size : until === null ? null : (until - start) / DAY;
    const reach = start + (length ?? 0) * (dated ? DAY : 1);
    const name = names.map((column) => textOf(column[row])).join(' / ');
    const bars = rows.get(name) ?? [];
    const share = Number(progress[row] ?? Number.NaN) / whole;
    bars.push({ done: share >= 0 && share <= 1 ? share : null, end: Math.max(start, reach), lane: 0, length, row, start: Math.min(start, reach) });
    rows.set(name, bars);
  }
  const all = [...rows.values()].flat();
  if (all.length === 0) {
    return <EmptyVisual className="dv-gantt" reason={tr('sin fechas válidas', 'no valid dates')} ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const lanes = new Map([...rows].map(([name, bars]) => {
    const freed: number[] = [];
    for (const bar of bars.sort((one, other) => one.start - other.start)) {
      const free = freed.findIndex((end) => end <= bar.start);
      bar.lane = free === -1 ? freed.length : free;
      freed[bar.lane] = bar.end;
    }
    return [name, freed.length];
  }));
  const rowNames = [...rows.keys()];
  const fontSize = Math.max(7, 10 * typeScale);
  const legendFont = Math.max(7, 9.5 * typeScale);
  const colors = markColors(visual, familyRole(visual, ['color', 'series']), width, height, legendFont);
  const startRef = startRole?.ref ?? '';
  const lengthRef = lengthRole?.ref ?? '';
  const lengthFormat = visual.role_formats?.[lengthRef];
  const top = 10;
  const right = 18;
  const bottom = height - fontSize - 12 - colors.legendHeight;
  const left = rowRoles.length > 0 ? Math.min(Math.max(48, labelGutter(rowNames, fontSize)), width * 0.32) : 16;
  const tickCount = Math.max(2, Math.min(8, Math.floor((width - left - right) / 70)));
  const [first, last] = [minOf(all.map((bar) => bar.start)), maxOf(all.map((bar) => bar.end))];
  const plain = dated ? null : rangeScale(first, last, tickCount);
  const pad = first === last ? DAY : (last - first) * 0.01;
  const [min, max] = plain ? [plain.min, plain.max] : [first - pad, last + pad];
  const times = plain ? [] : timeTicks(min, max, tickCount);
  const timeLabels = new Map(times.map((tick) => [tick.time, tick.label]));
  const xAt = (value: number) => left + ((value - min) / (max - min)) * (width - left - right);
  const at = (value: number) => (dated ? dayText(value) : formatScalar(value));
  const band = (bottom - top) / rows.size;
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-gantt"
      desc={chartSummary('gantt', roleLabel(visual, lengthRef), all.length, `${at(first)} – ${at(last)}`)}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-gantt-bars': all.length, 'data-gantt-rows': rows.size }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <PlotAxes bottom={bottom} fontSize={fontSize} left={left} right={width - right} top={top}
        x={{ at: xAt, format: (tick) => timeLabels.get(tick) ?? formatAxis(tick, startRef, visual.role_formats?.[startRef]), ticks: plain?.ticks ?? times.map((tick) => tick.time) }}
        y={{ at: () => bottom, format: () => '', ticks: [] }} />
      {rowRoles.length > 0 && <RowTicks band={band} fontSize={fontSize} names={rowNames} top={top} x={left - 8} />}
      {[...rows].map(([name, bars], index) => {
        const shown = Math.max(1, Math.min(lanes.get(name) ?? 1, Math.floor((band * 0.8) / 4)));
        const laneHeight = Math.min(28, (band * 0.8) / shown);
        const offset = top + (index + 0.5) * band - (laneHeight * shown) / 2;
        return (
          <g key={name}>
            {index > 0 && band > 8 && <line stroke="var(--dv-grid, #e2e7ec)" x1={left} x2={width - right} y1={top + index * band} y2={top + index * band} />}
            {bars.map((bar) => bar.done !== null && (
              <rect className="dv-gantt-done" fill={colors.fillAt(bar.row)} height={Math.max(1.5, laneHeight - (shown > 1 ? 1 : 0))} key={`done-${bar.row}`}
                width={Math.max(0, xAt(bar.end) - xAt(bar.start)) * bar.done} x={xAt(bar.start)} y={offset + (bar.lane % shown) * laneHeight} />
            ))}
            {bars.map((bar) => {
              const group = colors.textAt(bar.row);
              const label = [name, group !== name && group].filter(Boolean).join(' / ');
              return (
                <rect
                  className="dv-gantt-bar"
                  data-gantt-row={name}
                  fill={colors.fillAt(bar.row)}
                  fillOpacity={selection.muted(bar.row) ? MUTED_OPACITY : bar.done === null ? undefined : 0.45}
                  height={Math.max(1.5, laneHeight - (shown > 1 ? 1 : 0))}
                  key={bar.row}
                  rx="1.5"
                  width={Math.max(2, xAt(bar.end) - xAt(bar.start))}
                  x={xAt(bar.start)}
                  y={offset + (bar.lane % shown) * laneHeight}
                  {...selection.attrs(rowRoles[0] ?? startRole, bar.row, label)}
                >
                  <title>{`${label ? `${label}: ` : ''}${at(bar.start)} – ${at(bar.end)}${bar.length === null ? '' : `; ${tr('duración', 'duration')} ${formatDetail(Math.round(bar.length * 100) / 100, lengthRef, lengthFormat)}${dated ? ` ${tr('días', 'days')}` : ''}`}${bar.done === null ? '' : `; ${Math.round(bar.done * 100)}%`}${measureColorText(colors.tint, bar.row)}`}</title>
                </rect>
              );
            })}
          </g>
        );
      })}
      {colors.tint ? <MeasureColorLegend color={colors.tint} fontSize={legendFont} left={left} y={height - 3} /> : renderSeriesLegend(colors.legend, height, legendFont, colors.paint)}
    </ChartFrame>
  );
};
