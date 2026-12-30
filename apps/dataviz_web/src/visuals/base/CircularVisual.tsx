import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { addition, withRowTotals } from './RowTotals';
import { formatAxisValue, formatScalar, getRole, roleFormat } from './data';
import { markTooltip } from './markTooltip';
import { MUTED_OPACITY, inkOn, markSelection, textOf } from './markPrimitives';
import { paintOf } from './visualLook';
import { displayTitle } from './title';
import { AXIS_TEXT, roleByNames, roleColumn, roleLabel, useChartMarks, visualSid, tr } from './chartPrimitives';

export interface CircularVisualProps extends VisualProps {
  variant: 'pie' | 'donut';
}

const COMPACT_FMT = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1, notation: 'compact' });
const sliceFormatter = (format: string | null | undefined) => (value: number): string => (
  format ? formatAxisValue(value, format) : value >= 10_000 ? COMPACT_FMT.format(value) : formatScalar(value)
);

function circularRoles(visual: InterpretedVisual) {
  const valueRole = getRole(visual, ['value', 'y_axis', 'y', 'size', 'x_axis']);
  const nameRole = roleByNames(Object.fromEntries(Object.entries(visual.roles).filter(([, role]) => role.ref !== valueRole?.ref)), ['category', 'x_axis', 'x', 'label', 'color', 'series'], 'field:');
  return { nameRole, valueRole };
}

const CircularPlot: React.FC<CircularVisualProps> = (props) => {
  const { visual, variant } = props;
  const title = displayTitle(visual.title, visual.name);
  const { nameRole, valueRole } = circularRoles(visual);
  const format = roleFormat(visual, valueRole?.ref);
  const fmtSliceVal = sliceFormatter(format);
  const labels = roleColumn(nameRole);
  const values = roleColumn(valueRole);
  const slices = values
    .map((value, row) => ({
      label: nameRole ? textOf(labels[row]) : roleLabel(visual, valueRole?.ref),
      row,
      value: typeof value === 'number' && Number.isFinite(value) ? Math.max(0, value) : 0,
    }))
    .filter((slice) => slice.value > 0);
  const sid = visualSid(visual.name);
  const svgRef = React.useRef<SVGSVGElement>(null);
  useChartMarks(svgRef, { defaultRole: 'img', descId: `${sid}-desc`, hintId: `${sid}-hint`, labelId: `${sid}-title` });
  const selection = markSelection(props);
  const paint = paintOf(visual.look, sliceColor);

  const properties = visual.properties ?? {};
  const showDataLabels = properties.show_data_labels !== false;
  const showCategoryLabels = properties.show_category_labels !== false;

  if (slices.length === 0) {
    return (
      <section className="dv-circular dv-circular--empty" role="img" aria-labelledby={`${sid}-title`} style={frameStyle}>
        <span id={`${sid}-title`} style={{ color: '#718096' }}>{title}: {tr('la consulta no devolvió valores', 'the query returned no values')}</span>
      </section>
    );
  }

  const total = slices.reduce((sum, slice) => sum + slice.value, 0);
  const centerLabel = fmtSliceVal(total);
  const adds = slices.length === 1 || !valueRole || addition(visual, valueRole.ref) !== 'no';
  let cursor = -Math.PI / 2;
  const radius = 72;
  const cx = 100;
  const cy = 100;
  const donutHole = 34;

  return (
    <section className="dv-circular" style={frameStyle}>
      {showCategoryLabels && (
        <div
          className="dv-circular-legend"
          data-testid="circular-legend"
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            gap: '4px 10px',
            justifyContent: 'center',
            alignItems: 'center',
            marginBottom: '4px',
            fontSize: '11px',
            color: 'var(--dv-axis-text, #4b5563)',
            flexShrink: 0,
            lineHeight: 1.2,
          }}
        >
          {slices.map((slice, index) => {
            const share = total > 0 ? (slice.value / total) * 100 : 0;
            const lbl = String(slice.label);
            return (
              <span
                key={`${lbl}-legend-${index}`}
                style={{ display: 'inline-flex', alignItems: 'center', gap: 4, whiteSpace: 'nowrap' }}
                title={`${lbl}: ${fmtSliceVal(slice.value)} (${share.toFixed(1)}%)`}
              >
                <span
                  style={{
                    width: 7,
                    height: 7,
                    borderRadius: '50%',
                    backgroundColor: paint(index, slice.label),
                    flexShrink: 0,
                  }}
                />
                <span style={{ fontWeight: 550, color: 'var(--dv-text, #172536)' }}>{lbl}</span>
                {showDataLabels && <span style={{ opacity: 0.8, fontSize: '10px' }}>({fmtSliceVal(slice.value)} · {share.toFixed(0)}%)</span>}
              </span>
            );
          })}
        </div>
      )}
      <div style={{ flex: '1 1 auto', minHeight: 0, minWidth: 0, width: '100%', position: 'relative' }}>
        <svg
          ref={svgRef}
          preserveAspectRatio="xMidYMid meet"
          style={{ display: 'block', height: '100%', minHeight: 0, minWidth: 0, width: '100%' }}
          viewBox="0 0 200 200"
          {...markTooltip}
        >
          <title id={`${sid}-title`}>{`${title} (${variant})`}</title>
          <desc id={`${sid}-desc`}>{`${variant === 'donut' ? tr('dona', 'donut') : tr('circular', 'pie')}: ${slices.length} ${tr('sectores', 'slices')}${adds ? `, total ${centerLabel}` : ''}`}</desc>
          {slices.map((slice, index) => {
            const start = cursor;
            const end = cursor + (slice.value / total) * Math.PI * 2;
            cursor = end;
            const share = (slice.value / total) * 100;
            const mid = (start + end) / 2;
            const labelRadius = variant === 'donut' ? (radius + donutHole) / 2 : radius * 0.65;
            const lbl = String(slice.label);
            const percent = `${share.toFixed(0)}%`;
            const size = share >= 15 ? 8.5 : 7.5;
            const spot = [`${fmtSliceVal(slice.value)} (${percent})`, percent].flatMap((text) => [labelRadius, radius * 0.55, radius * 0.45].map((distance) => ({ at: point(cx, cy, distance, mid), text }))).find(({ at: [lx, ly], text }) => (
              [-1, 1].every((side) => [-1, 1].every((edge) => {
                const [x, y] = [lx - cx + side * text.length * size * 0.3, ly - cy + edge * size * 0.5];
                const reach = Math.hypot(x, y);
                const turn = Math.atan2(Math.sin(Math.atan2(y, x) - mid), Math.cos(Math.atan2(y, x) - mid));
                return reach < radius - 1 && reach > (variant === 'donut' ? donutHole + 1 : 0) && Math.abs(turn) < (end - start) / 2;
              }))
            ));

            const muted = selection.muted(slice.row);
            return (
              <g key={`${lbl}-${slice.row}`} {...selection.attrs(nameRole, slice.row, lbl)}>
                <path
                  d={arcPath(cx, cy, radius, start, end)}
                  fill={paint(index, slice.label)}
                  opacity={muted ? MUTED_OPACITY : undefined}
                  stroke="#ffffff"
                  strokeWidth={1}
                  aria-label={`${lbl}: ${fmtSliceVal(slice.value)}`}
                >
                  <title>{`${lbl}: ${fmtSliceVal(slice.value)} (${share.toFixed(1)}%)`}</title>
                </path>
                {showDataLabels && spot && (
                  <text
                    x={spot.at[0]}
                    y={spot.at[1]}
                    dominantBaseline="central"
                    fill={inkOn(paint(index, slice.label))}
                    fontSize={size}
                    fontWeight="700"
                    opacity={muted ? MUTED_OPACITY : undefined}
                    style={{ pointerEvents: 'none' }}
                    textAnchor="middle"
                  >
                    {spot.text}
                  </text>
                )}
              </g>
            );
          })}
          {variant === 'donut' && <circle cx={cx} cy={cy} r={donutHole} fill="var(--dv-surface, #ffffff)" />}
          {variant === 'donut' && adds && (
            <>
              <text
                data-donut-total={formatScalar(total, undefined, format)}
                dominantBaseline="middle"
                fill="var(--dv-text, #172536)"
                fontSize="15"
                fontWeight="600"
                textAnchor="middle"
                x={cx}
                y={cy - 4}
              >
                {centerLabel}
              </text>
              <text
                dominantBaseline="middle"
                fill={AXIS_TEXT}
                fontSize="9"
                textAnchor="middle"
                x={cx}
                y={cy + 10}
              >
                total
              </text>
            </>
          )}
        </svg>
      </div>
    </section>
  );
};

