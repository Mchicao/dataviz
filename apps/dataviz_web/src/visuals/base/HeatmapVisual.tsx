import React from 'react';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { withRowTotals } from './RowTotals';
import { roleFormat } from './data';
import { truncateLabel } from './axisDensity';
import { axisOrder } from './axisOrder';
import {
  AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, compactCategoryLabels, formatAxis, formatDetail, maxOf, minOf, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import {
  MUTED_OPACITY, RowTicks, familyRole, familyRoles, inkOn, isBlank, isField, isMeasure, isNumber, labelGutter, markSelection, measureRole, textOf,
} from './markPrimitives';
import { MeasureColorLegend, measureColor, measureShade } from './measureColor';

const HEADER_CHARS = 16;
const SLANT = (38 * Math.PI) / 180;

function inOrder(visual: InterpretedVisual, roles: InterpretedRole[], count: number): { keys: string[]; names: string[]; rows: Map<string, number> } {
  const columns = roles.map(roleColumn);
  const rows = new Map<string, number>();
  const keys = Array.from({ length: count }, (_, row) => columns.map((column) => textOf(column[row])).join(' / '));
  for (const [row, key] of keys.entries()) {
    if (!rows.has(key)) {rows.set(key, row);}
  }
  const names = [...rows.keys()];
  const arrange = (members: string[], level: number): string[] => {
    if (level >= columns.length || members.length < 2) {return members;}
    const groups = new Map<Scalar, string[]>();
    for (const name of members) {
      const value = columns[level][rows.get(name) ?? 0] ?? null;
      const group = groups.get(value);
      if (group) {group.push(name);} else {groups.set(value, [name]);}
    }
    const values = [...groups.keys()];
    return axisOrder(visual, roles[level].ref, values).flatMap((index) => arrange(groups.get(values[index]) ?? [], level + 1));
  };
  return { keys, names: arrange(names, 0), rows };
}

function heatmapRoles(visual: InterpretedVisual) {
  const spare = familyRoles(visual, ['category', 'series', 'color'], isField);
  const pick = (families: string[], taken: InterpretedRole[]): InterpretedRole[] => {
    const isFree = (role: InterpretedRole) => !taken.some((other) => other.ref === role.ref);
    const named = familyRoles(visual, families, isField).filter(isFree);
    return named.length > 0 ? named : spare.filter(isFree).slice(0, 1);
  };
  const rowRoles = pick(['row', 'y_axis'], familyRoles(visual, ['column', 'x_axis'], isField));
  const columnRoles = pick(['column', 'x_axis'], rowRoles);
  const labelRoles = familyRoles(visual, ['label']);
  const valueRole = measureRole(visual, ['value', 'y', 'size']) ?? familyRole(visual, ['x_axis', 'y_axis'], isMeasure);
  const shadeRole = familyRole(visual, ['color'], isMeasure) ?? valueRole ?? labelRoles.find(isMeasure);
  const textRoles = labelRoles.length > 0 ? labelRoles : valueRole ? [valueRole] : shadeRole ? [shadeRole] : [];
  return { columnRoles, rowRoles, shadeRole, textRoles };
}

export const HeatmapVisual = withRowTotals((props: VisualProps) => <HeatmapPlot {...props} />, (visual) => {
  const { columnRoles, rowRoles, shadeRole, textRoles } = heatmapRoles(visual);
  const keys = [...rowRoles, ...columnRoles];
  return { keys, values: keys.length > 0 ? [shadeRole, ...textRoles] : [] };
});

const HeatmapPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const { columnRoles, rowRoles, shadeRole, textRoles } = heatmapRoles(visual);
  const shades = roleColumn(shadeRole);
  const count = rowRoles.length + columnRoles.length === 0 ? 0 : maxOf([...rowRoles, ...columnRoles].map((role) => roleColumn(role).length), 0);
  if (count === 0 || (shades.length === 0 && textRoles.length === 0)) {
    return <EmptyVisual className="dv-heatmap" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const lines = inOrder(visual, rowRoles, count);
  const headers = inOrder(visual, columnRoles, count);
  const members = new Map<string, number[]>();
  for (let row = 0; row < count; row += 1) {
    const key = JSON.stringify([lines.keys[row], headers.keys[row]]);
    const group = members.get(key);
    if (group) {group.push(row);} else {members.set(key, [row]);}
  }
  const sum = (values: Scalar[], rows: number[]): number | null => {
    const numbers = rows.map((row) => values[row]).filter(isNumber);
    return numbers.length > 0 ? numbers.reduce((total, value) => total + value, 0) : null;
  };
  const textColumns = textRoles.map((role) => ({ format: roleFormat(visual, role.ref), role, values: roleColumn(role) }));
  const cells = lines.names.flatMap((rowKey, line) => headers.names.flatMap((columnKey, column) => {
    const rows = members.get(JSON.stringify([rowKey, columnKey]));
    if (!rows) {return [];}
    const texts = (write: typeof formatDetail) => textColumns.flatMap(({ format, role, values }) => {
      const total = sum(values, rows);
      const first = values[rows[0]];
      return total === null ? isBlank(first) ? [] : [textOf(first)] : [write(total, role.ref, format)];
    }).join(' · ');
    return [{ column, columnKey, exact: texts(formatDetail), line, row: rows[0], rowKey, short: texts(formatAxis), value: sum(shades, rows) }];
  }));
  const numbers = cells.flatMap((cell) => (cell.value === null ? [] : [cell.value]));
  const [min, max] = [minOf(numbers, numbers[0] ?? 0), maxOf(numbers, numbers[0] ?? 0)];
  const { shade } = measureShade(min, max, visual.look?.color_scale);
  const tint = measureColor(shadeRole, visual);

  const shadeRef = shadeRole?.ref ?? '';
  const shadeFormat = roleFormat(visual, shadeRef);
  const fontSize = Math.max(7, 10 * typeScale);
  const charWidth = fontSize * 0.58;
  const legendHeight = tint ? Math.ceil(fontSize * 1.4) + 6 : 4;
  const left = rowRoles.length > 0 ? Math.min(Math.max(40, labelGutter(lines.names, fontSize)), width * 0.32) : 8;
  const headerNames = compactCategoryLabels(headers.names).map(String);
  const longest = Math.min(HEADER_CHARS, maxOf(headerNames.map((name) => name.length), 0));
  const columnCount = headers.names.length;
  const slanted = columnRoles.length > 0 && longest * charWidth + 6 > (width - left - 10) / columnCount;
  const right = slanted ? Math.min(width * 0.12, Math.max(10, longest * charWidth * Math.cos(SLANT) - (width - left) / columnCount / 2)) : 10;
  const top = columnRoles.length === 0 ? 6 : slanted ? Math.min(height * 0.32, longest * charWidth * Math.sin(SLANT) + fontSize + 6) : fontSize + 10;
  const headerChars = slanted ? Math.max(3, Math.floor((top - fontSize - 4) / (charWidth * Math.sin(SLANT)))) : 0;
  const cellWidth = (width - left - right) / columnCount;
  const cellHeight = Math.max(1, (height - top - legendHeight) / lines.names.length);
  const headerStride = Math.max(1, Math.ceil((fontSize + 3) / cellWidth));
  const textSize = Math.max(7, 9.5 * typeScale);
  const selection = markSelection(props);
  const selectRole = rowRoles[0] ?? columnRoles[0];

  return (
    <ChartFrame
      className="dv-heatmap"
      desc={chartSummary(tr('mapa de calor', 'heatmap'), `${roleLabel(visual, shadeRef)} (${[...rowRoles, ...columnRoles].map((role) => roleLabel(visual, role.ref)).join(' × ')})`, cells.length, numbers.length > 0 ? `${formatDetail(min, shadeRef, shadeFormat)} – ${formatDetail(max, shadeRef, shadeFormat)}` : '')}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-heatmap-cells': cells.length, 'data-heatmap-cols': columnCount, 'data-heatmap-rows': lines.names.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      {columnRoles.length > 0 && headerNames.map((name, index) => {
        if (index % headerStride !== 0) {return null;}
        const x = left + (index + 0.5) * cellWidth;
        return (
          <text fill={AXIS_TEXT} fontSize={fontSize} key={headers.names[index]} textAnchor={slanted ? 'start' : 'middle'} transform={slanted ? `rotate(-38 ${x} ${top - 5})` : undefined} x={x} y={top - 5}>
            <title>{headers.names[index]}</title>
            {truncateLabel(name, headerChars)}
          </text>
        );
      })}
      {rowRoles.length > 0 && <RowTicks band={cellHeight} fontSize={fontSize} names={lines.names} top={top} x={left - 6} />}
      {cells.map((cell) => {
        const x = left + cell.column * cellWidth;
        const y = top + cell.line * cellHeight;
        const fill = tint?.members ? tint.fillAt(cell.row) : cell.value === null ? undefined : shade(cell.value);
        const text = [cell.exact, cell.short].find((candidate) => candidate.length * textSize * 0.56 + 4 <= cellWidth);
        const name = [rowRoles.length > 0 && cell.rowKey, columnRoles.length > 0 && cell.columnKey].filter(Boolean).join(' / ');
        const facts = [
          cell.exact,
          cell.value !== null && !textRoles.some((role) => role.ref === shadeRef) && `${roleLabel(visual, shadeRef)}: ${formatDetail(cell.value, shadeRef, shadeFormat)}`,
        ].filter(Boolean).join('; ');
        return (
          <g key={`${cell.line}-${cell.column}`}>
            <rect
              className="dv-heatmap-cell"
              data-heatmap-cell={`${cell.rowKey}:${cell.columnKey}`}
              fill={fill ?? 'transparent'}
              fillOpacity={selection.muted(cell.row) ? MUTED_OPACITY : undefined}
              height={Math.max(1, cellHeight - 1)}
              width={Math.max(1, cellWidth - 1)}
              x={x}
              y={y}
              {...selection.attrs(selectRole, cell.row, name, true, { x: cell.column, y: cell.line })}
            >
              <title>{`${name}: ${facts}`}</title>
            </rect>
            {text && cellHeight >= textSize + 2 && (
              <text fill={fill && !selection.muted(cell.row) ? inkOn(fill) : AXIS_TEXT} fontSize={textSize} pointerEvents="none" textAnchor="middle" x={x + cellWidth / 2} y={y + cellHeight / 2 + textSize * 0.35}>{text}</text>
            )}
          </g>
        );
      })}
      {tint && <MeasureColorLegend color={{ ...tint, max, min, shade }} fontSize={fontSize} left={left} y={height - 3} />}
    </ChartFrame>
  );
};
