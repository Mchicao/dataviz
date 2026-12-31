import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from '../base/types';
import { withRowTotals } from '../base/RowTotals';
import { truncateLabel } from '../base/axisDensity';
import { roleFormat } from '../base/data';
import { paintOf } from '../base/visualLook';
import { AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, formatAxis, formatDetail, maxOf, roleColumn, tr, useVisualMeta } from '../base/chartPrimitives';
import { MUTED_OPACITY, familyRole, familyRoles, inkOn, isBlank, isField, isMeasure, isNumber, markSelection, textOf } from '../base/markPrimitives';

interface FlowLink { muted: boolean; row: number; source: string; target: string; value: number }
interface FlowNode { depth: number; incoming: number; key: string; label: string; outgoing: number; row: number; side: 'source' | 'target'; size: number; y: number }

const NODE_WIDTH = 14;

function nodeDepths(links: FlowLink[]): Map<string, number> | null {
  const depths = new Map(links.flatMap((link) => [[link.source, 0], [link.target, 0]] as [string, number][]));
  for (let round = 0; round <= depths.size; round += 1) {
    let changed = false;
    for (const link of links) {
      const next = (depths.get(link.source) ?? 0) + 1;
      if ((depths.get(link.target) ?? 0) < next) {
        depths.set(link.target, next);
        changed = true;
      }
    }
    if (!changed) {return depths;}
  }
  return null;
}

function sankeyRoles(visual: InterpretedVisual) {
  const fields = familyRoles(visual, ['row', 'column', 'x_axis', 'category', 'series'], isField);
  const sourceRole = familyRole(visual, ['row'], isField) ?? fields[0];
  const targetRole = familyRole(visual, ['column'], isField) ?? fields.find((role) => role !== sourceRole);
  const valueRole = familyRole(visual, ['value', 'size', 'y_axis'], isMeasure) ?? familyRole(visual, ['value', 'size']);
  return { sourceRole, targetRole, valueRole };
}

export const SankeyVisual = withRowTotals((props: VisualProps) => <SankeyPlot {...props} />, (visual) => {
  const { sourceRole, targetRole, valueRole } = sankeyRoles(visual);
  return { area: true, keys: [sourceRole, targetRole], nested: true, values: targetRole ? [valueRole] : [] };
});

const SankeyPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;
  const { sourceRole, targetRole, valueRole } = sankeyRoles(visual);
  const sources = roleColumn(sourceRole);
  const targets = roleColumn(targetRole);
  const values = roleColumn(valueRole);
  const selection = markSelection(props);

  const merged = new Map<string, FlowLink>();
  sources.forEach((source, row) => {
    const value = valueRole ? values[row] : 1;
    if (!isNumber(value) || value <= 0 || !targetRole) {return;}
    const link = { muted: selection.muted(row), row, source: textOf(source), target: textOf(targets[row]), value };
    const key = JSON.stringify([link.source, link.target]);
    const existing = merged.get(key);
    if (existing) {existing.value += value;} else {merged.set(key, link);}
  });
  let links = [...merged.values()];
  if (links.length === 0) {
    return <EmptyVisual className="dv-sankey" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  let depths = nodeDepths(links);
  const split = !depths;
  if (!depths) {
    links = links.map((link) => ({ ...link, source: `<${link.source}`, target: `>${link.target}` }));
    depths = nodeDepths(links) ?? new Map<string, number>();
  }
  const levelOf = depths;
  const nodes = new Map<string, FlowNode>();
  const nodeAt = (key: string, side: FlowNode['side'], row: number): FlowNode => {
    let node = nodes.get(key);
    if (!node) {
      node = { depth: levelOf.get(key) ?? 0, incoming: 0, key, label: split ? key.slice(1) : key, outgoing: 0, row, side, size: 0, y: 0 };
      nodes.set(key, node);
    }
    return node;
  };
  for (const link of links) {
    nodeAt(link.source, 'source', link.row).outgoing += link.value;
    nodeAt(link.target, 'target', link.row).incoming += link.value;
  }
  for (const node of nodes.values()) {node.size = Math.max(node.incoming, node.outgoing);}
  const levels: FlowNode[][] = [];
  for (const node of nodes.values()) {(levels[node.depth] ??= []).push(node);}
  const lastDepth = levels.length - 1;
  const top = 8;
  const innerHeight = Math.max(20, height - top * 2);
  const gap = Math.min(12, (innerHeight * 0.35) / Math.max(1, maxOf(levels.map((level) => level.length)) - 1));
  const unit = levels.reduce((least, level) => (
    Math.min(least, (innerHeight - gap * (level.length - 1)) / level.reduce((sum, node) => sum + node.size, 0))
  ), Number.POSITIVE_INFINITY);
  const place = (level: FlowNode[]) => {
    let y = top + (innerHeight - gap * (level.length - 1) - level.reduce((sum, node) => sum + node.size * unit, 0)) / 2;
    for (const node of level) {
      node.y = y;
      y += node.size * unit + gap;
    }
  };
  for (const level of levels) {
    level.sort((left, right) => right.size - left.size);
    place(level);
  }
  const center = (key: string): number => {
    const node = nodes.get(key);
    return node ? node.y + (node.size * unit) / 2 : 0;
  };
  for (let round = 0; round < 6; round += 1) {
    const forward = round % 2 === 0;
    for (const level of forward ? levels : [...levels].reverse()) {
      const pull = new Map(level.map((node) => {
        const near = links.filter((link) => (forward ? link.target : link.source) === node.key);
        const total = near.reduce((sum, link) => sum + link.value, 0);
        return [node.key, total > 0 ? near.reduce((sum, link) => sum + center(forward ? link.source : link.target) * link.value, 0) / total : center(node.key)];
      }));
      level.sort((left, right) => (pull.get(left.key) ?? 0) - (pull.get(right.key) ?? 0));
      place(level);
    }
  }
  const fontSize = Math.max(8, 10 * typeScale);
  const edge = Math.min(width * 0.24, maxOf([...nodes.values()].map((node) => node.label.length), 4) * fontSize * 0.55 + 10);
  const maxChars = Math.max(3, Math.floor((edge - 8) / (fontSize * 0.55)));
  const xAt = (depth: number) => edge + (depth / Math.max(1, lastDepth)) * (width - edge * 2 - NODE_WIDTH);
  const paint = paintOf(visual.look);
  const colorOf = new Map([...nodes.values()].map((node, index) => [node.key, paint(index, node.label)]));
  const out = new Map<string, number>();
  const into = new Map<string, number>();
  const yOf = (key: string) => nodes.get(key)?.y ?? 0;
  const drawn = [...links].sort((left, right) => yOf(left.source) - yOf(right.source) || yOf(left.target) - yOf(right.target)).map((link) => {
    const thickness = link.value * unit;
    const from = yOf(link.source) + (out.get(link.source) ?? 0) + thickness / 2;
    out.set(link.source, (out.get(link.source) ?? 0) + thickness);
    return { ...link, from, thickness, to: 0 };
  });
  for (const link of [...drawn].sort((left, right) => yOf(left.target) - yOf(right.target) || yOf(left.source) - yOf(right.source))) {
    link.to = yOf(link.target) + (into.get(link.target) ?? 0) + link.thickness / 2;
    into.set(link.target, (into.get(link.target) ?? 0) + link.thickness);
  }
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const nameOf = (key: string) => nodes.get(key)?.label ?? key;
  return (
    <ChartFrame className="dv-sankey" desc={chartSummary('sankey', valueRef, links.length, `${nodes.size} ${tr('nodos', 'nodes')}`)}
      height={height} ref={frame.ref} sid={sid} title={title} typeScale={typeScale} width={width}>
      {drawn.map((link) => {
        const x1 = xAt(nodes.get(link.source)?.depth ?? 0) + NODE_WIDTH;
        const x2 = xAt(nodes.get(link.target)?.depth ?? 0);
        const middle = (x1 + x2) / 2;
        const label = `${nameOf(link.source)} → ${nameOf(link.target)}`;
        return (
          <path className="dv-sankey-link" d={`M${x1},${link.from} C${middle},${link.from} ${middle},${link.to} ${x2},${link.to}`} data-sankey-link={label} fill="none" key={label}
            stroke={colorOf.get(link.source)} strokeOpacity={link.muted ? 0.12 : 0.42} strokeWidth={Math.max(1, link.thickness)} {...selection.attrs(sourceRole, link.row, label)}>
            <title>{`${label}: ${formatDetail(link.value, valueRef, format)}`}</title>
          </path>
        );
      })}
      {[...nodes.values()].map((node) => {
        const x = xAt(node.depth);
        const tall = Math.max(1, node.size * unit);
        const first = node.depth === 0;
        const last = node.depth === lastDepth;
        return (
          <g key={node.key} {...selection.attrs(node.side === 'source' ? sourceRole : targetRole, node.row, node.label)}>
            <rect className="dv-sankey-node" data-sankey-node={node.label} fill={colorOf.get(node.key)} height={tall} rx="1.5" width={NODE_WIDTH} x={x} y={node.y}>
              <title>{`${node.label}: ${formatDetail(node.size, valueRef, format)}`}</title>
            </rect>
            {tall + gap >= fontSize && (
              <text fill={AXIS_TEXT} fontSize={fontSize} paintOrder="stroke" stroke={first || last ? undefined : '#ffffff'} strokeWidth="2.5" textAnchor={first ? 'end' : 'start'}
                x={first ? x - 5 : x + NODE_WIDTH + 5} y={node.y + tall / 2 + fontSize * 0.35}>
                {truncateLabel(node.label, maxChars)}
              </text>
            )}
          </g>
        );
      })}
    </ChartFrame>
  );
};