export const CircularVisual = withRowTotals(CircularPlot, (visual) => {
  const { nameRole, valueRole } = circularRoles(visual);
  return { area: true, keys: [nameRole], values: [valueRole] };
});

const COLORS = ['#3182ce', '#805ad5', '#38a169', '#dd6b20', '#d53f8c', '#718096'];
const sliceColor = (index: number): string => (
  index === 0 ? 'var(--dv-accent, #3182ce)' : COLORS[index % COLORS.length]
);
const frameStyle: React.CSSProperties = {
  backgroundColor: 'var(--dv-card-bg, #ffffff)',
  border: '1px solid var(--dv-card-border, #d8e0e7)',
  borderRadius: 6,
  boxSizing: 'border-box',
  display: 'flex',
  flexDirection: 'column',
  height: '100%',
  minHeight: 0,
  minWidth: 0,
  overflow: 'hidden',
  padding: 'clamp(0.35rem, 0.9vw, 0.65rem)',
  width: '100%',
};

function point(cx: number, cy: number, radius: number, angle: number): [number, number] {
  return [cx + radius * Math.cos(angle), cy + radius * Math.sin(angle)];
}

function arcPath(cx: number, cy: number, radius: number, start: number, end: number): string {
  const [sx, sy] = point(cx, cy, radius, start);
  if (end - start >= 2 * Math.PI) {
    return `M ${sx} ${sy} A ${radius} ${radius} 0 1 1 ${2 * cx - sx} ${2 * cy - sy} A ${radius} ${radius} 0 1 1 ${sx} ${sy} Z`;
  }
  const [ex, ey] = point(cx, cy, radius, end);
  return `M ${cx} ${cy} L ${sx} ${sy} A ${radius} ${radius} 0 ${end - start > Math.PI ? 1 : 0} 1 ${ex} ${ey} Z`;
}

