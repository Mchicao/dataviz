import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { withRowTotals } from './RowTotals';
import { formatScalar, roleFormat } from './data';
import { truncateLabel } from './axisDensity';
import {
  ChartFrame, EmptyVisual, chartSummary, formatAxis, formatDetail, maxOf, minOf, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import { MUTED_OPACITY, familyRoles, familyRole, inkOn, isField, isNumber, markColors, markSelection, measureRole, textOf } from './markPrimitives';
import { MeasureColorLegend, measureColorText } from './measureColor';
import { renderSeriesLegend } from './seriesLegend';

interface Circle {
  radius: number;
  x: number;
  y: number;
}

interface Link {
  circle: Circle;
  next: Link;
  previous: Link;
}

function rest(circle: Circle, first: Circle, second: Circle): void {
  const [dx, dy] = [first.x - second.x, first.y - second.y];
  const distance = dx * dx + dy * dy;
  const toSecond = (second.radius + circle.radius) ** 2;
  const toFirst = (first.radius + circle.radius) ** 2;
  const along = (distance + toSecond - toFirst) / (2 * distance);
  const aside = Math.sqrt(Math.max(0, toSecond / distance - along * along));
  circle.x = second.x + along * dx - aside * dy;
  circle.y = second.y + along * dy + aside * dx;
}

const overlaps = (one: Circle, other: Circle): boolean => {
  const reach = one.radius + other.radius - 1e-6;
  return reach * reach > (one.x - other.x) ** 2 + (one.y - other.y) ** 2;
};

const pull = ({ circle, next: { circle: other } }: Link): number => {
  const reach = circle.radius + other.radius;
  return ((circle.x * other.radius + other.x * circle.radius) / reach) ** 2 + ((circle.y * other.radius + other.y * circle.radius) / reach) ** 2;
};

function join(first: Link, second: Link): void {
  first.next = second;
  second.previous = first;
}

function linkOf(circle: Circle): Link {
  const link = { circle } as Link;
  join(link, link);
  return link;
}

function collision(first: Link, second: Link, circle: Circle): { ahead: boolean; link: Link } | null {
  let ahead = second.next;
  let behind = first.previous;
  let reachAhead = second.circle.radius;
  let reachBehind = first.circle.radius;
  do {
    if (reachAhead <= reachBehind) {
      if (overlaps(ahead.circle, circle)) {return { ahead: true, link: ahead };}
      reachAhead += ahead.circle.radius;
      ahead = ahead.next;
    } else {
      if (overlaps(behind.circle, circle)) {return { ahead: false, link: behind };}
      reachBehind += behind.circle.radius;
      behind = behind.previous;
    }
  } while (ahead !== behind.next);
  return null;
}

export function packCircles(radii: readonly number[]): Circle[] {
  const circles = radii.map((radius) => ({ radius, x: 0, y: 0 }));
  if (circles.length < 2) {return circles;}
  circles[0].x = -circles[1].radius;
  circles[1].x = circles[0].radius;
  if (circles.length < 3) {return circles;}
  rest(circles[2], circles[1], circles[0]);
  let first = linkOf(circles[0]);
  let second = linkOf(circles[1]);
  const third = linkOf(circles[2]);
  join(first, second);
  join(second, third);
  join(third, first);
  for (const circle of circles.slice(3)) {
    rest(circle, first.circle, second.circle);
    for (let hit = collision(first, second, circle); hit; hit = collision(first, second, circle)) {
      if (hit.ahead) {second = hit.link;} else {first = hit.link;}
      join(first, second);
      rest(circle, first.circle, second.circle);
    }
    const link = linkOf(circle);
    join(first, link);
    join(link, second);
    let nearest = first;
    for (let candidate = first.next; candidate !== first; candidate = candidate.next) {
      if (pull(candidate) < pull(nearest)) {nearest = candidate;}
    }
    first = nearest;
    second = first.next;
  }
  return circles;
}

function bubbleRoles(visual: InterpretedVisual) {
  const valueRole = measureRole(visual, ['value', 'size', 'y_axis']);
  const colorRole = familyRole(visual, ['color', 'series']);
  const named = familyRoles(visual, ['category', 'x_axis', 'label', 'row', 'detail'], isField);
  const nameRoles = named.length > 0 ? named : colorRole && isField(colorRole) ? [colorRole] : [];
  return { colorRole, nameRoles, valueRole };
}

const PackedBubblesPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const { colorRole, nameRoles, valueRole } = bubbleRoles(visual);
  const names = nameRoles.map(roleColumn);
  const groupColumn = colorRole && isField(colorRole) ? roleColumn(colorRole) : [];
  const totals = new Map<string, { label: string; row: number; value: number }>();
  for (const [row, value] of roleColumn(valueRole).entries()) {
    if (!isNumber(value) || value <= 0) {continue;}
    const label = names.map((column) => textOf(column[row])).join(' / ');
    const key = JSON.stringify([label, groupColumn[row] ?? null]);
    const entry = totals.get(key) ?? { label, row, value: 0 };
    entry.value += value;
    totals.set(key, entry);
  }
  const entries = [...totals.values()].sort((a, b) => b.value - a.value);
  if (entries.length === 0) {
    return <EmptyVisual className="dv-packed-bubbles" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const legendFont = Math.max(7, 9.5 * typeScale);
  const colors = markColors(visual, colorRole, width, height, legendFont);
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const packed = packCircles(entries.map((entry) => Math.sqrt(entry.value)));
  const low = { x: minOf(packed.map((circle) => circle.x - circle.radius)), y: minOf(packed.map((circle) => circle.y - circle.radius)) };
  const high = { x: maxOf(packed.map((circle) => circle.x + circle.radius)), y: maxOf(packed.map((circle) => circle.y + circle.radius)) };
  const plotHeight = Math.max(20, height - colors.legendHeight - 8);
  const fit = Math.min((width - 8) / (high.x - low.x), plotHeight / (high.y - low.y));
  const xAt = (value: number) => width / 2 + (value - (low.x + high.x) / 2) * fit;
  const yAt = (value: number) => 4 + plotHeight / 2 + (value - (low.y + high.y) / 2) * fit;
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-packed-bubbles"
      desc={chartSummary(tr('burbujas', 'bubbles'), valueRef, entries.length, `≤ ${formatScalar(entries[0].value, valueRef, format)}`)}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-bubble-count': entries.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      {entries.map((entry, index) => {
        const circle = packed[index];
        const radius = Math.max(0.5, circle.radius * fit - 0.75);
        const fill = colors.fillAt(entry.row);
        const fontSize = Math.max(8, Math.min(15, radius * 0.3));
        const maxChars = Math.floor((radius * 1.75) / (fontSize * 0.56));
        const value = formatAxis(entry.value, valueRef, format);
        const both = radius > fontSize * 2 && value.length <= maxChars;
        const group = colors.textAt(entry.row);
        return (
          <g key={`${entry.label}-${entry.row}`}>
            <circle className="dv-bubble" cx={xAt(circle.x)} cy={yAt(circle.y)} data-bubble={entry.label} fill={fill} fillOpacity={selection.muted(entry.row) ? MUTED_OPACITY : undefined} r={radius}
              {...selection.attrs(nameRoles[0], entry.row, entry.label)}>
              <title>{`${entry.label || roleLabel(visual, valueRef)}: ${formatDetail(entry.value, valueRef, format)}${group && group !== entry.label ? `; ${group}` : ''}${measureColorText(colors.tint, entry.row)}`}</title>
            </circle>
            {maxChars >= 5 && (
              <text fill={inkOn(fill)} fontSize={fontSize} pointerEvents="none" textAnchor="middle" x={xAt(circle.x)} y={yAt(circle.y) + fontSize * (both ? -0.15 : 0.35)}>
                {truncateLabel(entry.label, maxChars)}
                {both && <tspan dy={fontSize * 1.15} x={xAt(circle.x)}>{value}</tspan>}
              </text>
            )}
          </g>
        );
      })}
      {colors.tint ? <MeasureColorLegend color={colors.tint} fontSize={legendFont} left={8} y={height - 3} /> : renderSeriesLegend(colors.legend, height, legendFont, colors.paint)}
    </ChartFrame>
  );
};

export const PackedBubblesVisual = withRowTotals(PackedBubblesPlot, (visual) => {
  const { colorRole, nameRoles, valueRole } = bubbleRoles(visual);
  return { area: true, keys: colorRole && isField(colorRole) ? [...nameRoles, colorRole] : nameRoles, values: nameRoles.length > 0 ? [valueRole] : [] };
});
