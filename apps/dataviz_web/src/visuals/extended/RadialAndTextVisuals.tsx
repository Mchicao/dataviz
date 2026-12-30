import React from 'react';
import type { VisualProps } from '../base/types';
import { truncateLabel } from '../base/axisDensity';
import { formatScalar, roleFormat } from '../base/data';
import { MeasureColorLegend, measureColorText } from '../base/measureColor';
import { planLegend, renderSeriesLegend } from '../base/seriesLegend';
import {
  AXIS_TEXT, ChartFrame, EmptyVisual, GRID_COLOR, chartSummary, formatAxis, formatDetail, maxOf, minOf, roleColumn, roleLabel, seriesColor, tr, useChartMarks, useVisualMeta, visualSid,
} from '../base/chartPrimitives';
import { MUTED_OPACITY, familyRole, familyRoles, inkOn, isBlank, isField, isMeasure, isNumber, markColors, markSelection, rangeScale, textOf } from '../base/markPrimitives';
import type { MarkSelection } from '../base/markPrimitives';
import { linkFor } from '../base/imageLink';
import { displayTitle } from '../base/title';
import type { FigureSpec } from '../../runtime/types';
import { useMeasuredSize } from '../base/measuredSize';

interface Spoke { row: number; value: number }

export const RadarVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;
  const axisRole = familyRole(visual, ['x_axis', 'category'], isField);
  const seriesRole = familyRole(visual, ['series', 'color'], isField);
  const measured = familyRoles(visual, ['value', 'y_axis'], isMeasure);
  const measures = measured.length > 0 ? measured : familyRoles(visual, ['value', 'y_axis']);
  const axisValues = roleColumn(axisRole);
  const seriesValues = roleColumn(seriesRole);
  const axes = [...new Set(axisValues.map(textOf))];
  const series = new Map<string, { measure: number; spokes: Map<string, Spoke> }>();
  measures.forEach((role, measure) => roleColumn(role).forEach((value, row) => {
    if (!isNumber(value)) {return;}
    const name = [measures.length > 1 && roleLabel(visual, role.ref), seriesRole && textOf(seriesValues[row])].filter(Boolean).join(' · ') || roleLabel(visual, role.ref);
    let entry = series.get(name);
    if (!entry) {
      entry = { measure, spokes: new Map() };
      series.set(name, entry);
    }
    const axis = textOf(axisValues[row]);
    const spoke = entry.spokes.get(axis);
    entry.spokes.set(axis, { row: spoke?.row ?? row, value: (spoke?.value ?? 0) + value });
  }));
  if (series.size === 0 || axes.length === 0) {
    return <EmptyVisual className="dv-radar" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  const values = [...series.values()].flatMap((entry) => [...entry.spokes.values()].map((spoke) => spoke.value));
  const scale = rangeScale(minOf(values, 0), maxOf(values, 0), 5);
  const fontSize = Math.max(8, 10 * typeScale);
  const legendFont = Math.max(7, 9.5 * typeScale);
  const names = [...series.keys()];
  const legend = series.size > 1 ? planLegend(names, width, height, legendFont) : null;
  const cx = width / 2;
  const cy = (height - (legend?.height ?? 0)) / 2;
  const maxChars = Math.max(4, Math.min(16, Math.floor(width / 5 / (fontSize * 0.55))));
  const longest = Math.min(maxChars, maxOf(axes.map((axis) => axis.length)));
  const radius = Math.max(16, Math.min(cy - fontSize - 10, cx - longest * fontSize * 0.55 - 10));
  const at = (index: number, value: number): [number, number] => {
    const reach = ((value - scale.min) / (scale.max - scale.min)) * radius;
    const angle = (index / axes.length) * Math.PI * 2;
    return [cx + reach * Math.sin(angle), cy - reach * Math.cos(angle)];
  };
  const [first] = measures;
  const selection = markSelection(props);
  const formatOf = (measure: number) => roleFormat(visual, measures[measure].ref);
  return (
    <ChartFrame className="dv-radar" desc={chartSummary('radar', measures.map((role) => role.ref).join(', '), axes.length, `${formatDetail(minOf(values), first.ref, formatOf(0))} – ${formatDetail(maxOf(values), first.ref, formatOf(0))}`)}
      height={height} ref={frame.ref} sid={sid} title={title} typeScale={typeScale} width={width}>
      {scale.ticks.map((tick) => (
        <polygon fill="none" key={tick} points={axes.map((_, index) => at(index, tick).join(',')).join(' ')} stroke={GRID_COLOR} strokeDasharray={tick === 0 ? undefined : '3 3'} />
      ))}
      {axes.map((axis, index) => {
        const [x, y] = at(index, scale.max);
        const angle = (index / axes.length) * Math.PI * 2;
        const side = Math.sin(angle);
        return (
          <g key={axis}>
            <line stroke={GRID_COLOR} x1={cx} x2={x} y1={cy} y2={y} />
            <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor={Math.abs(side) < 0.05 ? 'middle' : side > 0 ? 'start' : 'end'} x={x + side * 7} y={y - Math.cos(angle) * 9 + fontSize * 0.35}>
              <title>{axis}</title>
              {truncateLabel(axis, maxChars)}
            </text>
          </g>
        );
      })}
      {[...series].map(([name, { measure, spokes }], order) => {
        const color = seriesColor(order);
        const marks = axes.flatMap((axis, index) => {
          const spoke = spokes.get(axis);
          return spoke ? [{ axis, axisIndex: index, ...spoke, position: at(index, spoke.value) }] : [];
        });
        return (
          <g data-radar-series={name} key={name}>
            <polygon className="dv-radar-area" fill={color} fillOpacity="0.16" points={marks.map((mark) => mark.position.join(',')).join(' ')} stroke={color} strokeLinejoin="round" strokeWidth="2">
              <title>{name}</title>
            </polygon>
            {marks.map((mark) => (
              <circle cx={mark.position[0]} cy={mark.position[1]} fill={color} fillOpacity={selection.muted(mark.row) ? MUTED_OPACITY : 1} key={mark.axis} r="3.5" {...selection.attrs(axisRole, mark.row, mark.axis, true, { x: mark.axisIndex, y: order })}>
                <title>{`${mark.axis} / ${name}: ${formatDetail(mark.value, measures[measure].ref, formatOf(measure))}`}</title>
              </circle>
            ))}
          </g>
        );
      })}
      {scale.ticks.slice(1).map((tick) => (
        <text fill={AXIS_TEXT} fontSize={fontSize * 0.85} key={tick} paintOrder="stroke" pointerEvents="none" stroke="#ffffff" strokeWidth="2.5" x={cx + 4} y={at(0, tick)[1] + 3}>{formatAxis(tick, first.ref, formatOf(0))}</text>
      ))}
      {renderSeriesLegend(legend, height, legendFont)}
    </ChartFrame>
  );
};

