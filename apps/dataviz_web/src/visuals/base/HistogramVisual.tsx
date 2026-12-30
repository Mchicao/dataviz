import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { formatScalar, getRole, roleFormat } from './data';
import {
  ACCENT_COLOR, AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, formatAxis, formatDetail, maxOf, minOf, niceMax, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import { MUTED_OPACITY, PlotAxes, familyRole, isNumber, markSelection } from './markPrimitives';
import { mirrored } from './visualLook';

interface Bin {
  count: number;
  from: number;
  row: number;
}

interface Bins {
  bins: Bin[];
  step: number;
}

function buildBins(values: number[]): Bins {
  const min = minOf(values);
  const max = maxOf(values);
  if (max === min) {return { bins: [{ count: values.length, from: min - 0.5, row: -1 }], step: 1 };}
  const size = Math.max(4, Math.min(16, Math.ceil(Math.sqrt(values.length))));
  const step = (max - min) / size;
  const bins = Array.from({ length: size }, (_, index) => ({ count: 0, from: min + index * step, row: -1 }));
  for (const value of values) {bins[Math.min(size - 1, Math.floor((value - min) / step))].count += 1;}
  return { bins, step };
}

function readBins(visual: InterpretedVisual) {
  const start = familyRole(visual, ['x_axis']);
  const count = familyRole(visual, ['y_axis', 'value'], (role) => role.ref !== start?.ref);
  const starts = roleColumn(start);
  const counts = roleColumn(count);
  if (!start || !count || !starts.some(isNumber) || !counts.some(isNumber)) {return null;}
  const found = new Map<number, Bin>();
  for (const [row, from] of starts.entries()) {
    const value = counts[row];
    if (!isNumber(from) || !isNumber(value)) {continue;}
    const bin = found.get(from);
    if (bin) {bin.count += value;} else {found.set(from, { count: value, from, row });}
  }
  const bins = [...found.values()].sort((one, other) => one.from - other.from);
  if (bins.length === 0) {return null;}
  const gaps = bins.slice(1).map((bin, index) => bin.from - bins[index].from);
  return { bins, count, start, step: gaps.length > 0 ? minOf(gaps) : 1 };
}

export const HistogramVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const ready = readBins(visual);
  const valueRole = ready?.start ?? getRole(visual, ['value', 'y_axis', 'y', 'x_axis']);
  const values = ready ? [] : roleColumn(valueRole).filter(isNumber);
  if (!ready && values.length === 0) {
    return <EmptyVisual className="dv-histogram" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const { bins, step } = ready ?? buildBins(values);
  const valueRef = valueRole?.ref ?? '';
  const format = ready ? visual.role_formats?.[valueRef] : roleFormat(visual, valueRef);
  const countRef = ready?.count.ref ?? '';
  const countFormat = ready ? roleFormat(visual, countRef) : undefined;
  const countText = (value: number) => (ready ? formatDetail(value, countRef, countFormat) : formatScalar(value));
  const edge = (value: number) => {
    const tidy = Number(value.toPrecision(12));
    return format ? formatScalar(tidy, valueRef, format) : formatScalar(Math.round(tidy * 100) / 100, valueRef);
  };
  const total = bins.reduce((sum, bin) => sum + bin.count, 0);
  const first = bins[0].from;
  const span = (bins.at(-1)?.from ?? first) + step - first;
  const max = niceMax(maxOf(bins.map((bin) => bin.count), 0));
  const fontSize = Math.max(7, 10 * typeScale);
  const top = 14;
  const right = 18;
  const baseline = height - fontSize - 14;
  const tickCount = Math.max(2, Math.min(6, Math.floor((baseline - top) / 26)));
  const ticks = Array.from({ length: tickCount }, (_, index) => (max * index) / (tickCount - 1));
  const tickText = (tick: number) => (ready ? formatAxis(tick, countRef, countFormat) : formatScalar(tick));
  const left = Math.max(38, maxOf(ticks.map((tick) => tickText(tick).length)) * 6.2 + 16);
  const innerWidth = width - left - right;
  const axes = visual.look?.axes;
  const xAt = mirrored((value) => left + ((value - first) / span) * innerWidth, left + width - right, axes?.category?.reversed);
  const yAt = mirrored((count) => baseline - (Math.max(0, count) / max) * (baseline - top), top + baseline, axes?.value?.reversed);
  const slots = Math.round(span / step);
  const labelStride = Math.max(1, Math.ceil(slots / Math.max(1, Math.floor(innerWidth / 58))));
  const marks = Array.from({ length: Math.floor(slots / labelStride) + 1 }, (_, index) => first + index * labelStride * step);
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-histogram"
      desc={chartSummary(tr('histograma', 'histogram'), valueRef, ready ? bins.length : values.length, ready ? `${edge(first)} – ${edge(first + span)}` : `${formatScalar(minOf(values), valueRef, format)} – ${formatScalar(maxOf(values), valueRef, format)}`)}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-bin-count': bins.length, 'data-bin-total': total }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <PlotAxes bottom={baseline} fontSize={fontSize} left={left} right={width - right} top={top} y={{ at: yAt, format: tickText, ticks }} />
      {bins.map((bin, index) => {
        const [from, to] = [xAt(bin.from), xAt(bin.from + step)];
        const [end, zero] = [yAt(bin.count), yAt(0)];
        const range = `${edge(bin.from)} – ${edge(bin.from + step)}`;
        return (
          <rect
            className="dv-histogram-bin"
            data-histogram-bin={index}
            data-histogram-count={bin.count}
            fill={ACCENT_COLOR}
            fillOpacity={selection.muted(bin.row) ? MUTED_OPACITY : undefined}
            height={Math.max(bin.count > 0 ? 1 : 0, Math.abs(zero - end))}
            key={bin.from}
            width={Math.max(1, Math.abs(to - from) - 1)}
            x={Math.min(from, to) + 0.5}
            y={Math.min(end, zero)}
            {...selection.attrs(ready?.start, bin.row, range)}
          >
            <title>{`${range}: ${countText(bin.count)} ${ready ? roleLabel(visual, countRef) : tr('valores', 'values')}`}</title>
          </rect>
        );
      })}
      {marks.map((mark) => (
        <text data-axis-label="true" fill={AXIS_TEXT} fontSize={fontSize} key={mark} textAnchor="middle" x={xAt(mark)} y={baseline + fontSize + 5}>
          {formatAxis(Number(mark.toPrecision(format || Number.isInteger(step) ? 12 : 3)), valueRef, format)}
        </text>
      ))}
    </ChartFrame>
  );
};
