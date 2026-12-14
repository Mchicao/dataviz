import React from 'react';
import type { VisualProps } from './types';
import { formatScalar, getRole } from './data';
import { truncateLabel } from './axisDensity';
import {
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  formatAxis,
  formatDetail,
  interpolateColor,
  numericOf,
  roleColumn,
  useVisualMeta,
} from './chartPrimitives';

export const HeatmapVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const rowRole = getRole(visual, ['row', 'category', 'y_axis']);
  const columnRole = getRole(visual, ['column', 'series', 'x_axis', 'color']);
  const valueRole = getRole(visual, ['value', 'y', 'size']);
  const rows = roleColumn(rowRole);
  const cols = roleColumn(columnRole);
  const vals = roleColumn(valueRole);

  const totals = new Map<string, number>();
  const rowTotals = new Map<string, number>();
  const colTotals = new Map<string, number>();
  const n = Math.max(rows.length, cols.length, vals.length);
  for (let index = 0; index < n; index += 1) {
    const row = String(rows[index] ?? '');
    const col = String(cols[index] ?? '');
    const value = numericOf(vals[index] ?? 0);
    if (!row || !col) {continue;}
    const key = `${row}\u0000${col}`;
    totals.set(key, (totals.get(key) ?? 0) + value);
    rowTotals.set(row, (rowTotals.get(row) ?? 0) + value);
    colTotals.set(col, (colTotals.get(col) ?? 0) + value);
  }
  const orderedRows = [...rowTotals.keys()].sort((a, b) => (rowTotals.get(b) ?? 0) - (rowTotals.get(a) ?? 0));
  const orderedCols = [...colTotals.keys()].sort((a, b) => (colTotals.get(b) ?? 0) - (colTotals.get(a) ?? 0));
  const aggregated = orderedRows.flatMap((rowKey, row) => orderedCols.map((colKey, col) => ({
    col,
    colKey,
    key: `${rowKey}\u0000${colKey}`,
    row,
    rowKey,
    value: totals.get(`${rowKey}\u0000${colKey}`) ?? 0,
  })));
  const maxValue = Math.max(...aggregated.map((cell) => cell.value), 0);

  if (aggregated.length === 0 || maxValue <= 0) {
    return <EmptyVisual className="dv-heatmap" reason="no data" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const format = visual.format_string;
  const valueRef = valueRole?.ref ?? '';
  const left = Math.min(Math.max(48, Math.max(...orderedRows.map((r) => r.length), 4) * 6.4 + 12), frame.width * 0.3);
  const top = 26;
  const right = 12;
  const bottom = 18;
  const cellWidth = (frame.width - left - right) / Math.max(orderedCols.length, 1);
  const cellHeight = (frame.height - top - bottom) / Math.max(orderedRows.length, 1);
  const showCellText = cellWidth > 34 && cellHeight > 14;
  const fontSz = Math.max(7, 10 * typeScale);

  return (
    <ChartFrame
      className="dv-heatmap"
      desc={`heatmap of ${valueRef} by ${rowRole?.ref ?? 'row'} and ${columnRole?.ref ?? 'column'}: ${orderedRows.length} rows x ${orderedCols.length} columns, max ${formatScalar(maxValue, valueRef, format)}.`}
      height={frame.height}
      ref={frame.ref}
      sectionProps={{ 'data-heatmap-cells': aggregated.length, 'data-heatmap-cols': orderedCols.length, 'data-heatmap-rows': orderedRows.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={frame.width}
    >
      {orderedCols.map((colKey, colIndex) => {
        const cx = left + colIndex * cellWidth + cellWidth / 2;
        return (
          <text
            key={colKey}
            textAnchor="end"
            transform={`rotate(38 ${cx} ${top - 8})`}
            x={cx}
            y={top - 8}
            fill={AXIS_TEXT}
            fontSize={fontSz}
          >
            <title>{colKey}</title>
            {truncateLabel(colKey, 14)}
          </text>
        );
      })}
      {orderedRows.map((rowKey, rowIndex) => (
        <text
          key={rowKey}
          textAnchor="end"
          x={left - 6}
          y={top + rowIndex * cellHeight + cellHeight / 2 + 3.5}
          fill={AXIS_TEXT}
          fontSize={fontSz}
        >
          <title>{rowKey}</title>
          {truncateLabel(rowKey, 14)}
        </text>
      ))}
      {aggregated.map((cell) => {
        const x = left + cell.col * cellWidth;
        const y = top + cell.row * cellHeight;
        const share = cell.value / maxValue;
        const key = `${cell.rowKey}:${cell.colKey}`;
        return (
          <g key={key}>
            <rect
              className="dv-heatmap-cell"
              data-heatmap-cell={key}
              fill={interpolateColor(share, '#f4f8fc', '#2f5e8f')}
              height={Math.max(1, cellHeight - 1)}
              rx="1.5"
              width={Math.max(1, cellWidth - 1)}
              x={x}
              y={y}
            >
              <title>{`${cell.rowKey} / ${cell.colKey}: ${formatDetail(cell.value, valueRef, format)}`}</title>
            </rect>
            {showCellText && (
              <text
                fill={share > 0.55 ? '#ffffff' : 'var(--dv-axis-text, #37474f)'}
                fontSize={Math.max(7, 9.5 * typeScale)}
                textAnchor="middle"
                x={x + cellWidth / 2}
                y={y + cellHeight / 2 + 3}
              >
                {formatAxis(cell.value, valueRef, format)}
              </text>
            )}
          </g>
        );
      })}
    </ChartFrame>
  );
};

