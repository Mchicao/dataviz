import React from 'react';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, formatScalar, getRole, roleFormat } from './data';
import { paintOf } from './visualLook';
import { pointFill } from './measureColor';
import { displayTitle } from './title';
import { ACCENT_COLOR, useChartMarks, useMeasuredSize, visualSid, tr } from './chartPrimitives';
import { MUTED_OPACITY, familyRole, inkOn, isBlank, isField, markSelection, textOf } from './markPrimitives';
import { withRowTotals } from './RowTotals';

const DETAIL_LIMIT = 100;
const HEADER_HEIGHT = 22;

interface Box { height: number; left: number; top: number; width: number }
interface Item { count: number; label: Scalar; row?: number; value: number }
interface Group extends Item { details: Item[] }

const placed = ({ height, left, top, width }: Box): React.CSSProperties => ({ height: `${height}%`, left: `${left}%`, top: `${top}%`, width: `${width}%` });

function tileBounds(values: number[], width: number, height: number): Box[] {
  const boxes: Box[] = [];
  function split(start: number, end: number, x: number, y: number, w: number, h: number) {
    if (end - start === 1) {
      boxes.push({ height: h, left: x, top: y, width: w });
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
  const detailRole = labelRole && familyRole(visual, ['detail'], (role) => isField(role) && role.ref !== labelRole.ref && columnForRef(role.ref, role.data).some((value) => !isBlank(value)));
  return { detailRole, labelRole, sizeRole: getRole(visual, ['size', 'value', 'y_axis', 'x_axis']) };
}

function withOthers(items: Item[], limit: number, name: (count: number) => string): Item[] {
  const hidden = items.slice(limit);
  const value = hidden.reduce((sum, item) => sum + item.value, 0);
  return value > 0 ? [...items.slice(0, limit), { count: hidden.length, label: name(hidden.length), value }] : items.slice(0, limit);
}

function GroupDetails({ box, detailRole, group, labelRole, selection, valueText }: {
  box: Pick<Box, 'height' | 'width'>;
  detailRole: InterpretedRole;
  group: Group & { row: number };
  labelRole: InterpretedRole | undefined;
  selection: ReturnType<typeof markSelection>;
  valueText: (value: number) => string;
}) {
  const header = box.height >= HEADER_HEIGHT * 2 && box.width >= 40 ? HEADER_HEIGHT : 0;
  const details = withOthers([...group.details].sort((left, right) => right.value - left.value), DETAIL_LIMIT, (count) => tr(`Otros ${count}`, `Other ${count}`));
  const height = box.height - header;
  const bounds = tileBounds(details.map(({ value }) => value), box.width, height);
  const name = String(group.label);
  const { style, ...attrs } = selection.attrs(labelRole, group.row, name, false) as { style?: React.CSSProperties };
  return (
    <>
      {header > 0 && <div style={{ ...style, height: header, overflow: 'hidden' }} title={name} {...attrs}><strong style={{ display: 'block', margin: '4px 7px 0' }}>{name}</strong></div>}
      <div style={{ height, position: 'relative' }}>
        {details.map((detail, index) => {
          const label = `${name} · ${String(detail.label)}`;
          const { style: cursor, ...mark } = detail.row === undefined
            ? { style: undefined }
            : selection.attrs(detailRole, detail.row, label, detail.count === 1) as { style?: React.CSSProperties };
          const place = bounds[index];
          const muted = detail.row === undefined ? group.details.every(({ row }) => row === undefined || selection.muted(row)) : selection.muted(detail.row);
          return (
            <div
              data-treemap-detail="true"
              key={index}
              style={{ ...placed(place), ...cursor, boxShadow: 'inset 0 0 0 0.5px white', boxSizing: 'border-box', opacity: muted ? MUTED_OPACITY : undefined, overflow: 'hidden', position: 'absolute' }}
              title={`${label}: ${valueText(detail.value)}`}
              {...mark}
            >
              {place.width * box.width >= 3600 && place.height * height >= 1800 && <span style={{ display: 'block', margin: '2px 5px' }}>{String(detail.label)}</span>}
            </div>
          );
        })}
      </div>
    </>
  );
}

const TreemapPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useMeasuredSize();
  const gridRef = React.useRef<HTMLDivElement>(null);
  const sid = visualSid(visual.name);
  const title = displayTitle(visual.title, visual.name);
  useChartMarks(gridRef, { hintId: `${sid}-hint`, label: title });
  const setGridRef = React.useCallback((node: HTMLDivElement | null) => {
    gridRef.current = node;
    frame.ref(node);
  }, [frame.ref]);
  const { detailRole, labelRole, sizeRole } = treemapRoles(visual);
  const labels = labelRole ? columnForRef(labelRole.ref, labelRole.data) : [];
  const names = detailRole ? columnForRef(detailRole.ref, detailRole.data) : [];
  const sizes = sizeRole ? columnForRef(sizeRole.ref, sizeRole.data) : [];
  const grouped = new Map<string, Group & { row: number }>();
  sizes.forEach((value, index) => {
    const numericValue = typeof value === 'number' && Number.isFinite(value) ? Math.max(0, value) : 0;
    if (!numericValue) {return;}
    const label = labels[index] ?? tr(`Elemento ${index + 1}`, `Item ${index + 1}`);
    const key = String(label);
    const current = grouped.get(key) ?? { count: 0, details: [], label, row: index, value: 0 };
    current.count += 1;
    current.value += numericValue;
    current.details.push({ count: 1, label: textOf(names[index]), row: index, value: numericValue });
    grouped.set(key, current);
  });
  const items = [...grouped.values()].sort((left, right) => right.value - left.value);
  const nested = detailRole !== undefined && items.some((item) => item.details.length > 1);
  const total = items.reduce((sum, item) => sum + item.value, 0);

  if (!total) {
    return <section className="dv-treemap dv-treemap--empty">{title}: {tr('la consulta no devolvió valores', 'the query returned no values')}</section>;
  }

  const hiddenItems = items.slice(12);
  const displayItems: (Item & Partial<Group>)[] = withOthers(items, 12, (count) => tr(`Otros ${count} grupos`, `Other ${count} groups`));
  const bounds = tileBounds(displayItems.map((item) => item.value), frame.width, frame.height);
  const selection = markSelection(props);
  const { look } = visual;
  const fill = pointFill(visual);
  const valueText = (value: number) => formatScalar(value, undefined, roleFormat(visual, sizeRole?.ref));
  const paint = paintOf(look, (index) => (look?.color || (index === 0 && look?.color_palette) ? ACCENT_COLOR : COLORS[index % COLORS.length]));

  return (
    <figure className="dv-treemap" aria-label={tr(`${title}: ${items.length} grupos`, `${title}: ${items.length} groups`)} style={frameStyle}>
      <figcaption className="dv-treemap__caption">
        <span>{title}</span>
        {hiddenItems.length > 0 && <span className="dv-treemap__summary">{tr('12 principales de', 'Top 12 of')} {items.length} {tr('grupos', 'groups')}</span>}
      </figcaption>
      <div className="dv-treemap__grid" ref={setGridRef}>
        {displayItems.map((item, index) => {
          const { style, ...attrs } = item.row === undefined
            ? { style: undefined }
            : selection.attrs(labelRole, item.row, String(item.label), item.count === 1) as { style?: React.CSSProperties };
          const muted = item.row === undefined
            ? hiddenItems.length > 0 && hiddenItems.every((hidden) => selection.muted(hidden.row))
            : selection.muted(item.row);
          const background = (item.row === undefined ? undefined : fill?.(item.row)) ?? paint(index, item.label);
          if (nested && item.details) {
            return (
              <div className="dv-treemap__tile" key={`${String(item.label)}-${index}`} style={{ ...placed(bounds[index]), background, color: look ? inkOn(background) : undefined, display: 'block' }}>
                <GroupDetails box={{ height: bounds[index].height * frame.height / 100, width: bounds[index].width * frame.width / 100 }} detailRole={detailRole} group={item as Group & { row: number }} labelRole={labelRole} selection={selection} valueText={valueText} />
              </div>
            );
          }
          return (
            <div
              className="dv-treemap__tile"
              key={`${String(item.label)}-${index}`}
              title={`${String(item.label)}: ${valueText(item.value)}`}
              style={{ ...placed(bounds[index]), background, ...(look && { color: inkOn(background) }), ...style, opacity: muted ? MUTED_OPACITY : undefined }}
              {...attrs}
            >
              <strong>{String(item.label as Scalar)}</strong>
              <span>{valueText(item.value)}</span>
            </div>
          );
        })}
      </div>
    </figure>
  );
};

export const TreemapVisual = withRowTotals(TreemapPlot, (visual) => {
  const { detailRole, labelRole, sizeRole } = treemapRoles(visual);
  return { area: true, keys: [labelRole, detailRole], values: labelRole ? [sizeRole] : [] };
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