const MAX_WORDS = 150;

interface Word { row: number; text: string; value: number }
interface PlacedWord extends Word { font: number; x: number; y: number }

function layoutWords(words: Word[], width: number, height: number, largest: number): PlacedWord[] {
  const top = words[0]?.value ?? 1;
  const low = words.at(-1)?.value ?? 0;
  const smallest = Math.min(largest, Math.max(8, largest * 0.18));
  const placed: (PlacedWord & { high: number; wide: number })[] = [];
  for (const word of words) {
    const font = top > low ? smallest + Math.sqrt((word.value - low) / (top - low)) * (largest - smallest) : largest * 0.6;
    const wide = word.text.length * font * 0.6 + 4;
    const high = font * 1.12;
    for (let step = 0; step < 900; step += 1) {
      const angle = step * 0.35;
      const reach = step * 0.0011;
      const x = width / 2 + Math.cos(angle) * reach * width * 0.55;
      const y = height / 2 + Math.sin(angle) * reach * height * 0.55;
      if (x - wide / 2 < 0 || x + wide / 2 > width || y - high / 2 < 0 || y + high / 2 > height) {continue;}
      if (placed.every((other) => Math.abs(other.x - x) * 2 >= other.wide + wide || Math.abs(other.y - y) * 2 >= other.high + high)) {
        placed.push({ ...word, font, high, wide, x, y });
        break;
      }
    }
  }
  return placed;
}