interface SunNode { children: Map<string, SunNode>; depth: number; label: string; row: number; value: number }

function ringPath(cx: number, cy: number, inner: number, outer: number, start: number, end: number): string {
  const stop = Math.min(end, start + Math.PI * 2 - 1e-4);
  const large = stop - start > Math.PI ? 1 : 0;
  const at = (radius: number, angle: number) => `${cx + radius * Math.sin(angle)},${cy - radius * Math.cos(angle)}`;
  return `M${at(outer, start)} A${outer},${outer} 0 ${large} 1 ${at(outer, stop)} L${at(inner, stop)} A${inner},${inner} 0 ${large} 0 ${at(inner, start)} Z`;
}

const sunburstRoles = (visual: InterpretedVisual) => ({
  levelRoles: familyRoles(visual, ['row', 'category', 'x_axis', 'series', 'detail'], isField),
  valueRole: familyRole(visual, ['value', 'size', 'y_axis'], isMeasure) ?? familyRole(visual, ['value', 'size']),
});

export const SunburstVisual = withRowTotals((props: VisualProps) => <SunburstPlot {...props} />, (visual) => {
  const { levelRoles, valueRole } = sunburstRoles(visual);
  return { area: true, keys: levelRoles, nested: true, values: levelRoles.length > 0 ? [valueRole] : [] };
});

const SunburstPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;
  const { levelRoles, valueRole } = sunburstRoles(visual);
  const levels = levelRoles.map(roleColumn);
  const values = roleColumn(valueRole);
  const root: SunNode = { children: new Map(), depth: 0, label: '', row: 0, value: 0 };
  (levels[0] ?? []).forEach((_, row) => {
    const value = values[row];
    if (!isNumber(value) || value <= 0) {return;}
    root.value += value;
    let node = root;
    for (const [index, column] of levels.entries()) {
      if (index > 0 && isBlank(column[row])) {break;}
      const label = textOf(column[row]);
      let child = node.children.get(label);
      if (!child) {
        child = { children: new Map(), depth: index + 1, label, row, value: 0 };
        node.children.set(label, child);
      }
      child.value += value;
      node = child;
    }
  });
  if (root.value <= 0) {
    return <EmptyVisual className="dv-sunburst" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  const selection = markSelection(props);
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const outer = Math.max(20, Math.min(width, height) / 2 - 6);
  const hole = outer * (levels.length > 2 ? 0.24 : 0.34);
  const ring = (outer - hole) / levels.length;
  const fontSize = Math.max(8, Math.min(12, 10 * typeScale));
  const [cx, cy] = [width / 2, height / 2];
  const arcs: React.ReactElement[] = [];
  const labels: React.ReactElement[] = [];
  const draw = (node: SunNode, start: number, end: number, color: string, path: string) => {
    const inner = hole + (node.depth - 1) * ring;
    const label = `${path}${node.label}`;
    const share = Math.round((node.value / root.value) * 1000) / 10;
    arcs.push(
      <path className="dv-sunburst-arc" d={ringPath(cx, cy, inner, inner + ring, start, end)} data-sunburst-level={node.depth} fill={color}
        fillOpacity={selection.muted(node.row) ? MUTED_OPACITY : Math.max(0.35, 1 - (node.depth - 1) * 0.22)} key={label} stroke="#ffffff" strokeWidth="1"
        {...selection.attrs(levelRoles[node.depth - 1], node.row, label)}>
        <title>{`${label}: ${formatDetail(node.value, valueRef, format)} (${share}%)`}</title>
      </path>,
    );
    const middle = (start + end) / 2;
    const radius = inner + ring / 2;
    const arcLength = (end - start) * radius;
    const wide = arcLength > node.label.length * fontSize * 0.5 && arcLength > ring;
    const room = Math.floor((wide ? arcLength : ring - 6) / (fontSize * 0.55));
    if (arcLength > fontSize * 1.2 && room >= 3) {
      const degrees = (middle * 180) / Math.PI;
      const turn = wide ? (degrees > 90 && degrees < 270 ? degrees + 180 : degrees) : degrees > 180 ? degrees + 90 : degrees - 90;
      const [x, y] = [cx + radius * Math.sin(middle), cy - radius * Math.cos(middle)];
      labels.push(
        <text dominantBaseline="central" fill={node.depth > 1 ? '#172536' : inkOn(color)} fontSize={fontSize} key={label} pointerEvents="none" textAnchor="middle" transform={`rotate(${turn} ${x} ${y})`} x={x} y={y}>
          {truncateLabel(node.label, room)}
        </text>,
      );
    }
    let cursor = start;
    for (const child of [...node.children.values()].sort((left, right) => right.value - left.value)) {
      const next = cursor + (child.value / node.value) * (end - start);
      draw(child, cursor, next, color, `${label} / `);
      cursor = next;
    }
  };
  const paint = paintOf(visual.look);
  let cursor = 0;
  [...root.children.values()].sort((left, right) => right.value - left.value).forEach((node, index) => {
    const next = cursor + (node.value / root.value) * Math.PI * 2;
    draw(node, cursor, next, paint(index, node.label), '');
    cursor = next;
  });
  const total = formatAxis(root.value, valueRef, format);
  return (
    <ChartFrame className="dv-sunburst" desc={chartSummary('sunburst', valueRef, arcs.length, `total ${formatDetail(root.value, valueRef, format)}`)}
      height={height} ref={frame.ref} sid={sid} title={title} typeScale={typeScale} width={width}>
      {arcs}
      {visual.properties?.show_category_labels !== false && labels}
      <text dominantBaseline="central" fill={AXIS_TEXT} fontSize={Math.min(18, (hole * 1.6) / Math.max(3, total.length * 0.6))} fontWeight="600" textAnchor="middle" x={cx} y={cy}>{total}</text>
    </ChartFrame>
  );
};
