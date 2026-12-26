import React from 'react';
import type { InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, formatScalar, getRole, roleFormat } from './data';
import { displayTitle } from './title';
import { useMeasuredSize, tr } from './chartPrimitives';
import { withRowTotals } from './RowTotals';

function tileBounds(values: number[], width: number, height: number): React.CSSProperties[] {
  const boxes: React.CSSProperties[] = [];
  function split(start: number, end: number, x: number, y: number, w: number, h: number) {
    if (end - start === 1) {
      boxes.push({ left: `${x}%`, top: `${y}%`, width: `${w}%`, height: `${h}%` });
      return;
    }
    const total = values.slice(start, end).reduce((sum, value) => sum + value, 0);
    let middle = start + 1;
    let weight = values[start];
    while (middle < end - 1 && weight * 2 + values[middle] < total) {
      weight += values[middle++];
    }
    if (w * width >= h * height) {
      const cut = w * (weight / total);
      split(start, middle, x, y, cut, h);
      split(middle, end, x + cut, y, w - cut, h);
    } else {
      const cut = h * (weight / total);
      split(start, middle, x, y, w, cut);
      split(middle, end, x, y + cut, w, h - cut);
    }
  }
  split(0, values.length, 0, 0, 100, 100);
  return boxes;
}

function treemapRoles(visual: InterpretedVisual) {
  const preferredLabelNames = ['label', 'label_2', 'label_3', 'category', 'x_axis', 'color'];
  const labelCandidates = Object.entries(visual.roles)
    .filter(([, role]) => !role.ref.startsWith('measure:'))
    .sort(([left], [right]) => {
      const leftRank = preferredLabelNames.indexOf(left);
      const rightRank = preferredLabelNames.indexOf(right);
      return (leftRank === -1 ? preferredLabelNames.length : leftRank)
        - (rightRank === -1 ? preferredLabelNames.length : rightRank);
    });
  const labelRole = labelCandidates
    .map(([, role]) => role)
    .find((role) => columnForRef(role.ref, role.data).some((value) => value !== null && String(value).trim() !== ''));
  return { labelRole, sizeRole: getRole(visual, ['size', 'value', 'y_axis', 'x_axis']) };
}

const TreemapPlot: React.FC<VisualProps> = ({ visual }) => {
  const frame = useMeasuredSize();
  const title = displayTitle(visual.title, visual.name);
  const { labelRole, sizeRole } = treemapRoles(visual);
  const labels = labelRole ? columnForRef(labelRole.ref, labelRole.data) : [];
  const sizes = sizeRole ? columnForRef(sizeRole.ref, sizeRole.data) : [];
  const grouped = new Map<string, { label: Scalar; value: number }>();
  sizes.forEach((value, index) => {
    const numericValue = typeof value === 'number' && Number.isFinite(value) ? Math.max(0, value) : 0;
    if (!numericValue) {return;}
    const label = labels[index] ?? tr(`Elemento ${index + 1}`, `Item ${index + 1}`);
    const key = String(label);
    const current = grouped.get(key);
    grouped.set(key, current
      ? { label: current.label, value: current.value + numericValue }
      : { label, value: numericValue });
  });
  const items = [...grouped.values()].sort((left, right) => right.value - left.value);
  const total = items.reduce((sum, item) => sum + item.value, 0);

  if (!total) {
    return <section className="dv-treemap dv-treemap--empty">{title}: {tr('la consulta no devolvió valores', 'the query returned no values')}</section>;
  }

  const visibleItems = items.slice(0, 12);
  const hiddenItems = items.slice(12);
  const otherValue = hiddenItems.reduce((sum, item) => sum + item.value, 0);
  const displayItems = otherValue > 0
    ? [...visibleItems, { label: tr(`Otros ${hiddenItems.length} grupos`, `Other ${hiddenItems.length} groups`), value: otherValue }]
    : visibleItems;
  const bounds = tileBounds(displayItems.map((item) => item.value), frame.width, frame.height);

  return (
    <figure className="dv-treemap" aria-label={tr(`${title}: ${items.length} grupos`, `${title}: ${items.length} groups`)} style={frameStyle}>
      <figcaption className="dv-treemap__caption">
        <span>{title}</span>
        {hiddenItems.length > 0 && <span className="dv-treemap__summary">{tr('12 principales de', 'Top 12 of')} {items.length} {tr('grupos', 'groups')}</span>}
      </figcaption>
      <div className="dv-treemap__grid" ref={frame.ref}>
        {displayItems.map((item, index) => (
          <div
            className="dv-treemap__tile"
            key={`${String(item.label)}-${index}`}
            title={`${String(item.label)}: ${formatScalar(item.value, undefined, roleFormat(visual, sizeRole?.ref))}`}
            style={{ ...bounds[index], background: COLORS[index % COLORS.length] }}
          >
            <strong>{String(item.label as Scalar)}</strong>
            <span>{formatScalar(item.value, undefined, roleFormat(visual, sizeRole?.ref))}</span>
          </div>
        ))}
      </div>
    </figure>
  );
};

export const TreemapVisual = withRowTotals(TreemapPlot, (visual) => {
  const { labelRole, sizeRole } = treemapRoles(visual);
  return { area: true, keys: [labelRole], values: labelRole ? [sizeRole] : [] };
});

const COLORS = ['#123b63', '#1d5d8f', '#226d9e', '#176383', '#165376', '#214969'];
const frameStyle: React.CSSProperties = {
  border: 0,
  borderRadius: 0,
  boxSizing: 'border-box',
  display: 'block',
  height: '100%',
  margin: 0,
  padding: 0,
  width: '100%',
};