export const WordCloudVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;
  const wordRole = familyRole(visual, ['x_axis', 'category', 'label', 'detail'], isField);
  const valueRole = familyRole(visual, ['value', 'size', 'y_axis'], isMeasure) ?? familyRole(visual, ['value', 'size']);
  const values = roleColumn(valueRole);
  const totals = new Map<string, Word>();
  roleColumn(wordRole).forEach((word, row) => {
    const value = valueRole ? values[row] : 1;
    if (isBlank(word) || !isNumber(value) || value <= 0) {return;}
    const text = textOf(word);
    const known = totals.get(text);
    if (known) {known.value += value;} else {totals.set(text, { row, text, value });}
  });
  const words = [...totals.values()].sort((left, right) => right.value - left.value);
  const legendFont = Math.max(7, 9.5 * typeScale);
  const colors = markColors(visual, familyRole(visual, ['color', 'series']), width, height, legendFont);
  const signature = JSON.stringify(words.slice(0, MAX_WORDS));
  const plotHeight = Math.max(20, height - colors.legendHeight);
  const placed = React.useMemo(() => {
    const shown = JSON.parse(signature) as Word[];
    const longest = Math.max(1, shown[0]?.text.length ?? 1);
    let largest = Math.min(plotHeight * 0.32, (width * 0.8) / (longest * 0.6), 72);
    let best = layoutWords(shown, width, plotHeight, largest);
    for (let attempt = 0; attempt < 5 && best.length < shown.length; attempt += 1) {
      largest *= 0.8;
      const next = layoutWords(shown, width, plotHeight, largest);
      if (next.length > best.length) {best = next;}
    }
    return best;
  }, [plotHeight, signature, width]);
  if (words.length === 0) {
    return <EmptyVisual className="dv-word-cloud" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  const selection = markSelection(props);
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const colored = colors.tint || colors.names.length > 0;
  return (
    <ChartFrame className="dv-word-cloud" desc={chartSummary(tr('nube de palabras', 'word cloud'), valueRef, words.length, `≤ ${formatDetail(words[0].value, valueRef, format)}`)}
      height={height} note={placed.length < words.length ? tr(`${placed.length} de ${words.length} palabras`, `${placed.length} of ${words.length} words`) : undefined}
      ref={frame.ref} sid={sid} title={title} typeScale={typeScale} width={width}>
      {placed.map((word, index) => (
        <text className="dv-word" dominantBaseline="central" fill={colored ? colors.fillAt(word.row) : seriesColor(index)} fillOpacity={selection.muted(word.row) ? MUTED_OPACITY : 1}
          fontSize={word.font} fontWeight="600" key={word.text} textAnchor="middle" x={word.x} y={word.y} {...selection.attrs(wordRole, word.row, word.text)}>
          <title>{`${word.text}: ${formatDetail(word.value, valueRef, format)}${measureColorText(colors.tint, word.row)}`}</title>
          {word.text}
        </text>
      ))}
      {colors.tint ? <MeasureColorLegend color={colors.tint} fontSize={legendFont} left={8} y={height - 3} /> : renderSeriesLegend(colors.legend, height, legendFont, colors.paint)}
    </ChartFrame>
  );
};

const MAX_CARDS = 100;

function selectableCard(selection: MarkSelection, role: Parameters<MarkSelection['attrs']>[0], row: number, label: string) {
  const { style, ...attrs } = selection.attrs(role, row, label) as { style?: React.CSSProperties };
  return { attrs, style };
}

