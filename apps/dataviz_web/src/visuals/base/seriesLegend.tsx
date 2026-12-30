import { truncateLabel } from './axisDensity';
import { AXIS_TEXT, seriesColor, tr } from './chartPrimitives';
import type { Paint } from './visualLook';

export interface LegendPlan {
  cols: number;
  height: number;
  hiddenCount: number;
  itemWidth: number;
  maxChars: number;
  rowHeight: number;
  rows: number;
  visible: string[];
}

export function planLegend(series: string[], width: number, height: number, fontSize = 9.5): LegendPlan | null {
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

export function renderSeriesLegend(plan: LegendPlan | null, height: number, fontSize = 9.5, paint: Paint = seriesColor) {
  if (!plan) {return null;}
  const startY = height - plan.height + 2;
  const moreIndex = plan.visible.length;
  const moreRow = Math.floor(moreIndex / plan.cols);
  const moreCol = moreIndex % plan.cols;
  return (
    <g aria-label={tr('Leyenda de series', 'Series legend')} data-legend-rows={plan.rows}>
      {plan.visible.map((name, index) => {
        const row = Math.floor(index / plan.cols);
        const col = index % plan.cols;
        const x = 44 + col * plan.itemWidth;
        const y = startY + row * plan.rowHeight;
        return (
          <g key={`${index}-${name}`}>
            <rect x={x} y={y} width="9" height="9" rx="2" fill={paint(index, name)} />
            <text x={x + 14} y={y + 8} fill={AXIS_TEXT} fontSize={fontSize}>
              <title>{name}</title>
              {truncateLabel(name, plan.maxChars)}
            </text>
          </g>
        );
      })}
      {plan.hiddenCount > 0 && (
        <text x={44 + moreCol * plan.itemWidth} y={startY + moreRow * plan.rowHeight + 8} fill={AXIS_TEXT} fontSize={fontSize}>
          {`+${plan.hiddenCount} ${tr('más', 'more')}`}
        </text>
      )}
    </g>
  );
}