export const MultiRowCardVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const title = displayTitle(visual.title ?? '', visual.name);
  const nameRoles = familyRoles(visual, ['x_axis', 'category', 'row'], isField);
  const valueRoles = familyRoles(visual, ['value', 'y_axis', 'label']).filter((role) => !nameRoles.includes(role));
  const names = nameRoles.map(roleColumn);
  const columns = valueRoles.map(roleColumn);
  const count = maxOf([...names, ...columns].map((column) => column.length), 0);
  const selection = markSelection(props);
  const listRef = React.useRef<HTMLDivElement>(null);
  const sid = visualSid(visual.name);
  const interactive = Boolean(props.onDataSelect && nameRoles[0]?.ref.startsWith('field:') && count > 0);
  useChartMarks(listRef, { hintId: `${sid}-hint`, label: title });
  return (
    <section aria-label={title} className="dv-multi-row-card" style={cardFrame} tabIndex={count > 1 && !interactive ? 0 : undefined}>
      {title && <h3 style={{ fontSize: 13, fontWeight: 600, margin: '0 0 6px' }}>{title}</h3>}
      {count === 0 && <p style={{ margin: 0 }}>{tr('La consulta no devolvió valores.', 'The query returned no values.')}</p>}
      <div ref={listRef}>
        {Array.from({ length: Math.min(count, MAX_CARDS) }, (_, row) => {
          const name = names.map((column) => textOf(column[row])).join(' · ');
          const { attrs, style } = selectableCard(selection, nameRoles[0], row, name);
          return (
            <div data-card-row={row} key={row} style={{ ...cardRow, ...style, borderTop: row > 0 ? '1px solid var(--dv-card-border, #d8e0e7)' : undefined, opacity: selection.muted(row) ? 0.4 : undefined }} {...attrs}>
              {name && <strong style={{ display: 'block', fontSize: 13, marginBottom: 4 }}>{name}</strong>}
              <dl style={{ display: 'flex', flexWrap: 'wrap', gap: '6px 24px', margin: 0 }}>
                {valueRoles.map((role, index) => (
                  <div key={role.ref} style={{ display: 'flex', flex: '0 1 auto', flexDirection: 'column-reverse', minWidth: 72 }}>
                    <dt style={{ color: 'var(--dv-card-title, #56687a)', fontSize: 12 }}>{roleLabel(visual, role.ref)}</dt>
                    <dd style={{ fontSize: 18, fontVariantNumeric: 'tabular-nums', fontWeight: 600, margin: 0, overflowWrap: 'anywhere' }}>
                      {linkFor(columns[index][row]) ?? formatScalar(columns[index][row] ?? null, role.ref, roleFormat(visual, role.ref))}
                    </dd>
                  </div>
                ))}
              </dl>
            </div>
          );
        })}
      </div>
      {count > MAX_CARDS && <small role="note">{tr(`Mostrando ${MAX_CARDS} de ${count} tarjetas`, `Showing ${MAX_CARDS} of ${count} cards`)}</small>}
    </section>
  );
};

const cardFrame: React.CSSProperties = {
  backgroundColor: 'var(--dv-card-bg, #ffffff)', border: '1px solid var(--dv-card-border, #d8e0e7)', borderRadius: 6, boxSizing: 'border-box', height: '100%', minWidth: 0, overflow: 'auto', padding: 10, width: '100%',
};
const cardRow: React.CSSProperties = { padding: '8px 0' };

const regularPolygon = (sides: number, inner = 1): string => {
  const steps = inner < 1 ? sides * 2 : sides;
  const points = Array.from({ length: steps }, (_, index) => {
    const angle = (index / steps) * Math.PI * 2;
    const reach = index % 2 === 1 ? inner : 1;
    return [Math.sin(angle) * reach, -Math.cos(angle) * reach];
  });
  const [lowX, highX] = [minOf(points.map(([x]) => x)), maxOf(points.map(([x]) => x))];
  const [lowY, highY] = [minOf(points.map(([, y]) => y)), maxOf(points.map(([, y]) => y))];
  return `M${points.map(([x, y]) => `${((x - lowX) / (highX - lowX)) * 100},${((y - lowY) / (highY - lowY)) * 100}`).join(' L')} Z`;
};

const FORMS: Record<Exclude<FigureSpec['form'], 'rectangle' | 'rounded_rectangle' | 'ellipse'>, string> = {
  arrow: 'M0,28 L62,28 L62,0 L100,50 L62,100 L62,72 L0,72 Z',
  chevron: 'M0,0 L72,0 L100,50 L72,100 L0,100 L28,50 Z',
  heart: 'M50,100 C20,72 0,52 0,28 C0,10 12,0 27,0 C37,0 46,6 50,17 C54,6 63,0 73,0 C88,0 100,10 100,28 C100,52 80,72 50,100 Z',
  hexagon: 'M25,0 L75,0 L100,50 L75,100 L25,100 L0,50 Z',
  line: 'M0,50 L100,50',
  pentagon: regularPolygon(5),
  speech_bubble: 'M8,0 L92,0 Q100,0 100,10 L100,64 Q100,74 92,74 L42,74 L20,100 L24,74 L8,74 Q0,74 0,64 L0,10 Q0,0 8,0 Z',
  star: regularPolygon(5, 0.382),
  triangle: 'M50,0 L100,100 L0,100 Z',
};

export const ShapeVisual: React.FC<VisualProps> = ({ visual }) => {
  const { height, ref, width } = useMeasuredSize();
  const figure: FigureSpec = visual.figure ?? { form: 'rectangle' };
  const { form, text } = figure;
  const rotation = figure.rotation ?? 0;
  const line = form === 'line';
  const stroke = figure.stroke ?? (line ? '#56687a' : undefined);
  const strokeWidth = stroke ? figure.stroke_width ?? 1 : 0;
  const angle = (rotation * Math.PI) / 180;
  const turned = Math.abs(Math.sin(angle)) > Math.abs(Math.cos(angle));
  const [wide, high] = turned ? [height, width] : [width, height];
  const boxWidth = wide * Math.abs(Math.cos(angle)) + high * Math.abs(Math.sin(angle));
  const boxHeight = wide * Math.abs(Math.sin(angle)) + high * Math.abs(Math.cos(angle));
  const fit = Math.min(1, width / boxWidth, height / boxHeight);
  const [w, h] = [Math.max(1, wide * fit - strokeWidth), Math.max(1, high * fit - strokeWidth)];
  const paint = {
    fill: line ? 'none' : figure.fill ?? (stroke ? 'none' : '#d7e0ea'), fillOpacity: figure.fill_opacity ?? undefined, stroke, strokeWidth, vectorEffect: 'non-scaling-stroke' as const,
  };
  return (
    <section aria-label={text ?? undefined} className="dv-shape" data-shape={form} ref={ref} role={text ? 'note' : 'presentation'} style={{ height: '100%', minHeight: 0, overflow: 'hidden', position: 'relative', width: '100%' }}>
      <svg aria-hidden="true" height="100%" style={{ display: 'block', inset: 0, position: 'absolute' }} viewBox={`0 0 ${width} ${height}`} width="100%">
        <g transform={`translate(${width / 2} ${height / 2}) rotate(${rotation}) translate(${-w / 2} ${-h / 2})`}>
          {form === 'ellipse' ? <ellipse cx={w / 2} cy={h / 2} rx={w / 2} ry={h / 2} {...paint} />
            : form === 'rectangle' || form === 'rounded_rectangle' ? <rect height={h} rx={form === 'rectangle' ? 0 : Math.min(w, h) * 0.12} width={w} {...paint} />
              : <path d={FORMS[form]} transform={`scale(${w / 100} ${h / 100})`} {...paint} />}
        </g>
      </svg>
      {text && <span style={{ alignItems: 'center', color: !line && figure.fill && (figure.fill_opacity ?? 1) > 0.5 ? inkOn(figure.fill) : undefined, display: 'flex', fontSize: Math.max(10, Math.min(16, height * 0.5)), height: '100%', justifyContent: 'center', lineHeight: 1.15, overflowWrap: 'anywhere', padding: '0 6px', position: 'relative', textAlign: 'center', whiteSpace: 'pre-wrap' }}>{text}</span>}
    </section>
  );
};
